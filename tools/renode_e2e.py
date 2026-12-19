#!/usr/bin/env python3
"""Self-contained Hardware GC265 E2E Verification Script for RayNeoOrange on Renode (BEST1700).

Boots the compiled release `orange-firmware` ELF inside Renode's BEST1700 AP board model
WITHOUT modifying any files under `<workspace>/emulator/`, and exercises every hardware
input channel supported by the emulator:
  1. SPI NAND (`nandControl`) + BBT + LittleFS v2 + uncached PSRAM CJK TrueType font streaming
  2. GC265 2.5D Vector GPU (`gpu`) + IV654DSF dual-eye LCDC QSPI scanout (`display` -> `frame.pgm`)
     with zero command-buffer overflow verification across all rendered scenes
  3. Dirty-driven zero-redraw clock-gating verification (`FrameCount` delta == 0 over 1.0 s idle)
  4. Bidirectional BLE HCI -> ATT/GATT `0xB81D` -> RNLink -> Guest Auth -> `0xF3` Diag +
     live `orange-protocol` injection (`0x0F` ClockSync/PhoneState/HandoffCmd, `0x15` Toast,
     `0xF1` Nav/Music/Reader) + unsolicited glasses-to-phone `0x0F` `SettingsSync` verification
     via a run-local TCP bridge on `BesBluetooth.cs`
  5. MixoOts optical rotary crown wheel (`i2c0.ots Rotate`)
  6. GPIO crown button (`gpio0` pin 1): short-click, double-click (Quick Panel), long-press hold
     (0.85 s Charge Ring + exit to Hub)
  7. GPIO Hall temple-fold sensor (`gpio0` pin 0): fold -> hard display power_off, unfold -> wake
  8. Dynamically attached ST LSM6DSO 6-axis hardware IMU (`i2c1.apImu`, `WHO_AM_I=0x6C`)
     transformed through Venus's physical right-temple `MountMatrix(101, -65, -65)` for:
       - Quick Panel subpixel `ImuPointer` movement
       - `ShakeSleep` gesture -> display `power_off`
       - Inbound BLE `0x15` Toast waking a `PowerState::Off` display cleanly and returning to sleep
       - `HeadUp` `WakeGesture` -> split-slide `Glance` screen

Outputs (under `--out-dir`, defaulting to `<repo>/target/renode-e2e/`):
  - `frames/*.png`: Decoded waveguide-green `1080x220` stereo L+R PNGs + `contact_sheet_2x.png`
  - `sleep_toast_wake.png`: Decoded stereo PNG captured when BLE `0x15` Toast wakes `PowerState::Off`
  - `boot.log`: Full UART0 boot & runtime log
  - `ram_log.txt`: RAM ring-buffer log downloaded live over BLE `0xF3 kind=4`
  - `renode.log`: Full Renode emulator log
  - `report.json`: Quantitative boot, font, BLE, IMU, zero-redraw, GPU overflow, and per-frame metrics
"""

from __future__ import annotations

import argparse
import binascii
import hashlib
import io
import json
import os
from pathlib import Path
import re
import shutil
import socket
import struct
import subprocess
import sys
import threading
import time
import zlib

try:
    from PIL import Image, ImageDraw
except ImportError:
    Image = None  # type: ignore[assignment]
    ImageDraw = None  # type: ignore[assignment]


SCRIPT_PATH = Path(__file__).resolve()
TOOLS_DIR = SCRIPT_PATH.parent
RUST_ROOT = TOOLS_DIR.parent
WORKSPACE_ROOT = RUST_ROOT.parent
EMU_ROOT = WORKSPACE_ROOT / "emulator"
EMU_PLATFORM = EMU_ROOT / "platform"
EMU_LOCAL = EMU_ROOT / ".local"

DEFAULT_ELF = RUST_ROOT / "target" / "thumbv8m.main-none-eabihf" / "release" / "orange-firmware"
DEFAULT_OUT_DIR = RUST_ROOT / "target" / "renode-e2e"
DEFAULT_RENODE = (
    EMU_LOCAL / "tools" / "renode-1.17.1-windows" / "renode_1.17.1-portable" / "renode.exe"
)
DEFAULT_TMP = EMU_LOCAL / "tmp"
DEFAULT_FONT_CACHE_SC = EMU_LOCAL / "font-cache" / "NotoSansSC[wght].ttf"
DEFAULT_EMU_FONTS_DIR = EMU_LOCAL / "fonts"

BES_AP_UNCACHED_BASE = 0x30190000
BES_FOOTER_MAGIC = 0xBE57341D

OPENRAYNEO_GUEST_SALT = bytes([
    0x07, 0x12, 0xC8, 0xAD, 0x27, 0x74, 0x41, 0x95,
    0xDE, 0x5F, 0xA1, 0xEA, 0x6D, 0x02, 0x5F, 0xB8,
])


# ============================================================================
# 1. BES1700 v5 Firmware Packer & Complete-CJK LittleFS Font Builder
# ============================================================================

def find_objcopy() -> str:
    for name in ("llvm-objcopy", "rust-objcopy", "arm-none-eabi-objcopy"):
        found = shutil.which(name)
        if found:
            return found
    raise FileNotFoundError("No objcopy found in PATH (install llvm-objcopy or rust-objcopy)")


def pack_firmware_elf(elf: Path, out_bin: Path) -> tuple[bytes, int, int]:
    """Convert compiled ELF into BES1700 v5 AP binary and extract (bytes, entry, stack)."""
    if not elf.is_file():
        raise FileNotFoundError(f"Firmware ELF not found: {elf}")
    raw_tmp = out_bin.with_suffix(".raw.bin")
    subprocess.run([find_objcopy(), "-O", "binary", str(elf), str(raw_tmp)], check=True)
    data = bytearray(raw_tmp.read_bytes())
    raw_tmp.unlink()
    if len(data) < 128:
        raise ValueError(f"Packed firmware too small: {len(data)} bytes")
    pad = (-len(data)) & 15
    if pad:
        data.extend(b"\xff" * pad)
    struct.pack_into("<I", data, 0, 0xFFFFFFFF)
    data.extend(struct.pack("<II", BES_FOOTER_MAGIC, BES_AP_UNCACHED_BASE))

    # Validate BES v5 startup trampoline and extract entry/SP (same logic as emulator/scripts/boot-ap.py).
    if data[4:8] != b"\x00\x00\x05\x00" or data[17:20] != b"\x48\x00\x47":
        raise ValueError("Invalid BES v5 startup header / trampoline")
    info_off = struct.unpack_from("<I", data, 12)[0] - BES_AP_UNCACHED_BASE
    if not 0 <= info_off < len(data) - 8 or b"CHIP=best1700" not in data[info_off:-8].splitlines():
        raise ValueError("Missing CHIP=best1700 in build-info block")
    literal = 0x14 + 4 * data[16]
    target, stack = struct.unpack_from("<II", data, literal)
    entry = BES_AP_UNCACHED_BASE - 0x20000000 + 0x10
    if target != entry + 5 or not 0x20000000 < stack <= 0x20400000 or stack % 4:
        raise ValueError(f"Unexpected entry/stack: target={target:#x} entry={entry:#x} stack={stack:#x}")

    out_bin.parent.mkdir(parents=True, exist_ok=True)
    out_bin.write_bytes(data)
    return bytes(data), entry, stack


def collect_orange_codepoints() -> set[int]:
    """Collect ASCII + punctuation + every character used across RayNeoOrange Rust sources & E2E fixtures."""
    cps: set[int] = set(range(0x20, 0x7F))
    # Include every non-ASCII character from this script itself so all E2E test fixtures are 100% covered.
    for ch in SCRIPT_PATH.read_text(encoding="utf-8", errors="ignore"):
        if ord(ch) >= 0x80:
            cps.add(ord(ch))

    crates_dir = RUST_ROOT / "crates"
    if crates_dir.is_dir():
        for rs in crates_dir.rglob("*.rs"):
            try:
                txt = rs.read_text(encoding="utf-8", errors="ignore")
            except OSError:
                continue
            for ch in txt:
                o = ord(ch)
                if o >= 0x80:
                    cps.add(o)
    return cps


def build_full_cjk_fonts_lfs(dest: Path) -> dict[str, object]:
    """Build a 20 MiB LittleFS v2 `nand_font` image with complete RayNeoOrange CJK coverage.

    Prefers instancing+subsetting `emulator/.local/font-cache/NotoSansSC[wght].ttf` at wght=400
    so zero tofu boxes appear on any Chinese UI string; falls back cleanly to
    `emulator/.local/fonts/` if the cached variable font is absent.
    """
    from littlefs import LittleFS

    if DEFAULT_FONT_CACHE_SC.is_file():
        from fontTools import subset
        from fontTools.ttLib import TTFont
        from fontTools.varLib import instancer

        t0 = time.perf_counter()
        unicodes = collect_orange_codepoints()
        raw_sc = DEFAULT_FONT_CACHE_SC.read_bytes()
        with TTFont(io.BytesIO(raw_sc)) as font:
            opts = subset.Options()
            opts.layout_features = []
            opts.name_IDs = [0, 1, 2, 3, 4, 5, 6]
            opts.notdef_outline = True
            opts.hinting = False
            subsetter = subset.Subsetter(options=opts)
            subsetter.populate(unicodes=unicodes)
            subsetter.subset(font)
            if "fvar" in font:
                axes = {a.axisTag: a.defaultValue for a in font["fvar"].axes}
                axes["wght"] = 400
                instancer.instantiateVariableFont(
                    font, axes, inplace=True, static=True, updateFontNames=True
                )
            buf = io.BytesIO()
            font.save(buf)
            ttf_bytes = buf.getvalue()
            num_glyphs = len(font.getGlyphOrder())
            cmap_count = len(font.getBestCmap() or {})

        fs = LittleFS(
            block_size=131072,
            block_count=160,
            read_size=8192,
            prog_size=2048,
            cache_size=8192,
            lookahead_size=32,
            mount=False,
        )
        fs.format()
        fs.mount()
        with fs.open("SourceHanSansCN_Regular.ttf", "wb") as f:
            f.write(ttf_bytes)
        fs.unmount()
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(fs.context.buffer)
        dt_s = round(time.perf_counter() - t0, 2)
        return {
            "source": str(DEFAULT_FONT_CACHE_SC),
            "lfs_path": str(dest),
            "ttf_bytes": len(ttf_bytes),
            "glyphs": num_glyphs,
            "cmap_entries": cmap_count,
            "build_s": dt_s,
        }

    if DEFAULT_EMU_FONTS_DIR.is_dir():
        fs = LittleFS(
            block_size=131072,
            block_count=160,
            read_size=8192,
            prog_size=2048,
            cache_size=8192,
            lookahead_size=32,
            mount=False,
        )
        fs.format()
        fs.mount()
        for ttf in sorted(DEFAULT_EMU_FONTS_DIR.glob("*.ttf")):
            with fs.open(ttf.name, "wb") as f:
                f.write(ttf.read_bytes())
        fs.unmount()
        dest.parent.mkdir(parents=True, exist_ok=True)
        dest.write_bytes(fs.context.buffer)
        return {"source": str(DEFAULT_EMU_FONTS_DIR), "lfs_path": str(dest), "regenerated": True}

    raise FileNotFoundError("No font source found to construct fonts_test.lfs")


# ============================================================================
# 2. RNLink + orange-protocol Binary Encoders & Live Virtual BLE Phone
# ============================================================================

def crc16_xmodem(data: bytes) -> int:
    return binascii.crc_hqx(data, 0)


def encode_tlv(tag: int, val: bytes) -> bytes:
    return struct.pack(">BH", tag, len(val)) + val


