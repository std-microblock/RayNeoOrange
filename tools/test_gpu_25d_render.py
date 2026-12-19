#!/usr/bin/env python3
"""End-to-end Renode GC265 2.5D GPU visual & functional verification for RayNeoOrange.

Boots RayNeoOrange inside the local BEST1700 Renode board model (`emulator/scripts/boot-ap.py`)
in a single multi-page session driven via `--monitor-script`, uses MixoOts crown wheel rotation
(`i2c0.ots Rotate 400`) to navigate across all requested HUD pages:
  - Page 0: Home / Clock + Telemetry (`page0_home.png`)
  - Page 1: IMU 2.5D Artificial Horizon (`page1_imu.png`)
  - Page 2: Stereo Depth Lab (`page2_stereo.png`)
  - Page 3: System & GPU Diagnostics (`page3_diag.png`)

Converts every captured stereo `1080x220` Gray4 `frame.pgm` into a crisp waveguide-green PNG
(`R = g >> 4, G = g, B = g >> 3`, matching `scripts/viewer.py`) plus a 2x nearest-neighbor
annotated contact sheet (`preview_2x.png`), and enforces quantitative assertions on:
  1. `renode.log`: zero `Unsupported GPU` warnings and zero C# compilation errors.
  2. `uart0.log`: `[GPU] GC265` ready/online log, `[DISP] first stereo frame`, and zero
     `[ORANGE-FAULT]`, `[ORANGE-PANIC]`, `CPU fallback`, or `frame error` lines.
  3. Stereo geometry: exact `1080x220` (`540 + 540`) P5 PGM dimensions.
  4. Coverage sanity: `2% < lit_pixels < 80%` (and both eyes actively lit).
  5. 16x anti-aliasing & 2x2 Bayer dithering: `>= 8` distinct gray levels out of the 16
     `Gray4` luminance steps (`0, 17, 34, ..., 255`).
  6. Stereoscopic depth disparity: Left eye (`0..540`) != Right eye (`540..1080`).
  7. Pairwise page distinctness across all captured pages.
"""

from __future__ import annotations

import argparse
from dataclasses import asdict, dataclass
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Iterable

from PIL import Image, ImageDraw, ImageFont


TOOLS_DIR = Path(__file__).resolve().parent
RUST_ROOT = TOOLS_DIR.parent
REPO_ROOT = RUST_ROOT.parent
EMU_ROOT = REPO_ROOT / "emulator"
EMU_LOCAL = EMU_ROOT / ".local"
BOOT_AP_PY = EMU_ROOT / "scripts" / "boot-ap.py"
PACK_IMAGE_PY = RUST_ROOT / "tools" / "pack_image.py"
DEFAULT_SIM_DIR = RUST_ROOT / "target" / "orange-sim"
DEFAULT_RENODE_EXE = (
    EMU_LOCAL / "tools" / "renode-1.17.1-windows" / "renode_1.17.1-portable" / "renode.exe"
)
DEFAULT_TMP_DIR = EMU_LOCAL / "tmp"
DEFAULT_RUNS_DIR = EMU_LOCAL / "runs"

EXPECTED_WIDTH = 1080
EXPECTED_HEIGHT = 220
EYE_WIDTH = 540
MIN_COVERAGE_PCT = 2.0
MAX_COVERAGE_PCT = 80.0
MIN_EYE_COVERAGE_PCT = 1.0
MIN_DISTINCT_GRAY_LEVELS = 8
PAGE_COUNT = 4

PAGE_META: dict[int, tuple[str, str]] = {
    0: ("home", "Home"),
    1: ("imu", "IMU 2.5D Horizon"),
    2: ("stereo", "Stereo Depth Lab"),
    3: ("diag", "Diagnostics & GPU"),
}

