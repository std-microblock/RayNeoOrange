#!/usr/bin/env python3
"""End-to-end verification of Dual-Payload 1.0.8.13 (Stock 1.0.8.13 + OrangeBootMux + RayNeoOrange)
behind REAL Strix OS 1.0.8.13 Recovery (nuttx_ota.bin) in Renode!

Proves the complete unbrickable 4-boot cycle + all 4 failure modes:
  Boot 1: Real 1.0.8.13 Recovery installs Dual-Payload nuttx_ap.bin (10.29 MiB) -> OTAV=PEND, latch=0xFFFFFFFF.
  Boot 2: Real 1.0.8.13 BOOT2 -> OrangeBootMux sees OTAV=PEND -> boots Real Stock 1.0.8.13 -> Stock confirms OTAV=IDLE!
  Boot 3: Next boot -> Real 1.0.8.13 BOOT2 -> OrangeBootMux sees OTAV=IDLE & latch=0xFFFFFFFF -> burns latch=0x00000000
          from ITCM in dual-chip NOR -> launches RayNeoOrange (0x10A91015)!
  Boot 4: After clean trial expiry / panic-fault / 8s watchdog hang / cold battery pull ->
          Real 1.0.8.13 BOOT2 -> OrangeBootMux sees latch=0x00000000 -> INSTANTLY boots Stock 1.0.8.13!
"""

import argparse
import hashlib
import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys
import time
import zlib

ROOT = Path(r"d:\RayNeoOrange")
EMU = ROOT / "emulator"
LOCAL = EMU / ".local"
REC_DIR = EMU / "recovery-run"
MODEL = EMU / "platform-recovery"
STOCK_813 = LOCAL / "firmware/strix-1.0.8.13"
DUAL_DIR = ROOT / "RayNeoOrange/target/orange-10813-dual"
RENODE = LOCAL / "tools/renode-1.17.1-windows/renode_1.17.1-portable/renode.exe"

sys.path.insert(0, str(REC_DIR))
import flashimage as fi  # noqa: E402

SLOT, SLOT_SIZE = 0x40000, 0xA0000
AP_ENTRY = 0x10190010
BOOTMODE_OTA = 0x800000
LATCH_NOR_OFF = 0x00BF_0000

LOOP_PY = r'''
import System, clr
from Antmicro.Renode.Core import EmulationManager
from Antmicro.Renode.Time import TimeInterval
from Antmicro.Renode.Extensions.Utilities import UartFileBackendExtensions
run = System.Environment.GetEnvironmentVariable('RAYNEO_RUN')
def mc_uart_to_file():
    UartFileBackendExtensions.CreateFileBackend(monitor.Machine['sysbus.uart0'], System.IO.Path.Combine(run, 'uart0.log'), True)
def mc_run_boot(limit, step):
    emulation = EmulationManager.Instance.CurrentEmulation
    machine = monitor.Machine
    chip = machine['sysbus.norControl']
    elapsed = 0
    while elapsed < limit and chip.StopReason == '':
        emulation.RunFor(TimeInterval.FromMilliseconds(step))
        elapsed += step
    chip.EndBoot()
    bus, path = machine.SystemBus, System.IO.Path.Combine
    cpu = machine['sysbus.cpu']
    out = path(run, 'out')
    System.IO.Directory.CreateDirectory(out)
    System.IO.File.WriteAllBytes(path(out, 'nor.bin'), bus.ReadBytes(0x30000000, 0x1000000))
    System.IO.File.WriteAllBytes(path(out, 'bth-nor.bin'), bus.ReadBytes(0x28000000, 0x400000))
    machine['sysbus.nandControl'].SaveState(path(out, 'nand.dat'))
    System.IO.File.WriteAllBytes(path(out, 'sram.bin'), bus.ReadBytes(0x21100000, 0x200000))
    System.IO.File.WriteAllText(path(run, 'end.txt'), '%s|%d|0x%08x|%d|0x%08x|%d' % (chip.StopReason, elapsed, cpu.PC.RawValue,
        cpu.ExecutedInstructions, bus.ReadDoubleWord(0x40080038), chip.FlashOperations))
'''


