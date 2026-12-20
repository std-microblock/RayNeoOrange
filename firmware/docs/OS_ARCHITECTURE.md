# RayNeoOrange OS — Architecture & Operations Guide

> Bare-metal Rust (`no_std`, Embassy async) AR smart-glasses operating system for **RayNeo iO / BEST1700** (Cortex-M55 + Vivante `GC265` 2.5D GPU + dual `IV654DSF` `540×220` emerald waveguides), paired with the **Android Companion (`com.rayneoorange.os`)**.

---

## 1. System Overview & Design Philosophy

- **Monochrome Emerald Waveguide Minimalism**: Native `540×220` per-eye (`1080×220` stereo) `Gray4` rendering engineered for additive green micro-LED waveguides—pure black (`0x00`) is optically transparent, so every unused pixel stays dark to preserve real-world see-through clarity and minimize LED current.
- **De-Cardified Spatial UI**: No heavy bordered cards or opaque panels. Visual hierarchy relies on floating vector glyphs (`orange-icons`), crisp TrueType CJK typography (`orange-font`), subtle luminance gradients, and binocular stereo depth planes (`depth::SURFACE`, `ELEVATED`, `HOVER`, `CURSOR`).
- **Nonlinear Spring Physics Everywhere**: All transitions (`SpatialZoom`, `Glance` split-slide, `QuickPanel`, `ToastOverlay`, `LongPressCharge` rebound, hover lift, lyric sweep) run on damped springs (`Spring1D`/`Spring2D`, `SpringPreset::Snappy`) and nonlinear easings (`EaseOutExpo`, `EaseOutCubic`) via `orange-anim`.
- **Zero-Redraw Power-Gating**: `DirtyTracker` hashes full OS + active-app visual state with 64-bit FNV-1a (`StateHasher`). Once animations settle and `continuous_render == false`, `display_ui_task` executes `gpu.sleep()` and `display.end_streaming()`, releasing refcounted `PLL1` (`CMU +0x0E8`) and gating GC265 + QSPI clocks to **zero redraws**. In `PowerState::Off`, `display.power_off()` cuts panel rails (`0x2B -> 1.8V -> 1.2V`) and blocks on `OS_EVENT_CH.receive()` with zero timer wakeups, while `imu_task` drops from `200 Hz` (active) -> `40 Hz` (asleep with pitch-wake) -> `20 Hz` (folded/wake-off).
- **Phone-as-Hub Ear-Touch Handoff**: Compute-heavy services (Amap 3D navigation, QQ Music lyrics, TXT bookshelf, notifications) live on the phone; bringing the phone to the ear transfers the active task to the glasses over BLE `0xB81D` and locks the phone screen (`input keyevent 223`).

```text
+--------------------------------------------------+         BLE 0xB81D (ATT MTU 247, RNLink CRC-16)
|  Android Companion (com.rayneoorange.os)         |<=================================================>+
|  - ArtSeek v0.1.2 (Root NDJSON) : Amap / QQMusic |   0x0F System | 0x15 Notify | 0xF1 App | 0xF3 OTA |
|  - EarTouchFusion (4-Gate) + HandoffLifecycle    |                                                   v
|  - Bookshelf + NotificationListener + MiniMirror |   +---------------------------------------------------+
+--------------------------------------------------+   |  BEST1700 Cortex-M55 (orange-firmware, 5 Tasks)   |
                                                       |  watchdog_task · bluetooth_task · imu_task (200Hz)|
  SPI NAND (nand_font LittleFS v2.1) --1,916 KiB/s-->  |  sensors_task (Crown/Hall/Bat/ALS)                |
  18 MiB Uncached AP PSRAM --> A8 GlyphAtlas (DTCM)    |  display_ui_task (OrangeShell + 5 Apps + Dirty)   |
                                                       +--------------------------+------------------------+
                                                                                  | Gc265Backend (12,288-word cmdbuf)
                                                                                  v Left->Right StereoTrack Replay
                                                       +---------------------------------------------------+
                                                       | Vivante GC265 2.5D GPU -> LCDC QSPI -> 2x IV654DSF|
                                                       +---------------------------------------------------+
```

---

## 2. Rust Firmware Workspace Architecture

