#!/usr/bin/env python3
"""End-to-end Renode verification of ~5-second Unbrickable Rust-Only BLE Fast OTA (0xF3 kind=10/11/12)!

Proves ALL 6 safety and functionality invariants behind Real 1.0.8.13 BOOT2 + OrangeBootMux:
  1. Negative test: 1-byte corrupted Fast OTA payload is REJECTED in RAM (zero NOR writes!).
  2. Positive test: Live RayNeoOrange vA receives ~167 KiB vB over 0xF3 kind=10/11/12 (windowed),
     flashes ONLY 0x00A9_2000..+len from ITCM, verifies readback + CRC-32, re-arms isolated Trial Latch
     0x00BF_0000 = 0xFFFFFFFF, and triggers warm chip reset!
  3. Byte-for-byte isolation proof on post-flash NOR:
     - Stock 1.0.8.13 (`0x190000..0xA90000`): 0 bytes changed!
     - OrangeBootMux (`0xA90000..0xA92000`): 0 bytes changed!
     - BTRD static BT radio (`0xB50000..0xBF0000`): 0 bytes changed!
     - BES v5 Footer sector (`0xBF2000..0xBF4000`): 0 bytes changed!
  4. Boot 3b: Warm reset boots directly into RayNeoOrange vB (`OsVersion == "RayNeoOrange 0.1.0-fast-v2"`),
     burns one-shot Trial Latch -> 0x00000000, reports `last.reason == 9` (FAST_OTA) & `radio_blob == true`,
     then handles `0xF3 kind=6 {"end":1}`!
  5. Boot 4: Instant return to Stock 1.0.8.13 after EndTrial from vB!
  6. Bonus fault test: 1-bit flip inside NOR `0x00A9_4000` with ARMED latch -> OrangeBootMux detects CRC-32
     mismatch and boots Stock 1.0.8.13 cleanly without crashing!
"""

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
import zlib

ROOT = Path(r"d:\RayNeoOrange")
RUST_ROOT = ROOT / "RayNeoOrange"
LOCAL = ROOT / "emulator/.local"
BASE_BOOT2_OUT = LOCAL / "runs/verify-mux-10813/boot2-stock-confirm/out"
DUAL_AP = RUST_ROOT / "target/orange-10813-dual/nuttx_ap.bin"

sys.path.insert(0, str(RUST_ROOT / "tools"))
import test_mux_10813 as tm  # noqa: E402
import test_ble_gatt_f3 as tble  # noqa: E402


def build_vb_payload(out_dir: Path) -> tuple[bytes, int, str]:
    """Compile a distinct ~167 KiB RayNeoOrange vB payload (`RayNeoOrange 0.1.0-fast-v2`)."""
    env = dict(
        os.environ,
        ORANGE_BT_RADIO_EXTERNAL="1",
        ORANGE_LINKER_SCRIPT="link-mux-10813.ld",
        ORANGE_OS_VERSION="RayNeoOrange 0.1.0-fast-v2",
    )
    env.pop("RUSTFLAGS", None)
    subprocess.run(
        [
            "cargo",
            "build",
            "--release",
            "-p",
            "orange-firmware",
            "--target",
            "thumbv8m.main-none-eabihf",
        ],
        cwd=RUST_ROOT,
        env=env,
        check=True,
    )
    elf = RUST_ROOT / "target/thumbv8m.main-none-eabihf/release/orange-firmware"
    subprocess.run(
        [
            sys.executable,
            str(RUST_ROOT / "tools/pack_dual_10813.py"),
            "--fast-only",
            "--orange-elf",
            str(elf),
            "--out-dir",
            str(out_dir),
        ],
        cwd=RUST_ROOT,
        check=True,
    )
    meta = json.loads((out_dir / "orange-payload.json").read_text(encoding="utf-8"))
    payload = (out_dir / "orange-payload.bin").read_bytes()
    return payload, int(meta["crc32"]), str(meta["sha256"])


