#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
//! System Settings Application (`AppId::Settings`) for RayNeoOrange OS.
//!
//! Uses the same de-cardified, borderless icon-first `ImuPointer` grid UX as the Shell's
//! double-click Quick Control Panel (`5 × 2` floating grid fitting all 10 settings at once):
//! - Aim with the IMU Subpixel Radial Pointer (`imu_pointer: true`) for simultaneous
//!   binocular hover parallax lift (`depth::SURFACE -> depth::HOVER`), subtle circular halo,
//!   and glowing bottom accent hairline.
//! - Rotate the optical crown (`CrownRotate`) as a rotary dial to adjust the hovered setting
//!   (continuous brightness & parallax, stepped focus depth & tap sensitivity, cycled wake mode,
//!   directional toggles for light-home & debug HUD).
//! - Tap the temple or short-press the crown (`PointerClick` / `CrownPress` / `TempleTap` /
//!   `NodConfirm`) to cycle, toggle, or double-confirm safe rollback to Stock OS.

use core::fmt::Write as _;

use heapless::String;
use orange_anim::{
    AnimId, DefaultAnimBank, Spring1D, SpringPreset, anim_id, clamp, clamp01, lerp,
};
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, OrangeApp, SettingDelta, ShellCmd, ShellCmdQueue,
    SystemSnapshot,
};
use orange_icons::Icon;
use orange_protocol::system::WakeMode;
use orange_ui::{
    GridLayout, HitTable, ImuPointer, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign,
    VIEWPORT_CX, VIEWPORT_CY, VisualProps, WidgetId, depth, luma,
};

/// Total number of system setting tiles presented in [`SettingsApp`].
pub const SETTINGS_COUNT: usize = 10;

/// Bounding box of the `5 × 2` Settings floating grid in `540 × 220` waveguide space.
pub const SETTINGS_GRID_RECT: RectF = RectF::new(16.0, 42.0, 508.0, 150.0);
const SETTINGS_GRID_COLS: usize = 5;
const SETTINGS_GRID_ROWS: usize = 2;
const SETTINGS_GRID_GAP_X: f32 = 8.0;
const SETTINGS_GRID_GAP_Y: f32 = 12.0;
const SETTINGS_MAGNET_STRENGTH: f32 = 0.48;

/// Super-minimal meter hairline dimensions rendered under `亮度` and `视差强度`.
pub const VALUE_METER_W: f32 = 26.0;
pub const VALUE_METER_STROKE_W: f32 = 1.5;

/// Positive waveguide brightness step per tap/press activation (`45 + 6 * 35 = 255`).
pub const BRIGHTNESS_STEP: i16 = 35;

/// Continuous crown-rotation brightness increment per detent (`15..=255`).
pub const BRIGHTNESS_CROWN_STEP: i16 = 15;

/// Continuous crown-rotation parallax increment per detent (`0..=160%`).
pub const PARALLAX_CROWN_STEP: i16 = 10;

/// Minimum readable waveguide brightness (`~18%`) wrapped to when stepping past peak.
pub const BRIGHTNESS_WRAP_MIN: u8 = 45;

/// Threshold at or above which brightness wraps back to [`BRIGHTNESS_WRAP_MIN`].
const BRIGHTNESS_WRAP_THRESHOLD: u8 = 250;

/// Animation-bank ID driving the snappy tactile scale pulse (`1.0 -> ~1.16 -> 1.0`) when
/// confirming/modifying a setting tile.
pub const ANIM_VALUE_PULSE: AnimId = anim_id!("settings_value_pulse");

/// Velocity impulse applied to [`ANIM_VALUE_PULSE`] (`SpringPreset::Bouncy`, `k=240, c=16`).
const VALUE_PULSE_IMPULSE: f32 = 5.45;

/// Ordered catalog of every system setting tile in [`SettingsApp`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingRow {
    /// Auto-wake head gesture (`HeadUp` / `HeadDown` / `Off`).
    WakeMode = 0,
    /// Stereoscopic focal plane distance preset (`1.5m` / `2.5m` / `5.0m`).
    DistancePreset = 1,
    /// Waveguide panel brightness (`0..=100%`).
    Brightness = 2,
    /// Binocular stereo parallax intensity (`0..=160%`).
    Parallax = 3,
    /// Minimalist light-disturbance home mode (`开启` / `标准`).
    LightHome = 4,
    /// Temple side-tap impulse detector sensitivity.
    TapSensitivity = 5,
    /// Offline Chinese glyph atlas availability readout (status-only).
    OfflineFont = 6,
    /// Top-left real-time FPS / GPU / Atlas / IMU performance debug overlay toggle.
    DebugHud = 7,
    /// Live system telemetry & OS summary tile (dual battery / BLE toggle).
    AboutSystem = 8,
    /// Safe double-confirmed rollback to Stock factory OS.
    StockRollback = 9,
}

/// Alias for [`SettingRow`].
pub type SettingKind = SettingRow;

impl SettingRow {
    /// Complete ordered list of all 10 settings tiles in `5 × 2` row-major order.
    pub const ALL: [Self; SETTINGS_COUNT] = [
        Self::WakeMode,
        Self::DistancePreset,
        Self::Brightness,
        Self::Parallax,
        Self::LightHome,
        Self::TapSensitivity,
        Self::OfflineFont,
        Self::DebugHud,
        Self::AboutSystem,
        Self::StockRollback,
    ];

