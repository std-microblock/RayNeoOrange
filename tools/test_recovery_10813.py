#!/usr/bin/env python3
"""End-to-end 3-boot verification of RayNeoOrange behind REAL Strix OS 1.0.8.13 Recovery (nuttx_ota.bin).

Boot 1: Real 1.0.8.13 Recovery installs RayNeoOrange AP-only package from /mnt/nand_data/ota.
Boot 2: Real 1.0.8.13 BOOT2 boots RayNeoOrange as OTAV/PEND trial attempt 1.
Boot 3: Simulated reset -> Real 1.0.8.13 BOOT2 sees attempts==1 and restores stock 1.0.8.13 AP byte-for-byte!
"""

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

ROOT = Path(r'd:\RayNeoOrange')
EMU = ROOT / 'emulator'
LOCAL = EMU / '.local'
REC_DIR = EMU / 'recovery-run'
MODEL = EMU / 'platform-recovery'
STOCK_813 = LOCAL / 'firmware/strix-1.0.8.13'
ORANGE_SIM = ROOT / 'RayNeoOrange/target/orange-sim'
RENODE = LOCAL / 'tools/renode-1.17.1-windows/renode_1.17.1-portable/renode.exe'

sys.path.insert(0, str(REC_DIR))
import flashimage as fi  # noqa: E402

SLOT, SLOT_SIZE = 0x40000, 0xA0000
AP_ENTRY = 0x10190010
BOOTMODE_OTA = 0x800000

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
    struct.pack_into('<I', rec, 0, 0x2BA80)
    rec[0x13C:0x143] = b'RayNeo\0'
    rec[0x238:0x23E] = bytes.fromhex('0100004e5202')
    rec[0x240:0x246] = bytes.fromhex('0100004e52f2')
    rec[0x254:0x25B] = b'RayNeo\0'
    struct.pack_into('<II', rec, 0x12C, 0x264, zlib.crc32(rec[0x134:0x398]))
    struct.pack_into('<I', rec, 0x800, 0x2BA80)
    struct.pack_into('<I', rec, 0x804, zlib.crc32(rec[0x808:0xAC8]))
    return bytes(rec)


def find_nor_calibration_pattern(recovery: bytes) -> bytes:
    needle = bytes.fromhex('f0f0f0f0a5a5a5a5')
    pos = recovery.find(needle)
    if pos < 0:
        raise ValueError('NOR calibration table not found in 1.0.8.13 nuttx_ota.bin')
    return recovery[pos:pos + 48]


def entry_point(image: bytes):
    literal = 0x14 + 4 * image[16]
    target, stack = struct.unpack_from('<II', image, literal)
    if image[:4] != fi.MAGIC or target != 0x10040015:
        raise ValueError(f'unexpected recovery header: magic={image[:4].hex()} target={target:#x}')
    return 0x10040010, stack


def build_initial_10813_flash(state_dir: Path, orange_ap: bytes):
    """Build initial 1.0.8.13 NOR/BTH/NAND state with stock 1.0.8.13 installed & backed up,
    and RayNeoOrange AP-only OTA staged in /mnt/nand_data/ota."""
    state_dir.mkdir(parents=True, exist_ok=True)
    recovery = (STOCK_813 / 'nuttx_ota.bin').read_bytes()
    stock_ap = (STOCK_813 / 'nuttx_ap.bin').read_bytes()
    stock_apc1 = (STOCK_813 / 'nuttx_apc1.bin').read_bytes()
    stock_bth = (STOCK_813 / 'nuttx_bth.bin').read_bytes()
    factory = virtual_factory()

    nor = bytearray(b'\xff') * fi.NOR_SIZE
    bth = bytearray(b'\xff') * fi.BTH_SIZE

    # Install stock 1.0.8.13 AP (@ 0x190000) and APC1 (@ 0xDE0000!)
    nor[0x190000:0x190000 + len(stock_ap)] = stock_ap
    nor[0x190000:0x190004] = fi.MAGIC
    nor[0xDE0000:0xDE0000 + len(stock_apc1)] = stock_apc1
    nor[0xDE0000:0xDE0004] = fi.MAGIC

    # Install stock 1.0.8.13 BTH (@ 0x28000000) + calibration table
    bth[0:len(stock_bth)] = stock_bth
    bth[0:4] = fi.MAGIC
    cal = find_nor_calibration_pattern(recovery)
    bth[fi.CALIBRATION_BTH:fi.CALIBRATION_BTH + len(cal)] = cal

    # Install real 1.0.8.13 Recovery in both BOOT2 slots (0x40000 & 0xE0000)
    for slot in (0x40000, 0xE0000):
        nor[slot:slot + len(recovery)] = recovery

    # Virtual factory identity
    nor[0xFFC000:0xFFE000] = factory
    nor[0xFFE000:0x1000000] = factory

    # Build NAND: /mnt/nand_ota holds stock 1.0.8.13 AP backup; /mnt/nand_data/ota stages RayNeoOrange AP-only!
    pages = {}
    fi.write_files(pages, 'nand_ota', fi.ap_package(stock_ap), fresh=True)
    staged = {f'ota/{k}': v for k, v in fi.ap_package(orange_ap).items()}
    fi.write_files(pages, 'nand_data', staged, fresh=True)

    (state_dir / 'nor.bin').write_bytes(nor)
    (state_dir / 'bth-nor.bin').write_bytes(bth)
    fi.save_nand(state_dir / 'nand.dat', pages)
    return hashlib.sha256(fi.MAGIC + stock_ap[4:]).hexdigest(), len(stock_ap)