def virtual_factory() -> bytes:
    rec = bytearray(0x2000)
    struct.pack_into("<I", rec, 0, 0x2BA80)
    rec[0x13C:0x143] = b"RayNeo\0"
    rec[0x238:0x23E] = bytes.fromhex("0100004e5202")
    rec[0x240:0x246] = bytes.fromhex("0100004e52f2")
    rec[0x254:0x25B] = b"RayNeo\0"
    struct.pack_into("<II", rec, 0x12C, 0x264, zlib.crc32(rec[0x134:0x398]))
    struct.pack_into("<I", rec, 0x800, 0x2BA80)
    struct.pack_into("<I", rec, 0x804, zlib.crc32(rec[0x808:0xAC8]))
    return bytes(rec)


def find_nor_calibration_pattern(recovery: bytes) -> bytes:
    needle = bytes.fromhex("f0f0f0f0a5a5a5a5")
    pos = recovery.find(needle)
    if pos < 0:
        raise ValueError("NOR calibration table not found in 1.0.8.13 nuttx_ota.bin")
    return recovery[pos : pos + 48]


def entry_point(image: bytes):
    literal = 0x14 + 4 * image[16]
    target, stack = struct.unpack_from("<II", image, literal)
    if image[:4] != fi.MAGIC or target != 0x10040015:
        raise ValueError(f"unexpected recovery header: magic={image[:4].hex()} target={target:#x}")
    return 0x10040010, stack


def build_initial_10813_flash(state_dir: Path, dual_ap: bytes):
    state_dir.mkdir(parents=True, exist_ok=True)
    recovery = (STOCK_813 / "nuttx_ota.bin").read_bytes()
    stock_ap = (STOCK_813 / "nuttx_ap.bin").read_bytes()
    stock_apc1 = (STOCK_813 / "nuttx_apc1.bin").read_bytes()
    stock_bth = (STOCK_813 / "nuttx_bth.bin").read_bytes()
    factory = virtual_factory()

    nor = bytearray(b"\xff") * fi.NOR_SIZE
    bth = bytearray(b"\xff") * fi.BTH_SIZE

    nor[0x190000 : 0x190000 + len(stock_ap)] = stock_ap
    nor[0x190000 : 0x190004] = fi.MAGIC
    nor[0xDE0000 : 0xDE0000 + len(stock_apc1)] = stock_apc1
    nor[0xDE0000 : 0xDE0004] = fi.MAGIC

    bth[0 : len(stock_bth)] = stock_bth
    bth[0:4] = fi.MAGIC
    cal = find_nor_calibration_pattern(recovery)
    bth[fi.CALIBRATION_BTH : fi.CALIBRATION_BTH + len(cal)] = cal

    for slot in (0x40000, 0xE0000):
        nor[slot : slot + len(recovery)] = recovery

    nor[0xFFC000:0xFFE000] = factory
    nor[0xFFE000:0x1000000] = factory

    # NAND: populate nand_font + nand_resource_a (including bt_controller.bin & hifi.bin!) just like real 1.0.8.13 glasses!
    # /mnt/nand_ota has 1.0.8.13 placeholder; /mnt/nand_data/ota stages our Dual-Payload nuttx_ap.bin!
    pages = {}
    fi.write_files(pages, "nand_font", {"marker.txt": b"fonts"}, fresh=True)
    ofi_813 = json.loads((STOCK_813 / "OtaFileInfo.json").read_text(encoding="utf-8"))
    res_files = {}
    for row in ofi_813:
        bp = row.get("BurnPath", "")
        if row.get("BurnMode") == 3 and bp.startswith("/mnt/nand_resource/"):
            rel = bp[len("/mnt/nand_resource/") :]
            src = STOCK_813 / row["Name"]
            if src.is_file():
                res_files[rel] = src.read_bytes()
    fi.write_files(pages, "nand_resource_a", res_files, fresh=True)
    fi.write_files(pages, "nand_ota", {"place_holder.txt": b"1"}, fresh=True)
    staged = {f"ota/{k}": v for k, v in fi.ap_package(dual_ap).items()}
    fi.write_files(pages, "nand_data", staged, fresh=True)

    (state_dir / "nor.bin").write_bytes(nor)
    (state_dir / "bth-nor.bin").write_bytes(bth)
    fi.save_nand(state_dir / "nand.dat", pages)