def decode_tlvs(data: bytes) -> list[tuple[int, bytes]]:
    out: list[tuple[int, bytes]] = []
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


def decode_pb_envelope(data: bytes) -> tuple[int, bytes, bytes]:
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
            while i < len(data):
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
            while i < len(data):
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


def decode_rnlink_stream(buf: bytearray) -> list[tuple[bool, int, int, bytes]]:
    frames: list[tuple[bool, int, int, bytes]] = []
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
        if crc != crc16_xmodem(body):
            raise ValueError(f"RNLink CRC mismatch: got {crc:#x}")
        seq, flags = struct.unpack_from(">HB", body, 0)
        ext = ((flags >> 1) & 1) + (flags >> 5)
        biz = body[3 + ext]
        payload = body[4 + ext :]
        frames.append((is_ack, seq, biz, payload))
    return frames


def proto_str(s: str) -> bytes:
    raw = s.encode("utf-8")
    return struct.pack("<H", len(raw)) + raw


def encode_clock_sync(year: int, month: int, day: int, weekday: int, hour: int, minute: int, second: int) -> bytes:
    return struct.pack("<BBHBBBBBB", 0x01, 0x01, year, month, day, weekday, hour, minute, second)


def encode_phone_state(battery_pct: int, charging: bool, screen_on: bool, rssi_dbm: int) -> bytes:
    return struct.pack("<BBBBBb", 0x01, 0x02, battery_pct, int(charging), int(screen_on), rssi_dbm)


def encode_handoff_cmd(cmd: int) -> bytes:
    return struct.pack("<BBB", 0x01, 0x04, cmd)


def encode_notify_toast(toast_id: int, app_kind: int, ttl_ms: int, sender: str, preview: str) -> bytes:
    return (
        struct.pack("<BBIBH", 0x01, 0x01, toast_id, app_kind, ttl_ms)
        + proto_str(sender)
        + proto_str(preview)
    )


def encode_notify_dismiss(toast_id: int) -> bytes:
    return struct.pack("<BBI", 0x01, 0x02, toast_id)


def encode_nav_summary(
    maneuver: int,
    dist_to_turn_m: int,
    remaining_m: int,
    remaining_min: int,
    near_junction: bool,
    mode: int,
    road_name: str,
    eta_text: str,
) -> bytes:
    return (
        struct.pack(
            "<BBBBIIHBB",
            0x01,
            0x01,
            0x01,
            maneuver,
            dist_to_turn_m,
            remaining_m,
            remaining_min,
            int(near_junction),
            mode,
        )
        + proto_str(road_name)
        + proto_str(eta_text)
    )


def encode_nav_vector_frame(
    seq: int,
    heading_cdeg: int,
    speed_cms: int,
    route: list[tuple[int, int]],
    buildings: list[tuple[int, int, int, int, int, int]],
    pois: list[tuple[int, int, str]],
) -> bytes:
    # Header: [ver=1, app=1, tag=2, seq:u16, heading:i16, speed:u16]
    out = bytearray(struct.pack("<BBBHhH", 0x01, 0x01, 0x02, seq, heading_cdeg, speed_cms))
    out.append(len(route))
    for x_dm, z_dm in route:
        out += struct.pack("<hh", x_dm, z_dm)
    out.append(len(buildings))
    for cx, cz, w, d, h, yaw in buildings:
        out += struct.pack("<hhHHHh", cx, cz, w, d, h, yaw)
    out.append(len(pois))
    for px, pz, name in pois:
        out += struct.pack("<hh", px, pz) + proto_str(name)
    return bytes(out)


def encode_music_meta(
    playing: bool, volume_pct: int, duration_ms: int, position_ms: int, title: str, artist: str
) -> bytes:
    return (
        struct.pack("<BBBBBII", 0x01, 0x02, 0x01, int(playing), volume_pct, duration_ms, position_ms)
        + proto_str(title)
        + proto_str(artist)
    )


def encode_music_lyric_line(
    line_index: int,
    start_ms: int,
    dur_ms: int,
    text: str,
    syllables: list[tuple[int, int, int, int]],
) -> bytes:
    out = bytearray(struct.pack("<BBBHIH", 0x01, 0x02, 0x02, line_index, start_ms, dur_ms))
    out += proto_str(text)
    out.append(len(syllables))
    for c_start, c_len, off_ms, s_dur in syllables:
        out += struct.pack("<BBHH", c_start, c_len, off_ms, s_dur)
    return bytes(out)


def encode_book_meta(book_id: int, total_bytes: int, cur_offset: int, title: str, chapter: str) -> bytes:
    return (
        struct.pack("<BBBIII", 0x01, 0x03, 0x01, book_id, total_bytes, cur_offset)
        + proto_str(title)
        + proto_str(chapter)
    )


def encode_book_chunk(book_id: int, offset: int, text: str) -> bytes:
    return struct.pack("<BBBII", 0x01, 0x03, 0x02, book_id, offset) + proto_str(text)