    /// Resolve a setting from its `0..SETTINGS_COUNT` index.
    #[inline]
    pub const fn from_index(index: usize) -> Option<Self> {
        match index {
            0 => Some(Self::WakeMode),
            1 => Some(Self::DistancePreset),
            2 => Some(Self::Brightness),
            3 => Some(Self::Parallax),
            4 => Some(Self::LightHome),
            5 => Some(Self::TapSensitivity),
            6 => Some(Self::OfflineFont),
            7 => Some(Self::DebugHud),
            8 => Some(Self::AboutSystem),
            9 => Some(Self::StockRollback),
            _ => None,
        }
    }

    /// Zero-based tile index (`0..SETTINGS_COUNT`).
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Stable compile-time [`WidgetId`] registered in [`HitTable`] and [`ImuPointer`].
    #[inline]
    pub const fn widget_id(self) -> WidgetId {
        match self {
            Self::WakeMode => WidgetId::from_str("set_wake_mode"),
            Self::DistancePreset => WidgetId::from_str("set_distance_preset"),
            Self::Brightness => WidgetId::from_str("set_brightness"),
            Self::Parallax => WidgetId::from_str("set_parallax"),
            Self::LightHome => WidgetId::from_str("set_light_home"),
            Self::TapSensitivity => WidgetId::from_str("set_tap_sensitivity"),
            Self::OfflineFont => WidgetId::from_str("set_offline_font"),
            Self::DebugHud => WidgetId::from_str("set_debug_hud"),
            Self::AboutSystem => WidgetId::from_str("set_about_system"),
            Self::StockRollback => WidgetId::from_str("set_stock_rollback"),
        }
    }

    /// Reverse-lookup a [`SettingRow`] from its [`WidgetId`].
    #[inline]
    pub const fn from_widget_id(id: WidgetId) -> Option<Self> {
        let raw = id.raw();
        if raw == Self::WakeMode.widget_id().raw() {
            Some(Self::WakeMode)
        } else if raw == Self::DistancePreset.widget_id().raw() {
            Some(Self::DistancePreset)
        } else if raw == Self::Brightness.widget_id().raw() {
            Some(Self::Brightness)
        } else if raw == Self::Parallax.widget_id().raw() {
            Some(Self::Parallax)
        } else if raw == Self::LightHome.widget_id().raw() {
            Some(Self::LightHome)
        } else if raw == Self::TapSensitivity.widget_id().raw() {
            Some(Self::TapSensitivity)
        } else if raw == Self::OfflineFont.widget_id().raw() {
            Some(Self::OfflineFont)
        } else if raw == Self::DebugHud.widget_id().raw() {
            Some(Self::DebugHud)
        } else if raw == Self::AboutSystem.widget_id().raw() {
            Some(Self::AboutSystem)
        } else if raw == Self::StockRollback.widget_id().raw() {
            Some(Self::StockRollback)
        } else {
            None
        }
    }

    /// Concise Chinese label displayed under the icon.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WakeMode => "自动亮屏",
            Self::DistancePreset => "焦距",
            Self::Brightness => "波导亮度",
            Self::Parallax => "视差强度",
            Self::LightHome => "轻打扰",
            Self::TapSensitivity => "轻敲灵敏",
            Self::OfflineFont => "中文字库",
            Self::DebugHud => "调试浮层",
            Self::AboutSystem => "关于系统",
            Self::StockRollback => "回退原厂",
        }
    }

    /// Vector icon paired with this setting tile given the current [`SystemSnapshot`].
    #[inline]
    pub const fn icon(self, sys: &SystemSnapshot) -> Icon {
        match self {
            Self::WakeMode => match sys.wake_mode {
                WakeMode::HeadDown => Icon::HeadDown,
                WakeMode::HeadUp | WakeMode::Off => Icon::HeadUp,
            },
            Self::DistancePreset => Icon::FocusDepth,
            Self::Brightness => Icon::Brightness,
            Self::Parallax => Icon::Glasses,
            Self::LightHome => Icon::DoNotDisturb,
            Self::TapSensitivity => Icon::Handoff,
            Self::OfflineFont => Icon::AppReader,
            Self::DebugHud => Icon::AppTimer,
            Self::AboutSystem => Icon::Glasses,
            Self::StockRollback => Icon::Rollback,
        }
    }

    /// Whether the tile is currently in an "accent/on" visual state.
    #[inline]
    pub const fn is_accent_on(self, sys: &SystemSnapshot) -> bool {
        match self {
            Self::WakeMode => !matches!(sys.wake_mode, WakeMode::Off),
            Self::LightHome => sys.light_home,
            Self::DebugHud => sys.debug_hud,
            Self::OfflineFont => sys.font_ready,
            Self::DistancePreset
            | Self::Brightness
            | Self::Parallax
            | Self::TapSensitivity
            | Self::AboutSystem
            | Self::StockRollback => true,
        }
    }
}

/// Snapshot of the subset of [`SystemSnapshot`] fields rendered by [`SettingsApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CachedDisplayedSettings {
    wake_mode: WakeMode,
    distance_preset: u8,
    brightness: u8,
    parallax_pct: u8,
    light_home: bool,
    tap_sensitivity: u8,
    font_ready: bool,
    debug_hud: bool,
    ble_connected: bool,
    battery_left_pct: u8,
    battery_right_pct: u8,
}

impl CachedDisplayedSettings {
    const DEFAULT: Self = Self {
        wake_mode: WakeMode::HeadUp,
        distance_preset: 1,
        brightness: 210,
        parallax_pct: 100,
        light_home: false,
        tap_sensitivity: 1,
        font_ready: false,
        debug_hud: false,
        ble_connected: false,
        battery_left_pct: 82,
        battery_right_pct: 80,
    };