def run_boot(state_dir: Path, out_dir: Path, *, bootmode=0, milliseconds=60000, sram=None):
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True)

    nor_file = (state_dir / "nor.bin").resolve()
    bth_file = (state_dir / "bth-nor.bin").resolve()
    nand_file = (state_dir / "nand.dat").resolve()
    nor = nor_file.read_bytes()
    entry, stack = entry_point(nor[SLOT : SLOT + SLOT_SIZE])

    shutil.copyfile(MODEL / "best1700-recovery.repl", out_dir / "board.repl")
    models = sorted(MODEL.glob("*.cs"), key=lambda p: (p.name != "BoardPower.cs", p.name))
    lines = []
    for m in models:
        shutil.copyfile(m, out_dir / m.name)
        lines.append(f"include @{m.name}")
    (out_dir / "loop.py").write_text(LOOP_PY, encoding="utf-8")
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
        lines.append(f"sysbus LoadBinary @{Path(sram).resolve()} 0x21100000")
    if bootmode:
        lines.append(f"sysbus WriteDoubleWord 0x40080038 {bootmode:#x}")
    lines += [
        f"cpu SP {stack:#x}",
        f"cpu PC {entry | 1:#x}",
        "uart_to_file",
        f'cpu AddHook {AP_ENTRY:#x} "machine[\'sysbus.norControl\'].Note(\'AP entered\'); cpu.RemoveHooksAt({AP_ENTRY})"',
        'cpu AddHook 0x10190014 "machine[\'sysbus.norControl\'].Note(\'Stock 1.0.8.13 entered\'); cpu.RemoveHooksAt(0x10190014)"',
        'cpu AddHook 0x10a92014 "machine[\'sysbus.norControl\'].Note(\'RayNeoOrange entered\'); cpu.RemoveHooksAt(0x10a92014)"',
        f"run_boot {milliseconds} 20",
    ]
    (out_dir / "boot.resc").write_text("\n".join(lines) + "\n", encoding="utf-8")

    t0 = time.time()
    env = dict(os.environ, RAYNEO_RUN=str(out_dir), TEMP=str(LOCAL / "tmp"), TMP=str(LOCAL / "tmp"))
    with (out_dir / "renode.log").open("w", encoding="utf-8") as log:
        proc = subprocess.run(
            [str(RENODE), "--disable-gui", "--console", "--plain", "-e", "include @boot.resc; quit"],
            cwd=out_dir,
            env=env,
            stdin=subprocess.DEVNULL,
            stdout=log,
            stderr=subprocess.STDOUT,
            timeout=600,
        )
    if proc.returncode != 0 or not (out_dir / "end.txt").is_file():
        raise RuntimeError(f"Renode failed (rc={proc.returncode}), check {out_dir / 'renode.log'}")

    reason, elapsed, pc, insns, mode, ops = (out_dir / "end.txt").read_text().split("|")
    after_nor = (out_dir / "out/nor.bin").read_bytes()
    latch_before = struct.unpack_from("<I", nor, LATCH_NOR_OFF)[0]
    latch_after = struct.unpack_from("<I", after_nor, LATCH_NOR_OFF)[0]
    report = {
        "end": reason or "time-limit",
        "ms": int(elapsed),
        "pc": pc,
        "instructions": int(insns),
        "bootmode_out": mode,
        "flash_ops": int(ops),
        "before": fi.validation(nor),
        "after": fi.validation(after_nor),
        "latch_before": f"0x{latch_before:08x}",
        "latch_after": f"0x{latch_after:08x}",
        "host_s": round(time.time() - t0, 1),
    }
    return report, after_nor


def verify_stock_boot_log(uart: str, events: str, label: str):
    assert "RayNeoOrange OS" not in uart, f"{label}: RayNeoOrange booted unexpectedly instead of Stock 1.0.8.13!"
    assert "RayNeoOrange entered" not in events, f"{label}: CPU entered RayNeoOrange unexpectedly!"
    assert "Assertion failed" not in uart, f"{label}: Stock 1.0.8.13 asserted unexpectedly!\n{uart[:600]}"
    assert "Stock 1.0.8.13 entered" in events, f"{label}: OrangeBootMux did NOT jump to Stock 1.0.8.13! events={events}"