class VirtualBlePhone:
    """Minimal BLE HCI LE controller + ATT/GATT + RNLink client coordinated with Renode via files."""

    def __init__(self, run_dir: Path, sock_srv: socket.socket):
        self.run_dir = run_dir
        self.sock_srv = sock_srv
        self.conn: socket.socket | None = None
        self.stop_evt = threading.Event()
        self.adv_data = b""
        self.scan_rsp = b""
        self.adv_enabled = False
        self.rn_stream = bytearray()
        self.l2_buf = bytearray()
        self.l2_expected = 0
        self.seq = 1
        self.conn_handle = 0x0040
        self.outbound_events: list[dict[str, object]] = []
        self.results: dict[str, object] = {}
        self.ram_log_text: str = ""
        self.error: Exception | None = None

    def send_h4(self, pkt: bytes) -> None:
        assert self.conn is not None
        self.conn.sendall(struct.pack("<H", len(pkt)) + pkt)

    def recv_h4(self, timeout: float = 0.25) -> bytes | None:
        assert self.conn is not None
        self.conn.settimeout(timeout)
        try:
            hdr = b""
            while len(hdr) < 2:
                chunk = self.conn.recv(2 - len(hdr))
                if not chunk:
                    raise EOFError("Renode closed HCI socket")
                hdr += chunk
        except socket.timeout:
            return None
        ln = struct.unpack("<H", hdr)[0]
        self.conn.settimeout(10.0)
        data = b""
        while len(data) < ln:
            chunk = self.conn.recv(ln - len(data))
            if not chunk:
                raise EOFError("Renode closed HCI socket mid-packet")
            data += chunk
        return data

    def send_cmd_complete(self, opcode: int, params: bytes) -> None:
        evt = bytes([0x04, 0x0E, 3 + len(params), 1, opcode & 0xFF, opcode >> 8]) + params
        self.send_h4(evt)

    def handle_hci_cmd(self, pkt: bytes) -> None:
        opcode = pkt[1] | (pkt[2] << 8)
        plen = pkt[3]
        params = pkt[4 : 4 + plen]
        if opcode == 0x0C03:
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x1005:
            self.send_cmd_complete(opcode, struct.pack("<BHBHH", 0, 251, 64, 8, 4))
        elif opcode == 0x2002:
            self.send_cmd_complete(opcode, struct.pack("<BHB", 0, 251, 8))
        elif opcode == 0x2008:
            self.adv_data = params[1 : 1 + params[0]]
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x2009:
            self.scan_rsp = params[1 : 1 + params[0]]
            self.send_cmd_complete(opcode, b"\x00")
        elif opcode == 0x200A:
            self.adv_enabled = params[0] == 1
            self.send_cmd_complete(opcode, b"\x00")
        else:
            self.send_cmd_complete(opcode, b"\x00")

    def send_att(self, att_pdu: bytes) -> None:
        l2cap = struct.pack("<HH", len(att_pdu), 0x0004) + att_pdu
        hdr = (self.conn_handle & 0x0FFF) | (2 << 12)
        acl = bytes([0x02]) + struct.pack("<HH", hdr, len(l2cap)) + l2cap
        self.send_h4(acl)

    def pump_one_att(self, timeout: float = 0.25) -> bytes | None:
        pkt = self.recv_h4(timeout=timeout)
        if pkt is None:
            return None
        if pkt[0] == 0x01:
            self.handle_hci_cmd(pkt)
            return None
        if pkt[0] == 0x02:
            hdr = pkt[1] | (pkt[2] << 8)
            pb = (hdr >> 12) & 3
            acl_len = pkt[3] | (pkt[4] << 8)
            body = pkt[5 : 5 + acl_len]
            ncp = bytes([0x04, 0x13, 0x05, 0x01]) + struct.pack("<HH", self.conn_handle, 1)
            self.send_h4(ncp)
            if pb in (0, 2):
                self.l2_expected, _cid = struct.unpack_from("<HH", body, 0)
                self.l2_buf = bytearray(body[4:])
            elif pb == 1:
                self.l2_buf.extend(body)
            if self.l2_expected > 0 and len(self.l2_buf) >= self.l2_expected:
                att = bytes(self.l2_buf[: self.l2_expected])
                self.l2_buf.clear()
                self.l2_expected = 0
                return att
        return None

    def wait_att(self, expect_op: int, timeout: float = 15.0) -> bytes:
        deadline = time.monotonic() + timeout
        while time.monotonic() < deadline and not self.stop_evt.is_set():
            att = self.pump_one_att(timeout=min(0.2, max(0.05, deadline - time.monotonic())))
            if att is None:
                continue
            if att[0] == expect_op:
                return att
            if att[0] == 0x1B and len(att) >= 3:
                for is_ack, _rseq, rbiz, rpay in self._ingest_notify(att):
                    if not is_ack:
                        self._record_unsolicited(rbiz, rpay)
        raise TimeoutError(f"Timed out waiting for ATT opcode {expect_op:#x}")

    def _ingest_notify(self, ntf: bytes) -> list[tuple[bool, int, int, bytes]]:
        handle = struct.unpack_from("<H", ntf, 1)[0]
        if handle != 0x0014:
            return []
        self.rn_stream.extend(ntf[3:])
        frames = decode_rnlink_stream(self.rn_stream)
        return frames

    def send_rnlink(self, biz: int, payload: bytes, expect_reply: bool = True, timeout: float = 15.0) -> tuple[int, bytes] | None:
        seq = self.seq
        self.seq += 1
        frame = encode_rnlink(seq, biz, payload, ack_req=True)
        for off in range(0, len(frame), 200):
            chunk = frame[off : off + 200]
            self.send_att(bytes([0x52]) + struct.pack("<H", 0x0012) + chunk)

        deadline = time.monotonic() + timeout
        got_ack = False
        while time.monotonic() < deadline and not self.stop_evt.is_set():
            att = self.pump_one_att(timeout=min(0.2, max(0.05, deadline - time.monotonic())))
            if att is None:
                continue
            if att[0] != 0x1B or len(att) < 3:
                continue
            for is_ack, rseq, rbiz, rpay in self._ingest_notify(att):
                if is_ack:
                    if rseq == seq and rbiz == biz:
                        got_ack = True
                        if not expect_reply:
                            return None
                else:
                    if expect_reply and rbiz == biz:
                        return rbiz, rpay
                    self._record_unsolicited(rbiz, rpay)
        raise TimeoutError(f"Timed out waiting for RNLink biz={biz:#x} (expect_reply={expect_reply}, got_ack={got_ack})")

    def _record_unsolicited(self, biz: int, pay: bytes) -> None:
        info: dict[str, object] = {"biz": f"0x{biz:02X}", "len": len(pay)}
        if biz == 0x0F and len(pay) >= 2 and pay[0] == 1:
            info["kind"] = pay[1]
            if pay[1] == 5 and len(pay) >= 10:
                screen_on, active_app, bat_l, bat_r, worn, handoff, fps_x10 = struct.unpack_from("<BBBBBBH", pay, 2)
                info["glasses_status"] = {
                    "screen_on": bool(screen_on),
                    "active_app": active_app,
                    "bat_l": bat_l,
                    "bat_r": bat_r,
                    "worn": bool(worn),
                    "handoff": bool(handoff),
                    "fps_x10": fps_x10,
                }
            elif pay[1] == 3 and len(pay) >= 8:
                if len(pay) >= 9:
                    wake_mode, dist_preset, brightness, parallax_pct, light_home, tap_sens, wake_angle = struct.unpack_from(
                        "<BBBBBBB", pay, 2
                    )
                    info["settings_sync"] = {
                        "wake_mode": wake_mode,
                        "distance_preset": dist_preset,
                        "brightness": brightness,
                        "parallax_pct": parallax_pct,
                        "light_home": bool(light_home),
                        "tap_sensitivity": tap_sens,
                        "wake_angle_deg": wake_angle,
                    }
                else:
                    wake_mode, dist_preset, brightness, parallax_pct, light_home, tap_sens = struct.unpack_from(
                        "<BBBBBB", pay, 2
                    )
                    info["settings_sync"] = {
                        "wake_mode": wake_mode,
                        "distance_preset": dist_preset,
                        "brightness": brightness,
                        "parallax_pct": parallax_pct,
                        "light_home": bool(light_home),
                        "tap_sensitivity": tap_sens,
                    }
        self.outbound_events.append(info)

    def _drain_pending(self) -> None:
        while True:
            att = self.pump_one_att(timeout=0.02)
            if att is None:
                break
            if att[0] == 0x1B and len(att) >= 3:
                for is_ack, _rseq, rbiz, rpay in self._ingest_notify(att):
                    if not is_ack:
                        self._record_unsolicited(rbiz, rpay)

    def _do_action(self, action: str) -> dict[str, object]:
        if action == "connect_and_auth":
            deadline = time.monotonic() + 30.0
            while not self.adv_enabled and time.monotonic() < deadline and not self.stop_evt.is_set():
                self.pump_one_att(timeout=0.1)
            if not self.adv_enabled:
                raise RuntimeError("Firmware did not enable BLE advertising")
            adv_all = self.adv_data + self.scan_rsp
            if b"\x1d\xb8" not in adv_all or b"RayNeoOrange" not in adv_all:
                raise RuntimeError(f"Unexpected BLE adv payload: adv={self.adv_data.hex()} scan={self.scan_rsp.hex()}")

            # Inject LE Connection Complete (status=0, handle=0x0040, slave=1)
            peer_addr = bytes([0xAA, 0xBB, 0xCC, 0xDD, 0xEE, 0x01])
            conn_evt = (
                bytes([0x04, 0x3E, 19, 0x01, 0x00])
                + struct.pack("<HBB", self.conn_handle, 1, 1)
                + peer_addr
                + struct.pack("<HHHB", 24, 0, 200, 0)
            )
            self.send_h4(conn_evt)

            # ATT Exchange MTU -> 247
            self.send_att(bytes([0x02]) + struct.pack("<H", 247))
            mtu_rsp = self.wait_att(0x03)
            mtu = struct.unpack_from("<H", mtu_rsp, 1)[0]
            if mtu != 247:
                raise RuntimeError(f"Expected ATT MTU 247, got {mtu}")

            # Discover Primary Services -> verify 0xB81D
            self.send_att(bytes([0x10]) + struct.pack("<HHH", 0x0001, 0xFFFF, 0x2800))
            grp_rsp = self.wait_att(0x11)
            if b"\x1d\xb8" not in grp_rsp:
                raise RuntimeError("0xB81D primary service not found")

            # Read Pairing Info (0x0017) -> 20 bytes
            self.send_att(bytes([0x0A]) + struct.pack("<H", 0x0017))
            pair_rsp = self.wait_att(0x0B)
            dev_mac = pair_rsp[1:7]

            # Enable CCCD notifications (0x0015 = 0x0001)
            self.send_att(bytes([0x12]) + struct.pack("<HH", 0x0015, 0x0001))
            self.wait_att(0x13)

            # OpenRayneo Guest Auth: cmd 17 -> cmd 24 -> cmd 25 mutual SHA-256
            phone_id = bytes([0x11, 0x22, 0x33, 0x44, 0x55, 0x66])
            res = self.send_rnlink(0x10, encode_tlv(17, encode_tlv(17, phone_id)), expect_reply=True)
            assert res is not None
            outer17 = dict(decode_tlvs(res[1]))
            info17 = dict(decode_tlvs(outer17[17]))
            if info17[17] != dev_mac:
                raise RuntimeError("Guest cmd17 MAC mismatch")

            chal = bytes([0xDE, 0xAD, 0xBE, 0xEF])
            proof = hashlib.sha256(chal + phone_id + dev_mac + OPENRAYNEO_GUEST_SALT).digest()
            res = self.send_rnlink(
                0x10,
                encode_tlv(24, encode_tlv(16, chal) + encode_tlv(17, proof)),
                expect_reply=True,
            )
            assert res is not None
            outer25 = dict(decode_tlvs(res[1]))
            info25 = dict(decode_tlvs(outer25[25]))
            peer_chal, peer_proof = info25[16], info25[17]
            if peer_proof != hashlib.sha256(peer_chal + phone_id + dev_mac + OPENRAYNEO_GUEST_SALT).digest():
                raise RuntimeError("Guest cmd25 mutual SHA-256 proof mismatch")

            # Query 0x09 OsVersion + 0xF3 BootStatus + 0xF3 Telemetry
            res_os = self.send_rnlink(0x09, encode_pb_envelope(1, b"{}"), expect_reply=True)
            assert res_os is not None
            _, os_meta, _ = decode_pb_envelope(res_os[1])
            os_ver = json.loads(os_meta.decode("utf-8"))

            res_boot = self.send_rnlink(0xF3, encode_pb_envelope(3, b"{}"), expect_reply=True)
            assert res_boot is not None
            _, boot_meta, _ = decode_pb_envelope(res_boot[1])
            boot_status = json.loads(boot_meta.decode("utf-8"))

            res_tel = self.send_rnlink(0xF3, encode_pb_envelope(5, b"{}"), expect_reply=True)
            assert res_tel is not None
            _, tel_meta, _ = decode_pb_envelope(res_tel[1])
            tel_json = json.loads(tel_meta.decode("utf-8"))

            # Sync exact wall clock & phone state over 0x0F
            self.send_rnlink(0x0F, encode_clock_sync(2026, 12, 19, 6, 20, 9, 15), expect_reply=False)
            self.send_rnlink(0x0F, encode_phone_state(88, True, False, -58), expect_reply=False)

            out = {
                "adv_ok": True,
                "mtu": mtu,
                "dev_mac": dev_mac.hex(":"),
                "guest_auth": True,
                "fw_name": info17[18].decode("utf-8", errors="replace"),
                "os_version": os_ver,
                "boot_status": boot_status,
                "telemetry_initial": tel_json,
            }
            self.results["connect_and_auth"] = out
            return out

        if action == "send_nav_live":
            # Push live Shanghai Jing'an / Huashan Rd navigation summary + 3D vector frame (Lite mode + near_junction)
            summary = encode_nav_summary(
                maneuver=2,  # TurnLeft
                dist_to_turn_m=55,
                remaining_m=950,
                remaining_min=11,
                near_junction=True,
                mode=1,  # Lite (with near-junction slide-down banner!)
                road_name="复兴中路",
                eta_text="20:20 到达",
            )
            frame = encode_nav_vector_frame(
                seq=1,
                heading_cdeg=0,
                speed_cms=140,
                route=[(0, 0), (0, 220), (0, 480), (-140, 620), (-360, 740)],
                buildings=[
                    (-130, 220, 90, 120, 180, 0),
                    (140, 260, 100, 130, 220, 0),
                    (-160, 460, 110, 100, 260, 0),
                    (150, 500, 100, 110, 190, 0),
                ],
                pois=[(-110, 280, "全家便利店"), (125, 360, "星巴克")],
            )
            self.send_rnlink(0xF1, summary, expect_reply=False)
            self.send_rnlink(0xF1, frame, expect_reply=False)
            self.results["nav_live_sent"] = True
            return {"nav_live_sent": True}

        if action == "send_toast":
            toast = encode_notify_toast(
                toast_id=42,
                app_kind=1,  # WeChat
                ttl_ms=5000,
                sender="林默",
                preview="晚上七点淮海中路见，记得带眼镜",
            )
            self.send_rnlink(0x15, toast, expect_reply=False)
            self.results["toast_sent"] = True
            return {"toast_sent": True}

        if action == "dismiss_toast":
            self.send_rnlink(0x15, encode_notify_dismiss(42), expect_reply=False)
            self.results["toast_dismissed"] = True
            return {"toast_dismissed": True}

        if action == "send_sleep_toast":
            toast = encode_notify_toast(
                toast_id=99,
                app_kind=1,  # WeChat
                ttl_ms=3500,
                sender="系统提醒",
                preview="熄屏通知已唤醒波导显示",
            )
            self.send_rnlink(0x15, toast, expect_reply=False)
            self.results["sleep_toast_sent"] = True
            return {"sleep_toast_sent": True}

        if action == "dismiss_sleep_toast":
            self.send_rnlink(0x15, encode_notify_dismiss(99), expect_reply=False)
            self.results["sleep_toast_dismissed"] = True
            return {"sleep_toast_dismissed": True}

        if action == "wait_settings_sync":
            deadline = time.monotonic() + 5.0
            found: dict[str, object] | None = None
            while time.monotonic() < deadline and not self.stop_evt.is_set():
                self._drain_pending()
                for ev in reversed(self.outbound_events):
                    if ev.get("biz") == "0x0F" and ev.get("kind") == 3 and int(ev.get("len", 0)) >= 8:  # type: ignore[arg-type]
                        found = ev
                        break
                if found is not None:
                    break
                time.sleep(0.03)
            out = {"received": found is not None, "event": found}
            self.results["settings_sync_received"] = out
            return out

        if action == "handoff_music":
            # Send track metadata + synchronized karaoke syllable lyrics + StartMusic handoff
            meta = encode_music_meta(
                playing=True,
                volume_pct=72,
                duration_ms=269000,
                position_ms=14500,
                title="晴天",
                artist="周杰伦",
            )
            l0 = encode_music_lyric_line(0, 8000, 4200, "故事的小黄花", [])
            l1 = encode_music_lyric_line(
                1,
                12500,
                4200,
                "从出生那年就飘着",
                [
                    (0, 1, 0, 450),
                    (1, 2, 450, 900),
                    (3, 2, 1350, 900),
                    (5, 1, 2250, 550),
                    (6, 2, 2800, 1400),
                ],
            )
            l2 = encode_music_lyric_line(2, 16700, 4500, "童年的荡秋千", [])
            l3 = encode_music_lyric_line(3, 21200, 4800, "随记忆一直晃到现在", [])
            self.send_rnlink(0xF1, meta, expect_reply=False)
            self.send_rnlink(0xF1, l0, expect_reply=False)
            self.send_rnlink(0xF1, l1, expect_reply=False)
            self.send_rnlink(0xF1, l2, expect_reply=False)
            self.send_rnlink(0xF1, l3, expect_reply=False)
            self.send_rnlink(0x0F, encode_handoff_cmd(1), expect_reply=False)  # StartMusic
            self.results["music_handoff_sent"] = True
            return {"music_handoff_sent": True}

        if action == "handoff_reader":
            text = (
                "夜空中的繁星像沉默的航标，悬浮在深邃无垠的宇宙里。"
                "透明波导将清晰的文字柔和地铺展在视野中央，轻轻抬头即可安静阅读，"
                "既不遮挡前方的街道与灯光，也让思绪得以片刻停留。"
            )
            text_bytes = text.encode("utf-8")
            meta = encode_book_meta(101, len(text_bytes), 0, "三体 · 科学边界", "第一章 科学边界")
            chunk = encode_book_chunk(101, 0, text)
            self.send_rnlink(0xF1, meta, expect_reply=False)
            self.send_rnlink(0xF1, chunk, expect_reply=False)
            self.send_rnlink(0x0F, encode_handoff_cmd(2), expect_reply=False)  # StartReader
            self.results["reader_handoff_sent"] = True
            return {"reader_handoff_sent": True}

        if action == "dump_final_diag":
            res_tel = self.send_rnlink(0xF3, encode_pb_envelope(5, b"{}"), expect_reply=True)
            assert res_tel is not None
            _, tel_meta, _ = decode_pb_envelope(res_tel[1])
            tel_json = json.loads(tel_meta.decode("utf-8"))

            full_log = bytearray()
            cursor = 0
            chunks = 0
            while chunks < 80:
                res_log = self.send_rnlink(
                    0xF3,
                    encode_pb_envelope(4, f'{{"from":{cursor}}}'.encode("ascii")),
                    expect_reply=True,
                )
                assert res_log is not None
                _, meta_b, raw_b = decode_pb_envelope(res_log[1])
                mj = json.loads(meta_b.decode("utf-8"))
                full_log.extend(raw_b)
                cursor += len(raw_b)
                chunks += 1
                if not mj.get("more") or len(raw_b) == 0:
                    break
            self.ram_log_text = full_log.decode("utf-8", errors="replace")
            out = {
                "telemetry_final": tel_json,
                "ram_log_bytes": len(full_log),
                "ram_log_chunks": chunks,
                "outbound_glasses_pushes": len(self.outbound_events),
            }
            self.results["final_diag"] = out
            return out

        raise ValueError(f"Unknown BLE action: {action}")

    def run(self) -> None:
        try:
            self.sock_srv.settimeout(60.0)
            self.conn, _ = self.sock_srv.accept()
            handled: set[str] = set()
            while not self.stop_evt.is_set():
                self._drain_pending()
                reqs = sorted(self.run_dir.glob("ble_req_*.json"))
                for req_path in reqs:
                    if req_path.name in handled:
                        continue
                    handled.add(req_path.name)
                    req = json.loads(req_path.read_text(encoding="utf-8"))
                    action = req["action"]
                    tag = req_path.stem.replace("ble_req_", "")
                    done_path = self.run_dir / f"ble_done_{tag}.json"
                    try:
                        res = self._do_action(action)
                        payload = {"ok": True, "action": action, "result": res}
                    except Exception as exc:
                        self.error = exc
                        payload = {"ok": False, "action": action, "error": str(exc)}
                    tmp = done_path.with_suffix(".tmp")
                    tmp.write_text(json.dumps(payload, ensure_ascii=False), encoding="utf-8")
                    tmp.replace(done_path)
                time.sleep(0.02)
        except EOFError:
            pass
        except Exception as exc:
            if not self.stop_evt.is_set():
                self.error = exc
        finally:
            if self.conn is not None:
                try:
                    self.conn.close()
                except OSError:
                    pass