    #[inline]
    const fn from_snapshot(sys: &SystemSnapshot) -> Self {
        Self {
            wake_mode: sys.wake_mode,
            distance_preset: sys.distance_preset,
            brightness: sys.brightness,
            parallax_pct: sys.parallax_pct,
            light_home: sys.light_home,
            tap_sensitivity: sys.tap_sensitivity,
            font_ready: sys.font_ready,
            debug_hud: sys.debug_hud,
            ble_connected: sys.ble_connected,
            battery_left_pct: sys.battery_left_pct,
            battery_right_pct: sys.battery_right_pct,
        }
    }
}

/// QuickPanel-style `ImuPointer` Settings application (`AppId::Settings`).
#[derive(Debug, Clone)]
pub struct SettingsApp {
    selected_idx: usize,
    hovered_row: Option<SettingRow>,
    hover_factors: [f32; SETTINGS_COUNT],
    rollback_armed: bool,
    about_show_ble: bool,
    pulse_row: Option<usize>,
    pulse_revision: u32,
    exiting: bool,
    cached: CachedDisplayedSettings,
}

impl Default for SettingsApp {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsApp {
    /// Construct a fresh [`SettingsApp`] focused at index `0` (`自动亮屏`).
    pub const fn new() -> Self {
        Self {
            selected_idx: 0,
            hovered_row: None,
            hover_factors: [0.0; SETTINGS_COUNT],
            rollback_armed: false,
            about_show_ble: false,
            pulse_row: None,
            pulse_revision: 0,
            exiting: false,
            cached: CachedDisplayedSettings::DEFAULT,
        }
    }

    /// Construct the deterministic `5 × 2` [`GridLayout`] for all 10 settings tiles.
    #[inline]
    pub fn grid() -> GridLayout {
        GridLayout::new(
            SETTINGS_GRID_RECT,
            SETTINGS_GRID_COLS,
            SETTINGS_GRID_ROWS,
            SETTINGS_GRID_GAP_X,
            SETTINGS_GRID_GAP_Y,
        )
    }

    /// Bounding rectangle for `row` in logical waveguide coordinates.
    #[inline]
    pub fn cell_rect(row: SettingRow) -> RectF {
        Self::grid().cell_index(row.index())
    }

    /// Center coordinate `(cx, cy)` for `row`.
    #[inline]
    pub fn cell_center(row: SettingRow) -> (f32, f32) {
        Self::cell_rect(row).center()
    }

    /// Populate `hits` with all 10 interactive Settings tiles on [`depth::ELEVATED`].
    pub fn populate_hits(&self, hits: &mut HitTable<32>) {
        hits.clear();
        let grid = Self::grid();
        for row in SettingRow::ALL {
            let rect = grid.cell_index(row.index());
            hits.push(
                row.widget_id(),
                rect,
                depth::ELEVATED,
                SETTINGS_MAGNET_STRENGTH,
            );
        }
    }

    /// Currently selected tile index (`0..SETTINGS_COUNT`).
    #[inline]
    pub const fn selected_index(&self) -> usize {
        self.selected_idx
    }

    /// Currently selected [`SettingRow`].
    #[inline]
    pub const fn selected_row(&self) -> SettingRow {
        match SettingRow::from_index(self.selected_idx) {
            Some(row) => row,
            None => SettingRow::WakeMode,
        }
    }

    /// Currently hovered [`SettingRow`] reported by `ImuPointer`, if any.
    #[inline]
    pub const fn hovered_row(&self) -> Option<SettingRow> {
        self.hovered_row
    }

    /// Returns `true` when the Stock OS rollback tile is awaiting a second confirmation.
    #[inline]
    pub const fn is_rollback_armed(&self) -> bool {
        self.rollback_armed
    }

    /// Returns `true` when [`SettingRow::AboutSystem`] is currently showing BLE status rather
    /// than dual-battery percentages.
    #[inline]
    pub const fn about_shows_ble(&self) -> bool {
        self.about_show_ble
    }

    /// Format the live system summary line into a stack buffer with zero heap allocation.
    pub fn format_about_summary(sys: &SystemSnapshot, out: &mut String<48>) {
        out.clear();
        let font_label = if sys.font_ready { "中文字库" } else { "ASCII" };
        let ble_label = if sys.ble_connected {
            "BLE已连"
        } else {
            "BLE待机"
        };
        let _ = write!(out, "OS 0.5 · {font_label} · {ble_label}");
    }

    /// Convert raw `0..=255` waveguide brightness to rounded percentage (`0..=100`).
    #[inline]
    pub const fn brightness_to_pct(brightness: u8) -> u8 {
        (((brightness as u16) * 100 + 127) / 255) as u8
    }

    /// Compute the signed `SettingDelta::StepBrightness` step (`+35` normally, wrapping cleanly
    /// back to [`BRIGHTNESS_WRAP_MIN`] once brightness reaches peak).
    #[inline]
    pub const fn brightness_step_delta(current_brightness: u8) -> i16 {
        if current_brightness >= BRIGHTNESS_WRAP_THRESHOLD {
            (BRIGHTNESS_WRAP_MIN as i16) - (current_brightness as i16)
        } else {
            BRIGHTNESS_STEP
        }
    }