def run_boot(state_dir: Path, out_dir: Path, *, bootmode=0, milliseconds=40000, sram=None):
    if out_dir.exists():
        shutil.rmtree(out_dir)
    out_dir.mkdir(parents=True)

    nor_file = (state_dir / 'nor.bin').resolve()
    bth_file = (state_dir / 'bth-nor.bin').resolve()
    nand_file = (state_dir / 'nand.dat').resolve()
    nor = nor_file.read_bytes()
    entry, stack = entry_point(nor[SLOT:SLOT + SLOT_SIZE])

    shutil.copyfile(MODEL / 'best1700-recovery.repl', out_dir / 'board.repl')
    models = sorted(MODEL.glob('*.cs'), key=lambda p: (p.name != 'BoardPower.cs', p.name))
    lines = []
    for m in models:
        shutil.copyfile(m, out_dir / m.name)
        lines.append(f'include @{m.name}')
    (out_dir / 'loop.py').write_text(LOOP_PY, encoding='utf-8')
    lines += [
        'include @loop.py',
        'mach create "glasses"',
        'machine LoadPlatformDescription @board.repl',
        'machine SetSerialExecution true',
        'emulation SetGlobalQuantum "0.001"',
        'cpu PerformanceInMips 24',
        'apc1 PerformanceInMips 3',
        'bth PerformanceInMips 3',
        f'sysbus LoadBinary @{nor_file} 0x30000000',
        f'sysbus LoadBinary @{bth_file} 0x28000000',
        f'nandControl LoadState @{nand_file}',
    ]
    if sram:
        lines.append(f'sysbus LoadBinary @{Path(sram).resolve()} 0x21100000')
    if bootmode:
        lines.append(f'sysbus WriteDoubleWord 0x40080038 {bootmode:#x}')
    lines += [
        f'cpu SP {stack:#x}',
        f'cpu PC {entry | 1:#x}',
        'uart_to_file',
        f'cpu AddHook {AP_ENTRY:#x} "machine[\'sysbus.norControl\'].Note(\'AP entered\'); cpu.RemoveHooksAt({AP_ENTRY})"',
        f'run_boot {milliseconds} 20',
    ]
    (out_dir / 'boot.resc').write_text('\n'.join(lines) + '\n', encoding='utf-8')

    t0 = time.time()
    env = dict(os.environ, RAYNEO_RUN=str(out_dir), TEMP=str(LOCAL / 'tmp'), TMP=str(LOCAL / 'tmp'))
    with (out_dir / 'renode.log').open('w', encoding='utf-8') as log:
        proc = subprocess.run(
            [str(RENODE), '--disable-gui', '--console', '--plain', '-e', 'include @boot.resc; quit'],
            cwd=out_dir, env=env, stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, timeout=300
        )
    if proc.returncode != 0 or not (out_dir / 'end.txt').is_file():
        raise RuntimeError(f'Renode failed (rc={proc.returncode}), check {out_dir / "renode.log"}')

    reason, elapsed, pc, insns, mode, ops = (out_dir / 'end.txt').read_text().split('|')
    after_nor = (out_dir / 'out/nor.bin').read_bytes()
    report = {
        'end': reason or 'time-limit',
        'ms': int(elapsed),
        'pc': pc,
        'instructions': int(insns),
        'bootmode_out': mode,
        'flash_ops': int(ops),
        'before': fi.validation(nor),
        'after': fi.validation(after_nor),
        'host_s': round(time.time() - t0, 1),
    }
    return report, after_nor


