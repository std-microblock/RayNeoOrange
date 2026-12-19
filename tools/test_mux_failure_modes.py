#!/usr/bin/env python3
"""Verify ALL 3 active failure recovery modes behind Real 1.0.8.13 BOOT2 + OrangeBootMux:
  1. Clean Trial Expiry (`test-short-trial` 2.5s) -> self-reset -> Instant Stock 1.0.8.13!
  2. Deliberate Panic / Fault (`test-fault`) -> fault/panic reset -> Instant Stock 1.0.8.13!
  3. Deliberate Masked Hang (`test-hang`, interrupts disabled) -> 8s SP805 Watchdog reset -> Instant Stock 1.0.8.13!

Then rebuilds the clean 180s Trial release binary (zero test features!) so target/orange-10813-dual/ is always clean.
"""

import json
import os
from pathlib import Path
import shutil
import struct
import subprocess
import sys

ROOT = Path(r"d:\RayNeoOrange")
RUST_ROOT = ROOT / "RayNeoOrange"
LOCAL = ROOT / "emulator/.local"
BASE_BOOT2_OUT = LOCAL / "runs/verify-mux-10813/boot2-stock-confirm/out"
STOCK_813_AP = LOCAL / "firmware/strix-1.0.8.13/nuttx_ap.bin"
PY = LOCAL / "companion-win/Scripts/python.exe"

sys.path.insert(0, str(RUST_ROOT / "tools"))
import test_mux_10813 as tm  # noqa: E402


def build_and_pack(feature: str | None, out_dir: Path) -> Path:
    env = dict(os.environ, ORANGE_LINKER_SCRIPT="link-mux-10813.ld")
    cmd = ["cargo", "build", "--release", "-p", "orange-firmware"]
    if feature:
        cmd += ["--features", feature]
    subprocess.run(cmd, cwd=RUST_ROOT, env=env, check=True)
    subprocess.run(
        [
            str(PY),
            str(RUST_ROOT / "tools/pack_dual_10813.py"),
            "--stock-ap",
            str(STOCK_813_AP),
            "--mux-elf",
            str(RUST_ROOT / "target/thumbv8m.main-none-eabihf/release/orange-mux"),
            "--orange-elf",
            str(RUST_ROOT / "target/thumbv8m.main-none-eabihf/release/orange-firmware"),
            "--out-dir",
            str(out_dir),
        ],
        cwd=RUST_ROOT,
        check=True,
    )
    return out_dir / "nuttx_ap.bin"


def run_failure_scenario(name: str, feature: str, trial_ms: int, expect_uart: str, expect_reason: int | None):
    print(f"\n================ FAILURE MODE: {name} ({feature}) ================")
    work = LOCAL / f"runs/verify-mux-fail-{name}"
    if work.exists():
        shutil.rmtree(work)
    dual_path = build_and_pack(feature, work / "pkg")
    dual_ap = dual_path.read_bytes()

    # Clone post-Boot-2 settled 1.0.8.13 flash (OTAV=idle) and write the test-variant dual AP with BES magic
    st = work / "state_post_boot2"
    shutil.copytree(BASE_BOOT2_OUT, st)
    nor = bytearray((st / "nor.bin").read_bytes())
    nor[0x190000 : 0x190000 + len(dual_ap)] = dual_ap
    nor[0x190000 : 0x190004] = struct.pack("<I", 0xBE57_EC1C)
    (st / "nor.bin").write_bytes(nor)

    # Boot 3: OrangeBootMux burns latch -> launches RayNeoOrange -> MUST hit reset within trial_ms!
    r3, _ = tm.run_boot(st, work / "boot3-trial", bootmode=0, milliseconds=trial_ms)
    u3 = (work / "boot3-trial/uart0.log").read_text(errors="replace")
    print("Boot 3 report:", json.dumps(r3))
    print("Boot 3 UART tail:\n" + "\n".join(u3.splitlines()[-10:]))
    assert "[BOOT] RayNeoOrange OS" in u3, f"{name}: RayNeoOrange did not boot!"
    assert expect_uart in u3, f"{name}: expected '{expect_uart}' in Boot 3 UART!"
    assert r3["latch_before"] == "0xffffffff" and r3["latch_after"] == "0x00000000", f"{name}: latch not burned!"
    assert r3["end"].startswith("reset:"), f"{name}: expected automatic reset, got {r3['end']}!"
    if expect_reason is not None:
        sram3 = (work / "boot3-trial/out/sram.bin").read_bytes()
        magic, _cnt, _stage, reason = struct.unpack_from("<4I", sram3, 0x1E0000)
        print(f"Boot 3 BootRecord: magic={magic:#x} reason={reason} (expect {expect_reason})")
        assert magic == 0x4F524742 and reason == expect_reason, f"{name}: unexpected BootRecord reason={reason}"

    # Boot 4: Automatic instant return to Stock 1.0.8.13!
    r4, _ = tm.run_boot(
        work / "boot3-trial/out",
        work / "boot4-stock-return",
        bootmode=int(r3["bootmode_out"], 16),
        milliseconds=15000,
        sram=work / "boot3-trial/out/sram.bin",
    )
    u4 = (work / "boot4-stock-return/uart0.log").read_text(errors="replace")
    e4 = (work / "boot4-stock-return/events.log").read_text(errors="replace")
    print("Boot 4 report:", json.dumps(r4))
    tm.verify_stock_boot_log(u4, e4, f"{name} Boot 4")
    assert r4["latch_after"] == "0x00000000"
    assert r4["flash_ops"] == 0
    print(f"PASS [{name}]: {r3['end']} at {r3['ms']}ms -> instant Stock 1.0.8.13 recovery verified!")


def main():
    assert BASE_BOOT2_OUT.is_dir(), "Run test_mux_10813.py first to produce settled post-Boot-2 state!"
    try:
        # 1. Clean timed trial expiry (2.5s) -> reason=7 (BOOT_REASON_TRIAL_END)
        run_failure_scenario(
            "trial-expiry",
            "test-short-trial",
            trial_ms=6000,
            expect_uart="[BOOT] trial ended -> rolling back",
            expect_reason=7,
        )
        # 2. Deliberate Panic / Fault -> reason=1 (panic)
        run_failure_scenario(
            "panic-fault",
            "test-fault",
            trial_ms=8000,
            expect_uart="[ORANGE-PANIC]",
            expect_reason=1,
        )
        # 3. Deliberate Masked Hang (interrupts disabled) -> 2x 8s = 16s SP805 hardware reset!
        run_failure_scenario(
            "watchdog-hang",
            "test-hang",
            trial_ms=22000,
            expect_uart="injecting deliberate masked hang",
            expect_reason=None,
        )
        print("\nALL 3 FAILURE RECOVERY MODES PASSED 100% BEHIND REAL 1.0.8.13!")
    finally:
        print("\n=== Rebuilding CLEAN 180s Trial Dual-Payload 1.0.8.13 release image (NO test features) ===")
        build_and_pack(None, RUST_ROOT / "target/orange-10813-dual")


if __name__ == "__main__":
    main()