`Cargo.toml` defines **25 workspace crates**: 17 core firmware crates, 5 independent `crates/apps/orange-app-*` apps, `orange-firmware` (the 5-task Cortex-M55 Embassy binary), `orange-desktop-sim` (host 60 fps simulator), and `orange-mux` (`8 KiB` `1.0.8.13` fail-safe A/B trial mux). The core runtime forms a strict layered architecture (19 logical firmware modules when grouping the 5 apps + `orange-desktop-sim`):

| Layer | Crate | Role & Key Abstractions |
|---|---|---|
| **Silicon & Boot** | `orange-pac` | BEST1700 MMIO bases, IRQ numbers, pins, `MEM`/`PSRAM`/`BOOT_RECORD` maps |
| | `orange-hal` | Non-IRQ-masking `BesI2c` (400 kHz), `UART0` (921600 + RAM ring), GPIO, ISPI, timers, `PLL1`/clock gates |
| | `orange-boot` | BES v5 header, VTOR, `MSPLIM`, 16-region MPU, SP805 WDT, `analog_boot`, `itcm_fast_ota_flash_and_reset`, rollback |
| | `orange-mux` | Standalone `8 KiB` `OrangeBootMux` (`0x10A90000`): one-shot NOR trial latch (`0x30BF0000`) -> Stock `1.0.8.13` fallback |
| **Peripherals** | `orange-bt` | BEST1700 HCI/BTRD radio loader, ATT/GATT `0xB81D` server, RNLink framing, `0x10` Guest Auth, `0xF3` Diag/OTA |
| | `orange-display` | Dual `IV654DSF` + `MAX77713` (`0x70`) bring-up, `0x3D=0x31` safety gate, async LCDC QSPI scanout (NVIC 27) |
| | `orange-gpu` | Vivante `GC265` 2.5D vector/blit/gradient encoder (`12,288`-word cmdbuf), `StereoTrack` replay, `L8->Gray4` packer |
| | `orange-gpu-backend` | `RenderBackend` adapter bridging `orange-ui` + `orange-icons` + `orange-font` to `Gpu25DRecorder` (batched `A8` runs) |
| | `orange-storage` | Read-only NOR/OTAV/Factory audit, SPI NAND driver, `nand_map` `NandBbt`, LittleFS `v2.0/v2.1` + `LfsFileStreamer` |
| | `orange-font` | Zero-heap `no_std` TrueType (`glyf`) rasterizer + 64B-aligned `GlyphAtlas<512,256,256>` `A8` Clock-LRU + ASCII fallback |
| | `orange-imu` | `LSM6DSO`/`ICM42688` driver, `MountMatrix` calibration, `SpatialStabilizer`, `GestureEngine`, `ReaderHeadControl` |
| | `orange-sensors` | `MixoOts` optical crown (`0x74`), button click/double/hold, Hall temple fold, dual fuel gauges, `W1160` ALS, `AW21104` LED |
| **UI & Protocol** | `orange-anim` | `no_std` `Spring1D`/`Spring2D`, easings, `Tween`, `DefaultAnimBank` |
| | `orange-icons` | Normalized `24×24` `no_std` vector icon library for HUD, nav maneuvers, media, status |
| | `orange-protocol` | `#![forbid(unsafe_code)]` little-endian binary codec (`<= 480 B`) for `0x0F`, `0x15`, `0xF1` |
| | `orange-ui` | `RenderBackend`, `StereoPainter`, `DirtyTracker` (`StateHasher`), `ImuPointer`, `HitTable`, spatial widgets |
| | `orange-app-sdk` | `OrangeApp` trait, `AppId`, `AppCapabilities`, `AppInput`, `SystemSnapshot`, `ShellCmd` |
| | `orange-shell` | `PowerState` (`Off`/`Glance`/`Active`), `TransitionDirector`, `QuickPanel`, `ToastOverlay`, `LongPressCharge`, Handoff |
| **5 OS Apps** | `orange-app-hub` | Spatial Hub (`AppId::Hub = 0`): center clock + surrounding vector app ring |
| `crates/apps/*` | `orange-app-nav` | Amap 3D vector & Lite maneuver HUD (`AppId::Nav = 1`) with near-junction banner |
| | `orange-app-reader` | Offline CJK book reader (`AppId::Reader = 2`) with pitch-follow & roll-speed control |
| | `orange-app-music` | QQ Music spring-scrolled char-by-char sweep lyrics & remote controls (`AppId::Music = 3`) |
| | `orange-app-settings` | System settings (`AppId::Settings = 4`): optics, gestures, diagnostics, Stock rollback |
| **Binaries** | `orange-firmware` | Cortex-M55 binary running 5 Embassy tasks: `watchdog_task`, `bluetooth_task`, `display_ui_task`, `imu_task`, `sensors_task` |
| | `orange-desktop-sim` | Host PC software `RenderBackend`, live 60 fps browser simulator (`--serve`), 15-PNG filmstrip dumper |