# ============================================================================
# 3. IronPython 2.7 E2E Hardware Scenario Driver (Executed Inside Renode)
# ============================================================================

RENODE_E2E_IRONPYTHON = r"""
import math
import System
from Antmicro.Renode.Core import EmulationManager
from Antmicro.Renode.Time import TimeInterval

run_dir = System.Environment.GetEnvironmentVariable('RAYNEO_RUN')
emulation = EmulationManager.Instance.CurrentEmulation
machine = monitor.Machine
display = machine['sysbus.display']
gpio0 = machine['sysbus.gpio0']
ots = machine['sysbus.i2c0.ots']
imu = machine['sysbus.i2c1.apImu']
uart_dev = machine['sysbus.uart0']

uart_buf = System.Text.StringBuilder()
def _on_uart(b):
    try:
        uart_buf.Append(chr(int(b) & 0x7f))
    except Exception:
        pass
uart_dev.CharReceived += _on_uart

frame_path = System.IO.Path.Combine(run_dir, 'frame.pgm')
manifest_path = System.IO.Path.Combine(run_dir, 'e2e_manifest.txt')

state = {'elapsed_ms': 0, 'ble_seq': 0, 'stereo_parity': 1}
manifest = []

def log_event(line):
    manifest.append(line)

def uart_text():
    return uart_buf.ToString()

def has_fatal():
    u = uart_text()
    return ('[ORANGE-FAULT]' in u) or ('[ORANGE-PANIC]' in u)

def run_ms(ms):
    if ms <= 0:
        return
    emulation.RunFor(TimeInterval.FromMilliseconds(ms))
    state['elapsed_ms'] += ms

# Venus right-temple MountMatrix: M = Rz(-65) * Ry(-65) * Rx(101).
# Sensor-frame vector for desired body-frame vector is M^T * v_body.
def _build_mount_matrix(roll_deg, pitch_deg, yaw_deg):
    r = math.radians(roll_deg)
    p = math.radians(pitch_deg)
    y = math.radians(yaw_deg)
    cr, sr = math.cos(r), math.sin(r)
    cp, sp = math.cos(p), math.sin(p)
    cy, sy = math.cos(y), math.sin(y)
    return [
        [cy * cp, cy * sp * sr - sy * cr, cy * sp * cr + sy * sr],
        [sy * cp, sy * sp * sr + cy * cr, sy * sp * cr - cy * sr],
        [-sp, cp * sr, cp * cr],
    ]

MOUNT_M = _build_mount_matrix(101.0, -65.0, -65.0)

def body_to_sensor(vx, vy, vz):
    # M^T * v
    sx = MOUNT_M[0][0] * vx + MOUNT_M[1][0] * vy + MOUNT_M[2][0] * vz
    sy = MOUNT_M[0][1] * vx + MOUNT_M[1][1] * vy + MOUNT_M[2][1] * vz
    sz = MOUNT_M[0][2] * vx + MOUNT_M[1][2] * vy + MOUNT_M[2][2] * vz
    return (sx, sy, sz)

def set_imu_body(pitch_deg, roll_deg, gx_dps, gy_dps, gz_dps):
    pr = math.radians(pitch_deg)
    rr = math.radians(roll_deg)
    ax_b = -math.sin(rr) * math.cos(pr)
    ay_b = math.sin(pr)
    az_b = math.cos(rr) * math.cos(pr)
    ax, ay, az = body_to_sensor(ax_b, ay_b, az_b)
    gx, gy, gz = body_to_sensor(gx_dps, gy_dps, gz_dps)
    imu.DefaultAccelerationX = System.Decimal(round(ax, 4))
    imu.DefaultAccelerationY = System.Decimal(round(ay, 4))
    imu.DefaultAccelerationZ = System.Decimal(round(az, 4))
    imu.DefaultAngularRateX = System.Decimal(round(gx, 3))
    imu.DefaultAngularRateY = System.Decimal(round(gy, 3))
    imu.DefaultAngularRateZ = System.Decimal(round(gz, 3))

def imu_level():
    set_imu_body(0.0, 0.0, 0.0, 0.0, 0.0)

def imu_shake_sleep():
    # 3-lobe alternating yaw shake matching SimGestureBurst::HeadShake (+180 / -190 / +165 dps)
    step_ms = 20
    t_ms = 0
    while t_ms < 520:
        t = t_ms / 1000.0
        if t < 0.16:
            wz = 180.0 * math.sin(math.pi * (t / 0.16))
        elif t < 0.34:
            wz = -190.0 * math.sin(math.pi * ((t - 0.16) / 0.18))
        elif t < 0.50:
            wz = 165.0 * math.sin(math.pi * ((t - 0.34) / 0.16))
        else:
            wz = 0.0
        set_imu_body(0.0, 0.0, 0.0, 0.0, wz)
        run_ms(step_ms)
        t_ms += step_ms
    imu_level()

def imu_head_up_wake():
    # Crisp 0 -> +26 deg pitch over 450 ms, hold 350 ms, return 400 ms (matching SimGestureBurst::HeadUp)
    step_ms = 20
    t_ms = 0
    amp = 26.0
    while t_ms < 1200:
        t = t_ms / 1000.0
        if t < 0.45:
            u = t / 0.45
            pitch = amp * 0.5 * (1.0 - math.cos(math.pi * u))
            wx = amp * 0.5 * (math.pi / 0.45) * math.sin(math.pi * u)
        elif t < 0.80:
            pitch = amp
            wx = 0.0
        else:
            u = (t - 0.80) / 0.40
            pitch = amp * 0.5 * (1.0 + math.cos(math.pi * u))
            wx = -amp * 0.5 * (math.pi / 0.40) * math.sin(math.pi * u)
        set_imu_body(pitch, 0.0, wx, 0.0, 0.0)
        run_ms(step_ms)
        t_ms += step_ms
    imu_level()

def imu_pointer_pan(yaw_dps, pitch_dps, duration_ms):
    # Rotate smoothly for duration_ms, then hold steady
    step_ms = 25
    t_ms = 0
    pitch = 0.0
    while t_ms < duration_ms:
        pitch += pitch_dps * (step_ms / 1000.0)
        set_imu_body(pitch, 0.0, pitch_dps, 0.0, yaw_dps)
        run_ms(step_ms)
        t_ms += step_ms
    set_imu_body(pitch, 0.0, 0.0, 0.0, 0.0)

def wait_stereo_aligned(max_wait_ms=400):
    # DisplayController::init() and power_on() each emit 1 simultaneous dual-eye clear (fc += 1),
    # while every rendered stereo frame emits Left (fc += 1) then Right (fc += 1).
    # Matching state['stereo_parity'] guarantees Left and Right eyes belong to the exact same frame!
    waited = 0
    while (int(display.FrameCount) % 2 != state['stereo_parity']) and waited < max_wait_ms:
        run_ms(10)
        waited += 10

def settle_and_snap(filename, min_ms=450, wait_static=True, max_extra_ms=900):
    fc0 = int(display.FrameCount)
    run_ms(min_ms)
    if wait_static:
        waited = 0
        last_fc = int(display.FrameCount)
        stable_ms = 0
        while waited < max_extra_ms:
            run_ms(50)
            waited += 50
            cur_fc = int(display.FrameCount)
            if cur_fc == last_fc and (cur_fc % 2 == state['stereo_parity']):
                stable_ms += 50
                if stable_ms >= 150:
                    break
            else:
                last_fc = cur_fc
                stable_ms = 0
    wait_stereo_aligned(400)
    out_file = System.IO.Path.Combine(run_dir, filename)
    copied = 0
    if System.IO.File.Exists(frame_path):
        System.IO.File.Copy(frame_path, out_file, True)
        copied = 1
    log_event(
        'frame|file=%s|copied=%d|elapsed_ms=%d|fc_before=%d|fc_after=%d'
        % (filename, copied, state['elapsed_ms'], fc0, int(display.FrameCount))
    )

def do_ble(action, timeout_ms=8000):
    state['ble_seq'] += 1
    tag = '%02d_%s' % (state['ble_seq'], action)
    req = System.IO.Path.Combine(run_dir, 'ble_req_%s.json' % tag)
    done = System.IO.Path.Combine(run_dir, 'ble_done_%s.json' % tag)
    tmp = req + '.tmp'
    System.IO.File.WriteAllText(tmp, '{"action":"%s"}' % action)
    System.IO.File.Move(tmp, req)
    waited = 0
    while waited < timeout_ms:
        run_ms(50)
        waited += 50
        if System.IO.File.Exists(done):
            txt = System.IO.File.ReadAllText(done)
            ok = '"ok": true' in txt or '"ok":true' in txt
            log_event('ble|action=%s|ok=%d|elapsed_ms=%d|waited_ms=%d' % (action, 1 if ok else 0, state['elapsed_ms'], waited))
            return ok
    log_event('ble|action=%s|ok=0|timeout=1|elapsed_ms=%d' % (action, state['elapsed_ms']))
    return False

def crown_rotate(delta, settle_ms=450):
    ots.Rotate(delta)
    run_ms(settle_ms)

def crown_click(pulse_ms=130, settle_ms=600):
    # Single short click (<600ms) + wait past 350ms double-click window
    gpio0.Pulse(1, False, pulse_ms, 0)
    run_ms(settle_ms)

def crown_double_click():
    # Two 90ms pulses 175ms apart (85ms gap, cleanly above 15ms debounce & 55ms frame build, well inside 350ms double-click window)
    gpio0.Pulse(1, False, 90, 0)
    run_ms(175)
    gpio0.Pulse(1, False, 90, 0)
    run_ms(500)

# Initialize IMU at level resting gravity before CPU starts booting
imu_level()

# ----------------------------------------------------------------------------
# Stage 1: Boot, SPI NAND Font Load, Hardware IMU Probe & Zero-Redraw Gate
# ----------------------------------------------------------------------------
boot_ready = False
boot_first_frame_ms = -1
boot_idle_ms = -1
while state['elapsed_ms'] < 12000:
    run_ms(100)
    u = uart_text()
    if has_fatal():
        log_event('fatal|stage=boot|elapsed_ms=%d' % state['elapsed_ms'])
        break
    if boot_first_frame_ms < 0 and '[DISP] first stereo frame scanned out' in u:
        boot_first_frame_ms = state['elapsed_ms']
    if boot_idle_ms < 0 and '[DISP] static scene -> GPU & QSPI clock-gated' in u:
        boot_idle_ms = state['elapsed_ms']
    if (
        '[DISP] first stereo frame scanned out' in u
        and '[DISP] static scene -> GPU & QSPI clock-gated' in u
        and '[SENSORS]' in u
        and '[IMU]' in u
        and '[FONT]' in u
        and System.IO.File.Exists(frame_path)
    ):
        boot_ready = True
        break

log_event(
    'boot|ready=%d|first_frame_ms=%d|idle_ms=%d|elapsed_ms=%d|fc=%d'
    % (1 if boot_ready else 0, boot_first_frame_ms, boot_idle_ms, state['elapsed_ms'], int(display.FrameCount))
)

# Wait 300ms for post-[SENSORS] initial battery telemetry (0% -> 82%) redraw to settle,
# then verify strict zero-redraw clock-gating over 1000 ms of complete idle!
run_ms(300)
fc_idle_start = int(display.FrameCount)
run_ms(1000)
fc_idle_end = int(display.FrameCount)
log_event('zero_redraw|fc_start=%d|fc_end=%d|delta=%d' % (fc_idle_start, fc_idle_end, fc_idle_end - fc_idle_start))

# Capture Frame 01: Boot Hub Center (initial RTC clock, font loaded, idle)
settle_and_snap('01_boot_hub_center.pgm', min_ms=100, wait_static=True, max_extra_ms=300)

# ----------------------------------------------------------------------------
# Stage 2: Live BLE HCI + GATT 0xB81D + Guest Auth + 0xF3 + ClockSync
# ----------------------------------------------------------------------------
do_ble('connect_and_auth', timeout_ms=10000)
run_ms(300)

# ----------------------------------------------------------------------------
# Stage 3: MixoOts Crown Rotate on Hub -> Focus Nav (with synced 20:09 clock)
# ----------------------------------------------------------------------------
crown_rotate(400, settle_ms=550)
settle_and_snap('02_hub_focus_nav.pgm', min_ms=250, wait_static=True, max_extra_ms=700)

# ----------------------------------------------------------------------------
# Stage 4: Crown Short Click -> Enter 3D Nav Demo, then BLE Live Nav (Lite)
# ----------------------------------------------------------------------------
crown_click()
# Wait for 0.30s SpatialZoom open transition + full 3D HUD & buildings render
settle_and_snap('03_nav_3d_demo.pgm', min_ms=750, wait_static=False)

do_ble('send_nav_live', timeout_ms=8000)
settle_and_snap('04_nav_lite_ble.pgm', min_ms=550, wait_static=False)

# ----------------------------------------------------------------------------
# Stage 5: Crown Double-Click -> Quick Control Panel + Hardware IMU Pointer
# ----------------------------------------------------------------------------
crown_double_click()
# Turn head smoothly right/up via real LSM6DSO IMU so ImuPointer glides onto a side tile!
imu_pointer_pan(yaw_dps=-26.0, pitch_dps=12.0, duration_ms=350)
settle_and_snap('05_quick_panel_imu.pgm', min_ms=300, wait_static=True, max_extra_ms=500)
imu_level()
run_ms(150)
# Close Quick Panel with another double-click
crown_double_click()
run_ms(250)

# ----------------------------------------------------------------------------
# Stage 6: BLE 0x15 Notification Toast Overlay & Dismiss
# ----------------------------------------------------------------------------
do_ble('send_toast', timeout_ms=8000)
settle_and_snap('06_ble_toast_overlay.pgm', min_ms=420, wait_static=False)
do_ble('dismiss_toast', timeout_ms=8000)
run_ms(400)

# ----------------------------------------------------------------------------
# Stage 7: Crown Long-Press Hold -> Charge Ring mid-hold + Exit to Hub
# ----------------------------------------------------------------------------
gpio0.SetInput(1, False)
# Wait ~780ms for Charge Ring mid-fill, then align to stereo Right eye before snapshot
run_ms(780)
settle_and_snap('07_long_press_charge_ring.pgm', min_ms=20, wait_static=False)
# Hold remaining ~1050ms until 0.85s Long-Press guarantees ExitToHub
run_ms(1050)
gpio0.SetInput(1, True)
run_ms(550)

# ----------------------------------------------------------------------------
# Stage 8: BLE Handoff Music (Lyrics Sweep) & Reader + Settings via Crown
# ----------------------------------------------------------------------------
do_ble('handoff_music', timeout_ms=8000)
settle_and_snap('08_music_lyrics_ble.pgm', min_ms=550, wait_static=False)

do_ble('handoff_reader', timeout_ms=8000)
settle_and_snap('09_reader_ble.pgm', min_ms=650, wait_static=True, max_extra_ms=700)

# Long-press out of Reader back to Hub (ends handoff): hold 1400ms (10ms press + 220ms delay + 850ms charge ring).
gpio0.SetInput(1, False)
run_ms(1400)
gpio0.SetInput(1, True)
run_ms(650)
# Rotate -1 detent (-260 vs 220 threshold) from Center Clock (0) -> Settings (4), settle, then click!
crown_rotate(-260, settle_ms=650)
crown_click()
# Confirm we entered Settings (if Hub was still on Nav=1 instead of Clock=0, rotate -1 more & click)
run_ms(900)
u_tail = uart_text()[-300:]
if 'app=Set' not in u_tail:
    crown_rotate(-260, settle_ms=650)
    crown_click()
settle_and_snap('10_settings_app.pgm', min_ms=500, wait_static=True, max_extra_ms=700)

# ----------------------------------------------------------------------------
# Stage 8b: Local Setting Toggle in SettingsApp -> Unsolicited 0x0F SettingsSync (P1-7)
# ----------------------------------------------------------------------------
# Scroll +2 rows (WakeMode -> DistancePreset -> Brightness) so WakeMode remains HeadUp
# for Stage 9 while toggling Brightness with a 100ms crown click!
crown_rotate(400, settle_ms=250)
crown_rotate(400, settle_ms=250)
crown_click(pulse_ms=100, settle_ms=650)
sync_ble_ok = do_ble('wait_settings_sync', timeout_ms=6000)
log_event('local_setting_sync|ok=%d|elapsed_ms=%d' % (1 if sync_ble_ok else 0, state['elapsed_ms']))

# ----------------------------------------------------------------------------
# Stage 9: Hardware IMU ShakeSleep -> Power Off -> BLE Toast Wakes Off Display
#          (P0-4) -> Auto-Sleep -> Head-Up Wake -> Glance!
# ----------------------------------------------------------------------------
# Let LSM6DSO stabilize level for 250ms before ShakeSleep gesture
imu_level()
run_ms(250)
u_off = len(uart_text())
imu_shake_sleep()
run_ms(650)
u_shake = uart_text()[u_off:]
shake_ok = ('[IMU] gesture: ShakeSleep' in u_shake) and ('[DISP] sleep -> panel power_off' in u_shake)
log_event('imu_shake_sleep|ok=%d|elapsed_ms=%d|fc=%d' % (1 if shake_ok else 0, state['elapsed_ms'], int(display.FrameCount)))

# Stage 9b: While in PowerState::Off (panel powered off), push BLE 0x15 Toast and verify
# display powers back ON (`panel power_on` + FrameCount increments) and renders toast cleanly!
run_ms(200)
u_toast_off = len(uart_text())
fc_toast_before = int(display.FrameCount)
do_ble('send_sleep_toast', timeout_ms=8000)
toast_power_on = False
waited_toast = 0
while waited_toast < 1500:
    run_ms(50)
    waited_toast += 50
    if '[DISP] wake -> panel power_on' in uart_text()[u_toast_off:]:
        toast_power_on = True
        break
if toast_power_on:
    state['stereo_parity'] ^= 1
# Let the toast slide smoothly into full view, align to stereo Right eye, and capture proof frame
run_ms(450)
wait_stereo_aligned(400)
fc_toast_after = int(display.FrameCount)
toast_snap_copied = 0
if System.IO.File.Exists(frame_path):
    System.IO.File.Copy(frame_path, System.IO.Path.Combine(run_dir, 'sleep_toast_wake.pgm'), True)
    toast_snap_copied = 1

# Dismiss the sleep-wake toast and verify the display powers cleanly back OFF before HeadUp test
u_dismiss_off = len(uart_text())
do_ble('dismiss_sleep_toast', timeout_ms=8000)
toast_reslept = False
waited_sleep = 0
while waited_sleep < 2000:
    run_ms(50)
    waited_sleep += 50
    if '[DISP] sleep -> panel power_off' in uart_text()[u_dismiss_off:]:
        toast_reslept = True
        break
toast_wake_ok = toast_power_on and ((fc_toast_after - fc_toast_before) >= 3) and (toast_snap_copied == 1) and toast_reslept
log_event(
    'toast_wake_off|ok=%d|power_on=%d|reslept=%d|copied=%d|fc_before=%d|fc_after=%d|elapsed_ms=%d'
    % (
        1 if toast_wake_ok else 0,
        1 if toast_power_on else 0,
        1 if toast_reslept else 0,
        toast_snap_copied,
        fc_toast_before,
        fc_toast_after,
        state['elapsed_ms'],
    )
)

# Wait 500ms level, then wake with crisp Head-Up pitch gesture -> Glance screen!
run_ms(500)
u_off = len(uart_text())
imu_head_up_wake()
u_wake = uart_text()[u_off:]
wake_ok = ('[IMU] gesture: Wake' in u_wake) and ('[DISP] wake -> panel power_on' in u_wake)
if '[DISP] wake -> panel power_on' in u_wake:
    state['stereo_parity'] ^= 1
log_event('imu_headup_wake|ok=%d|elapsed_ms=%d|fc=%d' % (1 if wake_ok else 0, state['elapsed_ms'], int(display.FrameCount)))
settle_and_snap('11_glance_imu_wake.pgm', min_ms=250, wait_static=True, max_extra_ms=500)

# Promote Glance -> Active Hub with Crown Short Click
crown_click()
run_ms(400)

# ----------------------------------------------------------------------------
# Stage 10: Hardware Temple-Fold Hall Sensor (gpio0 pin 0) Sleep & Unfold Wake
# ----------------------------------------------------------------------------
u_off = len(uart_text())
gpio0.SetInput(0, True)  # P0_0 = 1 => folded
run_ms(350)
u_fold = uart_text()[u_off:]
fold_ok = ('[INPUT] TempleClosed' in u_fold) and ('[DISP] sleep -> panel power_off' in u_fold)
log_event('temple_fold|ok=%d|elapsed_ms=%d' % (1 if fold_ok else 0, state['elapsed_ms']))

u_off = len(uart_text())
gpio0.SetInput(0, False)  # P0_0 = 0 => unfolded
run_ms(350)
crown_click()
run_ms(400)
u_unfold = uart_text()[u_off:]
unfold_ok = ('[INPUT] TempleOpened' in u_unfold) and ('[DISP] wake -> panel power_on' in u_unfold)
if '[DISP] wake -> panel power_on' in u_unfold:
    state['stereo_parity'] ^= 1
log_event('temple_unfold_wake|ok=%d|elapsed_ms=%d' % (1 if unfold_ok else 0, state['elapsed_ms']))

# ----------------------------------------------------------------------------
# Stage 11: Final BLE 0xF3 Telemetry & RAM Ring Log Download
# ----------------------------------------------------------------------------
do_ble('dump_final_diag', timeout_ms=10000)
run_ms(200)

System.IO.File.WriteAllText(manifest_path, '\n'.join(manifest) + '\n')
"""