# IronPython 2.7 script executed inside Renode via boot-ap.py --monitor-script.
# Uses only IronPython builtins + .NET System + Renode CLR APIs (no Python 3 syntax or stdlib).
CAPTURE_PAGES_IRONPYTHON = r"""
import System
from Antmicro.Renode.Core import EmulationManager
from Antmicro.Renode.Time import TimeInterval

run_dir = System.Environment.GetEnvironmentVariable('RAYNEO_RUN')
pages_raw = System.Environment.GetEnvironmentVariable('ORANGE_CAPTURE_PAGES') or '0,1,2,3'
max_boot_ms = int(System.Environment.GetEnvironmentVariable('ORANGE_MAX_BOOT_MS') or '7500')
settle_ms = int(System.Environment.GetEnvironmentVariable('ORANGE_SETTLE_MS') or '350')
crown_delta = int(System.Environment.GetEnvironmentVariable('ORANGE_CROWN_DELTA') or '400')

PAGE_NAMES = {0: 'home', 1: 'imu', 2: 'stereo', 3: 'diag'}
pages = [int(tok.strip()) for tok in pages_raw.split(',') if tok.strip() != '']

emulation = EmulationManager.Instance.CurrentEmulation
machine = monitor.Machine
display = machine['sysbus.display']
try:
    ots = machine['sysbus.i2c0.ots']
except Exception:
    ots = None

uart_buf = System.Text.StringBuilder()
uart_dev = machine['sysbus.uart0']

def _on_uart_char(b):
    try:
        uart_buf.Append(chr(int(b) & 0x7f))
    except Exception:
        pass

uart_dev.CharReceived += _on_uart_char

frame_path = System.IO.Path.Combine(run_dir, 'frame.pgm')
manifest_path = System.IO.Path.Combine(run_dir, 'capture_manifest.txt')

state = {'elapsed_ms': 0}

def read_uart_text():
    return uart_buf.ToString()

def run_ms(ms):
    if ms <= 0:
        return
    emulation.RunFor(TimeInterval.FromMilliseconds(ms))
    state['elapsed_ms'] += ms

def rotate_crown(delta):
    if ots is not None:
        ots.Rotate(delta)
    else:
        monitor.Parse('i2c0.ots Rotate %d' % delta)

def has_fatal_crash(uart_text):
    return ('[ORANGE-FAULT]' in uart_text) or ('[ORANGE-PANIC]' in uart_text)

manifest_lines = []

# Phase 1: Boot until display has scanned out first stereo frame, IMU is active, and sensors/crown are initialized.
boot_ready = False
boot_step_ms = 200
while state['elapsed_ms'] < max_boot_ms:
    run_ms(boot_step_ms)
    uart = read_uart_text()
    if has_fatal_crash(uart):
        manifest_lines.append('event=fatal_during_boot|elapsed_ms=%d' % state['elapsed_ms'])
        break
    has_disp = '[DISP] first stereo frame' in uart
    has_frame = System.IO.File.Exists(frame_path)
    has_sensors = '[SENSORS]' in uart
    has_imu = '[IMU]' in uart
    if has_disp and has_frame and has_sensors and has_imu:
        boot_ready = True
        break

# Let post-init telemetry and at least 2 full stereo pairs flush to frame.pgm.
if boot_ready:
    fc0 = int(display.FrameCount)
    settled = 0
    while settled < settle_ms or (int(display.FrameCount) < fc0 + 4 and settled < settle_ms + 800):
        run_ms(50)
        settled += 50
        if has_fatal_crash(read_uart_text()):
            break

manifest_lines.append(
    'event=boot_done|ready=%d|elapsed_ms=%d|frame_count=%d'
    % (1 if boot_ready else 0, state['elapsed_ms'], int(display.FrameCount))
)

# Phase 2: Capture every requested HUD page in order via MixoOts crown rotations.
cur_page = 0
for target in pages:
    steps = (target - cur_page) % 4
    nav_confirmed = 1 if steps == 0 else 0

    for _ in range(steps):
        next_page = (cur_page + 1) % 4
        uart_before = read_uart_text()
        uart_off = len(uart_before)
        rotate_crown(crown_delta)

        step_confirmed = False
        waited = 0
        while waited < 1500:
            run_ms(50)
            waited += 50
            uart_now = read_uart_text()
            if has_fatal_crash(uart_now):
                break
            delta_uart = uart_now[uart_off:]
            if (('-> page=%d' % next_page) in delta_uart) or (('page=%d ' % next_page) in delta_uart):
                step_confirmed = True
                break

        # Settle >= settle_ms (clears 120 ms crown detent idle accumulator) AND >= 4 scanouts (2 stereo pairs).
        fc_nav = int(display.FrameCount)
        settled = 0
        while settled < settle_ms or (int(display.FrameCount) < fc_nav + 4 and settled < settle_ms + 1000):
            run_ms(50)
            settled += 50
            if has_fatal_crash(read_uart_text()):
                break

        cur_page = next_page
        nav_confirmed = 1 if step_confirmed else 0

    name = PAGE_NAMES.get(target, 'page%d' % target)
    out_name = 'page%d_%s.pgm' % (target, name)
    out_file = System.IO.Path.Combine(run_dir, out_name)
    copied = 0
    if System.IO.File.Exists(frame_path):
        System.IO.File.Copy(frame_path, out_file, True)
        copied = 1

    manifest_lines.append(
        'page=%d|name=%s|file=%s|copied=%d|nav_confirmed=%d|elapsed_ms=%d|frame_count=%d'
        % (target, name, out_name, copied, nav_confirmed, state['elapsed_ms'], int(display.FrameCount))
    )

System.IO.File.WriteAllText(manifest_path, '\n'.join(manifest_lines) + '\n')
"""

MONITOR_RESC = (
    'python "import System; '
    "p = System.Environment.GetEnvironmentVariable('ORANGE_CAPTURE_PY'); "
    "exec(compile(System.IO.File.ReadAllText(p), p, 'exec'), globals())\"\n"
)


@dataclass
class PageMetrics:
    page: int
    name: str
    label: str
    pgm_path: str
    png_path: str
    width: int
    height: int
    total_pixels: int
    non_black_pixels: int
    coverage_pct: float
    left_coverage_pct: float
    right_coverage_pct: float
    distinct_gray_levels: int
    gray_level_values: list[int]
    gray_histogram: dict[str, int]
    non_gray4_pixels: int
    lr_diff_pixels: int
    lr_diff_pct: float
    lr_mean_abs_diff: float
    estimated_stereo_shift_px: int
    sha256: str
    elapsed_ms: int | None = None
    frame_count: int | None = None
    nav_confirmed: bool | None = None