---

## 3. Complete Interaction & Power Grammar

### Hardware Inputs, Gestures & Power States

| Input / Gesture | Detection Parameters | Behavior Across `Off` / `Glance` / `Active` |
|---|---|---|
| **Hall Temple Fold** | `gpio0` pin 0 (`TempleFolded(true)`) | Highest priority: immediate `sleep_immediate()` hard panel cut; all inputs ignored while folded |
| **Crown Rotate** | `MixoOts` (`I2C0 0x74`) signed detents | `Off`/`Glance` -> wake `Active`; Quick Panel -> step grid focus; App -> `AppInput::CrownRotate` |
| **Crown Short Press** | `gpio0` pin 1 single click | `Off`/`Glance` -> wake `Active`; Quick Panel / `imu_pointer` -> click hovered target; else `CrownPress` |
| **Crown Double-Click** | `gpio0` pin 1 double click | Toggles `3×2` floating **Quick Control Panel** (wakes to `Active` first if `Off`/`Glance`) |
| **Crown Long-Press** | `220 ms` hold delay -> **`0.85 s`** charge ring | `EaseOutCubic` radial gauge + `1.0 -> 0.92` screen shrink (elastic spring rebound on early release); triggers `EndHandoff` (if handoff active) -> `ExitToHub` (if in app) -> `Sleep` (on Hub/Glance) |
| **200 Hz Temple Tap** | `< 45 ms` accel/jerk impulse, `‖gyro‖ < 40 dps`, `320 ms` debounce (`Low 1.05g / Med 0.75g / High 0.52g`) | `Off`/`Glance` -> wake `Active`; Quick Panel / `imu_pointer` -> click hovered widget; else `TempleTap` |
| **Head-Shake Sleep** | Opposing yaw peaks `|gz| >= 115 dps` within `650 ms`, `|gz| > 1.3·|gx|`, `1.2 s` cooldown | **Unconditional sleep** from ANY screen, app, Quick Panel, or Toast; immediately ends active handoff |
| **HeadUp / HeadDown** | Pitch past `±wake_angle_deg` (`12°..32°`, default `19°`), `8°` hysteresis, `|roll| < 20°`, `2.0 s` cooldown | Wakes `Off` -> split-slide **`Glance`** (`-48 px`/`+48 px` `EaseOutExpo`, `4.5 s` idle auto-sleep) |
| **Nod Confirm** | Pitch `gx < -45 dps` then `> +35 dps` within `550 ms` | Dismisses active `ToastOverlay`; else routes to app if `AppCapabilities::allow_nod_confirm` |

### Spatial Pointer, Reader Head Control & Ear-Touch Handoff

- **IMU Radial Dimming Pointer (`ImuPointer`)**: Disabled globally by default; activates on the **Quick Control Panel** (`3×2`: 亮度 `40%/70%/95%`, 焦距 `1.5m/2.5m/5.0m`, 自动亮屏 `抬头/低头/关闭`, 轻打扰, 设置, 立即熄屏) or apps setting `AppCapabilities::imu_pointer`. Uses a hysteretic angular micro-deadzone (`0.28°` wake / `0.06°` track / `300 ms` settle), magnetic pull (`0.48`), an `L8` radial dimming mask (`outer_r = 25 px`, `inner_factor = 0.20`), crisp cursor ring (`r = 7.2 px`, center dot `1.4 px`) on `depth::CURSOR`, and binocular hover parallax lift (`depth::SURFACE -> depth::HOVER`).
- **Reader Pitch-Follow & Roll-Speed Control (`ReaderHeadControl`)**:
  - *Pitch velocity* (relative to neutral zero): deadzone `[-6.0°, +3.0°]` -> `0.0`; pitch down to `-20.0°` -> `+1.0` (`u²` convex scroll); pitch up to `+15.0°` -> `-0.55` (`-0.55·u²` rewind).
  - *Roll auto-scroll multiplier*: deadzone `[-4.0°, +4.0°]` -> `1.0×`; right tilt `+4°..+20°` -> `1.0×..2.6×` (`smoothstep`); left tilt `-4°..-14°` -> `1.0×..0.0×`; pause plateau `[-17.0°, -14.0°]` -> `0.0×`; reverse `-17°..-24°` -> `0.0×..-0.35×`.