    /// Refresh cached displayed fields from `sys` so [`OrangeApp::state_hash`] reflects updates.
    #[inline]
    pub fn sync_snapshot(&mut self, sys: &SystemSnapshot) {
        self.cached = CachedDisplayedSettings::from_snapshot(sys);
    }

    /// Fire a crisp `1.0 -> ~1.16 -> 1.0` tactile pulse on the active setting tile via `AnimBank`.
    fn trigger_value_pulse(&mut self, row: SettingRow, scale: f32, anim: &mut DefaultAnimBank) {
        self.pulse_row = Some(row.index());
        self.pulse_revision = self.pulse_revision.wrapping_add(1);
        anim.snap(ANIM_VALUE_PULSE, 1.0);
        let _ = anim.spring(ANIM_VALUE_PULSE, 1.0, SpringPreset::Bouncy);
        anim.impulse(ANIM_VALUE_PULSE, VALUE_PULSE_IMPULSE * scale);
    }

    /// Step selection by signed `delta` clamped to `[0, SETTINGS_COUNT - 1]`.
    fn step_selection(&mut self, delta: i32) {
        if delta == 0 {
            return;
        }
        let max_idx = (SETTINGS_COUNT - 1) as i32;
        let next_idx = (self.selected_idx as i32).saturating_add(delta).clamp(0, max_idx) as usize;
        if next_idx != self.selected_idx {
            self.selected_idx = next_idx;
            self.rollback_armed = false;
        }
    }

    /// Adjust the targeted setting continuously via optical crown detents.
    fn rotate_setting(
        &mut self,
        row: SettingRow,
        delta: i16,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        if delta == 0 {
            return;
        }
        self.selected_idx = row.index();
        let setting = match row {
            SettingRow::Brightness => {
                let next = (sys.brightness as i16 + delta.saturating_mul(BRIGHTNESS_CROWN_STEP))
                    .clamp(15, 255) as u8;
                if next == sys.brightness {
                    return;
                }
                Some(SettingDelta::SetBrightness(next))
            }
            SettingRow::Parallax => {
                let next = (sys.parallax_pct as i16 + delta.saturating_mul(PARALLAX_CROWN_STEP))
                    .clamp(0, 160) as u8;
                if next == sys.parallax_pct {
                    return;
                }
                Some(SettingDelta::SetParallaxPct(next))
            }
            SettingRow::DistancePreset => {
                let next = (sys.distance_preset as i16 + delta).clamp(0, 2) as u8;
                if next == sys.distance_preset {
                    return;
                }
                Some(SettingDelta::SetDistancePreset(next))
            }
            SettingRow::WakeMode => {
                let cur = match sys.wake_mode {
                    WakeMode::Off => 0i32,
                    WakeMode::HeadUp => 1,
                    WakeMode::HeadDown => 2,
                };
                let next = match (cur + delta as i32).rem_euclid(3) {
                    0 => WakeMode::Off,
                    1 => WakeMode::HeadUp,
                    _ => WakeMode::HeadDown,
                };
                if next == sys.wake_mode {
                    return;
                }
                Some(SettingDelta::SetWakeMode(next))
            }
            SettingRow::TapSensitivity => {
                let next = (sys.tap_sensitivity as i16 + delta).clamp(0, 2) as u8;
                if next == sys.tap_sensitivity {
                    return;
                }
                Some(SettingDelta::SetTapSensitivity(next))
            }
            SettingRow::LightHome => {
                let want_on = delta > 0;
                if sys.light_home == want_on {
                    return;
                }
                Some(SettingDelta::ToggleLightHome)
            }
            SettingRow::DebugHud => {
                let want_on = delta > 0;
                if sys.debug_hud == want_on {
                    return;
                }
                Some(SettingDelta::SetDebugHud(want_on))
            }
            SettingRow::AboutSystem => {
                self.about_show_ble = !self.about_show_ble;
                self.trigger_value_pulse(row, 0.65, anim);
                return;
            }
            SettingRow::OfflineFont | SettingRow::StockRollback => return,
        };

        if let Some(d) = setting {
            self.trigger_value_pulse(row, 0.65, anim);
            let _ = cmds.push(ShellCmd::UpdateSetting(d));
        }
    }

    /// Activate the currently focused setting tile, emitting the corresponding `ShellCmd` if any.
    fn activate_row(
        &mut self,
        row: SettingRow,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        self.selected_idx = row.index();
        let mut pulsed = true;
        let delta = match row {
            SettingRow::WakeMode => Some(SettingDelta::CycleWakeMode),
            SettingRow::DistancePreset => Some(SettingDelta::CycleDistancePreset),
            SettingRow::Brightness => Some(SettingDelta::StepBrightness(
                Self::brightness_step_delta(sys.brightness),
            )),
            SettingRow::Parallax => Some(SettingDelta::CycleParallax),
            SettingRow::LightHome => Some(SettingDelta::ToggleLightHome),
            SettingRow::TapSensitivity => Some(SettingDelta::CycleTapSensitivity),
            SettingRow::OfflineFont => {
                pulsed = false;
                None
            }
            SettingRow::DebugHud => Some(SettingDelta::ToggleDebugHud),
            SettingRow::AboutSystem => {
                self.about_show_ble = !self.about_show_ble;
                None
            }
            SettingRow::StockRollback => {
                if self.rollback_armed {
                    self.rollback_armed = false;
                    Some(SettingDelta::RequestStockRollback)
                } else {
                    self.rollback_armed = true;
                    None
                }
            }
        };

        if pulsed {
            self.trigger_value_pulse(row, 1.0, anim);
        }

        if let Some(d) = delta {
            let _ = cmds.push(ShellCmd::UpdateSetting(d));
        }
    }