def main():
    work = LOCAL / 'runs/verify-recovery-10813'
    if work.exists():
        shutil.rmtree(work)
    orange_ap = (ORANGE_SIM / 'nuttx_ap.bin').read_bytes()
    orange_expected_sha = hashlib.sha256(fi.MAGIC + orange_ap[4:]).hexdigest()

    print('=== [Setup] Building simulated Strix OS 1.0.8.13 NOR + BTH + NAND state ===')
    stock_sha, stock_len = build_initial_10813_flash(work / 'state0', orange_ap)
    print(f'Stock 1.0.8.13 AP: {stock_len} B (sha256={stock_sha[:16]}...)')
    print(f'RayNeoOrange AP  : {len(orange_ap)} B (sha256={orange_expected_sha[:16]}...)')

    print('\n=== [Boot 1] Real 1.0.8.13 Recovery installing RayNeoOrange AP-only OTA ===')
    r1, nor1 = run_boot(work / 'state0', work / 'boot1-install', bootmode=BOOTMODE_OTA, milliseconds=40000)
    print('Boot 1 report:', json.dumps(r1))
    print('Boot 1 UART tail:\n' + '\n'.join((work / 'boot1-install/uart0.log').read_text(errors='replace').splitlines()[-15:]))
    installed_sha = hashlib.sha256(nor1[0x190000:0x190000 + len(orange_ap)]).hexdigest()
    print(f'Installed AP sha match RayNeoOrange? {installed_sha == orange_expected_sha} ({installed_sha[:16]})')
    assert installed_sha == orange_expected_sha, '1.0.8.13 Recovery did not install RayNeoOrange AP!'
    assert r1['after']['state'] == 'PEND', f"Expected OTAV state PEND after install, got {r1['after']}"

    print('\n=== [Boot 2] Real 1.0.8.13 BOOT2 launching RayNeoOrange as OTAV/PEND Trial ===')
    r2, nor2 = run_boot(work / 'boot1-install/out', work / 'boot2-trial', bootmode=0, milliseconds=3000)
    print('Boot 2 report:', json.dumps(r2))
    u2 = (work / 'boot2-trial/uart0.log').read_text(errors='replace')
    print('Boot 2 UART:\n' + u2)
    assert '[BOOT] RayNeoOrange OS' in u2, 'RayNeoOrange did not boot behind 1.0.8.13 BOOT2!'
    assert 'layout=venus-ota6-1.0.8.13' in u2, 'Did not detect 1.0.8.13 NOR layout!'
    assert '[BOOT] analog: stock applied' in u2, 'analog_boot did not apply 1250mV stock step behind real BOOT2!'
    assert '[DISP] first stereo frame scanned out' in u2, 'Display did not scan out behind 1.0.8.13 BOOT2!'
    assert r2['after']['state'] == 'PEND' and r2['after']['attempts'] == '00000001', f"Unexpected OTAV after trial: {r2['after']}"

    print('\n=== [Boot 3] Simulated Reset -> Real 1.0.8.13 Recovery Automatic Rollback! ===')
    r3, nor3 = run_boot(work / 'boot2-trial/out', work / 'boot3-rollback', bootmode=0, milliseconds=45000,
                        sram=work / 'boot2-trial/out/sram.bin')
    print('Boot 3 report:', json.dumps(r3))
    print('Boot 3 UART tail:\n' + '\n'.join((work / 'boot3-rollback/uart0.log').read_text(errors='replace').splitlines()[-15:]))
    restored_sha = hashlib.sha256(nor3[0x190000:0x190000 + stock_len]).hexdigest()
    print(f'Restored AP sha256 matches original stock 1.0.8.13 byte-for-byte? {restored_sha == stock_sha} ({restored_sha[:16]})')
    assert restored_sha == stock_sha, 'Rollback did NOT restore stock 1.0.8.13 AP byte-for-byte!'
    assert r3['after']['state'] == 'idle', f"Expected OTAV state idle after rollback, got {r3['after']}"
    print('\nALL 3 BOOTS PASSED 100% — REAL 1.0.8.13 INSTALL -> TRIAL -> AUTOMATIC ROLLBACK VERIFIED!')


if __name__ == '__main__':
    main()