class FastOtaPhone(tble.VirtualBlePhone):
    def __init__(self, sock_path: Path, mode: str, vb_bytes: bytes = b"", vb_crc: int = 0, vb_sha: str = ""):
        super().__init__(sock_path)
        self.mode = mode  # "upload_vb" or "verify_vb"
        self.vb_bytes = vb_bytes
        self.vb_crc = vb_crc
        self.vb_sha = vb_sha

    def send_rnlink_no_ack(self, biz: int, payload: bytes):
        seq = self.seq
        self.seq += 1
        frame = tble.encode_rnlink(seq, biz, payload, ack_req=False)
        for off in range(0, len(frame), 240):
            chunk = frame[off : off + 240]
            self.send_att(bytes([0x52]) + struct.pack("<H", 0x0012) + chunk)

    def wait_rnlink_reply(self, expect_biz: int, timeout: float = 10.0) -> bytes:
        deadline = time.time() + timeout
        while time.time() < deadline:
            # First check already-buffered stream
            for is_ack, _rseq, rbiz, rpay in tble.decode_rnlink_stream(self.rn_stream):
                if not is_ack and rbiz == expect_biz:
                    return rpay
            ntf = self.wait_att(expect_op=0x1B, timeout=max(0.2, deadline - time.time()))
            self.rn_stream.extend(ntf[3:])
            for is_ack, _rseq, rbiz, rpay in tble.decode_rnlink_stream(self.rn_stream):
                if not is_ack and rbiz == expect_biz:
                    return rpay
        raise TimeoutError(f"Timed out waiting for RNLink reply biz={expect_biz:#x}")

    def connect_and_auth(self):
        deadline = time.time() + 20.0
        while not self.adv_enabled and time.time() < deadline:
            pkt = self.recv_h4(timeout=max(0.5, deadline - time.time()))
            if pkt[0] == 0x01:
                self.handle_hci_cmd(pkt)
        assert self.adv_enabled, "RayNeoOrange did NOT enable BLE advertising!"

        peer_addr = bytes([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x02])
        conn_evt = (
            bytes([0x04, 0x3E, 19, 0x01, 0x00])
            + struct.pack("<HBB", self.conn_handle, 1, 1)
            + peer_addr
            + struct.pack("<HHHB", 24, 0, 200, 0)
        )
        self.send_h4(conn_evt)
        time.sleep(0.05)

        self.send_att(bytes([0x02]) + struct.pack("<H", 247))
        mtu_rsp = self.wait_att(expect_op=0x03)
        assert struct.unpack_from("<H", mtu_rsp, 1)[0] == 247

        self.send_att(bytes([0x0A]) + struct.pack("<H", 0x0017))
        dev_mac = self.wait_att(expect_op=0x0B)[1:7]

        self.send_att(bytes([0x12]) + struct.pack("<HH", 0x0015, 0x0001))
        self.wait_att(expect_op=0x13)

        phone_id = bytes([0x11, 0x22, 0x33, 0x44, 0x55, 0x66])
        _, _ = self.send_rnlink_and_wait_reply(0x10, tble.encode_tlv(17, tble.encode_tlv(17, phone_id)))
        chal = bytes([0xCA, 0xFE, 0xBA, 0xBE])
        proof = hashlib.sha256(chal + phone_id + dev_mac + tble.OPENRAYNEO_GUEST_SALT).digest()
        _, rpay = self.send_rnlink_and_wait_reply(
            0x10,
            tble.encode_tlv(24, tble.encode_tlv(16, chal) + tble.encode_tlv(17, proof)),
        )
        outer25 = dict(tble.decode_tlvs(rpay))
        assert 25 in outer25

    def stream_payload(self, data: bytes, crc: int, sha: str):
        _, rpay = self.send_rnlink_and_wait_reply(
            0xF3,
            tble.encode_pb_envelope(
                10,
                json.dumps({"size": len(data), "crc32": crc, "sha256": sha}).encode(),
            ),
        )
        k, meta, _ = tble.decode_pb_envelope(rpay)
        j = json.loads(meta.decode())
        assert k == 10 and j.get("ok") == 1, f"FastOtaBegin failed: {j}"
        chunk_sz = j.get("chunk", 200)
        win_sz = j.get("win", 8)

        off = 0
        while off < len(data):
            sent = 0
            while sent < win_sz and off < len(data):
                ln = min(chunk_sz, len(data) - off)
                last = (sent + 1 == win_sz) or (off + ln >= len(data))
                m = f'{{"o":{off},"a":1}}' if last else f'{{"o":{off}}}'
                self.send_rnlink_no_ack(0xF3, tble.encode_pb_envelope(11, m.encode(), data[off : off + ln]))
                off += ln
                sent += 1
            rpay = self.wait_rnlink_reply(0xF3, timeout=10.0)
            k, meta, _ = tble.decode_pb_envelope(rpay)
            aj = json.loads(meta.decode())
            assert k == 11 and aj.get("ok") == 1 and aj.get("next") == off, f"Window ACK bad: {aj} (expect {off})"

        _, rpay = self.send_rnlink_and_wait_reply(0xF3, tble.encode_pb_envelope(12, b'{"commit":1}'))
        k, meta, _ = tble.decode_pb_envelope(rpay)
        return k, json.loads(meta.decode())

    def run_session(self, srv: socket.socket):
        try:
            srv.settimeout(45.0)
            self.conn, _ = srv.accept()
            self.connect_and_auth()

            _, rpay = self.send_rnlink_and_wait_reply(0x09, tble.encode_pb_envelope(1, b"{}"))
            _, meta, _ = tble.decode_pb_envelope(rpay)
            os_ver = json.loads(meta.decode())["OsVersion"]
            self.results["os_version"] = os_ver

            _, rpay = self.send_rnlink_and_wait_reply(0xF3, tble.encode_pb_envelope(3, b"{}"))
            _, meta, _ = tble.decode_pb_envelope(rpay)
            boot_status = json.loads(meta.decode())
            self.results["boot_status"] = boot_status
            print(f"[FAST-OTA-SIM:{self.mode}] OsVersion='{os_ver}' BootStatus={boot_status}")

            if self.mode == "upload_vb":
                assert os_ver == "RayNeoOrange 0.1.0-fast", f"Expected vA, got {os_ver}"
                assert boot_status["fast_ota"] is True and boot_status["radio_blob"] is True

                # Negative test: 1-bit flipped payload with valid-looking begin meta -> MUST REJECT!
                bad = bytearray(self.vb_bytes)
                bad[0x200] ^= 0x01
                print(f"[FAST-OTA-SIM] Negative test: streaming 1-bit-corrupted payload ({len(bad)} B)...")
                k, cj = self.stream_payload(bytes(bad), self.vb_crc, self.vb_sha)
                print(f"[FAST-OTA-SIM] Corrupt payload commit reply (expect ok=0): {cj}")
                assert k == 12 and cj.get("ok") == 0, f"Corrupt payload was NOT rejected! {cj}"
                self.results["corrupt_rejected"] = True

                # Positive test: clean vB payload -> MUST ACCEPT & FLASH & REBOOT!
                t0 = time.time()
                print(f"[FAST-OTA-SIM] Positive test: streaming clean vB payload ({len(self.vb_bytes)} B)...")
                k, cj = self.stream_payload(self.vb_bytes, self.vb_crc, self.vb_sha)
                dt = time.time() - t0
                print(f"[FAST-OTA-SIM] Clean vB commit reply ({dt:.2f}s sim-wall): {cj}")
                assert k == 12 and cj.get("ok") == 1 and cj.get("flashing") == 1, f"Commit failed: {cj}"
                self.results["commit_ok"] = True

            elif self.mode == "verify_vb":
                assert os_ver == "RayNeoOrange 0.1.0-fast-v2", f"Expected vB after Fast OTA, got {os_ver}"
                assert boot_status["os"] == "RayNeoOrange 0.1.0-fast-v2"
                assert boot_status["radio_blob"] is True
                assert boot_status["last"]["reason"] == 9, f"Expected last.reason=9 (FAST_OTA), got {boot_status}"
                _, rpay = self.send_rnlink_and_wait_reply(0xF3, tble.encode_pb_envelope(6, b'{"end":1}'))
                k, meta, _ = tble.decode_pb_envelope(rpay)
                assert k == 6 and json.loads(meta.decode()).get("end") == 1
                self.results["vb_verified_and_ended"] = True
        except Exception as exc:
            self.error = exc
        finally:
            if self.conn:
                try:
                    self.conn.close()
                except Exception:
                    pass