# ============================================================================
# 4. PGM -> Waveguide-Green PNG Conversion & Stereo Analysis
# ============================================================================

def parse_p5_pgm(path: Path) -> tuple[int, int, bytes]:
    raw = path.read_bytes()
    idx = 0
    tokens: list[bytes] = []
    n = len(raw)
    while len(tokens) < 4 and idx < n:
        while idx < n and raw[idx] in b" \t\r\n":
            idx += 1
        if idx < n and raw[idx] == ord("#"):
            while idx < n and raw[idx] != ord("\n"):
                idx += 1
            continue
        start = idx
        while idx < n and raw[idx] not in b" \t\r\n":
            idx += 1
        tokens.append(raw[start:idx])
    if len(tokens) < 4 or tokens[0] != b"P5":
        raise ValueError(f"Not a P5 PGM file: {path}")
    w, h, maxval = int(tokens[1]), int(tokens[2]), int(tokens[3])
    if maxval != 255:
        raise ValueError(f"Unsupported PGM maxval {maxval}")
    idx += 1  # single whitespace byte after maxval
    pixels = raw[idx : idx + w * h]
    if len(pixels) != w * h:
        raise ValueError(f"Truncated PGM {path}: got {len(pixels)} bytes, expected {w * h}")
    return w, h, pixels


