#!/usr/bin/env python3
"""Extract the verified 625,364-byte BEST1700 BT radio core binary from local stock 1.0.4.12 AP."""

import argparse
import hashlib
from pathlib import Path
import sys

OFFSET = 0x86DC00
LENGTH = 0x98AD4  # 625,364 bytes
EXPECTED_SHA256 = '0060cc360b04577e8f5ce8f5d54fabde6103a6fef5a1a052260097920165a0c6'


def extract(stock_ap: Path, out_bin: Path) -> None:
    data = stock_ap.read_bytes()
    if len(data) < OFFSET + LENGTH:
        raise ValueError(f'{stock_ap} too short ({len(data)} bytes)')
    blob = data[OFFSET : OFFSET + LENGTH]
    digest = hashlib.sha256(blob).hexdigest()
    if digest != EXPECTED_SHA256:
        raise ValueError(f'BT radio SHA-256 mismatch: got {digest}, expected {EXPECTED_SHA256}')
    out_bin.parent.mkdir(parents=True, exist_ok=True)
    out_bin.write_bytes(blob)
    print(f'Extracted BT radio blob ({len(blob)} bytes, sha256={digest[:16]}...) -> {out_bin}')


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument(
        '--stock-ap',
        type=Path,
        default=Path(r'd:\RayNeoOrange\emulator\.local\firmware\strix-1.0.4.12\nuttx_ap.bin'),
    )
    parser.add_argument(
        '--out',
        type=Path,
        default=Path(r'd:\RayNeoOrange\RayNeoOrange\target\bt_radio.bin'),
    )
    args = parser.parse_args()
    extract(args.stock_ap, args.out)


if __name__ == '__main__':
    try:
        main()
    except Exception as exc:
        sys.exit(f'extract_bt_radio error: {exc}')
