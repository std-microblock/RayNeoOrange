<div align="center">

# RayNeoOrange

Bare-metal Rust custom OS & Android companion app for **RayNeo X3** smart glasses.

[![Latest Release](https://img.shields.io/github/v/release/std-microblock/RayNeoOrange?label=Release&color=10b981)](https://github.com/std-microblock/RayNeoOrange/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-0ea5e9.svg)](LICENSE)
[![Firmware: Rust no_std](https://img.shields.io/badge/Firmware-Rust%20no__std-f97316.svg)](firmware/Cargo.toml)
[![Companion: Android Jetpack Compose](https://img.shields.io/badge/Companion-Android%2012%2B-3ddc84.svg)](companion-app/app/build.gradle.kts)

[简体中文](README.md) · **English**

[Features](#features) · [Screenshots](#screenshots) · [Quick Start](#quick-start) · [Release Artifacts](#release-artifacts) · [Build from Source](#build-from-source) · [Disclaimer](#disclaimer)

<img src="./docs/screenshots/hero-waveguide.png" alt="RayNeoOrange Waveguide UI" width="880" />

</div>

---

**RayNeoOrange** is an open-source bare-metal Rust firmware and Android companion app built for **RayNeo X3** (BES1700 / Cortex-M55 with binocular monochrome green MicroLED waveguides).

It coexists safely with stock Strix OS 1.0.8.13 via `OrangeBootMux` (fail-safe fallback + 5-second BLE Fast OTA), paired with a Jetpack Compose companion app featuring OOBE onboarding, GitHub OTA updates, 3D AR navigation, synced lyrics, Legado e-reader sync, rich notifications, and ear-touch handoff.

## Features

- **60fps Bare-Metal Rust Waveguide UI**: Built on `no_std` + Embassy async runtime with hardware 2.5D GPU acceleration, binocular stereo parallax, streaming SPI NAND CJK fonts, and IMU head-stabilized virtual screens.
- **Fail-Safe Dual-Boot & 5-Second BLE Fast OTA**: `OrangeBootMux` runs alongside stock Strix OS 1.0.8.13 with watchdog/low-battery fallback; subsequent updates flash `orange-payload.bin` over BLE in seconds.
- **5 Built-in Glasses Apps**: Hub & Glance, 3D AR Navigation (Amap), Dynamic Lyrics, Legado E-Reader with head-pitch scrolling, and Settings + 16×16 app-icon notifications.
- **Android Companion App with OOBE & GitHub OTA**: Automatically detects stock Strix OS vs. RayNeoOrange on first launch, downloads verified artifacts from GitHub Releases, and flashes seamlessly.

## Screenshots

| Hub | 3D AR Navigation |
| :---: | :---: |
| <img src="./docs/screenshots/glasses-hub.png" width="420" /> | <img src="./docs/screenshots/glasses-nav-3d.png" width="420" /> |

| Dynamic Lyrics | Legado Reader |
| :---: | :---: |
| <img src="./docs/screenshots/glasses-music.png" width="420" /> | <img src="./docs/screenshots/glasses-reader.png" width="420" /> |

<div align="center">
<img src="./docs/screenshots/app-glasses.png" alt="RayNeoOrange Companion App" width="280" />
</div>

## Quick Start

1. Download and install `RayNeoOrange-companion.apk` from [Releases](https://github.com/std-microblock/RayNeoOrange/releases/latest) (Android 12 / API 31+).
2. Complete the first-run OOBE wizard to grant Bluetooth/Notification permissions and pair your RayNeo X3.
3. The app automatically detects your glasses firmware and guides you through either a one-tap Dual-Boot install (from stock Strix OS 1.0.8.13, requires battery ≥ 50%) or a 5-second BLE Fast OTA update.

## Release Artifacts

| Artifact | Purpose | Target Users |
| --- | --- | --- |
| `RayNeoOrange-companion.apk` | Signed Android companion app | All users |
| `orange-payload.bin` + `orange-payload.json` | Fast BLE OTA Rust firmware payload | Existing RayNeoOrange users |
| `nuttx_ap.bin` + `OtaFileInfo.json` | Dual-boot bundle (Strix 1.0.8.13 + OrangeBootMux + RayNeoOrange) | Stock Strix OS 1.0.8.13 users |
| `manifest.json` | Unified release manifest with checksums & URLs | Companion App auto-updater |

## Build from Source

```bash
# Desktop waveguide simulator (no hardware required)
cd firmware
cargo run --release -p orange-desktop-sim --target x86_64-pc-windows-msvc -- --serve 8765

# Glasses firmware
rustup target add thumbv8m.main-none-eabihf
cargo build --release -p orange-firmware --target thumbv8m.main-none-eabihf
cargo build --release --manifest-path crates/orange-mux/Cargo.toml --target thumbv8m.main-none-eabihf

# Android companion app
cd ../companion-app
./gradlew assembleDebug
```

## Disclaimer

- This is an independent open-source project and is not affiliated with RayNeo.
- Flashing custom firmware carries inherent risk. Although `OrangeBootMux` and `SafeOtaValidator` include multiple integrity, battery, and fallback protections, proceed at your own risk.
- No proprietary stock firmware binaries are committed to this repository.
