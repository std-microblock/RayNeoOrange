#!/usr/bin/env python3
"""Generate unified GitHub Release manifest.json for RayNeoOrange Companion App OTA."""

import argparse
from datetime import datetime, timezone
import hashlib
import json
from pathlib import Path


def sha256_file(path: Path) -> str:
    h = hashlib.sha256()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def md5_file(path: Path) -> str:
    h = hashlib.md5()
    with path.open("rb") as f:
        for chunk in iter(lambda: f.read(65536), b""):
            h.update(chunk)
    return h.hexdigest()


def main() -> None:
    parser = argparse.ArgumentParser(description="Generate RayNeoOrange release manifest.json")
    parser.add_argument("--repo", default="std-microblock/RayNeoOrange", help="GitHub owner/repo")
    parser.add_argument("--tag", required=True, help="Release tag, e.g. v0.1.0")
    parser.add_argument("--changelog", default="", help="Short release changelog")
    parser.add_argument("--min-mux-version", type=int, default=1)
    parser.add_argument("--fast-payload", type=Path, help="Path to orange-payload.bin")
    parser.add_argument("--fast-json", type=Path, help="Path to orange-payload.json")
    parser.add_argument("--dual-ap", type=Path, help="Path to nuttx_ap.bin")
    parser.add_argument("--dual-info", type=Path, help="Path to OtaFileInfo.json")
    parser.add_argument(
        "--inherit-dual-from-url",
        default="",
        help="Optional existing manifest.json URL to inherit dualBundle from when --dual-ap is omitted",
    )
    parser.add_argument("--companion-apk", type=Path, help="Path to RayNeoOrange-companion.apk")
    parser.add_argument("--out", type=Path, required=True, help="Output manifest.json path")
    args = parser.parse_args()

    tag = args.tag.strip()
    version = tag.lstrip("vV")
    base_url = f"https://github.com/{args.repo}/releases/download/{tag}"

    manifest: dict = {
        "version": version,
        "tag": tag,
        "publishedAt": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
        "changelog": args.changelog,
        "minMuxVersion": args.min_mux_version,
    }

    if args.fast_payload and args.fast_payload.exists():
        fp = args.fast_payload
        meta = json.loads(args.fast_json.read_text(encoding="utf-8")) if (args.fast_json and args.fast_json.exists()) else {}
        crc_hex = meta.get("crc32Hex")
        manifest["fastPayload"] = {
            "fileName": fp.name,
            "url": f"{base_url}/{fp.name}",
            "size": fp.stat().st_size,
            "crc32": f"0x{crc_hex}" if crc_hex else meta.get("crc32"),
            "sha256": meta.get("sha256") or sha256_file(fp),
        }

    if args.dual_ap and args.dual_ap.exists():
        ap = args.dual_ap
        dual_obj: dict = {
            "fileName": ap.name,
            "url": f"{base_url}/{ap.name}",
            "size": ap.stat().st_size,
            "md5": md5_file(ap),
        }
        if args.dual_info and args.dual_info.exists():
            dual_obj["otaInfoUrl"] = f"{base_url}/{args.dual_info.name}"
            dual_obj["otaInfo"] = json.loads(args.dual_info.read_text(encoding="utf-8"))
        manifest["dualBundle"] = dual_obj
    elif args.inherit_dual_from_url:
        import urllib.request
        try:
            with urllib.request.urlopen(args.inherit_dual_from_url, timeout=15) as resp:
                prev = json.loads(resp.read().decode("utf-8"))
                if isinstance(prev.get("dualBundle"), dict):
                    manifest["dualBundle"] = prev["dualBundle"]
        except Exception as exc:
            print(f"Warning: could not inherit dualBundle from {args.inherit_dual_from_url}: {exc}")

    if args.companion_apk and args.companion_apk.exists():
        apk = args.companion_apk
        manifest["companionApk"] = {
            "fileName": apk.name,
            "url": f"{base_url}/{apk.name}",
            "size": apk.stat().st_size,
            "sha256": sha256_file(apk),
        }

    args.out.parent.mkdir(parents=True, exist_ok=True)
    args.out.write_text(json.dumps(manifest, ensure_ascii=False, indent=2) + "\n", encoding="utf-8")
    print(f"Wrote {args.out} ({args.out.stat().st_size} B)")


if __name__ == "__main__":
    main()