- **Ear-Touch Handoff (`EarTouchFusionEngine` + `HandoffLifecycleController`)**:
  - *4-Gate Trigger*: Proximity NEAR (`<= 2.0 cm`) **AND** upright phone-to-ear gravity (`gy > 5.5`, `|gz| < 6.5`) **AND** BLE RSSI EMA `>= threshold` (default `-54 dBm`, rising or `>= threshold + 3 dBm`) **AND** `2500 ms` cooldown -> haptic confirm -> `su -c input keyevent 223` sleeps phone -> sends `0x0F HandoffCmd::Start{Nav|Music|Reader}`.
  - *All 3 Exit Paths*:
    1. **Phone Wake Auto-Pause**: `ACTION_SCREEN_ON` / `USER_PRESENT` after `1200 ms` grace -> phone pauses collectors & sends `HandoffCmd::PauseByPhoneWake` -> glasses sleep (`Off`); companion banner offers `[恢复流转]` or full stop.
    2. **Phone Stop / Target App Exit**: Notification shade 1-tap `"结束流转"` (**2a**), or live Amap/QQ Music exiting foreground for `2` consecutive `2.5 s` polls while screen ON & Root/ArtSeek online (**2b**) -> phone sends `HandoffCmd::StopProjection` -> glasses clear handoff and return to Hub.
    3. **Glasses-Initiated Exit**: `0.85 s` Long-Press (`EndHandoff`), `ShakeSleep`, `CloseApp`, or `TempleFolded` -> glasses emit `0x0F GlassesStatus(handoff_active = false)` -> after `1500 ms` grace, phone stops collectors without echoing `StopProjection`.

---

## 4. Memory, Stack & Hardware Safety Invariants

### DTCM, ITCM & Stack Protection (`link-mux-10813.ld` / `orange-firmware` Release ELF)

| Region | Address Range | Actual / Limit | Key Invariants |
|---|---|---|---|
| **ITCM** | `0x00100000..0x001FFFFF` | `34.2 KiB` / `1 MiB` | Zero-wait-state `analog_boot()` and `itcm_fast_ota_flash_and_reset()` |
| **DTCM `.data + .bss`** | `0x20100500..0x20226960` | `1,177.1 KiB` (`~1.15 MiB`) | `512 KiB` `FAST_OTA_BUF`, `146 KiB` `GlyphAtlas`, stereo `Gray4` FBs, GC265 workspace, `16 KiB` NAND LRU |
| **Free DTCM Headroom** | `0x20226960..0x202D0000` | **`677.7 KiB`** (`~680 KiB`) | Worst-case Embassy task peak stacks `< 27 KiB` (`#[inline(never)] init_os_runtime`, `.bss` `ICON_PATH_SCRATCH`) |
| **MSP Hardware Stack** | `0x202D0000..0x202E0000` | **`64 KiB`** | Protected by Armv8-M `MSPLIM` + linker `ASSERT(__ebss <= _stack_limit)` |
| **Persistent RAM Log** | `0x202E0000..0x202E5FFF` | `24 KiB` | `BootRecord` + `"ORGL"` UART ring buffer; survives warm chip reset & Stock rollback |
| **Uncached AP PSRAM** | `0x3A100000..0x3B5FFFFF` | `18 MiB` font / `21 MiB` | `3 MiB` clear of top `0x3B5F_FC00` probe tail; reversible non-aliasing probe before load |

### Flash Layout, Zero-Brick Fast OTA & Hardware Safety Gates

