<div align="center">

# RayNeoOrange

面向 **RayNeo X3（雷鸟 X3）** 智能眼镜的裸机 Rust 第三方操作系统与 Android 伴侣应用。

[![Latest Release](https://img.shields.io/github/v/release/std-microblock/RayNeoOrange?label=Release&color=10b981)](https://github.com/std-microblock/RayNeoOrange/releases/latest)
[![License: MIT](https://img.shields.io/badge/License-MIT-0ea5e9.svg)](LICENSE)
[![Firmware: Rust no_std](https://img.shields.io/badge/Firmware-Rust%20no__std-f97316.svg)](firmware/Cargo.toml)
[![Companion: Android Jetpack Compose](https://img.shields.io/badge/Companion-Android%2012%2B-3ddc84.svg)](companion-app/app/build.gradle.kts)

**简体中文** · [English](README.en.md)

[核心特性](#核心特性) · [界面预览](#界面预览) · [快速开始](#快速开始) · [Release 产物](#release-产物) · [源码构建](#源码构建) · [免责声明](#免责声明)

<img src="./docs/screenshots/hero-waveguide.png" alt="RayNeoOrange Waveguide UI" width="880" />

</div>

---

**RayNeoOrange** 是一套专为 **RayNeo X3（BES1700 / Cortex-M55 + 双目单绿 MicroLED 光波导）** 打造的轻量级开源固件与 Android 伴侣 App。

固件通过 `OrangeBootMux` 与原厂 Strix OS 1.0.8.13 安全共存（支持双系统防变砖回退与 5 秒级 BLE Fast OTA 热更新）；伴侣 App 提供开箱引导（OOBE）、GitHub 直拉更新、高德 3D 导航、歌词同步、Legado 同步阅读、消息通知与贴耳流转等完整体验。

## 核心特性

- **裸机 Rust 60fps 光波导引擎**：基于 `no_std` + Embassy 异步运行时与硬件 2.5D GPU 加速，支持双目视差、SPI NAND 中文字库流式渲染与头动防抖/虚拟屏交互。
- **双系统防变砖 + 5 秒级 Fast OTA**：`OrangeBootMux` 与原厂 Strix OS 1.0.8.13 共存，内置看门狗/低电回退保护；刷入双系统后可通过 BLE 秒级热更 `orange-payload.bin`。
- **内置 5 大核心应用**：
  - **Hub 桌面 & Glance**：时间、导航状态、快捷面板与硬件敲击/抬手唤醒。
  - **3D AR 导航**：对接高德实时导航，双目 3D 路线与路口视图。
  - **动态歌词**：支持居中 / 居左 / 极简单句模式与 60fps 扫光进度。
  - **Legado 同步阅读**：支持俯仰头控翻页与流畅中文排版。
  - **系统设置 & 通知气泡**：亮度、唤醒角度、敲击灵敏度与 16×16 真实应用图标通知。
- **Android 伴侣 App（内置 OOBE + GitHub OTA）**：首次启动自动识别原厂/已刷状态，一键拉取 GitHub Release 并校验刷机。

## 界面预览

### 眼镜端光波导 UI（`orange-desktop-sim` 实机同源渲染）

| 桌面中心（Hub） | 3D AR 导航 |
| :---: | :---: |
| <img src="./docs/screenshots/glasses-hub.png" width="420" /> | <img src="./docs/screenshots/glasses-nav-3d.png" width="420" /> |

| 动态歌词 | Legado 同步阅读 |
| :---: | :---: |
| <img src="./docs/screenshots/glasses-music.png" width="420" /> | <img src="./docs/screenshots/glasses-reader.png" width="420" /> |

| 系统设置 | 通知气泡 |
| :---: | :---: |
| <img src="./docs/screenshots/glasses-settings.png" width="420" /> | <img src="./docs/screenshots/glasses-toast.png" width="420" /> |

### Android 伴侣 App

<div align="center">
<img src="./docs/screenshots/app-glasses.png" alt="RayNeoOrange Companion App" width="280" />
</div>

## 快速开始

1. 前往 [Releases](https://github.com/std-microblock/RayNeoOrange/releases/latest) 下载并安装 `RayNeoOrange-companion.apk`（需 Android 12 / API 31 及以上）。
2. 打开 App，跟随首次启动引导（OOBE）授予蓝牙/通知权限并连接 RayNeo X3。
3. App 会自动识别眼镜当前系统：
   - **原厂 Strix OS 1.0.8.13**：确认电量 ≥ 50% 后，一键下载并刷入双系统包。
   - **已刷 RayNeoOrange**：自动检测最新版本，通过 BLE Fast OTA 秒级更新。

## Release 产物

每个 GitHub Release 均包含以下文件（App 通过 `manifest.json` 自动拉取并校验）：

| 文件名 | 用途 | 适用对象 |
| --- | --- | --- |
| `RayNeoOrange-companion.apk` | Android 伴侣 App（已签名 Release 包） | 所有用户 |
| `orange-payload.bin` + `orange-payload.json` | 裸机 Rust 固件增量热更包（BLE Fast OTA） | 已刷双系统的用户 |
| `nuttx_ap.bin` + `OtaFileInfo.json` | 双系统首刷完整包（Strix 1.0.8.13 + OrangeBootMux + RayNeoOrange） | 原厂 Strix OS 1.0.8.13 用户 |
| `manifest.json` | 统一版本清单（含版本号、校验和与下载链接） | 伴侣 App 自动更新 |

## 仓库结构

```text
RayNeoOrange/
├── firmware/          # 裸机 Rust 固件 Workspace（OrangeBootMux + OS + 桌面模拟器 + 打包工具）
├── companion-app/     # Android 伴侣 App（Kotlin + Jetpack Compose）
├── scripts/           # 本地构建与调试脚本
└── docs/screenshots/  # 眼镜端与 App 端界面截图
```

## 源码构建

### 1. 运行桌面模拟器（无需实机）

```bash
cd firmware
# 导出 15 张光波导 UI 渲染图
cargo run --release -p orange-desktop-sim --target x86_64-pc-windows-msvc -- --out-dir sim_frames --scale 2

# 启动 60fps 浏览器交互模拟器（http://127.0.0.1:8765）
cargo run --release -p orange-desktop-sim --target x86_64-pc-windows-msvc -- --serve 8765
```

### 2. 编译眼镜端 Rust 固件

```bash
cd firmware
rustup target add thumbv8m.main-none-eabihf

# 编译主固件（Fast OTA / 双系统槽位）
cargo build --release -p orange-firmware --target thumbv8m.main-none-eabihf

# 编译双系统引导器 OrangeBootMux
cargo build --release --manifest-path crates/orange-mux/Cargo.toml --target thumbv8m.main-none-eabihf
```

### 3. 编译 Android 伴侣 App

```bash
cd companion-app
./gradlew assembleDebug
# Release 包（需配置 keystore.properties 或 CI 环境变量）
./gradlew assembleRelease
```

## 免责声明

- 本项目为社区开源实验项目，与雷鸟创新（RayNeo）官方无任何隶属关系。
- 刷写第三方固件存在一定风险，虽然 `OrangeBootMux` 与 `SafeOtaValidator` 已内置多重校验、电量检查与自动回退保护，但请在刷机前确保电量充足并自行承担相关风险。
- 本项目不包含任何原厂专有二进制文件；如需本地重新打包双系统完整镜像，请自行提取原厂 `strix-1.0.8.13` 固件。