def write_png_rgb_fallback(path: Path, width: int, height: int, rgb_bytes: bytes) -> None:
    """Pure-stdlib RGB PNG writer used only if Pillow is unavailable."""
    def chunk(tag: bytes, payload: bytes) -> bytes:
        crc = zlib.crc32(tag + payload) & 0xFFFFFFFF
        return struct.pack(">I", len(payload)) + tag + payload + struct.pack(">I", crc)

    stride = width * 3
    rows = bytearray()
    for y in range(height):
        rows.append(0)
        rows.extend(rgb_bytes[y * stride : (y + 1) * stride])
    ihdr = struct.pack(">IIBBBBB", width, height, 8, 2, 0, 0, 0)
    png = b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", ihdr) + chunk(b"IDAT", zlib.compress(bytes(rows), 6)) + chunk(b"IEND", b"")
    path.write_bytes(png)


def decode_pgm_to_green_png(pgm_path: Path, png_path: Path) -> dict[str, object]:
    w, h, gray = parse_p5_pgm(pgm_path)
    rgb = bytearray(w * h * 3)
    levels: set[int] = set()
    non_black = 0
    left_lit = 0
    right_lit = 0
    lr_diff_px = 0
    eye_w = w // 2

    for y in range(h):
        row_off = y * w
        for x in range(w):
            g = gray[row_off + x]
            levels.add(g)
            if g > 0:
                non_black += 1
                if x < eye_w:
                    left_lit += 1
                else:
                    right_lit += 1
            o = (row_off + x) * 3
            rgb[o] = g >> 4
            rgb[o + 1] = g
            rgb[o + 2] = g >> 3
        for x in range(eye_w):
            if gray[row_off + x] != gray[row_off + eye_w + x]:
                lr_diff_px += 1

    png_path.parent.mkdir(parents=True, exist_ok=True)
    if Image is not None:
        img = Image.frombytes("RGB", (w, h), bytes(rgb))
        img.save(png_path, format="PNG", optimize=True)
    else:
        write_png_rgb_fallback(png_path, w, h, bytes(rgb))

    total = w * h
    eye_total = eye_w * h
    return {
        "png": str(png_path),
        "width": w,
        "height": h,
        "coverage_pct": round(100.0 * non_black / total, 2),
        "left_coverage_pct": round(100.0 * left_lit / eye_total, 2),
        "right_coverage_pct": round(100.0 * right_lit / eye_total, 2),
        "distinct_gray_levels": len(levels),
        "lr_stereo_diff_pixels": lr_diff_px,
        "lr_stereo_diff_pct": round(100.0 * lr_diff_px / eye_total, 2),
        "sha256": hashlib.sha256(gray).hexdigest()[:16],
    }


def build_contact_sheet(frame_entries: list[tuple[str, Path]], out_path: Path) -> None:
    """Assemble a clean stereo contact sheet of all captured frames."""
    if Image is None or not frame_entries:
        return
    banner_h = 26
    pad = 12
    # Each tile shows the full 1080x220 stereo frame scaled 1x (1080 wide) stacked vertically
    tile_w = 1080
    tile_h = 220 + banner_h
    sheet_w = tile_w + pad * 2
    sheet_h = pad + len(frame_entries) * (tile_h + pad)
    sheet = Image.new("RGB", (sheet_w, sheet_h), (10, 14, 12))
    draw = ImageDraw.Draw(sheet)

    y = pad
    for label, png_path in frame_entries:
        draw.rectangle([pad, y, pad + tile_w, y + banner_h], fill=(18, 30, 22))
        draw.text((pad + 10, y + 6), label, fill=(130, 255, 165))
        with Image.open(png_path) as tile:
            sheet.paste(tile, (pad, y + banner_h))
        # Subtle center divider between Left (0..540) and Right (540..1080) eye
        draw.line(
            [(pad + 540, y + banner_h), (pad + 540, y + tile_h - 1)],
            fill=(30, 60, 40),
            width=1,
        )
        y += tile_h + pad
    sheet.save(out_path, format="PNG", optimize=True)


# ============================================================================
# 5. Main Orchestrator
# ============================================================================