- **Dual-Payload `1.0.8.13` NOR Map** (8 KiB dual-chip sector-isolated):
  - `0x10190000..0x10A82768`: Intact Stock Strix OS `1.0.8.13` (only `+0x64` points to `OrangeBootMux`).
  - `0x10A90000..0x10A91FFF` (`8 KiB`): `OrangeBootMux` (**never erased**).
  - `0x10A92000..0x10B4FFFF` (`760 KiB`): RayNeoOrange Fast-OTA slot — current `orange-payload.bin` is **`458,584 B` (`447.8 KiB` / `760 KiB`, 58.9%)**.
  - `0x30B50000..0x30BEFFFF` (`640 KiB`): Static `BTRD` BT radio blob (**never erased by Fast OTA**).
  - `0x30BF0000..0x30BF1FFF` (`8 KiB`): One-shot Trial Latch (burned `1 -> 0` by `OrangeBootMux` before entry).
  - `0x30BF2000..0x30BF3FFF` (`8 KiB`): BES v5 footer (**never erased**).
- **100% ITCM Self-Contained Fast OTA (`itcm_fast_ota_flash_and_reset`)**: Validates `'ORNG'` + length + trampoline `0x10A92015` + CRC-32 + SHA-256 in DTCM RAM (`512 KiB` staging, rejects if battery `< 20%`). Executes exclusively in ITCM with zero NOR `.rodata` reads, opens **only** MPU Region 12 (`NOR_CTRL`) while keeping DTCM (Region 5) & `0x30000000` (Region 9) Non-Cacheable, hard-fences erases/writes to `[0x00A92000, 0x00B50000)`, feeds SP805 WDT (`8 s` IRQ / `16 s` reset) per sector and every `32 KiB` during full byte-for-byte + IEEE 802.3 CRC-32 uncached readback, and erases `0x30BF0000` (re-arming `0xFFFF_FFFF`) **only after 100% verification**. Power loss at any step boots cleanly into Stock `1.0.8.13`.
- **Battery, Panel & IRQ Safety**:
  - *Dual-Battery Rollback*: `min(batL, batR) <= 10%` or `min_mv < 3350 mV` across `3` consecutive `500 ms` watchdog beats (`1.5 s` debounce) triggers clean `end_trial_and_rollback()`.
  - *Panel Overcurrent Gate*: `DisplayController::power_on()` programs and **reads back** `IV654DSF` reg `0x3D = 0x31` on both eyes and caps `MAX77713` reg `0x10 = 0x25` (`1850 mV`) before raising pixel supply (`GPIO 0x2B`).
  - *Zero `PRIMASK=1` Bus Blackouts*: `BesI2c` synchronizes with per-bus `AtomicBool` locks (`I2C_LOCKS[5]`) and `UART0` uses non-IRQ-masking `UART_TX_LOCK`, keeping `BT_RX_READY`, `DISPLAY`, `GPU`, `SysTick`, and `WATCHDOG` live across `12–125 ms` I2C waits. 16-region Armv8-M MPU locks both NOR controllers (`0x40190000`, `0x50140000`) RO/XN.

### SPI NAND Font Streaming & GC265 Stereo GPU Pipeline

- **SPI NAND `nand_font` + PSRAM Streaming**: `NandBbt` loads Block 0 `nand_map` (32 rolling `4 KiB` slots, magic `0x4E414E44` v2; identity fallback when blank) and mounts read-only LittleFS `v2.0/v2.1` (`160 × 128 KiB` blocks). `LfsFileStreamer` copies the TTF (`<= 18 MiB`) into uncached PSRAM in a single linear pass (theoretical minimum NAND page reads, zero CTZ rewalks, up to `1,916 KiB/s` with `64 KiB` cooperative yield + WDT feed); falls back to `8 × 2 KiB` (`16 KiB` `.bss`) LRU `NandFontSource`, then built-in ASCII.
- **Subpixel `GlyphAtlas` & Batched `A8` Runs**: `GlyphAtlas<512, 256, 256>` separates `48×48` hero cells and `24×24` body cells with 1 px `0x00` guard bands on all 4 sides for bleed-free `FilterMode::BiLinear` subpixel scaling (`draw_text_scaled`). `Gc265Backend` batches up to `32` `A8GlyphQuad` quads per shared-state `encode_a8_glyph_run_tracked` flush.
- **GC265 Command Buffer & `StereoTrack` Replay**: `12,288`-word (`48 KiB`) 64-bit aligned command buffer eliminates overflow across worst-case triple-overlay scenes. Left eye (`+1.0`) records `StereoTrack` (`1024` word patches + `512` `TileOp`s); Right eye (`-1.0`) patches & replays the Left command buffer in place while overlapped (`embassy_futures::join`) with Left-eye QSPI scanout and 16-pixel dirty-tile `L8 -> Gray4` packing.