    /// Format the concise live value caption underneath the label for `row`.
    fn format_tile_value(&self, row: SettingRow, sys: &SystemSnapshot, out: &mut String<24>) {
        out.clear();
        match row {
            SettingRow::WakeMode => {
                let txt = match sys.wake_mode {
                    WakeMode::HeadUp => "抬头",
                    WakeMode::HeadDown => "低头",
                    WakeMode::Off => "关闭",
                };
                let _ = out.push_str(txt);
            }
            SettingRow::DistancePreset => {
                let _ = out.push_str(sys.distance_label());
            }
            SettingRow::Brightness => {
                let pct = Self::brightness_to_pct(sys.brightness);
                let _ = write!(out, "{pct}%");
            }
            SettingRow::Parallax => {
                let _ = write!(out, "{}%", sys.parallax_pct);
            }
            SettingRow::LightHome => {
                let _ = out.push_str(if sys.light_home { "开启" } else { "标准" });
            }
            SettingRow::TapSensitivity => {
                let txt = match sys.tap_sensitivity {
                    0 => "低",
                    2 => "高",
                    _ => "中",
                };
                let _ = out.push_str(txt);
            }
            SettingRow::OfflineFont => {
                let _ = out.push_str(if sys.font_ready { "已就绪" } else { "回退" });
            }
            SettingRow::DebugHud => {
                let _ = out.push_str(if sys.debug_hud { "开启" } else { "关闭" });
            }
            SettingRow::AboutSystem => {
                if self.about_show_ble {
                    let _ = out.push_str(if sys.ble_connected {
                        "BLE已连"
                    } else {
                        "离线"
                    });
                } else {
                    let l_pct = sys.battery_left_pct.min(100);
                    let r_pct = sys.battery_right_pct.min(100);
                    let _ = write!(out, "L{l_pct} R{r_pct}");
                }
            }
            SettingRow::StockRollback => {
                let _ = out.push_str(if self.rollback_armed {
                    "再点确认"
                } else {
                    "点击回退"
                });
            }
        }
    }

    /// Draw a whisper-minimal meter hairline under `Brightness` or `Parallax`.
    fn draw_value_meter<B: RenderBackend>(
        cell_p: &mut StereoPainter<'_, B>,
        cx: f32,
        meter_y: f32,
        frac: f32,
        hover: f32,
    ) {
        let meter_x0 = cx - VALUE_METER_W * 0.5;
        let meter_x1 = cx + VALUE_METER_W * 0.5;
        let clamped = clamp01(frac);
        let track_luma = ImuPointer::hover_luma(hover, luma::FAINT, luma::SUBTLE);
        let track_alpha = luma::scale_alpha(255, lerp(0.55, 0.78, hover));
        cell_p.stroke_line(
            meter_x0,
            meter_y,
            meter_x1,
            meter_y,
            1.0,
            true,
            track_luma,
            track_alpha,
        );
        let fill_w = VALUE_METER_W * clamped;
        if fill_w > 0.5 {
            let fill_luma = ImuPointer::hover_luma(hover, luma::DIM, luma::BRIGHT);
            let fill_alpha = luma::scale_alpha(255, lerp(0.75, 1.0, hover));
            cell_p.stroke_line(
                meter_x0,
                meter_y,
                meter_x0 + fill_w,
                meter_y,
                VALUE_METER_STROKE_W,
                true,
                fill_luma,
                fill_alpha,
            );
        }
    }
}

impl OrangeApp for SettingsApp {
    #[inline]
    fn id(&self) -> AppId {
        AppId::Settings
    }

    #[inline]
    fn capabilities(&self) -> AppCapabilities {
        AppCapabilities {
            imu_pointer: true,
            uses_imu_spatial: false,
            continuous_render: false,
            allow_nod_confirm: true,
        }
    }

    fn on_enter(&mut self, sys: &SystemSnapshot) {
        self.sync_snapshot(sys);
        self.hovered_row = None;
        self.hover_factors = [0.0; SETTINGS_COUNT];
        self.rollback_armed = false;
        self.pulse_row = None;
        self.exiting = false;
    }

    fn on_exit(&mut self) {
        self.hovered_row = None;
        self.rollback_armed = false;
        self.pulse_row = None;
        self.exiting = true;
    }

    fn on_input(
        &mut self,
        input: AppInput,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        self.sync_snapshot(sys);
        match input {
            AppInput::PointerHover(wid_opt) => {
                let next_row = wid_opt.and_then(SettingRow::from_widget_id);
                if next_row != self.hovered_row {
                    self.hovered_row = next_row;
                    if let Some(row) = next_row {
                        if row.index() != self.selected_idx {
                            self.rollback_armed = false;
                        }
                        self.selected_idx = row.index();
                    }
                }
            }
            AppInput::PointerClick(wid) => {
                if let Some(row) = SettingRow::from_widget_id(wid) {
                    self.hovered_row = Some(row);
                    self.activate_row(row, sys, anim, cmds);
                }
            }
            AppInput::CrownRotate(steps) => {
                if steps == 0 {
                    return;
                }
                if let Some(row) = self.hovered_row {
                    self.rotate_setting(row, steps, sys, anim, cmds);
                } else {
                    self.step_selection(i32::from(steps));
                }
            }
            AppInput::CrownPress | AppInput::TempleTap | AppInput::NodConfirm => {
                let target = self.hovered_row.unwrap_or_else(|| self.selected_row());
                self.activate_row(target, sys, anim, cmds);
            }
            AppInput::ImuMotion { .. } => {}
        }
    }