@dataclass
class PairwiseComparison:
    page_a: int
    page_b: int
    diff_pixels: int
    diff_pct: float
    left_diff_pixels: int
    right_diff_pixels: int
    distinct: bool


def parse_pages_arg(spec: str) -> list[int]:
    """Parse a comma-separated list of unique HUD page indices from 0..3."""
    pages: list[int] = []
    seen: set[int] = set()
    for raw in spec.split(","):
        tok = raw.strip()
        if not tok:
            continue
        try:
            page = int(tok, 10)
        except ValueError as exc:
            raise argparse.ArgumentTypeError(f"Invalid page index {tok!r}: expected integer 0..3") from exc
        if not 0 <= page < PAGE_COUNT:
            raise argparse.ArgumentTypeError(f"Page index {page} out of range (expected 0..{PAGE_COUNT - 1})")
        if page in seen:
            raise argparse.ArgumentTypeError(f"Duplicate page index {page} in --pages {spec!r}")
        seen.add(page)
        pages.append(page)
    if not pages:
        raise argparse.ArgumentTypeError("--pages must specify at least one page index (e.g. 0,1,2,3)")
    return pages


def build_and_pack_firmware(sim_dir: Path) -> None:
    """Compile release `orange-firmware` and pack BES1700 v5 sim image into `sim_dir`."""
    print("=== [1/3] Building orange-firmware (thumbv8m.main-none-eabihf, release) ===", flush=True)
    subprocess.run(
        ["cargo", "build", "--release", "-p", "orange-firmware"],
        cwd=RUST_ROOT,
        check=True,
    )
    elf_path = RUST_ROOT / "target" / "thumbv8m.main-none-eabihf" / "release" / "orange-firmware"
    if not elf_path.is_file():
        raise FileNotFoundError(f"Compiled ELF not found at {elf_path}")

    print(f"=== [2/3] Packing BES1700 v5 AP image -> {sim_dir} ===", flush=True)
    subprocess.run(
        [sys.executable, "-B", str(PACK_IMAGE_PY), str(elf_path), str(sim_dir)],
        cwd=RUST_ROOT,
        check=True,
    )


def parse_pgm_p5(pgm_bytes: bytes) -> tuple[int, int, int, bytes]:
    """Parse a binary P5 PGM buffer into `(width, height, maxval, pixel_bytes)`."""
    idx = 0
    tokens: list[bytes] = []
    n = len(pgm_bytes)
    while len(tokens) < 4 and idx < n:
        while idx < n and pgm_bytes[idx] in b" \t\r\n":
            idx += 1
        if idx < n and pgm_bytes[idx] == ord("#"):
            while idx < n and pgm_bytes[idx] != ord("\n"):
                idx += 1
            continue
        start = idx
        while idx < n and pgm_bytes[idx] not in b" \t\r\n":
            idx += 1
        if start < idx:
            tokens.append(pgm_bytes[start:idx])
    if len(tokens) < 4:
        raise ValueError(f"Truncated PGM header (got {len(tokens)} tokens)")
    if tokens[0] != b"P5":
        raise ValueError(f"Expected binary P5 PGM magic, got {tokens[0]!r}")
    if idx < n and pgm_bytes[idx] in b" \t\r\n":
        idx += 1
    width = int(tokens[1])
    height = int(tokens[2])
    maxval = int(tokens[3])
    pixels = pgm_bytes[idx : idx + width * height]
    if len(pixels) != width * height:
        raise ValueError(
            f"Truncated PGM pixel payload: expected {width * height} bytes for {width}x{height}, got {len(pixels)}"
        )
    return width, height, maxval, pixels


def gray_to_waveguide_green_image(width: int, height: int, pixels: bytes) -> Image.Image:
    """Convert raw 8-bit grayscale bytes to a waveguide-green RGB Pillow image.

    Exact tint matches `scripts/viewer.py`: `R = g >> 4, G = g, B = g >> 3`.
    """
    rgb = bytearray(width * height * 3)
    rgb[0::3] = bytes(p >> 4 for p in pixels)
    rgb[1::3] = pixels
    rgb[2::3] = bytes(p >> 3 for p in pixels)
    return Image.frombytes("RGB", (width, height), bytes(rgb))


def split_stereo_eyes(width: int, height: int, pixels: bytes) -> tuple[bytes, bytes]:
    """Split a side-by-side stereo buffer (`1080x220`) into `(left_bytes, right_bytes)` (`540x220` each)."""
    half = width // 2
    left = bytearray(half * height)
    right = bytearray(half * height)
    for y in range(height):
        src_row = y * width
        dst_row = y * half
        left[dst_row : dst_row + half] = pixels[src_row : src_row + half]
        right[dst_row : dst_row + half] = pixels[src_row + half : src_row + width]
    return bytes(left), bytes(right)


def estimate_horizontal_stereo_shift(
    left: bytes, right: bytes, eye_w: int, height: int, max_shift: int = 24
) -> int:
    """Estimate dominant horizontal disparity `dx` (where `right[x - dx] ~= left[x]`) via subsampled SAD."""
    best_dx = 0
    best_sad = 1 << 62
    for dx in range(-max_shift, max_shift + 1):
        sad = 0
        x_start = max(0, dx)
        x_end = min(eye_w, eye_w + dx)
        for y in range(0, height, 4):
            row_off = y * eye_w
            for x in range(x_start, x_end, 2):
                sad += abs(left[row_off + x] - right[row_off + x - dx])
        if sad < best_sad:
            best_sad = sad
            best_dx = dx
    return best_dx