---

## 5. BLE `0xB81D` / `orange-protocol` Wire Channels

Transport: BLE GATT Service `0xB81D` (Write `EA8B70D5-2BD3-49AB-9C31-9C38B2C3C4F9`, Notify `7DB3E235-3608-41F3-A03C-955FCBD2EA4B`, ATT MTU `247`), framed with RNLink (`0xAA55` data / `0x55AA` ACK + `LenBE` + `SeqBE` + `Flags` + `Biz` + payload + `CRC-16/XMODEM`). Sessions authenticate via `0x10` OpenRayneo Guest Auth (`cmd 17 -> 24 -> 25` mutual SHA-256). All `orange-protocol` payloads start with version `0x01`, use little-endian fields, and stay `<= 480 B`.

| Channel (`Biz`) | Envelope | Messages & Direction |
|---|---|---|
| **`0x0F` System** | `[0x01, tag]` | `0x01` `ClockSync` (P->G, 10 B) · `0x02` `PhoneState` (P->G, 6 B) · `0x03` `SettingsSync` (Bi-dir, 9 B) · `0x04` `HandoffCmd` (P->G, 3 B: `StartNav/Music/Reader`, `WakeHome`, `PauseByPhoneWake`, `StopProjection`) · `0x05` `GlassesStatus` (G->P, 10 B) |
| **`0x15` Notify** | `[0x01, tag]` | `0x01` `NotificationToast` (P->G, `<= 181 B`, wakes `PowerState::Off` cleanly) · `0x02` `NotificationDismiss` (P->G, 6 B) |
| **`0xF1` App** | `[0x01, app, tag]` | **`0x01` Nav**: `0x01` `NavSummary`, `0x02` `NavVectorFrame` (<=24 route pts, <=20 buildings, <=4 POIs, `<= 468 B`), `0x03` `Stop` · **`0x02` Music**: `0x01` `MusicMeta`, `0x02` `MusicLyricLine` (<=32 syllables), `0x03` `ClearLyrics`, `0x04` `MusicControl` (G->P) · **`0x03` Reader**: `0x01` `BookMeta`, `0x02` `BookTextChunk` (<=360 B UTF-8), `0x03` `ReaderProgress` (G->P), `0x04` `RequestChunk` (G->P) |
| **`0xF3` Diag & Fast OTA** | Protobuf-lite (`kind`, JSON, raw) | `kind=1` LinkReport · `3` BootStatus · `4` RAM Log (`256 B` chunks) · `5` LiveTelemetry · `6` `{"end":1}` Stock Rollback · `10` Fast OTA Begin (`size/crc32/sha256`) · `11` Data (`200 B` chunks, window `8`) · `12` Commit & ITCM Flash |
| **`0x09` OTA Preflight** | Protobuf-lite | `kind=1` `OsVersion` · `2` `BatteryLevel` · `3/4/11` rejected read-only during trial |

---

## 6. Android Companion App (`D:\RayNeoOrange\companion-app\`, `com.rayneoorange.os`)

Jetpack Compose (`minSdk 31`, `targetSdk 35`) foreground hub with **4 tabs**:

1. **眼镜 (`GlassesTab`)**: BLE scan/connect, dual-battery & RSSI hero, **21:9 Waveguide Mini-Mirror** (live emerald preview of Nav/Music/Reader/Paused state), Phone-Wake Auto-Pause banner, quick optics/wake controls.
2. **接力·书架 (`HubTab`)**: **ArtSeek `v0.1.2` Root engine** status & 1-tap Demo streams, **Bookshelf** (local `.txt` import, read-progress sync, `0xF1` chunk server), and **Notification Whitelist** (`0x15` `OrangeNotificationListener` per-app filter chips + test toast).
3. **手感 (`TuningTab`)**: Instant `0x0F SettingsSync` tuning (Parallax `0–160%`, Wake Angle `12°–32°`, Tap Sensitivity `0/1/2`), Ear-Touch Handoff toggle, and **Live BLE RSSI Calibration Bar** (`(currentRssi - 3).coerceIn(-80, -35)`).
4. **系统 (`SystemTab`)**: 5-second Fast Rust OTA (`orange-payload.bin`), Stock-safe AP-only Trial OTA validator, `0xF3` BootRecord/Telemetry/RAM log puller, and one-tap Stock OS rollback (`kind=6`).