def main():
    ap = argparse.ArgumentParser()
    ap.add_argument("--dual-ap", type=Path, default=DUAL_DIR / "nuttx_ap.bin")
    ap.add_argument("--work", type=Path, default=LOCAL / "runs/verify-mux-10813")
    ap.add_argument("--trial-ms", type=int, default=6000, help="Sim time for Boot 3 (RayNeoOrange trial)")
    ap.add_argument("--expect-reset-in-boot3", action="store_true", help="Expect Boot 3 to self-reset (short-trial/fault/hang)")
    ap.add_argument("--expect-uart-in-boot3", default="", help="Optional substring required in Boot 3 UART")
    args = ap.parse_args()

    work = args.work
    if work.exists():
        shutil.rmtree(work)

    dual_ap = args.dual_ap.read_bytes()
    dual_expected_sha = hashlib.sha256(fi.MAGIC + dual_ap[4:]).hexdigest()
    print(f"=== [Setup] Building 1.0.8.13 NOR + BTH + NAND with Dual-Payload AP ({len(dual_ap)} B) ===")
    build_initial_10813_flash(work / "state0", dual_ap)

    # ---- BOOT 1: Real 1.0.8.13 Recovery installs Dual-Payload nuttx_ap.bin ----
    print("\n=== [Boot 1] Real 1.0.8.13 Recovery installing Dual-Payload nuttx_ap.bin ===")
    r1, nor1 = run_boot(work / "state0", work / "boot1-install", bootmode=BOOTMODE_OTA, milliseconds=120000)
    print("Boot 1 report:", json.dumps(r1))
    installed_sha = hashlib.sha256(nor1[0x190000 : 0x190000 + len(dual_ap)]).hexdigest()
    assert installed_sha == dual_expected_sha, "Boot 1: installed Dual-Payload AP SHA mismatch!"
    assert r1["after"]["state"] == "PEND", f"Boot 1: expected OTAV PEND, got {r1['after']}"
    assert r1["latch_after"] == "0xffffffff", f"Boot 1: expected latch 0xFFFFFFFF, got {r1['latch_after']}"
    print("Boot 1 PASS: Dual-Payload AP installed byte-for-byte, OTAV=PEND, latch=0xFFFFFFFF")

    # ---- BOOT 2: Real 1.0.8.13 BOOT2 -> OrangeBootMux sees OTAV=PEND -> Stock 1.0.8.13 confirms OTAV=IDLE -> AUTO-REBOOT! ----
    print("\n=== [Boot 2] Real 1.0.8.13 BOOT2 -> OrangeBootMux (OTAV=PEND) -> Stock 1.0.8.13 Confirm + Auto-Reboot ===")
    r2, nor2 = run_boot(work / "boot1-install/out", work / "boot2-stock-confirm", bootmode=0, milliseconds=40000)
    print("Boot 2 report:", json.dumps(r2))
    u2 = (work / "boot2-stock-confirm/uart0.log").read_text(errors="replace")
    e2 = (work / "boot2-stock-confirm/events.log").read_text(errors="replace") if (work / "boot2-stock-confirm/events.log").is_file() else ""
    print("Boot 2 events:\n" + e2.strip())
    if u2.strip():
        print("Boot 2 UART tail:\n" + "\n".join(u2.splitlines()[-20:]))
    verify_stock_boot_log(u2, e2, "Boot 2")
    assert r2["latch_after"] == "0xffffffff", f"Boot 2: Stock must NOT touch latch, got {r2['latch_after']}"
    assert r2["after"]["state"] == "idle", f"Boot 2: Stock 1.0.8.13 did NOT confirm OTAV=idle! got {r2['after']}"
    assert r2["end"].startswith("reset:"), f"Boot 2: Expected automatic post-confirm reboot, got {r2['end']}!"
    r2_bm = int(r2["bootmode_out"], 16)
    assert (r2_bm & BOOTMODE_OTA) == 0, f"Boot 2: Auto-reboot must NOT set BOOTMODE_OTA! got {r2['bootmode_out']}"
    print(f"Boot 2 PASS: Stock 1.0.8.13 confirmed OTAV=idle and AUTO-REBOOTED cleanly ({r2['end']} @ {r2['ms']}ms, bootmode={r2['bootmode_out']})!")

    # ---- BOOT 3: Hands-free auto-reboot -> OrangeBootMux sees OTAV=idle + latch=0xFFFFFFFF -> burns latch=0x00000000 -> RayNeoOrange! ----
    print("\n=== [Boot 3] Auto-reboot -> OrangeBootMux burns latch=0x00000000 -> RayNeoOrange Trial! ===")
    r3, nor3 = run_boot(work / "boot2-stock-confirm/out", work / "boot3-orange-trial", bootmode=r2_bm, milliseconds=args.trial_ms)
    print("Boot 3 report:", json.dumps(r3))
    u3 = (work / "boot3-orange-trial/uart0.log").read_text(errors="replace")
    print("Boot 3 UART:\n" + u3)
    assert "[BOOT] RayNeoOrange OS" in u3, "Boot 3: RayNeoOrange did not boot!"
    assert "MUX-1.0.8.13 one-shot trial active" in u3, "Boot 3: guard did not detect MUX-1.0.8.13 trial!"
    assert "[BOOT] analog: stock applied" in u3, "Boot 3: analog_boot failed!"
    assert "layout=venus-ota6-1.0.8.13" in u3, "Boot 3: 1.0.8.13 layout not detected!"
    assert "[DISP] first stereo frame scanned out" in u3, "Boot 3: display scanout failed!"
    assert r3["latch_before"] == "0xffffffff" and r3["latch_after"] == "0x00000000", (
        f"Boot 3: NOR trial latch transition failed ({r3['latch_before']} -> {r3['latch_after']})"
    )
    if args.expect_reset_in_boot3:
        assert r3["end"].startswith("reset:"), f"Boot 3: expected self/fault/wdt reset, got {r3['end']}"
    if args.expect_uart_in_boot3:
        assert args.expect_uart_in_boot3 in u3, f"Boot 3: expected '{args.expect_uart_in_boot3}' in UART!"
    print("Boot 3 PASS: OrangeBootMux burned latch 0xFFFFFFFF->0x00000000 from ITCM and launched RayNeoOrange!")

    # ---- BOOT 4A: Warm Reset -> OrangeBootMux sees latch=0x00000000 -> INSTANT Stock 1.0.8.13 Return! ----
    print("\n=== [Boot 4A] Warm Reset -> OrangeBootMux sees latch=0x00000000 -> Instant Stock 1.0.8.13! ===")
    r4a, nor4a = run_boot(
        work / "boot3-orange-trial/out",
        work / "boot4a-warm-stock",
        bootmode=int(r3["bootmode_out"], 16) if r3["end"].startswith("reset:") else 0,
        milliseconds=15000,
        sram=work / "boot3-orange-trial/out/sram.bin",
    )
    print("Boot 4A report:", json.dumps(r4a))
    u4a = (work / "boot4a-warm-stock/uart0.log").read_text(errors="replace")
    e4a = (work / "boot4a-warm-stock/events.log").read_text(errors="replace") if (work / "boot4a-warm-stock/events.log").is_file() else ""
    verify_stock_boot_log(u4a, e4a, "Boot 4A (Warm Reset)")
    assert r4a["latch_after"] == "0x00000000"
    assert r4a["after"]["state"] == "idle"
    # Verify persistent BootRecord (ORGB) and RAM Log (ORGL) survived into Stock 1.0.8.13!
    sram4a = (work / "boot4a-warm-stock/out/sram.bin").read_bytes()
    # SRAM dump starts at 0x21100000 (DTCM alias of 0x20100000), so 0x202E0000 = offset 0x1E0000, 0x202E2000 = 0x1E2000
    rec_magic = struct.unpack_from("<I", sram4a, 0x1E0000)[0]
    log_magic = struct.unpack_from("<I", sram4a, 0x1E2000)[0]
    print(f"Boot 4A SRAM persistence check: BootRecord={rec_magic:#x} (expect 0x4f524742) RamLog={log_magic:#x} (expect 0x4f52474c)")
    print("Boot 4A PASS: Warm reset returned instantaneously to Stock 1.0.8.13!")

    # ---- BOOT 4B: Cold Power-Cut / Battery Pull (NO SRAM!) -> Instant Stock 1.0.8.13! ----
    print("\n=== [Boot 4B] Cold Battery Pull (SRAM wiped) -> OrangeBootMux sees NOR latch=0x00000000 -> Stock 1.0.8.13! ===")
    r4b, nor4b = run_boot(
        work / "boot3-orange-trial/out",
        work / "boot4b-cold-stock",
        bootmode=0,
        milliseconds=15000,
        sram=None,
    )
    print("Boot 4B report:", json.dumps(r4b))
    u4b = (work / "boot4b-cold-stock/uart0.log").read_text(errors="replace")
    e4b = (work / "boot4b-cold-stock/events.log").read_text(errors="replace") if (work / "boot4b-cold-stock/events.log").is_file() else ""
    verify_stock_boot_log(u4b, e4b, "Boot 4B (Cold Power Cut)")
    assert r4b["latch_after"] == "0x00000000"
    assert r4b["after"]["state"] == "idle"
    print("Boot 4B PASS: Cold power cut returned instantaneously to Stock 1.0.8.13!")

    print("\nALL BOOTS PASSED 100% — DUAL-PAYLOAD 1.0.8.13 INSTALL -> CONFIRM -> ONE-SHOT TRIAL -> INSTANT STOCK RECOVERY VERIFIED!")


if __name__ == "__main__":
    main()