def prepare_run_dir(
    run_dir: Path,
    ap_bin: Path,
    entry: int,
    stack: int,
    fonts_lfs: Path,
    e2e_py: Path,
) -> None:
    if run_dir.exists():
        shutil.rmtree(run_dir)
    run_dir.mkdir(parents=True)

    shutil.copyfile(EMU_PLATFORM / "best1700-ap.repl", run_dir / "board.repl")
    commands: list[str] = []
    for cs in sorted(EMU_PLATFORM.glob("*.cs")):
        dst = run_dir / cs.name
        if cs.name == "BesBluetooth.cs":
            # Run-local TCP bridge (leaves emulator/ 100% untouched!)
            src = cs.read_text(encoding="utf-8")
            old = (
                "radio = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified);\r\n"
                "            radio.Connect(new UnixDomainSocketEndPoint(path));"
            )
            if old not in src:
                old = old.replace("\r\n", "\n")
            if old not in src:
                raise RuntimeError("Could not locate Unix socket connect line in BesBluetooth.cs")
            new = (
                'if(path.StartsWith("tcp://")) { var hp = path.Substring(6).Split(\':\'); '
                'radio = new Socket(AddressFamily.InterNetwork, SocketType.Stream, ProtocolType.Tcp); '
                'radio.Connect(System.Net.IPAddress.Parse(hp[0]), int.Parse(hp[1])); } else { '
                'radio = new Socket(AddressFamily.Unix, SocketType.Stream, ProtocolType.Unspecified); '
                'radio.Connect(new UnixDomainSocketEndPoint(path)); }'
            )
            dst.write_text(src.replace(old, new, 1), encoding="utf-8")
        elif cs.name == "BoardI2cDevices.cs":
            # Run-local streaming RX-FIFO fix for 12-byte LSM6DSO IMU burst reads (leaves emulator/ untouched!).
            # Renode's DesignWare_APB_I2C batches CMD_READ until CMD_STOP, which stalls when orange-hal's
            # real-silicon MAX_INFLIGHT_READS=7 waits for STAT_RFNE before writing byte 8..12.
            src = cs.read_text(encoding="utf-8")
            old_cls = """    public class BesI2c : DesignWare_APB_I2C, IDoubleWordPeripheral
    {
        public BesI2c(IMachine machine, IGPIOReceiver dma = null) : base(machine, dma: dma) { }
        public new void WriteDoubleWord(long offset, uint value)
        {
            if(offset == 0x10 && (base.ReadDoubleWord(0x6c) & 1) != 0
                && !TryGetByAddress((int)(base.ReadDoubleWord(4) & 0x3ff), out var _))
            {
                addressNack = true;
                base.WriteDoubleWord(0x6c, 3); // flush TX and set TX_ABRT
                return;
            }
            base.WriteDoubleWord(offset, value);
        }
        public new uint ReadDoubleWord(long offset)
        {
            if(offset == 0x80 && addressNack) return 1; // ABRT_7B_ADDR_NOACK
            if(offset == 0x40 || offset == 0x54) addressNack = false;
            return base.ReadDoubleWord(offset);
        }
        public override void Reset() { base.Reset(); addressNack = false; }
        private bool addressNack;
    }"""
            if old_cls not in src:
                old_cls = old_cls.replace("\n", "\r\n")
            if old_cls not in src:
                raise RuntimeError("Could not locate BesI2c class in BoardI2cDevices.cs")
            new_cls = """    public class BesI2c : DesignWare_APB_I2C, IDoubleWordPeripheral
    {
        public BesI2c(IMachine machine, IGPIOReceiver dma = null) : base(machine, dma: dma) { }
        private bool IsStreamingImu(out II2CPeripheral dev)
        {
            dev = null;
            int addr = (int)(base.ReadDoubleWord(4) & 0x3ff);
            return addr == 0x6a && TryGetByAddress(addr, out dev);
        }
        public new void WriteDoubleWord(long offset, uint value)
        {
            if(offset == 0x6c && (value & 1) == 0)
            {
                if(imuActive && IsStreamingImu(out var endDev)) endDev.FinishTransmission();
                imuTx.Clear(); imuRx.Clear(); imuActive = false;
            }
            if(offset == 0x10 && (base.ReadDoubleWord(0x6c) & 1) != 0)
            {
                if(IsStreamingImu(out var imuDev))
                {
                    if((value & 0x100) == 0)
                    {
                        imuTx.Add((byte)(value & 0xff));
                        imuActive = true;
                        if((value & 0x200) != 0)
                        {
                            imuDev.Write(imuTx.ToArray());
                            imuTx.Clear();
                            imuDev.FinishTransmission();
                            imuActive = false;
                        }
                    }
                    else
                    {
                        if(imuTx.Count > 0) { imuDev.Write(imuTx.ToArray()); imuTx.Clear(); }
                        imuActive = true;
                        var rd = imuDev.Read(1);
                        imuRx.Enqueue(rd.Length > 0 ? rd[0] : (byte)0);
                        if((value & 0x200) != 0) { imuDev.FinishTransmission(); imuActive = false; }
                    }
                    return;
                }
                if(!TryGetByAddress((int)(base.ReadDoubleWord(4) & 0x3ff), out var _))
                {
                    addressNack = true;
                    base.WriteDoubleWord(0x6c, 3); // flush TX and set TX_ABRT
                    return;
                }
            }
            base.WriteDoubleWord(offset, value);
        }
        public new uint ReadDoubleWord(long offset)
        {
            if(IsStreamingImu(out _))
            {
                if(offset == 0x10) return imuRx.Count > 0 ? imuRx.Dequeue() : 0u;
                if(offset == 0x70) return 0x06u | (imuRx.Count > 0 ? 0x08u : 0u);
                if(offset == 0x34 || offset == 0x80) return 0u;
            }
            if(offset == 0x80 && addressNack) return 1; // ABRT_7B_ADDR_NOACK
            if(offset == 0x40 || offset == 0x54) addressNack = false;
            return base.ReadDoubleWord(offset);
        }
        public override void Reset()
        {
            base.Reset();
            addressNack = false; imuActive = false;
            imuTx.Clear(); imuRx.Clear();
        }
        private bool addressNack, imuActive;
        private readonly System.Collections.Generic.List<byte> imuTx = new System.Collections.Generic.List<byte>();
        private readonly System.Collections.Generic.Queue<byte> imuRx = new System.Collections.Generic.Queue<byte>();
    }"""
            dst.write_text(src.replace(old_cls, new_cls, 1), encoding="utf-8")
        elif cs.name == "BesDisplay.cs":
            # Run-local Windows AV/indexer resilience for rapid 60 Hz frame.pgm atomic replace
            # (leaves emulator/ 100% untouched!).
            src = cs.read_text(encoding="utf-8")
            old_move = (
                '                    using(var stream = File.Create(path + ".tmp"))\n'
                '                    {\n'
                '                        stream.Write(Encoding.ASCII.GetBytes($"P5\\n{2 * Width} {outputRows}\\n255\\n"));\n'
                '                        stream.Write(pixels, outputTop * 2 * Width, outputRows * 2 * Width);\n'
                '                    }\n'
                '                    File.Move(path + ".tmp", path, true);'
            )
            if old_move not in src:
                old_move = old_move.replace("\n", "\r\n")
            if old_move not in src:
                raise RuntimeError("Could not locate frame.pgm write/move block in BesDisplay.cs")
            new_move = (
                '                    for(int _r = 0; _r < 16; _r++)\n'
                '                    {\n'
                '                        try\n'
                '                        {\n'
                '                            using(var stream = File.Create(path + ".tmp"))\n'
                '                            {\n'
                '                                stream.Write(Encoding.ASCII.GetBytes($"P5\\n{2 * Width} {outputRows}\\n255\\n"));\n'
                '                                stream.Write(pixels, outputTop * 2 * Width, outputRows * 2 * Width);\n'
                '                            }\n'
                '                            File.Move(path + ".tmp", path, true);\n'
                '                            break;\n'
                '                        }\n'
                '                        catch(Exception ex) when (ex is UnauthorizedAccessException || ex is IOException)\n'
                '                        {\n'
                '                            if(_r == 15) throw;\n'
                '                            System.Threading.Thread.Sleep(5);\n'
                '                        }\n'
                '                    }'
            )
            dst.write_text(src.replace(old_move, new_move, 1), encoding="utf-8")
        else:
            shutil.copyfile(cs, dst)
        commands.append(f"include @{cs.name}")

    shutil.copyfile(ap_bin, run_dir / "nuttx_ap.bin")
    e2e_py.write_text(RENODE_E2E_IRONPYTHON, encoding="utf-8")

    fonts_posix = str(fonts_lfs.resolve()).replace("\\", "/")
    commands += [
        'mach create "RayNeo-AP"',
        "machine LoadPlatformDescription @board.repl",
        # Attach ST LSM6DSO IMU on AP i2c1 0x6a dynamically (without modifying emulator/*.repl!)
        'machine LoadPlatformDescriptionFromString "apImu: Sensors.LSM6DSO_IMU @ i2c1 0x6a"',
        "cpu PerformanceInMips 24",
        "apc1 PerformanceInMips 3",
        "bth PerformanceInMips 3",
        "sysbus LoadBinary @nuttx_ap.bin 0x30190000",
        "sysbus WriteDoubleWord 0x30190000 0xbe57ec1c",
        # OTAV PEND 1 trial header
        "sysbus WriteDoubleWord 0x30188020 0x4f544156",
        "sysbus WriteDoubleWord 0x30188024 0x50454e44",
        "sysbus WriteDoubleWord 0x30188038 0x1",
        f"nandControl LoadFonts @{fonts_posix}",
        f"cpu SP {stack:#x}",
        f"cpu PC {entry | 1:#x}",
        '''python "import System; from Antmicro.Renode.Extensions.Utilities import UartFileBackendExtensions; runDir = System.Environment.GetEnvironmentVariable('RAYNEO_RUN'); UartFileBackendExtensions.CreateFileBackend(monitor.Machine['sysbus.uart0'], System.IO.Path.Combine(runDir, 'uart0.log'), True)"''',
        '''python "import System; p = System.Environment.GetEnvironmentVariable('ORANGE_E2E_PY'); exec(compile(System.IO.File.ReadAllText(p), p, 'exec'), globals())"''',
    ]
    (run_dir / "boot.resc").write_text("\n".join(commands) + "\n", encoding="utf-8")