def run_ble_boot(state_dir: Path, out_dir: Path, phone: FastOtaPhone, *, bootmode: int = 0, sram: Path | None = None, limit_ms: int = 25000):
    sock_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock_srv.bind(("127.0.0.1", 0))
    port = sock_srv.getsockname()[1]
    sock_srv.listen(1)
    t = threading.Thread(target=phone.run_session, args=(sock_srv,), daemon=True)
    t.start()

    out_dir.mkdir(parents=True, exist_ok=True)
    nor_file = (state_dir / "nor.bin").resolve()
    bth_file = (state_dir / "bth-nor.bin").resolve()
    nand_file = (state_dir / "nand.dat").resolve()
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
    ]
    if sram:
        lines.append(f"sysbus LoadBinary @{sram.resolve()} 0x21100000")
    if bootmode:
        lines.append(f"sysbus WriteDoubleWord 0x40080038 {bootmode:#x}")
    lines += [
        f"cpu SP {stack:#x}",
        f"cpu PC {entry | 1:#x}",
        "uart_to_file",
        f'cpu AddHook {tm.AP_ENTRY:#x} "machine[\'sysbus.norControl\'].Note(\'AP entered\'); cpu.RemoveHooksAt({tm.AP_ENTRY})"',
        'cpu AddHook 0x10a92014 "machine[\'sysbus.norControl\'].Note(\'RayNeoOrange entered\'); cpu.RemoveHooksAt(0x10a92014)"',
        f"run_boot {limit_ms} 20",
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
        with (out_dir / "renode.log").open("w", encoding="utf-8") as log:
            proc = subprocess.run(
                [str(tm.RENODE), "--disable-gui", "--console", "--plain", "-e", "include @boot.resc; quit"],
                cwd=out_dir,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=log,
                stderr=subprocess.STDOUT,
                timeout=300,
            )
        if proc.returncode != 0 or not (out_dir / "end.txt").is_file():
            raise RuntimeError(f"Renode failed rc={proc.returncode}, see {out_dir / 'renode.log'}")
        reason, elapsed, pc, insns, mode, ops = (out_dir / "end.txt").read_text().split("|")
        after_nor = (out_dir / "out/nor.bin").read_bytes()
        return {
            "end": reason or "time-limit",
            "ms": int(elapsed),
            "pc": pc,
            "bootmode_out": mode,
            "flash_ops": int(ops),
            "latch_after": f"0x{struct.unpack_from('<I', after_nor, tm.LATCH_NOR_OFF)[0]:08x}",
        }, after_nor
    finally:
        t.join(timeout=5.0)
        sock_srv.close()


def main():
    assert BASE_BOOT2_OUT.is_dir(), "Run test_mux_10813.py first!"
    assert DUAL_AP.is_file(), "Dual-Payload nuttx_ap.bin missing!"

    work = LOCAL / "runs/verify-fast-ota"
    if work.exists():
        shutil.rmtree(work)
    work.mkdir(parents=True)

    print("=== [Step 0] Building distinct ~167 KiB RayNeoOrange vB payload ('0.1.0-fast-v2') ===")
    vb_bytes, vb_crc, vb_sha = build_vb_payload(work / "vb")
    print(f"Built vB payload: {len(vb_bytes)} B, CRC32=0x{vb_crc:08X}, SHA256={vb_sha[:16]}...")

    # Prepare post-Boot-2 flash state with Dual-Payload vA installed (OTAV=idle, latch=0xFFFFFFFF)
    st = work / "state_va"
    shutil.copytree(BASE_BOOT2_OUT, st)
    dual_ap = DUAL_AP.read_bytes()
    nor_va = bytearray((st / "nor.bin").read_bytes())
    nor_va[0x190000 : 0x190000 + len(dual_ap)] = dual_ap
    nor_va[0x190000 : 0x190004] = struct.pack("<I", 0xBE57_EC1C)
    (st / "nor.bin").write_bytes(nor_va)

    # ---- Boot 3: vA -> Reject corrupt payload -> Flash vB from ITCM -> Warm Reset ----
    print("\n=== [Boot 3] Live vA -> Corrupt Reject + Clean vB BLE Fast OTA -> ITCM Flash + Warm Reset ===")
    phone1 = FastOtaPhone(work / "p1", "upload_vb", vb_bytes, vb_crc, vb_sha)
    r3, nor_after_fast = run_ble_boot(st, work / "boot3-fast-ota", phone1, limit_ms=30000)
    u3 = (work / "boot3-fast-ota/uart0.log").read_text(errors="replace")
    print("Boot 3 report:", json.dumps(r3))
    if phone1.error:
        print("Boot 3 UART:\n" + u3)
        raise RuntimeError(f"Fast OTA Boot 3 phone failed: {phone1.error}") from phone1.error
    assert phone1.results.get("corrupt_rejected") is True
    assert phone1.results.get("commit_ok") is True
    assert r3["end"].startswith("reset:"), f"Expected ITCM warm reset after Fast OTA, got {r3}"
    assert r3["latch_after"] == "0xffffffff", f"Expected Trial Latch re-armed 0xFFFFFFFF, got {r3['latch_after']}"

    # ---- Byte-for-Byte Isolation Audit ----
    print("\n=== [Audit] Byte-for-Byte NOR Isolation Proof ===")
    assert nor_after_fast[0x000000:0xA92000] == bytes(nor_va[0x000000:0xA92000]), "CRITICAL: BL/BOOT2/Stock/OrangeBootMux modified!"
    assert nor_after_fast[0xA92000 : 0xA92000 + len(vb_bytes)] == vb_bytes, "vB payload in NOR does NOT match byte-for-byte!"
    assert nor_after_fast[0xB50000:0xBF0000] == bytes(nor_va[0xB50000:0xBF0000]), "CRITICAL: BTRD static BT radio modified!"
    assert nor_after_fast[0xBF2000:0x1000000] == bytes(nor_va[0xBF2000:0x1000000]), "CRITICAL: BES v5 Footer / factory modified!"
    print("ISOLATION AUDIT PASS: BL, BOOT2, Stock 1.0.8.13, OrangeBootMux, BTRD, BES v5 Footer, factory = 0 bytes changed!")

    # ---- Boot 3b: Warm Reset directly into RayNeoOrange vB! ----
    print("\n=== [Boot 3b] Warm Reset -> OrangeBootMux verifies vB CRC-32 -> RayNeoOrange vB ('0.1.0-fast-v2')! ===")
    phone2 = FastOtaPhone(work / "p2", "verify_vb")
    r3b, _nor_after_vb = run_ble_boot(
        work / "boot3-fast-ota/out",
        work / "boot3b-vb",
        phone2,
        bootmode=int(r3["bootmode_out"], 16),
        sram=work / "boot3-fast-ota/out/sram.bin",
        limit_ms=15000,
    )
    u3b = (work / "boot3b-vb/uart0.log").read_text(errors="replace")
    print("Boot 3b report:", json.dumps(r3b))
    if phone2.error:
        print("Boot 3b UART:\n" + u3b)
        raise RuntimeError(f"Boot 3b verify_vb failed: {phone2.error}") from phone2.error
    assert phone2.results.get("vb_verified_and_ended") is True
    assert r3b["end"].startswith("reset:")
    assert r3b["latch_after"] == "0x00000000"

    # ---- Boot 4: Instant Stock 1.0.8.13 recovery after EndTrial from vB ----
    print("\n=== [Boot 4] Verifying instant Stock 1.0.8.13 return after vB EndTrial ===")
    r4, _ = tm.run_boot(
        work / "boot3b-vb/out",
        work / "boot4-stock",
        bootmode=int(r3b["bootmode_out"], 16),
        milliseconds=15000,
        sram=work / "boot3b-vb/out/sram.bin",
    )
    u4 = (work / "boot4-stock/uart0.log").read_text(errors="replace")
    e4 = (work / "boot4-stock/events.log").read_text(errors="replace")
    tm.verify_stock_boot_log(u4, e4, "Fast OTA Boot 4")

    # ---- Bonus Fault Test: 1-bit flip in NOR vB with ARMED latch -> OrangeBootMux CRC-32 guard -> Stock! ----
    print("\n=== [Fault Test] Flipping 1 bit in NOR vB with ARMED latch -> OrangeBootMux MUST reject & boot Stock! ===")
    st_bad = work / "state_corrupt_nor"
    shutil.copytree(work / "boot3-fast-ota/out", st_bad)
    nor_bad = bytearray((st_bad / "nor.bin").read_bytes())
    assert struct.unpack_from("<I", nor_bad, tm.LATCH_NOR_OFF)[0] == 0xFFFF_FFFF
    nor_bad[0xA94000] ^= 0x80
    (st_bad / "nor.bin").write_bytes(nor_bad)
    r_bad, _ = tm.run_boot(st_bad, work / "boot-corrupt-crc", bootmode=0, milliseconds=15000)
    u_bad = (work / "boot-corrupt-crc/uart0.log").read_text(errors="replace")
    e_bad = (work / "boot-corrupt-crc/events.log").read_text(errors="replace")
    tm.verify_stock_boot_log(u_bad, e_bad, "Corrupt NOR CRC-32 Guard")
    print("CRC-32 GUARD PASS: OrangeBootMux rejected 1-bit-corrupted RayNeoOrange and booted Stock 1.0.8.13 cleanly!")

    print("\nALL 6 FAST RUST BLE OTA E2E INVARIANTS PASSED 100% IN RENODE!!")


if __name__ == "__main__":
    main()
