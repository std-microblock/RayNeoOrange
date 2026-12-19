#!/usr/bin/env python3
"""End-to-end BLE GATT 0xB81D + OpenRayneo Guest Auth + 0xF3 Diagnostics + EndTrial verification
against live RayNeoOrange running behind Real 1.0.8.13 BOOT2 + OrangeBootMux in Renode!

Uses Windows native AF_UNIX sockets (`RAYNEO_HCI_SOCKET`) directly into Renode's `BesBluetooth.cs`.
"""

import binascii
import hashlib
import json
import os
from pathlib import Path
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time

ROOT = Path(r"d:\RayNeoOrange")
RUST_ROOT = ROOT / "RayNeoOrange"
LOCAL = ROOT / "emulator/.local"
BASE_BOOT2_OUT = LOCAL / "runs/verify-mux-10813/boot2-stock-confirm/out"
DUAL_AP = RUST_ROOT / "target/orange-10813-dual/nuttx_ap.bin"

sys.path.insert(0, str(RUST_ROOT / "tools"))
import test_mux_10813 as tm  # noqa: E402

OPENRAYNEO_GUEST_SALT = bytes([
    0x07, 0x12, 0xC8, 0xAD, 0x27, 0x74, 0x41, 0x95,
    0xDE, 0x5F, 0xA1, 0xEA, 0x6D, 0x02, 0x5F, 0xB8,
])


def crc16_xmodem(data: bytes) -> int:
    return binascii.crc_hqx(data, 0)


def encode_tlv(tag: int, val: bytes) -> bytes:
    return struct.pack(">BH", tag, len(val)) + val


def decode_tlvs(data: bytes):
    out = []
    i = 0
    while i + 3 <= len(data):
        tag, length = struct.unpack_from(">BH", data, i)
        i += 3
        out.append((tag, data[i : i + length]))
        i += length
    return out


def encode_varint(v: int) -> bytes:
    out = bytearray()
    while True:
        b = v & 0x7F
        v >>= 7
        if v:
            out.append(b | 0x80)
        else:
            out.append(b)
            break
    return bytes(out)


def encode_pb_envelope(kind: int, meta_json: bytes, raw: bytes = b"") -> bytes:
    out = bytearray(b"\x08\x01")
    out += b"\x10" + encode_varint(kind)
    if meta_json:
        out += b"\x1a" + encode_varint(len(meta_json)) + meta_json
    if raw:
        out += b"\x22" + encode_varint(len(raw)) + raw
    return bytes(out)


def decode_pb_envelope(data: bytes):
    i = 0
    kind = 0
    meta = b""
    raw = b""
    while i < len(data):
        tag = data[i]
        i += 1
        field = tag >> 3
        wt = tag & 7
        if wt == 0:
            val = 0
            shift = 0
            while True:
                b = data[i]
                i += 1
                val |= (b & 0x7F) << shift
                if not (b & 0x80):
                    break
                shift += 7
            if field == 2:
                kind = val
        elif wt == 2:
            ln = 0
            shift = 0
            while True:
                b = data[i]
                i += 1
                ln |= (b & 0x7F) << shift
                if not (b & 0x80):
                    break
                shift += 7
            val = data[i : i + ln]
            i += ln
            if field == 3:
                meta = val
            elif field == 4:
                raw = val
        else:
            break
    return kind, meta, raw


def encode_rnlink(seq: int, biz: int, payload: bytes, ack_req: bool = True) -> bytes:
    body = struct.pack(">HBB", seq, 1 if ack_req else 0, biz) + payload
    crc = crc16_xmodem(body)
    return b"\xAA\x55" + struct.pack(">H", len(body)) + body + struct.pack(">H", crc)