def parse_boot_metrics(uart_text: str, renode_text: str, manifest_lines: list[str]) -> dict[str, object]:
    metrics: dict[str, object] = {}

    m_nand = re.search(r"NAND ID=([0-9A-Fa-f ]+)\s*\(([^)]+)\)", uart_text)
    if m_nand:
        metrics["nand_id"] = m_nand.group(1).strip()
        metrics["nand_size"] = m_nand.group(2).strip()

    m_nor = re.search(r"NOR ID=([0-9A-Fa-f]{2} [0-9A-Fa-f]{2} [0-9A-Fa-f]{2})", uart_text)
    if m_nor:
        metrics["nor_id"] = m_nor.group(1).strip()

    m_lfs = re.search(r"\[FONT\] nand_font LittleFS (v[\d.]+) mounted \(([^)]+)\)", uart_text)
    if m_lfs:
        metrics["littlefs_version"] = m_lfs.group(1)
        metrics["littlefs_geometry"] = m_lfs.group(2)

    # Matches both upgraded font_loader.rs (`... PSRAM, 87ms, 1898 KiB/s`) and previous/legacy formats.
    m_font = re.search(
        r"\[FONT\] ready '([^']+)' \((\d+) KiB, (\d+) glyphs, ([^,)]+)(?:, (\d+)ms(?:, (\d+) KiB/s)?)?\)",
        uart_text,
    )
    if m_font:
        metrics["font_name"] = m_font.group(1)
        metrics["font_kib"] = int(m_font.group(2))
        metrics["font_glyphs"] = int(m_font.group(3))
        metrics["font_location"] = m_font.group(4).strip()
        if m_font.group(5) is not None:
            metrics["font_load_ms"] = int(m_font.group(5))
        if m_font.group(6) is not None:
            metrics["font_load_kbps"] = int(m_font.group(6))
    else:
        m_legacy = re.search(
            r"\[FONT\] loaded '([^']+)' \((\d+) KiB(?:, (\d+) glyphs)?\) into PSRAM",
            uart_text,
        )
        if m_legacy:
            metrics["font_name"] = m_legacy.group(1)
            metrics["font_kib"] = int(m_legacy.group(2))
            if m_legacy.group(3) is not None:
                metrics["font_glyphs"] = int(m_legacy.group(3))
            metrics["font_location"] = "PSRAM"

    m_imu = re.search(r"\[IMU\] active kind=([^\s]+) who_am_i=(0x[0-9A-Fa-f]+)", uart_text)
    if m_imu:
        metrics["imu_kind"] = m_imu.group(1)
        metrics["imu_who_am_i"] = m_imu.group(2)

    m_gpu = re.search(r"\[GPU\] GC265 online \| id=(0x[0-9A-Fa-f]+) rev=(0x[0-9A-Fa-f]+) cid=(0x[0-9A-Fa-f]+)", uart_text)
    if m_gpu:
        metrics["gpu_id"] = m_gpu.group(1)
        metrics["gpu_rev"] = m_gpu.group(2)
        metrics["gpu_cid"] = m_gpu.group(3)

    m_first = re.search(
        r"\[DISP\] first stereo frame rendered via Gc265Backend \(draws=(\d+) build=(\d+)us gpu=(\d+)us pack=(\d+)us scan=(\d+)us replay=(\w+)\)",
        uart_text,
    )
    if m_first:
        metrics["first_frame_stats"] = {
            "draws": int(m_first.group(1)),
            "build_us": int(m_first.group(2)),
            "gpu_us": int(m_first.group(3)),
            "pack_us": int(m_first.group(4)),
            "scan_us": int(m_first.group(5)),
            "replay": m_first.group(6) == "true",
        }

    metrics["zero_redraw_logged"] = "[DISP] static scene -> GPU & QSPI clock-gated (zero redraw)" in uart_text

    # Parse manifest events
    events: dict[str, dict[str, str]] = {}
    frames_meta: list[dict[str, str]] = []
    ble_events: list[dict[str, str]] = []
    for line in manifest_lines:
        parts = line.strip().split("|")
        if not parts or not parts[0]:
            continue
        kind = parts[0]
        kv = dict(p.split("=", 1) for p in parts[1:] if "=" in p)
        if kind == "frame":
            frames_meta.append(kv)
        elif kind == "ble":
            ble_events.append(kv)
        else:
            events[kind] = kv

    metrics["manifest_events"] = events
    metrics["ble_steps"] = ble_events
    metrics["frames_manifest"] = frames_meta

    # Fault, GPU command-buffer overflow & warning audit
    uart_faults = [
        ln.strip()
        for ln in uart_text.splitlines()
        if any(tok in ln for tok in ("[ORANGE-FAULT]", "[ORANGE-PANIC]", "Assertion failed", "CPU fallback", "frame error", "disabling HW GPU"))
    ]
    gpu_overflow_warnings = [
        ln.strip()
        for ln in uart_text.splitlines()
        if "[GPU][WARN] command buffer overflow" in ln
    ]
    renode_gpu_warnings = [
        ln.strip()
        for ln in renode_text.splitlines()
        if any(tok in ln for tok in ("Unsupported GPU", "[ERROR]", "Could not compile", "Exception"))
    ]
    metrics["uart_faults"] = uart_faults
    metrics["gpu_overflow_warnings"] = gpu_overflow_warnings
    metrics["renode_errors_or_gpu_warnings"] = renode_gpu_warnings
    return metrics


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--elf", type=Path, default=DEFAULT_ELF, help="Path to compiled release orange-firmware ELF")
    parser.add_argument("--out-dir", type=Path, default=DEFAULT_OUT_DIR, help="Output directory for logs, frames, and report.json")
    parser.add_argument("--fonts-lfs", type=Path, default=None, help="Optional existing 20 MiB fonts LittleFS image")
    parser.add_argument("--rebuild-fonts", action="store_true", help="Force rebuild of <out-dir>/fonts_test.lfs")
    parser.add_argument("--renode", type=Path, default=DEFAULT_RENODE, help="Path to renode.exe")
    parser.add_argument("--timeout", type=int, default=240, help="Host wall-clock timeout (seconds)")
    args = parser.parse_args()

    t_start = time.perf_counter()
    out_dir = args.out_dir.resolve()
    frames_dir = out_dir / "frames"
    work_dir = out_dir / "work"
    run_dir = work_dir / "run"
    ap_bin = work_dir / "nuttx_ap.bin"
    e2e_py = work_dir / "e2e_driver.py"

    out_dir.mkdir(parents=True, exist_ok=True)
    frames_dir.mkdir(parents=True, exist_ok=True)
    work_dir.mkdir(parents=True, exist_ok=True)

    # 1. Pack firmware ELF -> BES1700 v5 binary
    print(f"[1/5] Packing ELF {args.elf} -> {ap_bin}", flush=True)
    ap_bytes, entry, stack = pack_firmware_elf(args.elf, ap_bin)
    print(f"      packed {len(ap_bytes)} B (entry={entry:#x}, SP={stack:#x})", flush=True)

    # 2. Prepare 20 MiB LittleFS font image
    if args.fonts_lfs is not None:
        fonts_lfs = args.fonts_lfs.resolve()
        font_build_info: dict[str, object] = {"source": str(fonts_lfs), "lfs_path": str(fonts_lfs), "custom": True}
    else:
        fonts_lfs = out_dir / "fonts_test.lfs"
        if not fonts_lfs.is_file() or args.rebuild_fonts:
            print(f"[2/5] Building complete-CJK LittleFS font partition -> {fonts_lfs}", flush=True)
            font_build_info = build_full_cjk_fonts_lfs(fonts_lfs)
            print(f"      {font_build_info}", flush=True)
        else:
            font_build_info = {"lfs_path": str(fonts_lfs), "reused_cached": True}
            print(f"[2/5] Reusing cached font partition {fonts_lfs}", flush=True)

    # 3. Prepare run-local Renode directory + Virtual BLE Phone TCP server
    print(f"[3/5] Preparing run-local Renode board + Virtual BLE Phone", flush=True)
    prepare_run_dir(run_dir, ap_bin, entry, stack, fonts_lfs, e2e_py)

    sock_srv = socket.socket(socket.AF_INET, socket.SOCK_STREAM)
    sock_srv.bind(("127.0.0.1", 0))
    port = sock_srv.getsockname()[1]
    sock_srv.listen(1)

    phone = VirtualBlePhone(run_dir, sock_srv)
    phone_thread = threading.Thread(target=phone.run, name="virtual-ble-phone", daemon=True)
    phone_thread.start()

    # 4. Run Renode headless
    renode_log_dst = out_dir / "renode.log"
    DEFAULT_TMP.mkdir(parents=True, exist_ok=True)
    env = dict(
        os.environ,
        RAYNEO_RUN=str(run_dir),
        RAYNEO_HCI_SOCKET=f"tcp://127.0.0.1:{port}",
        ORANGE_E2E_PY=str(e2e_py),
        TEMP=str(DEFAULT_TMP),
        TMP=str(DEFAULT_TMP),
    )
    print(f"[4/5] Launching Renode ({args.renode}) with BLE HCI on tcp://127.0.0.1:{port}...", flush=True)
    try:
        with renode_log_dst.open("w", encoding="utf-8") as log_f:
            proc = subprocess.run(
                [str(args.renode), "--disable-gui", "--console", "--plain", "-e", "include @boot.resc; quit"],
                cwd=run_dir,
                env=env,
                stdin=subprocess.DEVNULL,
                stdout=log_f,
                stderr=subprocess.STDOUT,
                timeout=args.timeout,
            )
    finally:
        phone.stop_evt.set()
        try:
            sock_srv.close()
        except OSError:
            pass
        phone_thread.join(timeout=5.0)

    # 5. Collect logs, convert every captured PGM -> PNG, validate assertions
    uart_src = run_dir / "uart0.log"
    boot_log_dst = out_dir / "boot.log"
    if uart_src.is_file():
        shutil.copyfile(uart_src, boot_log_dst)
        uart_text = uart_src.read_text(encoding="utf-8", errors="replace")
    else:
        uart_text = ""

    ram_log_dst = out_dir / "ram_log.txt"
    if phone.ram_log_text:
        ram_log_dst.write_text(phone.ram_log_text, encoding="utf-8")

    renode_text = renode_log_dst.read_text(encoding="utf-8", errors="replace")
    manifest_src = run_dir / "e2e_manifest.txt"
    manifest_lines = manifest_src.read_text(encoding="utf-8").splitlines() if manifest_src.is_file() else []

    print(f"[5/5] Decoding captured GC265 stereo PGM frames -> PNG ({frames_dir})", flush=True)
    # Remove stale PNGs in frames_dir
    for old_png in frames_dir.glob("*.png"):
        old_png.unlink()

    frame_reports: list[dict[str, object]] = []
    sheet_items: list[tuple[str, Path]] = []
    for pgm in sorted(run_dir.glob("[0-9][0-9]_*.pgm")):
        png_path = frames_dir / (pgm.stem + ".png")
        frep = decode_pgm_to_green_png(pgm, png_path)
        frep["name"] = pgm.stem
        frame_reports.append(frep)
        label = (
            f"{pgm.stem}  |  {frep['width']}x{frep['height']}  "
            f"cov={frep['coverage_pct']}% (L={frep['left_coverage_pct']}% R={frep['right_coverage_pct']}%)  "
            f"gray={frep['distinct_gray_levels']}/16  stereo_diff={frep['lr_stereo_diff_pct']}%"
        )
        sheet_items.append((label, png_path))
        print(f"      {label}", flush=True)

    contact_sheet = frames_dir / "contact_sheet_2x.png"
    build_contact_sheet(sheet_items, contact_sheet)

    # Decode proof frame captured when BLE 0x15 Toast woke PowerState::Off display
    toast_wake_frame_report: dict[str, object] | None = None
    toast_wake_pgm = run_dir / "sleep_toast_wake.pgm"
    if toast_wake_pgm.is_file():
        toast_wake_png = out_dir / "sleep_toast_wake.png"
        toast_wake_frame_report = decode_pgm_to_green_png(toast_wake_pgm, toast_wake_png)
        toast_wake_frame_report["name"] = "sleep_toast_wake"
        print(
            f"      sleep_toast_wake  |  {toast_wake_frame_report['width']}x{toast_wake_frame_report['height']}  "
            f"cov={toast_wake_frame_report['coverage_pct']}% "
            f"(L={toast_wake_frame_report['left_coverage_pct']}% R={toast_wake_frame_report['right_coverage_pct']}%)  "
            f"stereo_diff={toast_wake_frame_report['lr_stereo_diff_pct']}%",
            flush=True,
        )

    metrics = parse_boot_metrics(uart_text, renode_text, manifest_lines)
    wall_s = round(time.perf_counter() - t_start, 2)

    manifest_events = metrics.get("manifest_events", {})
    assert isinstance(manifest_events, dict)

    settings_sync_events = [
        ev
        for ev in phone.outbound_events
        if ev.get("biz") == "0x0F"
        and ev.get("kind") == 3
        and int(ev.get("len", 0)) >= 8  # type: ignore[arg-type]
    ]

    toast_wake_rendered = (
        toast_wake_frame_report is not None
        and float(toast_wake_frame_report.get("left_coverage_pct", 0.0)) > 0.2  # type: ignore[arg-type]
        and float(toast_wake_frame_report.get("right_coverage_pct", 0.0)) > 0.2  # type: ignore[arg-type]
    )

    # Assertions / Pass-Fail summary (21 automated hardware E2E checks)
    checks: dict[str, bool] = {
        "renode_exit_ok": proc.returncode == 0,
        "boot_ready": manifest_events.get("boot", {}).get("ready") == "1",  # type: ignore[union-attr]
        "nand_id_ok": metrics.get("nand_id") == "C8 81 C8",
        "font_loaded_psram": (
            metrics.get("font_location") == "PSRAM"
            and (
                (metrics.get("font_glyphs", 0) or 0) >= 500  # type: ignore[operator]
                if "font_glyphs" in metrics
                else (metrics.get("font_kib", 0) or 0) > 0  # type: ignore[operator]
            )
        ),
        "gpu_gc265_online": metrics.get("gpu_id") == "0x0265",
        "imu_hw_lsm6dso": metrics.get("imu_who_am_i") == "0x6C",
        "zero_redraw_verified": (
            bool(metrics.get("zero_redraw_logged"))
            and manifest_events.get("zero_redraw", {}).get("delta") == "0"  # type: ignore[union-attr]
        ),
        "zero_gpu_overflow": len(metrics.get("gpu_overflow_warnings", [])) == 0,  # type: ignore[arg-type]
        "ble_guest_auth_ok": bool(phone.results.get("connect_and_auth", {}).get("guest_auth")),  # type: ignore[union-attr]
        "ble_ram_log_ok": len(phone.ram_log_text) > 500,
        "local_setting_syncs_to_phone": len(settings_sync_events) > 0,
        "imu_shake_sleep_ok": manifest_events.get("imu_shake_sleep", {}).get("ok") == "1",  # type: ignore[union-attr]
        "toast_wakes_off_display": (
            manifest_events.get("toast_wake_off", {}).get("ok") == "1"  # type: ignore[union-attr]
            and toast_wake_rendered
        ),
        "imu_headup_wake_ok": manifest_events.get("imu_headup_wake", {}).get("ok") == "1",  # type: ignore[union-attr]
        "temple_fold_ok": manifest_events.get("temple_fold", {}).get("ok") == "1",  # type: ignore[union-attr]
        "temple_unfold_wake_ok": manifest_events.get("temple_unfold_wake", {}).get("ok") == "1",  # type: ignore[union-attr]
        "all_11_frames_captured": len(frame_reports) == 11,
        "all_frames_distinct": len({f["sha256"] for f in frame_reports}) == len(frame_reports) and len(frame_reports) > 0,
        "zero_uart_faults": len(metrics.get("uart_faults", [])) == 0,  # type: ignore[arg-type]
        "zero_renode_gpu_errors": len(metrics.get("renode_errors_or_gpu_warnings", [])) == 0,  # type: ignore[arg-type]
        "no_ble_phone_error": phone.error is None,
    }

    report = {
        "passed": all(checks.values()),
        "passed_count": sum(1 for v in checks.values() if v),
        "total_checks": len(checks),
        "wall_seconds": wall_s,
        "renode_returncode": proc.returncode,
        "checks": checks,
        "font_build": font_build_info,
        "metrics": metrics,
        "ble_phone_results": phone.results,
        "ble_outbound_events": phone.outbound_events,
        "ble_settings_sync_events": settings_sync_events,
        "ble_phone_error": str(phone.error) if phone.error else None,
        "frames": frame_reports,
        "toast_wake_frame": toast_wake_frame_report,
        "contact_sheet": str(contact_sheet) if contact_sheet.is_file() else None,
        "boot_log": str(boot_log_dst),
        "ram_log": str(ram_log_dst) if ram_log_dst.is_file() else None,
        "renode_log": str(renode_log_dst),
    }

    report_path = out_dir / "report.json"
    report_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    passed_n = report["passed_count"]
    total_n = report["total_checks"]
    print(f"\n=== RayNeoOrange Hardware GC265 Renode E2E Summary ({passed_n}/{total_n}) ===", flush=True)
    for k, v in checks.items():
        print(f"  [{'PASS' if v else 'FAIL'}] {k}", flush=True)
    print(f"Wall time: {wall_s}s | Report: {report_path}", flush=True)
    if phone.error:
        print(f"BLE phone error: {phone.error}", flush=True)
    return 0 if report["passed"] else 1


if __name__ == "__main__":
    sys.exit(main())