    fn tick(
        &mut self,
        _dt_s: f32,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
        self.sync_snapshot(sys);
        if self.pulse_row.is_some() && anim.get(ANIM_VALUE_PULSE).is_none() {
            self.pulse_row = None;
        }
    }

    fn state_hash(&self, hasher: &mut StateHasher) {
        hasher.write_u8(AppId::Settings.as_u8());
        hasher.write_u8(self.selected_idx as u8);
        hasher.write_u8(self.hovered_row.map_or(u8::MAX, |r| r.index() as u8));
        for &hf in &self.hover_factors {
            hasher.write_f32_quantized(hf, 0.01);
        }
        hasher.write_bool(self.rollback_armed);
        hasher.write_bool(self.about_show_ble);
        hasher.write_u32(self.pulse_revision);
        // Hash every displayed field from SystemSnapshot.
        hasher.write_u8(self.cached.wake_mode.to_u8());
        hasher.write_u8(self.cached.distance_preset);
        hasher.write_u8(self.cached.brightness);
        hasher.write_u8(self.cached.parallax_pct);
        hasher.write_bool(self.cached.light_home);
        hasher.write_u8(self.cached.tap_sensitivity);
        hasher.write_bool(self.cached.font_ready);
        hasher.write_bool(self.cached.debug_hud);
        hasher.write_bool(self.cached.ble_connected);
        hasher.write_u8(self.cached.battery_left_pct);
        hasher.write_u8(self.cached.battery_right_pct);
    }

    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    ) {
        self.sync_snapshot(sys);
        if !self.exiting {
            self.populate_hits(hits);
        }

        // Sample optional tactile value-change pulse (`1.0 -> ~1.16 -> 1.0`).
        let value_pulse = if !self.exiting && self.pulse_row.is_some() {
            if anim.get(ANIM_VALUE_PULSE).is_some() {
                let s = anim.spring(ANIM_VALUE_PULSE, 1.0, SpringPreset::Bouncy);
                if !anim.has_active() && libm::fabsf(s - 1.0) <= Spring1D::DEFAULT_EPS {
                    self.pulse_row = None;
                    1.0
                } else {
                    clamp(s, 0.88, 1.25)
                }
            } else {
                self.pulse_row = None;
                1.0
            }
        } else {
            1.0
        };

        // Minimal floating header matching QuickPanel aesthetic
        painter.with_abs_depth(depth::SURFACE, |hdr| {
            hdr.draw_text(
                "系统设置",
                VIEWPORT_CX,
                22.0,
                13,
                luma::TEXT,
                235,
                TextAlign::Center,
            );
            hdr.stroke_line(
                VIEWPORT_CX - 64.0,
                33.0,
                VIEWPORT_CX + 64.0,
                33.0,
                1.0,
                true,
                luma::SUBTLE,
                150,
            );
        });

        let grid = Self::grid();
        for row in SettingRow::ALL {
            let cell = grid.cell_index(row.index());
            let (cx, cy) = cell.center();
            let is_hovered = self.hovered_row == Some(row);
            let hover_key = row.widget_id().to_anim_id().with_tag("imu_hover");
            let hover_target = if is_hovered { 1.0 } else { 0.0 };
            let hover = if self.exiting {
                self.hover_factors[row.index()]
            } else {
                let h = clamp01(anim.spring_from(hover_key, 0.0, hover_target, SpringPreset::Snappy));
                self.hover_factors[row.index()] = h;
                h
            };

            let armed_rollback = row == SettingRow::StockRollback && self.rollback_armed;
            let row_pulse = if self.pulse_row == Some(row.index()) {
                value_pulse
            } else {
                1.0
            };

            // Simultaneous binocular hover parallax lift (`depth::SURFACE -> depth::HOVER`) + crisp scale
            let item_scale = lerp(1.0, 1.10, hover);
            let item_depth = lerp(depth::SURFACE, depth::HOVER, hover);
            let item_props =
                VisualProps::scaled_around(cx, cy, item_scale).with_depth(item_depth);

            painter.with_layer(item_props, |cell_p| {
                let icon_cy = cy - 15.0;

                // Sleek borderless optical focus treatment when hovered (or armed rollback)
                let focus = if armed_rollback { hover.max(0.85) } else { hover };
                if focus > 0.04 {
                    cell_p.fill_circle(
                        cx,
                        icon_cy,
                        lerp(13.0, 17.0, focus),
                        luma::SUBTLE,
                        luma::scale_alpha(40, focus),
                    );

                    let halo_luma = if armed_rollback {
                        luma::BRIGHT
                    } else {
                        luma::lerp_luma(luma::DIM, luma::TEXT, focus)
                    };
                    cell_p.stroke_circle(
                        cx,
                        icon_cy,
                        lerp(19.5, 17.5, focus),
                        1.15,
                        halo_luma,
                        luma::scale_alpha(if armed_rollback { 235 } else { 185 }, focus),
                    );

                    let accent_y = cell.bottom() - 1.5;
                    let glow_w = lerp(14.0, 46.0, focus);
                    let core_w = lerp(12.0, 38.0, focus);
                    cell_p.stroke_line(
                        cx - glow_w * 0.5,
                        accent_y,
                        cx + glow_w * 0.5,
                        accent_y,
                        2.6,
                        true,
                        luma::DIM,
                        luma::scale_alpha(90, focus),
                    );
                    cell_p.stroke_line(
                        cx - core_w * 0.5,
                        accent_y,
                        cx + core_w * 0.5,
                        accent_y,
                        1.5,
                        true,
                        luma::BRIGHT,
                        luma::scale_alpha(255, focus),
                    );
                }

                let base_icon_luma = if armed_rollback {
                    luma::BRIGHT
                } else if row.is_accent_on(sys) {
                    165
                } else {
                    105
                };
                let icon_luma = ImuPointer::hover_luma(hover, base_icon_luma, luma::BRIGHT);
                cell_p.draw_icon(
                    row.icon(sys),
                    cx,
                    icon_cy,
                    22.0 * row_pulse,
                    0.0,
                    icon_luma,
                    255,
                );

                let label_luma = ImuPointer::hover_luma(hover, 165, luma::BRIGHT);
                cell_p.draw_text(
                    row.label(),
                    cx,
                    cy + 11.0,
                    12,
                    label_luma,
                    250,
                    TextAlign::Center,
                );

                let mut val_buf: String<24> = String::new();
                self.format_tile_value(row, sys, &mut val_buf);
                let value_luma = if armed_rollback {
                    luma::BRIGHT
                } else {
                    ImuPointer::hover_luma(hover, 115, luma::TEXT)
                };
                cell_p.draw_text(
                    val_buf.as_str(),
                    cx,
                    cy + 24.0,
                    10,
                    value_luma,
                    235,
                    TextAlign::Center,
                );

                // Super-minimal luminance / parallax meter hairline matching QuickPanel
                match row {
                    SettingRow::Brightness => {
                        Self::draw_value_meter(
                            cell_p,
                            cx,
                            cell.bottom() + 3.0,
                            (sys.brightness as f32) / 255.0,
                            hover,
                        );
                    }
                    SettingRow::Parallax => {
                        Self::draw_value_meter(
                            cell_p,
                            cx,
                            cell.bottom() + 3.0,
                            (sys.parallax_pct as f32) / 160.0,
                            hover,
                        );
                    }
                    _ => {}
                }
            });
        }

        // Minimal bottom interaction cue (shows live OS summary when AboutSystem is hovered)
        let mut cue_buf: String<48> = String::new();
        let cue_text = if self.hovered_row == Some(SettingRow::AboutSystem) {
            Self::format_about_summary(sys, &mut cue_buf);
            cue_buf.as_str()
        } else {
            "长按返回桌面 · 旋转调节 · 轻点/短按确认"
        };

        painter.with_abs_depth(depth::CHROME, |ftr| {
            ftr.draw_text(
                cue_text,
                VIEWPORT_CX,
                VIEWPORT_CY + 96.0,
                11,
                luma::SUBTLE,
                210,
                TextAlign::Center,
            );
        });
    }
}