def analyze_page_frame(
    page: int,
    pgm_path: Path,
    png_path: Path,
    manifest_entry: dict[str, str] | None,
) -> tuple[PageMetrics, Image.Image, bytes, bytes, bytes]:
    """Parse, convert to waveguide-green PNG, and compute all quantitative metrics for a captured page."""
    name, label = PAGE_META[page]
    raw = pgm_path.read_bytes()
    width, height, maxval, pixels = parse_pgm_p5(raw)
    if maxval != 255:
        raise ValueError(f"Expected PGM maxval=255 for {pgm_path.name}, got {maxval}")

    green_img = gray_to_waveguide_green_image(width, height, pixels)
    green_img.save(png_path, format="PNG")

    total_pixels = width * height
    counts = [0] * 256
    for p in pixels:
        counts[p] += 1

    non_black = total_pixels - counts[0]
    coverage_pct = (100.0 * non_black / total_pixels) if total_pixels else 0.0
    distinct_values = [v for v, c in enumerate(counts) if c > 0]
    non_gray4 = sum(c for v, c in enumerate(counts) if c > 0 and (v % 17) != 0)
    gray_hist = {str(lvl): counts[lvl * 17] for lvl in range(16) if counts[lvl * 17] > 0}

    left, right = split_stereo_eyes(width, height, pixels)
    eye_total = len(left)
    left_lit = sum(1 for p in left if p > 0)
    right_lit = sum(1 for p in right if p > 0)
    left_cov = (100.0 * left_lit / eye_total) if eye_total else 0.0
    right_cov = (100.0 * right_lit / eye_total) if eye_total else 0.0

    lr_diff_pixels = 0
    lr_abs_sum = 0
    for l_val, r_val in zip(left, right):
        if l_val != r_val:
            lr_diff_pixels += 1
            lr_abs_sum += abs(l_val - r_val)
    lr_diff_pct = (100.0 * lr_diff_pixels / eye_total) if eye_total else 0.0
    lr_mean_abs_diff = (lr_abs_sum / eye_total) if eye_total else 0.0
    est_shift = (
        estimate_horizontal_stereo_shift(left, right, width // 2, height)
        if width == EXPECTED_WIDTH and height == EXPECTED_HEIGHT
        else 0
    )

    elapsed_ms = int(manifest_entry["elapsed_ms"]) if manifest_entry and "elapsed_ms" in manifest_entry else None
    frame_count = int(manifest_entry["frame_count"]) if manifest_entry and "frame_count" in manifest_entry else None
    nav_confirmed = (
        manifest_entry["nav_confirmed"] == "1"
        if manifest_entry and "nav_confirmed" in manifest_entry
        else None
    )

    metrics = PageMetrics(
        page=page,
        name=name,
        label=label,
        pgm_path=str(pgm_path),
        png_path=str(png_path),
        width=width,
        height=height,
        total_pixels=total_pixels,
        non_black_pixels=non_black,
        coverage_pct=round(coverage_pct, 3),
        left_coverage_pct=round(left_cov, 3),
        right_coverage_pct=round(right_cov, 3),
        distinct_gray_levels=len(distinct_values),
        gray_level_values=distinct_values,
        gray_histogram=gray_hist,
        non_gray4_pixels=non_gray4,
        lr_diff_pixels=lr_diff_pixels,
        lr_diff_pct=round(lr_diff_pct, 3),
        lr_mean_abs_diff=round(lr_mean_abs_diff, 4),
        estimated_stereo_shift_px=est_shift,
        sha256=hashlib.sha256(pixels).hexdigest(),
        elapsed_ms=elapsed_ms,
        frame_count=frame_count,
        nav_confirmed=nav_confirmed,
    )
    return metrics, green_img, pixels, left, right


def build_preview_2x_sheet(
    items: list[tuple[PageMetrics, Image.Image]],
    out_path: Path,
) -> None:
    """Create a 2x nearest-neighbor scaled, vertically stacked preview PNG of all captured pages."""
    if not items:
        return
    scale = 2
    header_h = 30
    gap_h = 8
    strip_w = max(img.width for _, img in items) * scale
    total_h = sum(header_h + img.height * scale + gap_h for _, img in items)

    sheet = Image.new("RGB", (strip_w, total_h), (8, 12, 10))
    draw = ImageDraw.Draw(sheet)
    try:
        font = ImageFont.load_default(size=15)
    except TypeError:
        font = ImageFont.load_default()

    y_cursor = 0
    for metrics, img in items:
        scaled = img.resize((img.width * scale, img.height * scale), Image.Resampling.NEAREST)
        draw.rectangle([0, y_cursor, strip_w - 1, y_cursor + header_h - 1], fill=(14, 24, 19))
        mid_x = (img.width // 2) * scale
        draw.line([(mid_x, y_cursor), (mid_x, y_cursor + header_h - 1)], fill=(38, 84, 62), width=1)
        caption = (
            f"PAGE {metrics.page}: {metrics.label}  |  {metrics.width}x{metrics.height} stereo  |  "
            f"lit={metrics.coverage_pct:.1f}% (L {metrics.left_coverage_pct:.1f}% / R {metrics.right_coverage_pct:.1f}%)  |  "
            f"gray={metrics.distinct_gray_levels}/16  |  L/R diff={metrics.lr_diff_pct:.2f}%"
        )
        draw.text((12, y_cursor + 6), caption, fill=(138, 248, 184), font=font)
        sheet.paste(scaled, (0, y_cursor + header_h))
        y_cursor += header_h + scaled.height + gap_h

    sheet.save(out_path, format="PNG")


def parse_capture_manifest(manifest_path: Path) -> tuple[dict[str, str], dict[int, dict[str, str]]]:
    """Parse key=value pipe-delimited lines written by `capture_pages.py` inside Renode."""
    boot_info: dict[str, str] = {}
    page_entries: dict[int, dict[str, str]] = {}
    if not manifest_path.is_file():
        return boot_info, page_entries
    for line in manifest_path.read_text(encoding="utf-8", errors="replace").splitlines():
        line = line.strip()
        if not line:
            continue
        fields: dict[str, str] = {}
        for part in line.split("|"):
            if "=" in part:
                k, v = part.split("=", 1)
                fields[k.strip()] = v.strip()
        if "event" in fields:
            boot_info.update(fields)
        elif "page" in fields:
            try:
                page_entries[int(fields["page"])] = fields
            except ValueError:
                pass
    return boot_info, page_entries


def find_matching_lines(text: str, patterns: Iterable[tuple[str, re.Pattern[str]]]) -> list[tuple[str, str]]:
    """Return `(label, line)` for every line matching any compiled regex pattern."""
    hits: list[tuple[str, str]] = []
    for raw_line in text.splitlines():
        line = raw_line.strip()
        if not line:
            continue
        for label, pat in patterns:
            if pat.search(line):
                hits.append((label, line))
                break
    return hits


def inspect_renode_log(log_text: str) -> dict[str, object]:
    """Check `renode.log` for Unsupported GPU warnings, C# compiler errors, and monitor script errors."""
    unsupported_gpu = find_matching_lines(
        log_text,
        [("unsupported_gpu", re.compile(r"Unsupported GPU", re.IGNORECASE))],
    )
    cs_errors = find_matching_lines(
        log_text,
        [
            ("cs_compiler_error", re.compile(r"\berror\s+CS\d+\b")),
            ("compilation_failed", re.compile(r"Errors during compilation|Compilation failed|Error while compiling|Could not compile", re.IGNORECASE)),
            ("cs_include_error", re.compile(r"There was an error executing command 'include @[^']+\.cs'", re.IGNORECASE)),
        ],
    )
    script_errors = find_matching_lines(
        log_text,
        [
            ("python_command_error", re.compile(r"There was an error executing command 'python ", re.IGNORECASE)),
            ("python_traceback", re.compile(r"Traceback \(most recent call last\):")),
        ],
    )
    return {
        "unsupported_gpu_count": len(unsupported_gpu),
        "unsupported_gpu_lines": [line for _, line in unsupported_gpu[:20]],
        "cs_compile_error_count": len(cs_errors),
        "cs_compile_error_lines": [line for _, line in cs_errors[:20]],
        "script_error_count": len(script_errors),
        "script_error_lines": [line for _, line in script_errors[:20]],
    }


def inspect_uart_log(uart_text: str) -> dict[str, object]:
    """Check `uart0.log` for GC265 ready/online, first stereo frame, and forbidden faults/fallbacks."""
    gpu_ready_pat = re.compile(r"\[GPU\]\s*GC265\b.*\b(ready|online)\b", re.IGNORECASE)
    gpu_lines = [line.strip() for line in uart_text.splitlines() if gpu_ready_pat.search(line)]
    has_first_stereo = "[DISP] first stereo frame" in uart_text

    forbidden_patterns = [
        ("orange_fault", re.compile(r"\[ORANGE-FAULT\]")),
        ("orange_panic", re.compile(r"\[ORANGE-PANIC\]")),
        ("cpu_fallback", re.compile(r"CPU fallback|software fallback|fallback to CPU", re.IGNORECASE)),
        ("frame_error", re.compile(r"frame error|\[DISP\]\s*present error", re.IGNORECASE)),
        ("gpu_hw_error", re.compile(r"\[GPU\]\s*(BUS ERROR|CMD ERROR|SUBMIT TIMEOUT|init failed|init error)", re.IGNORECASE)),
        ("assertion_failed", re.compile(r"Assertion failed|panicked at", re.IGNORECASE)),
    ]
    forbidden_hits = find_matching_lines(uart_text, forbidden_patterns)

    return {
        "has_gpu_gc265": len(gpu_lines) > 0,
        "gpu_gc265_lines": gpu_lines[:10],
        "has_first_stereo_frame": has_first_stereo,
        "forbidden_count": len(forbidden_hits),
        "forbidden_hits": [{"kind": kind, "line": line} for kind, line in forbidden_hits[:25]],
    }


def run_renode_capture(
    sim_dir: Path,
    out_dir: Path,
    pages: list[int],
    max_boot_ms: int,
    settle_ms: int,
    tail_ms: int,
) -> tuple[Path, int, float]:
    """Invoke `emulator/scripts/boot-ap.py` with `--monitor-script` to capture all requested pages."""
    renode_run_dir = out_dir / "renode-run"
    if renode_run_dir.exists():
        shutil.rmtree(renode_run_dir)

    capture_py = out_dir / "capture_pages.py"
    monitor_resc = out_dir / "capture_monitor.resc"
    capture_py.write_text(CAPTURE_PAGES_IRONPYTHON.lstrip("\n"), encoding="utf-8")
    monitor_resc.write_text(MONITOR_RESC, encoding="utf-8")

    env = os.environ.copy()
    if not env.get("RENODE") or not Path(env["RENODE"]).is_file():
        if DEFAULT_RENODE_EXE.is_file():
            env["RENODE"] = str(DEFAULT_RENODE_EXE)
    DEFAULT_TMP_DIR.mkdir(parents=True, exist_ok=True)
    env["TEMP"] = env["TMP"] = str(DEFAULT_TMP_DIR)
    env["ORANGE_CAPTURE_PY"] = str(capture_py.resolve())
    env["ORANGE_CAPTURE_PAGES"] = ",".join(str(p) for p in pages)
    env["ORANGE_MAX_BOOT_MS"] = str(max_boot_ms)
    env["ORANGE_SETTLE_MS"] = str(settle_ms)
    env["ORANGE_CROWN_DELTA"] = "400"

    cmd = [
        sys.executable,
        "-B",
        str(BOOT_AP_PY),
        str(sim_dir),
        "--output",
        str(renode_run_dir),
        "--milliseconds",
        str(tail_ms),
        "--monitor-script",
        str(monitor_resc),
    ]
    print(f"=== [3/3] Running Renode multi-page GPU verification (pages={pages}) ===", flush=True)
    print(f"  cmd: {' '.join(cmd)}", flush=True)
    t0 = time.monotonic()
    proc = subprocess.run(
        cmd,
        cwd=REPO_ROOT,
        env=env,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
    )
    wall_s = time.monotonic() - t0
    boot_ap_log = out_dir / "boot_ap.log"
    boot_ap_log.write_text(
        f"exit_code={proc.returncode}\nwall_seconds={wall_s:.2f}\n\n--- STDOUT ---\n{proc.stdout}\n--- STDERR ---\n{proc.stderr}\n",
        encoding="utf-8",
    )
    if proc.stdout.strip():
        for line in proc.stdout.strip().splitlines():
            print(f"  [boot-ap] {line}", flush=True)
    if proc.stderr.strip():
        for line in proc.stderr.strip().splitlines():
            print(f"  [boot-ap stderr] {line}", flush=True)
    return renode_run_dir, proc.returncode, wall_s


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        "--sim-dir",
        type=Path,
        default=DEFAULT_SIM_DIR,
        help=f"Sim AP image folder containing OtaFileInfo.json (default: {DEFAULT_SIM_DIR})",
    )
    parser.add_argument(
        "--out-dir",
        type=Path,
        default=None,
        help="Output directory for captured PGMs, waveguide-green PNGs, 2x preview, logs, and report.json (default: auto temp dir)",
    )
    parser.add_argument(
        "--pages",
        type=parse_pages_arg,
        default=parse_pages_arg("0,1,2,3"),
        help="Comma-separated HUD page indices to capture & verify from 0..3 (default: 0,1,2,3)",
    )
    parser.add_argument(
        "--skip-build",
        action="store_true",
        help="Skip `cargo build --release -p orange-firmware` and `pack_image.py`",
    )
    parser.add_argument(
        "--max-boot-ms",
        type=int,
        default=7500,
        help="Maximum virtual milliseconds to wait for display + IMU + crown sensors init (default: 7500)",
    )
    parser.add_argument(
        "--settle-ms",
        type=int,
        default=350,
        help="Virtual milliseconds to settle after each page switch before snapshotting (default: 350)",
    )
    parser.add_argument(
        "--tail-ms",
        type=int,
        default=800,
        help="Virtual milliseconds passed to boot-ap.py --milliseconds after capture (default: 800)",
    )
    args = parser.parse_args()

    sim_dir = args.sim_dir.resolve()
    if not args.skip_build:
        build_and_pack_firmware(sim_dir)
    else:
        print(f"=== Skipping build; using existing sim image at {sim_dir} ===", flush=True)

    if not (sim_dir / "OtaFileInfo.json").is_file() or not (sim_dir / "nuttx_ap.bin").is_file():
        print(f"ERROR: sim-dir missing OtaFileInfo.json or nuttx_ap.bin: {sim_dir}", file=sys.stderr)
        return 2

    if args.out_dir is not None:
        out_dir = args.out_dir.resolve()
        out_dir.mkdir(parents=True, exist_ok=True)
    else:
        DEFAULT_RUNS_DIR.mkdir(parents=True, exist_ok=True)
        out_dir = Path(tempfile.mkdtemp(prefix="gpu-25d-", dir=DEFAULT_RUNS_DIR)).resolve()

    renode_run_dir, boot_rc, wall_s = run_renode_capture(
        sim_dir=sim_dir,
        out_dir=out_dir,
        pages=args.pages,
        max_boot_ms=args.max_boot_ms,
        settle_ms=args.settle_ms,
        tail_ms=args.tail_ms,
    )

    renode_log_path = renode_run_dir / "renode.log"
    uart_log_path = renode_run_dir / "uart0.log"
    manifest_path = renode_run_dir / "capture_manifest.txt"

    renode_log_text = renode_log_path.read_text(encoding="utf-8", errors="replace") if renode_log_path.is_file() else ""
    uart_log_text = uart_log_path.read_text(encoding="utf-8", errors="replace") if uart_log_path.is_file() else ""
    boot_info, page_manifest = parse_capture_manifest(manifest_path)

    renode_checks = inspect_renode_log(renode_log_text)
    uart_checks = inspect_uart_log(uart_log_text)

    failures: list[str] = []

    if boot_rc != 0:
        failures.append(f"boot-ap.py exited with non-zero status {boot_rc} (see {out_dir / 'boot_ap.log'})")
    if not renode_log_path.is_file():
        failures.append(f"renode.log missing at {renode_log_path}")
    if not uart_log_path.is_file():
        failures.append(f"uart0.log missing at {uart_log_path}")

    # 1. Renode log assertions
    if renode_checks["unsupported_gpu_count"] > 0:
        failures.append(
            f"renode.log contains {renode_checks['unsupported_gpu_count']} 'Unsupported GPU' warning(s): "
            f"{renode_checks['unsupported_gpu_lines'][0]}"
        )
    if renode_checks["cs_compile_error_count"] > 0:
        failures.append(
            f"renode.log contains {renode_checks['cs_compile_error_count']} C# compilation error(s): "
            f"{renode_checks['cs_compile_error_lines'][0]}"
        )
    if renode_checks["script_error_count"] > 0:
        failures.append(
            f"renode.log contains {renode_checks['script_error_count']} monitor Python error(s): "
            f"{renode_checks['script_error_lines'][0]}"
        )

    # 2. UART log assertions
    if not uart_checks["has_gpu_gc265"]:
        failures.append("uart0.log missing '[GPU] GC265' ready/online log line")
    if not uart_checks["has_first_stereo_frame"]:
        failures.append("uart0.log missing '[DISP] first stereo frame' log line")
    if uart_checks["forbidden_count"] > 0:
        first_hit = uart_checks["forbidden_hits"][0]
        failures.append(
            f"uart0.log contains {uart_checks['forbidden_count']} forbidden fault/fallback/error line(s): "
            f"[{first_hit['kind']}] {first_hit['line']}"
        )

    # 3. Per-page frame capture, PNG conversion, and quantitative assertions
    page_metrics_list: list[PageMetrics] = []
    preview_items: list[tuple[PageMetrics, Image.Image]] = []
    page_pixels: dict[int, tuple[bytes, bytes, bytes]] = {}

    for page in args.pages:
        name, label = PAGE_META[page]
        src_pgm = renode_run_dir / f"page{page}_{name}.pgm"
        dst_pgm = out_dir / f"page{page}_{name}.pgm"
        dst_png = out_dir / f"page{page}_{name}.png"
        if not src_pgm.is_file():
            failures.append(f"Page {page} ({label}): captured PGM missing at {src_pgm}")
            continue
        shutil.copyfile(src_pgm, dst_pgm)

        try:
            metrics, green_img, full_px, left_px, right_px = analyze_page_frame(
                page=page,
                pgm_path=dst_pgm,
                png_path=dst_png,
                manifest_entry=page_manifest.get(page),
            )
        except Exception as exc:
            failures.append(f"Page {page} ({label}): failed to parse/render {dst_pgm.name}: {exc}")
            continue

        page_metrics_list.append(metrics)
        preview_items.append((metrics, green_img))
        page_pixels[page] = (full_px, left_px, right_px)

        if metrics.width != EXPECTED_WIDTH or metrics.height != EXPECTED_HEIGHT:
            failures.append(
                f"Page {page} ({label}): expected {EXPECTED_WIDTH}x{EXPECTED_HEIGHT}, got {metrics.width}x{metrics.height}"
            )
        if not (MIN_COVERAGE_PCT < metrics.coverage_pct < MAX_COVERAGE_PCT):
            failures.append(
                f"Page {page} ({label}): lit pixel coverage {metrics.coverage_pct:.2f}% outside ({MIN_COVERAGE_PCT}%, {MAX_COVERAGE_PCT}%)"
            )
        if metrics.left_coverage_pct <= MIN_EYE_COVERAGE_PCT or metrics.right_coverage_pct <= MIN_EYE_COVERAGE_PCT:
            failures.append(
                f"Page {page} ({label}): eye coverage too low (L={metrics.left_coverage_pct:.2f}%, R={metrics.right_coverage_pct:.2f}%)"
            )
        if metrics.non_gray4_pixels > 0:
            failures.append(
                f"Page {page} ({label}): {metrics.non_gray4_pixels} pixels are not valid Gray4*17 values"
            )
        if metrics.distinct_gray_levels < MIN_DISTINCT_GRAY_LEVELS:
            failures.append(
                f"Page {page} ({label}): only {metrics.distinct_gray_levels} distinct gray levels "
                f"(need >= {MIN_DISTINCT_GRAY_LEVELS} for 16x-AA & Bayer dithering); levels={metrics.gray_level_values}"
            )
        if metrics.lr_diff_pixels == 0:
            failures.append(
                f"Page {page} ({label}): Left eye (0..{EYE_WIDTH}) and Right eye ({EYE_WIDTH}..{EXPECTED_WIDTH}) "
                f"are identical (zero stereoscopic disparity)"
            )

    preview_path = out_dir / "preview_2x.png"
    if preview_items:
        build_preview_2x_sheet(preview_items, preview_path)

    # 4. Pairwise page distinctness across all captured pages
    pairwise: list[PairwiseComparison] = []
    captured_ids = [m.page for m in page_metrics_list]
    for i in range(len(captured_ids)):
        for j in range(i + 1, len(captured_ids)):
            pa, pb = captured_ids[i], captured_ids[j]
            full_a, left_a, right_a = page_pixels[pa]
            full_b, left_b, right_b = page_pixels[pb]
            total = min(len(full_a), len(full_b))
            diff_px = sum(1 for a, b in zip(full_a, full_b) if a != b) + abs(len(full_a) - len(full_b))
            left_diff = sum(1 for a, b in zip(left_a, left_b) if a != b)
            right_diff = sum(1 for a, b in zip(right_a, right_b) if a != b)
            diff_pct = (100.0 * diff_px / total) if total else 0.0
            is_distinct = full_a != full_b and left_diff > 0 and right_diff > 0
            pairwise.append(
                PairwiseComparison(
                    page_a=pa,
                    page_b=pb,
                    diff_pixels=diff_px,
                    diff_pct=round(diff_pct, 3),
                    left_diff_pixels=left_diff,
                    right_diff_pixels=right_diff,
                    distinct=is_distinct,
                )
            )
            if not is_distinct:
                failures.append(
                    f"Pages {pa} ({PAGE_META[pa][0]}) and {pb} ({PAGE_META[pb][0]}) are NOT distinct "
                    f"(diff={diff_px} px, L={left_diff}, R={right_diff})"
                )

    passed = len(failures) == 0
    report = {
        "passed": passed,
        "wall_seconds": round(wall_s, 2),
        "sim_dir": str(sim_dir),
        "out_dir": str(out_dir),
        "renode_run_dir": str(renode_run_dir),
        "pages_requested": args.pages,
        "boot_manifest": boot_info,
        "preview_2x_png": str(preview_path) if preview_path.is_file() else None,
        "renode_checks": renode_checks,
        "uart_checks": uart_checks,
        "pages": [asdict(m) for m in page_metrics_list],
        "pairwise_distinctness": [asdict(p) for p in pairwise],
        "failures": failures,
    }
    report_path = out_dir / "report.json"
    report_path.write_text(json.dumps(report, indent=2, ensure_ascii=False) + "\n", encoding="utf-8")

    # Print crisp verification summary
    print("\n================ GC265 2.5D GPU VERIFICATION SUMMARY ================")
    print(f"Output dir : {out_dir}")
    print(f"Logs       : {renode_log_path} | {uart_log_path}")
    print(f"Wall time  : {wall_s:.2f}s | boot-ap exit={boot_rc}")
    print(
        f"renode.log : Unsupported GPU={renode_checks['unsupported_gpu_count']}, "
        f"C# compile errors={renode_checks['cs_compile_error_count']}, "
        f"script errors={renode_checks['script_error_count']}"
    )
    print(
        f"uart0.log  : [GPU] GC265={'OK' if uart_checks['has_gpu_gc265'] else 'MISSING'}, "
        f"[DISP] first stereo frame={'OK' if uart_checks['has_first_stereo_frame'] else 'MISSING'}, "
        f"forbidden hits={uart_checks['forbidden_count']}"
    )
    if uart_checks["gpu_gc265_lines"]:
        print(f"  GPU log  : {uart_checks['gpu_gc265_lines'][0]}")

    print("\nCaptured HUD pages:")
    for m in page_metrics_list:
        print(
            f"  Page {m.page} ({m.name:6s}) | {m.width}x{m.height} | "
            f"lit={m.coverage_pct:5.2f}% (L {m.left_coverage_pct:5.2f}% / R {m.right_coverage_pct:5.2f}%) | "
            f"gray={m.distinct_gray_levels:2d}/16 | "
            f"L/R diff={m.lr_diff_pct:5.2f}% (dx~{m.estimated_stereo_shift_px:+d}px) | "
            f"{Path(m.png_path).name}"
        )

    if pairwise:
        print("\nPairwise page distinctness:")
        for cmp in pairwise:
            tag = "OK" if cmp.distinct else "FAIL"
            print(
                f"  Page {cmp.page_a} vs Page {cmp.page_b}: [{tag}] "
                f"{cmp.diff_pct:5.2f}% pixels differ ({cmp.diff_pixels} px)"
            )

    if preview_path.is_file():
        print(f"\n2x Preview : {preview_path}")
    print(f"JSON Report: {report_path}")

    if failures:
        print(f"\n[FAIL] {len(failures)} assertion(s) failed:")
        for idx, msg in enumerate(failures, 1):
            print(f"  {idx}. {msg}")
        return 1

    print(f"\n[PASS] All GC265 2.5D visual & functional assertions passed across {len(page_metrics_list)} page(s)!")
    return 0


if __name__ == "__main__":
    sys.exit(main())