> **KernelSU Root Setup (Required for Live ArtSeek & Auto-Sleep)**:
> `ArtSeekClient` spawns `su -c /data/local/tmp/.artseek/artseek --cache-dir /data/local/tmp/.artseek --idle-ms 0` (NDJSON IPC) to inspect `com.autonavi.minimap` and `com.tencent.qqmusic`, and `RootPowerController` runs `su -c input keyevent 223` on Ear-Touch Handoff. After installing `com.rayneoorange.os`, open **KernelSU Manager -> Superuser** and explicitly grant Root to `com.rayneoorange.os` (without Root, collectors gracefully fall back to Android notifications and 1-tap Demo streams).

---

## 7. Build, Simulation, E2E & Real-Device Fast-OTA Commands

Run Rust commands from `D:\RayNeoOrange\RayNeoOrange` and Gradle commands from `D:\RayNeoOrange\companion-app`.

```powershell
# 1. Host unit tests (all platform-agnostic crates + storage LittleFS/BBT + GPU command encoder)
cargo test --target x86_64-pc-windows-msvc `
  -p orange-anim -p orange-icons -p orange-font -p orange-protocol -p orange-ui `
  -p orange-gpu-backend -p orange-app-sdk -p orange-shell `
  -p orange-app-hub -p orange-app-nav -p orange-app-reader -p orange-app-music -p orange-app-settings `
  -p orange-desktop-sim -p orange-storage
cargo test --target x86_64-pc-windows-msvc -p orange-gpu --no-default-features

# 2. Clippy (firmware Cortex-M55 target + host simulator)
cargo clippy -p orange-firmware --target thumbv8m.main-none-eabihf -- -D warnings
cargo clippy -p orange-desktop-sim --target x86_64-pc-windows-msvc -- -D warnings

# 3. PC Live 60 fps Interactive Simulator (http://127.0.0.1:8765) & 15-PNG Filmstrip Dumper
cargo run -p orange-desktop-sim --target x86_64-pc-windows-msvc -- --serve
cargo run -p orange-desktop-sim --target x86_64-pc-windows-msvc -- --out-dir target/sim_frames --scale 2
# Produces 01_glance..11_long_press_exit (2x 1080x440), 12_nav_3d_stereo_lr (1080x220),
# and 13_anim_glance_split..15_anim_charge_ring (540x880 4-panel filmstrips).

# 4. 21-Check Hardware GC265 Renode E2E (boots default link.ld @ 0x10190000 ELF)
#    Verifies NAND C8 81 C8 + PSRAM font, GC265 0x0265, LSM6DSO 0x6C, zero-redraw delta==0,
#    zero GPU overflow, BLE 0xB81D Guest Auth + RAM log + SettingsSync, ShakeSleep, Toast wake,
#    HeadUp Glance, Hall fold/unfold, 11 distinct stereo PNG frames, and zero UART/GPU faults.
Remove-Item Env:ORANGE_LINKER_SCRIPT, Env:ORANGE_BT_RADIO_EXTERNAL -ErrorAction SilentlyContinue
cargo build -p orange-firmware --release --target thumbv8m.main-none-eabihf
python tools/renode_e2e.py
# Artifacts -> target/renode-e2e/{report.json, boot.log, ram_log.txt, frames/contact_sheet_2x.png}

# 5. 5-Second BLE Fast Rust OTA to Real Glasses (sets ORANGE_LINKER_SCRIPT=link-mux-10813.ld
#    + ORANGE_BT_RADIO_EXTERNAL=1 -> packs 0x10A92000 orange-payload.bin, pushes via ADB, flashes & verifies)
.\tools\fast_ota.ps1 -CompanionPkg com.rayneoorange.os
.\tools\fast_ota.ps1 -CompanionPkg com.rayneoorange.os -WatchOnly   # Verify BootRecord/Telemetry only
.\tools\fast_ota.ps1 -NoFlash                                       # Build & pack orange-payload.bin only

# 6. Android Companion App unit tests & Debug APK (from D:\RayNeoOrange\companion-app)
.\gradlew testDebugUnitTest assembleDebug
```