#[cfg(test)]
mod tests {
    use std::string::String as StdString;
    use std::vec::Vec as StdVec;

    use super::*;

    #[derive(Default)]
    struct RecordingBackend {
        texts: StdVec<StdString>,
        icons: StdVec<(Icon, f32, f32, f32)>,
        lines: StdVec<(f32, f32, f32, f32)>,
        circles: usize,
    }

    impl RenderBackend for RecordingBackend {
        fn clear(&mut self, _luma: u8) {}
        fn set_eye(&mut self, _eye_sign: f32, _parallax_scale: f32) {}
        fn set_depth(&mut self, _depth: f32) {}
        fn set_clip(&mut self, _clip: Option<RectF>) {}
        fn stroke_rect(&mut self, _rect: RectF, _radius: f32, _stroke_w: f32, _luma: u8, _alpha: u8) {}
        fn fill_rect(&mut self, _rect: RectF, _radius: f32, _luma: u8, _alpha: u8) {}
        fn fill_linear_grad_rect(
            &mut self,
            _rect: RectF,
            _radius: f32,
            _p0: (f32, f32),
            _p1: (f32, f32),
            _luma0: u8,
            _alpha0: u8,
            _luma1: u8,
            _alpha1: u8,
        ) {
        }
        fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, _w: f32, _aa: bool, _l: u8, _a: u8) {
            self.lines.push((x0, y0, x1, y1));
        }
        fn stroke_polyline(&mut self, _pts: &[(f32, f32)], _w: f32, _closed: bool, _l: u8, _a: u8) {}
        fn stroke_arc(&mut self, _cx: f32, _cy: f32, _r: f32, _start: f32, _sweep: f32, _w: f32, _l: u8, _a: u8) {}
        fn fill_poly(&mut self, _pts: &[(f32, f32)], _l: u8, _a: u8) {}
        fn stroke_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _w: f32, _l: u8, _a: u8) {
            self.circles += 1;
        }
        fn fill_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _l: u8, _a: u8) {
            self.circles += 1;
        }
        fn draw_icon(&mut self, icon: Icon, cx: f32, cy: f32, size: f32, _rot: f32, _l: u8, _a: u8) {
            self.icons.push((icon, cx, cy, size));
        }
        fn draw_text(&mut self, text: &str, _x: f32, _y: f32, _px: u8, _l: u8, _a: u8, _align: TextAlign) {
            self.texts.push(StdString::from(text));
        }
        fn draw_text_scaled(&mut self, text: &str, _x: f32, _y: f32, _px: u8, _s: f32, _l: u8, _a: u8, _align: TextAlign) {
            self.texts.push(StdString::from(text));
        }
        fn draw_text_sweep(
            &mut self,
            text: &str,
            _x: f32,
            _y: f32,
            _px: u8,
            _progress: f32,
            _feather: f32,
            _base_l: u8,
            _active_l: u8,
            _a: u8,
            _align: TextAlign,
        ) {
            self.texts.push(StdString::from(text));
        }
        fn measure_text(&self, text: &str, px: u8) -> (f32, f32) {
            (text.chars().count() as f32 * (px as f32) * 0.6, px as f32)
        }
        fn apply_radial_dim(&mut self, _cx: f32, _cy: f32, _r: f32, _f: f32, _a: u8) {}
        fn apply_edge_fade(&mut self, _l: f32, _r: f32, _t: f32, _b: f32) {}
    }

    #[test]
    fn capabilities_enable_imu_pointer_matching_quick_panel() {
        let app = SettingsApp::new();
        let caps = app.capabilities();
        assert!(caps.imu_pointer);
        assert!(!caps.uses_imu_spatial);
        assert!(!caps.continuous_render);
        assert!(caps.allow_nod_confirm);
    }

    #[test]
    fn widget_id_roundtrip_for_all_rows() {
        for row in SettingRow::ALL {
            assert_eq!(SettingRow::from_widget_id(row.widget_id()), Some(row));
        }
    }

    #[test]
    fn crown_rotate_adjusts_hovered_brightness_and_parallax() {
        let mut app = SettingsApp::new();
        let mut sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        app.on_enter(&sys);

        // Hover Brightness and turn crown +2 detents
        app.on_input(AppInput::PointerHover(Some(SettingRow::Brightness.widget_id())), &sys, &mut anim, &mut cmds);
        cmds.clear();
        app.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
        assert_eq!(
            cmds.first().map(|c| matches!(c, ShellCmd::UpdateSetting(SettingDelta::SetBrightness(240)))),
            Some(true)
        );

        // Hover Parallax and turn crown -3 detents
        sys.parallax_pct = 100;
        app.on_input(AppInput::PointerHover(Some(SettingRow::Parallax.widget_id())), &sys, &mut anim, &mut cmds);
        cmds.clear();
        app.on_input(AppInput::CrownRotate(-3), &sys, &mut anim, &mut cmds);
        assert_eq!(
            cmds.first().map(|c| matches!(c, ShellCmd::UpdateSetting(SettingDelta::SetParallaxPct(70)))),
            Some(true)
        );
    }

    #[test]
    fn crown_rotate_adjusts_discrete_and_toggle_settings() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        app.on_enter(&sys);

        // DistancePreset: 1 -> 2 on +1
        app.on_input(AppInput::PointerHover(Some(SettingRow::DistancePreset.widget_id())), &sys, &mut anim, &mut cmds);
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.first(),
            Some(ShellCmd::UpdateSetting(SettingDelta::SetDistancePreset(2)))
        ));

        // TapSensitivity: 1 -> 0 on -1
        app.on_input(AppInput::PointerHover(Some(SettingRow::TapSensitivity.widget_id())), &sys, &mut anim, &mut cmds);
        cmds.clear();
        app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.first(),
            Some(ShellCmd::UpdateSetting(SettingDelta::SetTapSensitivity(0)))
        ));

        // WakeMode cycles backwards: HeadUp -> Off on -1
        app.on_input(AppInput::PointerHover(Some(SettingRow::WakeMode.widget_id())), &sys, &mut anim, &mut cmds);
        cmds.clear();
        app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.first(),
            Some(ShellCmd::UpdateSetting(SettingDelta::SetWakeMode(WakeMode::Off)))
        ));

        // StockRollback MUST NOT trigger on crown rotate
        app.on_input(AppInput::PointerHover(Some(SettingRow::StockRollback.widget_id())), &sys, &mut anim, &mut cmds);
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        assert!(cmds.is_empty());
        assert!(!app.is_rollback_armed());
    }

    #[test]
    fn rollback_requires_double_click() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        app.on_enter(&sys);

        app.on_input(AppInput::PointerClick(SettingRow::StockRollback.widget_id()), &sys, &mut anim, &mut cmds);
        assert!(app.is_rollback_armed());
        assert!(cmds.is_empty());

        app.on_input(AppInput::PointerClick(SettingRow::StockRollback.widget_id()), &sys, &mut anim, &mut cmds);
        assert!(!app.is_rollback_armed());
        assert!(matches!(
            cmds.first(),
            Some(ShellCmd::UpdateSetting(SettingDelta::RequestStockRollback))
        ));
    }

    #[test]
    fn render_populates_all_10_hit_targets_and_hover_halo() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut hits = HitTable::<32>::new();
        let mut backend = RecordingBackend::default();

        app.on_enter(&sys);
        app.on_input(AppInput::PointerHover(Some(SettingRow::Brightness.widget_id())), &sys, &mut anim, &mut cmds);

        // First render seeds the hover spring at 0.0; advancing anim ticks it toward 1.0.
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        backend = RecordingBackend::default();
        anim.begin_frame(0.15);
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }

        assert_eq!(hits.len(), SETTINGS_COUNT);
        assert_eq!(backend.icons.len(), SETTINGS_COUNT);
        assert!(backend.circles >= 2, "hovered tile must render circular glow + halo");
        assert!(backend.texts.iter().any(|t| t == "系统设置"));
        assert!(backend.texts.iter().any(|t| t == "波导亮度"));
    }
}