def decode_rnlink_stream(buf: bytearray):
    frames = []
    while len(buf) >= 10:
        if buf[0:2] not in (b"\xAA\x55", b"\x55\xAA"):
            del buf[0]
            continue
        is_ack = buf[0:2] == b"\x55\xAA"
        body_len = struct.unpack_from(">H", buf, 2)[0]
        total = 4 + body_len + 2
        if len(buf) < total:
            break
        body = bytes(buf[4 : 4 + body_len])
        crc = struct.unpack_from(">H", buf, 4 + body_len)[0]
        del buf[:total]
        assert crc == crc16_xmodem(body), f"RNLink CRC mismatch: got {crc:#x}"
        seq, flags = struct.unpack_from(">HB", body, 0)
        ext = ((flags >> 1) & 1) + (flags >> 5)
        biz = body[3 + ext]
        payload = body[4 + ext :]
        frames.append((is_ack, seq, biz, payload))
    return frames


class VirtualBlePhone:
    """Minimal HCI LE controller + ATT/GATT + RNLink client speaking over BesBluetooth's AF_UNIX socket."""

    def __init__(self, sock_path: Path):
        self.sock_path = sock_path
        self.conn: socket.socket | None = None
        self.adv_data = b""
        self.scan_rsp = b""
        self.adv_enabled = False
        self.rx_att_queue = []
        self.rn_stream = bytearray()
        self.seq = 1
        self.conn_handle = 0x0040
        self.results = {}
        self.error: Exception | None = None

    def send_h4(self, pkt: bytes):
        assert self.conn is not None
        self.conn.sendall(struct.pack("<H", len(pkt)) + pkt)

    def recv_h4(self, timeout: float = 15.0) -> bytes:
        assert self.conn is not None
        self.conn.settimeout(timeout)
        hdr = b""
        while len(hdr) < 2:
            chunk = self.conn.recv(2 - len(hdr))
            if not chunk:
                raise EOFError("Renode closed HCI socket")
            hdr += chunk
        ln = struct.unpack("<H", hdr)[0]
        data = b""
        while len(data) < ln:
            chunk = self.conn.recv(ln - len(data))
            if not chunk:
                raise EOFError("Renode closed HCI socket mid-packet")
            data += chunk
        return data

    def send_cmd_complete(self, opcode: int, params: bytes):
        evt = bytes([0x04, 0x0E, 3 + len(params), 1, opcode & 0xFF, opcode >> 8]) + params
        self.send_h4(evt)

    def handle_hci_cmd(self, pkt: bytes):
        opcode = pkt[1] | (pkt[2] << 8)
        plen = pkt[3]
        params = pkt[4 : 4 + plen]
        if opcode == 0x0C03:  # Reset
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x1005:  # Read Buffer Size
            self.send_cmd_complete(opcode, struct.pack("<BHBHH", 0, 251, 64, 8, 4))
        elif opcode == 0x2002:  # LE Read Buffer Size
            self.send_cmd_complete(opcode, struct.pack("<BHB", 0, 251, 8))
        elif opcode in (0x0C01, 0x2001, 0x2005, 0x2006):
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x2008:  # LE Set Adv Data
            self.adv_data = params[1 : 1 + params[0]]
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x2009:  # LE Set Scan Rsp Data
            self.scan_rsp = params[1 : 1 + params[0]]
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x200A:  # LE Set Adv Enable
            self.adv_enabled = (params[0] == 1)
            self.send_cmd_complete(opcode, b"\x00")
        else:
            self.send_cmd_complete(opcode, b"\x00")

    def send_att(self, att_pdu: bytes):
        # L2CAP header (len, CID=0x0004) over HCI ACL (H4=0x02, PB=2, BC=0)
        l2cap = struct.pack("<HH", len(att_pdu), 0x0004) + att_pdu
        hdr = (self.conn_handle & 0x0FFF) | (2 << 12)
        acl = bytes([0x02]) + struct.pack("<HH", hdr, len(l2cap)) + l2cap
        self.send_h4(acl)

    def wait_att(self, expect_op: int | None = None, timeout: float = 10.0) -> bytes:
        # Reassemble L2CAP ATT PDUs from glasses
        l2_buf = bytearray()
        l2_expected = 0
        deadline = time.time() + timeout
        while time.time() < deadline:
            pkt = self.recv_h4(timeout=max(0.2, deadline - time.time()))
            if pkt[0] == 0x01:
                self.handle_hci_cmd(pkt)
                continue
            if pkt[0] == 0x02:
                hdr = pkt[1] | (pkt[2] << 8)
                pb = (hdr >> 12) & 3
                acl_len = pkt[3] | (pkt[4] << 8)
                body = pkt[5 : 5 + acl_len]
                # Send Number Of Completed Packets back so host ACL credits stay full!
                ncp = bytes([0x04, 0x13, 0x05, 0x01]) + struct.pack("<HH", self.conn_handle, 1)
                self.send_h4(ncp)
                if pb in (0, 2):
                    l2_expected, cid = struct.unpack_from("<HH", body, 0)
                    l2_buf = bytearray(body[4:])
                elif pb == 1:
                    l2_buf.extend(body)
                if l2_expected > 0 and len(l2_buf) >= l2_expected:
                    att = bytes(l2_buf[:l2_expected])
                    l2_buf.clear()
                    l2_expected = 0
                    if expect_op is None or att[0] == expect_op:
                        return att
                    self.rx_att_queue.append(att)
        raise TimeoutError(f"Timed out waiting for ATT opcode {expect_op}")

    def send_rnlink_and_wait_reply(self, biz: int, payload: bytes) -> tuple[int, bytes]:
        seq = self.seq
        self.seq += 1
        frame = encode_rnlink(seq, biz, payload, ack_req=True)
        # Write Command (0x52) to handle 0x0012 (RNLink Write char), chunked at 200B
        for off in range(0, len(frame), 200):
            chunk = frame[off : off + 200]
            self.send_att(bytes([0x52]) + struct.pack("<H", 0x0012) + chunk)

        deadline = time.time() + 10.0
        got_ack = False
        while time.time() < deadline:
            ntf = self.wait_att(expect_op=0x1B, timeout=max(0.2, deadline - time.time()))
            handle = struct.unpack_from("<H", ntf, 1)[0]
            assert handle == 0x0014, f"Unexpected notify handle {handle:#x}"
            self.rn_stream.extend(ntf[3:])
            for is_ack, rseq, rbiz, rpay in decode_rnlink_stream(self.rn_stream):
                if is_ack:
                    assert rseq == seq and rbiz == biz
                    got_ack = True
                else:
                    return rbiz, rpay
        raise TimeoutError(f"Timed out waiting for RNLink reply for biz={biz:#x} (got_ack={got_ack})")

    def run_session(self, srv: socket.socket):
        try:
            srv.settimeout(45.0)
            self.conn, _ = srv.accept()
            print("[PHONE-SIM] Renode BesBluetooth connected to AF_UNIX HCI socket!")

            # 1. Wait until RayNeoOrange finishes HCI init and enables BLE advertising
            deadline = time.time() + 20.0
            while not self.adv_enabled and time.time() < deadline:
                pkt = self.recv_h4(timeout=max(0.5, deadline - time.time()))
                if pkt[0] == 0x01:
                    self.handle_hci_cmd(pkt)
            assert self.adv_enabled, "RayNeoOrange did NOT enable BLE advertising!"
            adv_all = self.adv_data + self.scan_rsp
            print(f"[PHONE-SIM] BLE Advertising LIVE! adv={self.adv_data.hex()} scan={self.scan_rsp.hex()}")
            assert b"\x1d\xb8" in adv_all, "Service UUID 0xB81D missing from BLE adv data!"
            assert b"RayNeoOrange" in adv_all, "Device name 'RayNeoOrange' missing from BLE adv/scan data!"
            self.results["adv_ok"] = True

            # 2. Inject LE Connection Complete (status=0, handle=0x0040, role=slave=1)
            peer_addr = bytes([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01])
            conn_evt = bytes([0x04, 0x3E, 19, 0x01, 0x00]) + struct.pack("<HBB", self.conn_handle, 1, 1) + peer_addr + struct.pack("<HHHB", 24, 0, 200, 0)
            self.send_h4(conn_evt)
            time.sleep(0.1)

            # 3. ATT Exchange MTU (247)
            self.send_att(bytes([0x02]) + struct.pack("<H", 247))
            mtu_rsp = self.wait_att(expect_op=0x03)
            mtu = struct.unpack_from("<H", mtu_rsp, 1)[0]
            print(f"[PHONE-SIM] ATT Exchange MTU -> {mtu}")
            assert mtu == 247
            self.results["mtu"] = mtu

            # 4. ATT Read By Group Type (0x2800 Primary Services)
            self.send_att(bytes([0x10]) + struct.pack("<HHH", 0x0001, 0xFFFF, 0x2800))
            grp_rsp = self.wait_att(expect_op=0x11)
            assert b"\x1d\xb8" in grp_rsp, f"0xB81D primary service not found in {grp_rsp.hex()}"
            print(f"[PHONE-SIM] Primary service 0xB81D discovered! ({grp_rsp.hex()})")

            # 5. ATT Read Pairing Info (handle 0x0017) -> extract 6-byte device identity MAC
            self.send_att(bytes([0x0A]) + struct.pack("<H", 0x0017))
            pair_rsp = self.wait_att(expect_op=0x0B)
            pair_val = pair_rsp[1:]
            dev_mac = pair_val[:6]
            print(f"[PHONE-SIM] Read PairingInfo (0x0017): len={len(pair_val)} mac={dev_mac.hex(':')}")
            assert len(pair_val) == 20

            # 6. Enable CCCD notifications on handle 0x0015 (Write Req 0x12)
            self.send_att(bytes([0x12]) + struct.pack("<HH", 0x0015, 0x0001))
            _wr_rsp = self.wait_att(expect_op=0x13)
            print("[PHONE-SIM] CCCD 0x0015 notifications enabled!")

            # 7. OpenRayneo Guest Auth: 0x10 cmd 17 -> cmd 24 -> cmd 25 SHA-256 mutual proof!
            phone_id = bytes([0x11, 0x22, 0x33, 0x44, 0x55, 0x66])
            cmd17_inner = encode_tlv(17, phone_id)
            rbiz, rpay = self.send_rnlink_and_wait_reply(0x10, encode_tlv(17, cmd17_inner))
            assert rbiz == 0x10
            outer17 = dict(decode_tlvs(rpay))
            assert 17 in outer17
            info17 = dict(decode_tlvs(outer17[17]))
            assert info17[17] == dev_mac
            assert 25 not in info17 and 26 not in info17  # unbound guest mode!
            print(f"[PHONE-SIM] Guest cmd17 OK: name={info17[18].decode()} fw={info17[20].decode()} model={info17[22].decode()}")

            chal = bytes([0xDE, 0xAD, 0xBE, 0xEF])
            proof = hashlib.sha256(chal + phone_id + dev_mac + OPENRAYNEO_GUEST_SALT).digest()
            cmd24_inner = encode_tlv(16, chal) + encode_tlv(17, proof)
            rbiz, rpay = self.send_rnlink_and_wait_reply(0x10, encode_tlv(24, cmd24_inner))
            assert rbiz == 0x10
            outer25 = dict(decode_tlvs(rpay))
            assert 25 in outer25
            info25 = dict(decode_tlvs(outer25[25]))
            peer_chal, peer_proof = info25[16], info25[17]
            expect_peer = hashlib.sha256(peer_chal + phone_id + dev_mac + OPENRAYNEO_GUEST_SALT).digest()
            assert peer_proof == expect_peer, "Glasses cmd25 mutual SHA-256 proof mismatch!"
            print("[PHONE-SIM] Guest cmd24/25 Mutual SHA-256 Auth VERIFIED 100%!")
            self.results["guest_auth"] = True

            # 8. 0x09 OTA Read-Only Preflight (kind=1, kind=2, kind=4 refused)
            _, rpay = self.send_rnlink_and_wait_reply(0x09, encode_pb_envelope(1, b"{}"))
            k, meta, _ = decode_pb_envelope(rpay)
            j1 = json.loads(meta.decode())
            print(f"[PHONE-SIM] 0x09 kind=1 OsVersion: {j1}")
            assert k == 1 and "RayNeoOrange" in j1["OsVersion"]

            _, rpay = self.send_rnlink_and_wait_reply(0x09, encode_pb_envelope(4, b'{"Mode":1}'))
            k, meta, _ = decode_pb_envelope(rpay)
            j4 = json.loads(meta.decode())
            print(f"[PHONE-SIM] 0x09 kind=4 StartOTA (expect read-only reject): {j4}")
            assert k == 4 and j4.get("Result") is False

            # 9. 0xF3 kind=3 BootRecord JSON
            _, rpay = self.send_rnlink_and_wait_reply(0xF3, encode_pb_envelope(3, b"{}"))
            k, meta, _ = decode_pb_envelope(rpay)
            boot_json = json.loads(meta.decode())
            print(f"[PHONE-SIM] 0xF3 kind=3 BootStatus: {boot_json}")
            assert k == 3 and boot_json["mpu"] is True and boot_json["radio_blob"] is True and boot_json["analog"] == "stock"
            self.results["boot_status"] = boot_json

            # 10. 0xF3 kind=4 Full RAM Ring Log Download
            full_log = bytearray()
            cursor = 0
            chunks = 0
            while chunks < 40:
                _, rpay = self.send_rnlink_and_wait_reply(0xF3, encode_pb_envelope(4, f'{{"from":{cursor}}}'.encode()))
                k, meta, raw = decode_pb_envelope(rpay)
                mj = json.loads(meta.decode())
                assert k == 4 and mj["size"] == len(raw)
                full_log.extend(raw)
                cursor += len(raw)
                chunks += 1
                if not mj.get("more"):
                    break
            log_text = full_log.decode("utf-8", errors="replace")
            print(f"[PHONE-SIM] 0xF3 kind=4 RAM Log downloaded: {len(full_log)} B in {chunks} chunks!")
            assert "[BOOT] RayNeoOrange OS" in log_text
            assert "MUX-1.0.8.13 one-shot trial active" in log_text
            assert "[BOOT] analog: stock applied" in log_text
            assert "[DISP] first stereo frame scanned out" in log_text
            self.results["ram_log_bytes"] = len(full_log)

            # 11. 0xF3 kind=5 Live Board Telemetry JSON (poll briefly for staggered sensors_task)
            tel_json = {}
            k = 0
            for _ in range(10):
                _, rpay = self.send_rnlink_and_wait_reply(0xF3, encode_pb_envelope(5, b"{}"))
                k, meta, _ = decode_pb_envelope(rpay)
                tel_json = json.loads(meta.decode())
                if tel_json.get("bat_l", 0) > 0:
                    break
                time.sleep(0.4)
            print(f"[PHONE-SIM] 0xF3 kind=5 Telemetry: {tel_json}")
            assert k == 5 and tel_json["bat_l"] == 82 and tel_json["dist"] == "2.5m"
            self.results["telemetry"] = tel_json

            # 12. 0xF3 kind=6 {"end":1} -> Clean BLE-triggered EndTrial rollback!
            _, rpay = self.send_rnlink_and_wait_reply(0xF3, encode_pb_envelope(6, b'{"end":1}'))
            k, meta, _ = decode_pb_envelope(rpay)
            end_json = json.loads(meta.decode())
            print(f"[PHONE-SIM] 0xF3 kind=6 EndTrial reply: {end_json}")
            assert k == 6 and end_json.get("end") == 1
            self.results["end_trial_ack"] = True
        except Exception as exc:
            self.error = exc
        finally:
            if self.conn:
                try:
                    self.conn.close()
                except Exception:
                    pass


