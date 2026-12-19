#!/usr/bin/env python3
"""Pack a compiled RayNeoOrange ELF binary into a BES1700 v5 AP image + OtaFileInfo.json."""

import argparse
import hashlib
import json
from pathlib import Path
import shutil
import struct
import subprocess
import sys


BES_AP_UNCACHED_BASE = 0x30190000
BES_FOOTER_MAGIC = 0xBE57341D


def find_objcopy() -> str:
    for candidate in ('llvm-objcopy', 'rust-objcopy', 'arm-none-eabi-objcopy'):
        found = shutil.which(candidate)
        if found:
            return found
    raise FileNotFoundError('No objcopy tool found (install llvm-objcopy or llvm-tools)')


def pack(elf: Path, out_dir: Path) -> Path:
    out_dir.mkdir(parents=True, exist_ok=True)
    raw_bin = out_dir / 'nuttx_ap.raw.bin'
    objcopy = find_objcopy()
    subprocess.run([objcopy, '-O', 'binary', str(elf), str(raw_bin)], check=True)

    data = bytearray(raw_bin.read_bytes())
    raw_bin.unlink()

    if len(data) < 128:
        raise ValueError(f'Binary too small ({len(data)} bytes)')

    # Align to 16 bytes before appending BES v5 footer
    pad = (-len(data)) & 15
    if pad:
        data.extend(b'\xff' * pad)

    # Ensure word 0 is 0xFFFFFFFF in the OTA file (Renode / OTA installer commits 0xBE57EC1C)
    struct.pack_into('<I', data, 0, 0xFFFFFFFF)

    # Append 8-byte BES footer: (0xBE57341D, 0x30190000)
    data.extend(struct.pack('<II', BES_FOOTER_MAGIC, BES_AP_UNCACHED_BASE))

    # Sanity-check header matches RayNeo-emulator/scripts/boot-ap.py expectations
    if data[4:8] != b'\x00\x00\x05\x00' or data[17:20] != b'\x48\x00\x47':
        raise ValueError('Invalid BES v5 startup header / trampoline at +0x04..+0x14')
    info_off = struct.unpack_from('<I', data, 12)[0] - BES_AP_UNCACHED_BASE
    if not 0 <= info_off < len(data) - 8 or b'CHIP=best1700' not in data[info_off:-8]:
        raise ValueError(f'Missing CHIP=best1700 in build_info at offset {info_off:#x}')

    ap_path = out_dir / 'nuttx_ap.bin'
    ap_path.write_bytes(data)

    manifest = [{
        'Name': 'nuttx_ap.bin',
        'Size': len(data),
        'Md5': hashlib.md5(data).hexdigest(),
        'BurnMode': 1,
        'BurnAddr': '0',
    }]
    (out_dir / 'OtaFileInfo.json').write_text(json.dumps(manifest, indent=2) + '\n', encoding='utf-8')
    print(f'Packed {ap_path} ({len(data)} bytes, md5={manifest[0]["Md5"]})')
    return ap_path


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('elf', type=Path, help='input compiled ELF binary')
    parser.add_argument('out_dir', type=Path, help='output sim-image directory')
    args = parser.parse_args()
    pack(args.elf, args.out_dir)


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        sys.exit(f'pack_image error: {exc}')