def main():
    assert BASE_BOOT2_OUT.is_dir(), "Run test_mux_10813.py first!"
    assert DUAL_AP.is_file(), "Clean Dual-Payload nuttx_ap.bin missing!"

    work = LOCAL / "runs/verify-ble-gatt-f3"
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)

    # Prepare post-Boot-2 flash state with clean Dual-Payload AP installed (OTAV=idle, latch=0xFFFFFFFF)
    st = work / "state_post_boot2"
    shutil.copytree(BASE_BOOT2_OUT, st)
    dual_ap = DUAL_AP.read_bytes()
    nor = bytearray((st / "nor.bin").read_bytes())
    nor[0x190000 : 0x190000 + len(dual_ap)] = dual_ap
    nor[0x190000 : 0x190004] = struct.pack("<I", 0xBE57_EC1C)
    (st / "nor.bin").write_bytes(nor)

    sock_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock_srv.bind(("127.0.0.1", 0))
    port = sock_srv.getsockname()[1]
    sock_srv.listen(1)

    phone = VirtualBlePhone(work / f"tcp-{port}")
    t = threading.Thread(target=phone.run_session, args=(sock_srv,), daemon=True)
    t.start()

    # Run Boot 3 with a run-local TCP bridge in the copied BesBluetooth.cs (zero repo modification!)
    out_dir = work / "boot3-ble"
    out_dir.mkdir(parents=True)
    nor_file = (st / "nor.bin").resolve()
    bth_file = (st / "bth-nor.bin").resolve()
    nand_file = (st / "nand.dat").resolve()
    nor_bytes = nor_file.read_bytes()
    entry, stack = tm.entry_point(nor_bytes[tm.SLOT : tm.SLOT + tm.SLOT_SIZE])
    shutil.copyfile(tm.MODEL / "best1700-recovery.repl", out_dir / "board.repl")
    models = sorted(tm.MODEL.glob("*.cs"), key=lambda p: (p.name != "BoardPower.cs", p.name))
    lines = []
    for m in models:
        dst_cs = out_dir / m.name
        if m.name == "BesBluetooth.cs":
            src_txt = m.read_text(encoding="utf-8")
            old_conn = (
                "radio = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);\r\n"
                "            radio.Connect(new UnixDomainSocketEndPoint(path));"
            )
            if old_conn not in src_txt:
                old_conn = old_conn.replace("\r\n", "\n")
            assert old_conn in src_txt, "BesBluetooth.cs socket connect line not found"
            new_conn = (
                'if(path.StartsWith("tcp://")) { var hp = path.Substring(6).Split(\':\'); '
                'radio = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp); '
                'radio.Connect(System.Net.IPAddress.Parse(hp[0]), int.Parse(hp[1])); } else { '
                'radio = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified); '
                'radio.Connect(new UnixDomainSocketEndPoint(path)); }'
            )
            dst_cs.write_text(src_txt.replace(old_conn, new_conn, 1), encoding="utf-8")
        else:
            shutil.copyfile(m, dst_cs)
        lines.append(f"include @{m.name}")
    (out_dir / "loop.py").write_text(tm.LOOP_PY, encoding="utf-8")
    lines += [
        "include @loop.py",
        'mach create "glasses"',
        "machine LoadPlatformDescription @board.repl",
        "machine SetSerialExecution true",
        'emulation SetGlobalQuantum "0.001"',
        "cpu PerformanceInMips 24",
        "apc1 PerformanceInMips 3",
        "bth PerformanceInMips 3",
        f"sysbus LoadBinary @{nor_file} 0x30000000",
        f"sysbus LoadBinary @{bth_file} 0x28000000",
        f"nandControl LoadState @{nand_file}",
        f"cpu SP {stack:#x}",
        f"cpu PC {entry | 1:#x}",
        "uart_to_file",
        f'cpu AddHook {tm.AP_ENTRY:#x} "machine[\'sysbus.norControl\'].Note(\'AP entered\'); cpu.RemoveHooksAt({tm.AP_ENTRY})"',
        'cpu AddHook 0x10a92014 "machine[\'sysbus.norControl\'].Note(\'RayNeoOrange entered\'); cpu.RemoveHooksAt(0x10a92014)"',
        "run_boot 12000 20",
    ]
    (out_dir / "boot.resc").write_text("\n".join(lines) + "\n", encoding="utf-8")

    env = dict(
        os.environ,
        RAYNEO_RUN=str(out_dir),
        RAYNEO_HCI_SOCKET=f"tcp://127.0.0.1:{port}",
        TEMP=str(LOCAL / "tmp"),
        TMP=str(LOCAL / "tmp"),
    )
    try:
        print(f"=== [BLE Test Boot 3] Booting RayNeoOrange behind Real 1.0.8.13 BOOT2 + Virtual BLE Phone (tcp://127.0.0.1:{port}) ===")
        with (out_dir / "renode.log").open("w", encoding="utf-8") as log:
            proc = subprocess.run(
                [str(tm.RENODE), "--disable-gui", "--console", "--plain", "-e", "include @boot.resc; quit"],
                cwd=out_dir,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=180,
            )
        if proc.returncode != 0 or not (out_dir / "end.txt").is_file():
            raise RuntimeError(f"Renode failed rc={proc.returncode}, see {out_dir / 'renode.log'}")
        reason, elapsed, pc, insns, mode, ops = (out_dir / "end.txt").read_text().split("|")
        after_nor = (out_dir / "out/nor.bin").read_bytes()
        r3 = {
            "end": reason or "time-limit",
            "ms": int(elapsed),
            "pc": pc,
            "bootmode_out": mode,
            "flash_ops": int(ops),
            "latch_after": f"0x{struct.unpack_from('<I', after_nor, tm.LATCH_NOR_OFF)[0]:08x}",
        }
    finally:
        t.join(timeout=5.0)
        sock_srv.close()

    u3 = (work / "boot3-ble/uart0.log").read_text(errors="replace")
    print("Boot 3 report:", json.dumps(r3))
    print("Boot 3 UART:\n" + u3)

    if phone.error:
        raise RuntimeError(f"Virtual BLE Phone failed: {phone.error}") from phone.error

    assert phone.results.get("adv_ok") is True
    assert phone.results.get("guest_auth") is True
    assert phone.results.get("ram_log_bytes", 0) > 400
    assert phone.results.get("end_trial_ack") is True
    assert r3["end"].startswith("reset:"), f"Expected BLE EndTrial to trigger chip reset, got {r3['end']}"
    assert r3["latch_after"] == "0x00000000"
    assert "[BT] 0xF3 EndTrial requested by companion" in u3
    assert "[BOOT] trial ended -> rolling back" in u3

    # Verify Boot 4 immediately returns to Stock 1.0.8.13!
    print("\n=== [BLE Test Boot 4] Verifying instant return to Stock 1.0.8.13 after BLE EndTrial ===")
    r4, _ = tm.run_boot(
        work / "boot3-ble/out",
        work / "boot4-stock",
        bootmode=int(r3["bootmode_out"], 16),
        milliseconds=15000,
        sram=work / "boot3-ble/out/sram.bin",
    )
    u4 = (work / "boot4-stock/uart0.log").read_text(errors="replace")
    e4 = (work / "boot4-stock/events.log").read_text(errors="replace")
    tm.verify_stock_boot_log(u4, e4, "BLE EndTrial Boot 4")
    print("ALL BLE GATT 0xB81D + GUEST AUTH + 0xF3 LOGS/TELEMETRY + ENDTRIAL -> STOCK 1.0.8.13 PASSED 100%!")


if __name__ == "__main__":
    main()
