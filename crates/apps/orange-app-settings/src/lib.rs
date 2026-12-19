#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
//! Virtual Large-Screen System Settings Application (`AppId::Settings`) for RayNeoOrange OS.
//!
//! Renders a de-cardified, icon-first curved vertical canvas where the focused setting row
//! stays locked at optical center (`VIEWPORT_CY + 6.0`), floats forward in binocular parallax
//! (`depth::ELEVATED`), and transitions via damped harmonic spring physics (`Spring1D`,
//! `SpringPreset::Snappy`) driven by the optical crown or decisive head-pitch gestures
//! beyond a `±12°` anti-drift deadzone.

use core::fmt::Write as _;

use heapless::String;
use orange_anim::{
    AnimId, DefaultAnimBank, Spring1D, SpringPreset, anim_id, clamp, clamp01, lerp, smoothstep,
};
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, OrangeApp, SettingDelta, ShellCmd, ShellCmdQueue,
    SystemSnapshot,
};
use orange_icons::Icon;
use orange_protocol::system::WakeMode;
use orange_ui::{
    HitTable, RenderBackend, StateHasher, StereoPainter, TextAlign, Tilt25D, VIEWPORT_CX,
    VIEWPORT_CY, VisualProps, depth, draw_focus_brackets_at, luma,
};

/// Total number of system setting rows presented in [`SettingsApp`].
pub const SETTINGS_COUNT: usize = 9;

/// Center-locked vertical anchor for the focused row (`VIEWPORT_CY + 6.0 = 116.0 px`).
pub const CENTER_Y: f32 = VIEWPORT_CY + 6.0;

/// Vertical spacing between adjacent rows along the virtual canvas (logical px).
const ROW_SPACING: f32 = 40.0;

/// Virtual cylinder radius governing subtle 2.5D vertical curved-screen projection (px).
const CURVE_RADIUS_Y: f32 = 260.0;

/// Half-width of each de-cardified row centered on `VIEWPORT_CX` (`384 px` total span).
const ROW_HALF_W: f32 = 192.0;

/// Top and bottom waveguide edge-fade heights (px) dissolving off-center rows into air.
const EDGE_FADE_TOP: f32 = 42.0;
const EDGE_FADE_BOTTOM: f32 = 34.0;

/// Maximum row distance (in row units) before an off-center row is fully culled.
const MAX_VISIBLE_ROW_DIST: f32 = 2.75;

/// Head-pitch deadzone (degrees) preventing subtle head bob or downward nods (`~11.5°`)
/// from accidentally scrolling settings.
pub const HEAD_PITCH_DEADZONE_DEG: f32 = 12.0;

/// Minimum interval (seconds) between consecutive head-pitch browse steps.
pub const HEAD_PITCH_COOLDOWN_S: f32 = 0.42;

/// Positive waveguide brightness step per activation (`45 + 6 * 35 = 255`).
pub const BRIGHTNESS_STEP: i16 = 35;

/// Minimum readable waveguide brightness (`~18%`) wrapped to when stepping past peak.
pub const BRIGHTNESS_WRAP_MIN: u8 = 45;

/// Threshold at or above which brightness wraps back to [`BRIGHTNESS_WRAP_MIN`].
const BRIGHTNESS_WRAP_THRESHOLD: u8 = 250;

/// Quantization granularity (in row units, `~0.2 px`) for `scroll_spring` in `state_hash`.
const SCROLL_HASH_QUANT: f32 = 0.005;

/// Animation-bank mirror ID keeping `DirtyTracker` at 60 Hz until the scroll spring settles.
const ANIM_SCROLL_SYNC: AnimId = anim_id!("settings_scroll_sync");

/// Animation-bank ID driving the snappy tactile scale pulse (`1.0 -> ~1.16 -> 1.0`) when
/// confirming/modifying a setting row.
pub const ANIM_VALUE_PULSE: AnimId = anim_id!("settings_value_pulse");

/// Velocity impulse applied to [`ANIM_VALUE_PULSE`] (`SpringPreset::Bouncy`, `k=240, c=16`)
/// so toggling a setting pops crisply `1.0 -> ~1.16 -> 1.0` and settles smoothly to `1.0`.
const VALUE_PULSE_IMPULSE: f32 = 5.45;

/// Ordered catalog of every system setting row in [`SettingsApp`].
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum SettingRow {
    /// Auto-wake head gesture (`HeadUp` / `HeadDown` / `Off`).
    WakeMode = 0,
    /// Stereoscopic focal plane distance preset (`1.5m` / `2.5m` / `5.0m`).
    DistancePreset = 1,
    /// Waveguide panel brightness (`0..=100%`, stepping `+35` with wrap).
    Brightness = 2,
    /// Binocular stereo parallax intensity (`0..=160%`).
    Parallax = 3,
    /// Minimalist light-disturbance home mode (`已开启` / `标准`).
    LightHome = 4,
    /// Temple side-tap impulse detector sensitivity.
    TapSensitivity = 5,
    /// Offline Chinese glyph atlas availability readout (status-only).
    OfflineFont = 6,
    /// Live system telemetry & OS summary row (dual battery / BLE toggle + focused info line).
    AboutSystem = 7,
    /// Safe double-confirmed rollback to Stock factory OS.
    StockRollback = 8,
}

/// Alias for [`SettingRow`].
pub type SettingKind = SettingRow;

impl SettingRow {
    /// Complete ordered list of all 9 settings rows.
    pub const ALL: [Self; SETTINGS_COUNT] = [
        Self::WakeMode,
        Self::DistancePreset,
        Self::Brightness,
        Self::Parallax,
        Self::LightHome,
        Self::TapSensitivity,
        Self::OfflineFont,
        Self::AboutSystem,
        Self::StockRollback,
    ];

    /// Resolve a row from its `0..SETTINGS_COUNT` index.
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
            7 => Some(Self::AboutSystem),
            8 => Some(Self::StockRollback),
            _ => None,
        }
    }

    /// Zero-based row index (`0..SETTINGS_COUNT`).
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Primary Chinese label displayed for this setting row.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::WakeMode => "自动亮屏",
            Self::DistancePreset => "焦平面距离",
            Self::Brightness => "波导亮度",
            Self::Parallax => "空间视差强度",
            Self::LightHome => "桌面轻打扰",
            Self::TapSensitivity => "轻敲灵敏度",
            Self::OfflineFont => "离线中文字库",
            Self::AboutSystem => "关于系统",
            Self::StockRollback => "安全回退原厂 OS",
        }
    }

    /// Vector icon paired with this setting row given the current [`SystemSnapshot`].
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
            // `Icon::AppReader` is the open-book vector glyph in `orange-icons`.
            Self::OfflineFont => Icon::AppReader,
            Self::AboutSystem => Icon::Glasses,
            Self::StockRollback => Icon::Rollback,
        }
    }
}

/// Snapshot of the subset of [`SystemSnapshot`] fields rendered by [`SettingsApp`],
/// cached so `OrangeApp::state_hash(&self, hasher)` detects any displayed setting change
/// without waking the GPU on unrelated telemetry ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct CachedDisplayedSettings {
    wake_mode: WakeMode,
    distance_preset: u8,
    brightness: u8,
    parallax_pct: u8,
    light_home: bool,
    tap_sensitivity: u8,
    font_ready: bool,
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
            ble_connected: sys.ble_connected,
            battery_left_pct: sys.battery_left_pct,
            battery_right_pct: sys.battery_right_pct,
        }
    }
}

/// Projected 2.5D optical transform for a single row on the virtual curved canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
struct RowProjection {
    screen_y: f32,
    scale: f32,
    depth: f32,
    opacity: f32,
    pitch_tilt: f32,
    focus_01: f32,
}

impl RowProjection {
    #[inline]
    fn is_visible(self) -> bool {
        self.opacity > 0.01
    }
}

/// Project row `row_idx` relative to continuous spring scroll position `scroll_pos`.
fn project_row(row_idx: usize, scroll_pos: f32) -> RowProjection {
    let rel = (row_idx as f32) - scroll_pos;
    let abs_rel = libm::fabsf(rel);

    let raw_dy = rel * ROW_SPACING;
    let theta = clamp(raw_dy / CURVE_RADIUS_Y, -1.10, 1.10);
    let screen_y = CENTER_Y + CURVE_RADIUS_Y * libm::sinf(theta);
    let pitch_tilt = -theta * 0.45;

    let focus_01 = 1.0 - smoothstep(0.0, 1.0, abs_rel);
    let far_t = smoothstep(1.0, MAX_VISIBLE_ROW_DIST, abs_rel);

    // Focused center row scales smoothly 0.88 -> 1.05; distant rows shrink subtly further.
    let scale = lerp(0.88, 1.05, focus_01) - 0.06 * far_t;

    // Focused center row floats at `depth::ELEVATED`, receding smoothly off-center.
    let row_depth = if abs_rel <= 1.0 {
        lerp(depth::SURFACE, depth::ELEVATED, focus_01)
    } else {
        lerp(depth::SURFACE, depth::CHROME, far_t)
    };

    // Progressive optical dimming + soft culling past visible canvas span.
    let dist_fade = 1.0 - smoothstep(0.85, MAX_VISIBLE_ROW_DIST, abs_rel);
    let opacity = clamp01(lerp(0.70, 1.0, focus_01) * dist_fade);

    RowProjection {
        screen_y,
        scale,
        depth: row_depth,
        opacity,
        pitch_tilt,
        focus_01,
    }
}

/// Virtual Large-Screen Settings application (`AppId::Settings`).
#[derive(Debug, Clone)]
pub struct SettingsApp {
    selected_idx: usize,
    scroll_spring: Spring1D,
    rollback_armed: bool,
    about_show_ble: bool,
    pulse_row: Option<usize>,
    pulse_revision: u32,
    exiting: bool,
    pitch_cooldown_s: f32,
    imu_dt_accum: f32,
    cached: CachedDisplayedSettings,
}

impl Default for SettingsApp {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl SettingsApp {
    /// Construct a fresh [`SettingsApp`] focused at row `0` (`自动亮屏`) with a settled spring.
    pub const fn new() -> Self {
        Self {
            selected_idx: 0,
            scroll_spring: Spring1D::new(0.0, SpringPreset::Snappy),
            rollback_armed: false,
            about_show_ble: false,
            pulse_row: None,
            pulse_revision: 0,
            exiting: false,
            pitch_cooldown_s: 0.0,
            imu_dt_accum: 0.0,
            cached: CachedDisplayedSettings::DEFAULT,
        }
    }

    /// Currently selected row index (`0..SETTINGS_COUNT`).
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

    /// Current continuous scroll spring value in row units.
    #[inline]
    pub const fn scroll_position(&self) -> f32 {
        self.scroll_spring.value()
    }

    /// Returns `true` when the vertical scroll spring has completely settled.
    #[inline]
    pub fn is_scroll_settled(&self) -> bool {
        self.scroll_spring.is_settled(Spring1D::DEFAULT_EPS)
    }

    /// Returns `true` when the Stock OS rollback row is awaiting a second confirmation.
    #[inline]
    pub const fn is_rollback_armed(&self) -> bool {
        self.rollback_armed
    }

    /// Returns `true` when [`SettingRow::AboutSystem`] is currently showing BLE status rather
    /// than dual-battery percentages on its right-side badge.
    #[inline]
    pub const fn about_shows_ble(&self) -> bool {
        self.about_show_ble
    }

    /// Format the focused single-line live system summary for [`SettingRow::AboutSystem`]
    /// into a stack buffer with zero heap allocation (e.g. `"OS 0.5 · 中文字库 · BLE已连"`).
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

    /// Step selection by signed `delta` clamped to `[0, SETTINGS_COUNT - 1]`.
    fn step_selection(&mut self, delta: i32, anim: &mut DefaultAnimBank) {
        if delta == 0 {
            return;
        }
        let max_idx = (SETTINGS_COUNT - 1) as i32;
        let next_idx = (self.selected_idx as i32).saturating_add(delta).clamp(0, max_idx) as usize;
        if next_idx == self.selected_idx {
            return;
        }

        let prev_pos = self.scroll_spring.value();
        self.selected_idx = next_idx;
        self.scroll_spring.set_target(next_idx as f32);
        // Scrolling away from any row always cancels pending rollback confirmation.
        self.rollback_armed = false;

        // Mirror scroll target into `AnimBank` so `DirtyTracker` stays at 60 Hz until settled.
        if anim.get(ANIM_SCROLL_SYNC).is_none() {
            anim.snap(ANIM_SCROLL_SYNC, prev_pos);
        }
        let _ = anim.spring(ANIM_SCROLL_SYNC, next_idx as f32, SpringPreset::Snappy);
    }

    /// Fire a crisp `1.0 -> ~1.16 -> 1.0` tactile pulse on the active setting row via `AnimBank`.
    fn trigger_value_pulse(&mut self, anim: &mut DefaultAnimBank) {
        self.pulse_row = Some(self.selected_idx);
        self.pulse_revision = self.pulse_revision.wrapping_add(1);
        anim.snap(ANIM_VALUE_PULSE, 1.0);
        let _ = anim.spring(ANIM_VALUE_PULSE, 1.0, SpringPreset::Bouncy);
        anim.impulse(ANIM_VALUE_PULSE, VALUE_PULSE_IMPULSE);
    }

    /// Activate the currently focused setting row, emitting the corresponding `ShellCmd` if any.
    fn activate_selected(
        &mut self,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        let mut pulsed = true;
        let delta = match self.selected_row() {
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
            self.trigger_value_pulse(anim);
        }

        if let Some(d) = delta {
            let _ = cmds.push(ShellCmd::UpdateSetting(d));
        }
    }

    /// Handle optional gentle head-pitch browsing beyond `±12°` with anti-jitter cooldown.
    fn handle_imu_pitch(&mut self, pitch_deg: f32, dt_s: f32, anim: &mut DefaultAnimBank) {
        let safe_dt = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s
        } else {
            0.0
        };
        if safe_dt > 0.0 {
            if self.pitch_cooldown_s > 0.0 {
                self.pitch_cooldown_s = (self.pitch_cooldown_s - safe_dt).max(0.0);
            }
            self.imu_dt_accum += safe_dt;
        }

        if !pitch_deg.is_finite() {
            return;
        }

        // Ignore subtle head movement and downward confirm nods inside the ±12° deadzone.
        if libm::fabsf(pitch_deg) <= HEAD_PITCH_DEADZONE_DEG {
            return;
        }

        if self.pitch_cooldown_s > 0.0 {
            return;
        }

        // Standard IMU convention (`orange-imu`): `-pitch` = looking down -> next row (+1),
        // `+pitch` = looking up -> previous row (-1).
        let step = if pitch_deg < -HEAD_PITCH_DEADZONE_DEG {
            1
        } else {
            -1
        };

        let prev_idx = self.selected_idx;
        self.step_selection(step, anim);
        if self.selected_idx != prev_idx {
            self.pitch_cooldown_s = HEAD_PITCH_COOLDOWN_S;
            self.imu_dt_accum = 0.0;
        }
    }

    /// Format the right-hand value label for `row` into a stack buffer with zero heap allocation.
    fn format_row_value(&self, row: SettingRow, sys: &SystemSnapshot, out: &mut String<32>) {
        out.clear();
        match row {
            SettingRow::WakeMode => {
                let _ = out.push_str(sys.wake_mode_label());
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
                let _ = out.push_str(if sys.light_home { "已开启" } else { "标准" });
            }
            SettingRow::TapSensitivity => {
                let _ = out.push_str(sys.tap_sensitivity_label());
            }
            SettingRow::OfflineFont => {
                let _ = out.push_str(if sys.font_ready {
                    "已就绪"
                } else {
                    "内置回退"
                });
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
                    let _ = write!(out, "L{l_pct}% R{r_pct}%");
                }
            }
            SettingRow::StockRollback => {
                let _ = out.push_str(if self.rollback_armed {
                    "再次点击确认回退"
                } else {
                    "点击回退"
                });
            }
        }
    }

    /// Render a single de-cardified setting row at its projected 2.5D transform.
    fn render_row<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        row: SettingRow,
        proj: RowProjection,
        sys: &SystemSnapshot,
        value_pulse: f32,
    ) {
        let armed_rollback = row == SettingRow::StockRollback && self.rollback_armed;
        let is_about = row == SettingRow::AboutSystem;
        let focus = proj.focus_01;
        let row_pulse = if self.pulse_row == Some(row.index()) {
            value_pulse
        } else {
            1.0
        };

        let icon_luma = if armed_rollback {
            luma::BRIGHT
        } else {
            luma::lerp_luma(luma::DIM, luma::BRIGHT, focus)
        };
        let label_luma = luma::lerp_luma(luma::TEXT, luma::BRIGHT, focus);
        let value_luma = if armed_rollback {
            luma::BRIGHT
        } else if (row == SettingRow::OfflineFont && !sys.font_ready)
            || (is_about && self.about_show_ble && !sys.ble_connected)
        {
            luma::lerp_luma(luma::SUBTLE, luma::TEXT, focus)
        } else {
            luma::lerp_luma(luma::DIM, luma::BRIGHT, focus)
        };

        let mut val_buf: String<32> = String::new();
        self.format_row_value(row, sys, &mut val_buf);

        // Only set 2.5D tilt while actively scrolling and measurably non-zero; keeping static/zero
        // rows at `Tilt25D::ZERO` avoids redundant `set_tilt` calls and preserves StereoTrack replay.
        let tilt = if self.is_scroll_settled() || self.exiting {
            Tilt25D::ZERO
        } else {
            let speed_t = clamp01(libm::fabsf(self.scroll_spring.velocity()) / 4.0);
            let eff_pitch = proj.pitch_tilt * speed_t;
            if libm::fabsf(eff_pitch) <= 1e-3 {
                Tilt25D::ZERO
            } else {
                Tilt25D::new(eff_pitch, 0.0, 0.0)
            }
        };

        let layer = VisualProps {
            depth: proj.depth,
            opacity: proj.opacity,
            offset_x: VIEWPORT_CX,
            offset_y: proj.screen_y,
            scale: proj.scale,
            tilt,
        };

        painter.with_layer(layer, |p| {
            // Left vector icon (pops subtly with `row_pulse` on confirmation)
            p.draw_icon(
                row.icon(sys),
                -ROW_HALF_W + 16.0,
                0.0,
                19.0 * row_pulse,
                0.0,
                icon_luma,
                255,
            );

            // Chinese setting label
            p.draw_text(
                row.label(),
                -ROW_HALF_W + 40.0,
                0.0,
                16,
                label_luma,
                255,
                TextAlign::Left,
            );

            // Right-aligned current value / confirmation prompt (scales around its right anchor on pulse)
            let val_x = ROW_HALF_W - 10.0;
            if libm::fabsf(row_pulse - 1.0) > 1e-4 {
                let parent_scale = p.current().scale;
                let pulse_layer = VisualProps::IDENTITY
                    .with_scale(row_pulse)
                    .with_offset(val_x * parent_scale * (1.0 - row_pulse), 0.0);
                p.with_layer(pulse_layer, |vp| {
                    vp.draw_text(
                        val_buf.as_str(),
                        val_x,
                        0.0,
                        15,
                        value_luma,
                        255,
                        TextAlign::Right,
                    );
                });
            } else {
                p.draw_text(
                    val_buf.as_str(),
                    val_x,
                    0.0,
                    15,
                    value_luma,
                    255,
                    TextAlign::Right,
                );
            }

            // Crisp single-line live system summary under "关于系统" when focused (zero allocation)
            if is_about && focus > 0.25 {
                let summary_vis = smoothstep(0.25, 1.0, focus);
                let mut summary_buf: String<48> = String::new();
                Self::format_about_summary(sys, &mut summary_buf);
                p.draw_text(
                    summary_buf.as_str(),
                    -ROW_HALF_W + 40.0,
                    15.5,
                    11,
                    luma::DIM,
                    luma::scale_alpha(230, summary_vis),
                    TextAlign::Left,
                );
            }

            // De-cardified center-focus optical accent: minimal bottom hairline + subtle corner ticks
            if focus > 0.04 {
                let extra_h = if is_about { lerp(0.0, 8.5, focus) } else { 0.0 };
                let line_y = 15.0 + extra_h;
                let line_hw = lerp(ROW_HALF_W * 0.22, ROW_HALF_W - 6.0, focus);
                let line_w = if armed_rollback { 1.6 } else { 1.2 };
                let line_alpha = luma::scale_alpha(if armed_rollback { 255 } else { 225 }, focus);
                p.stroke_line(
                    -line_hw,
                    line_y,
                    line_hw,
                    line_y,
                    line_w,
                    true,
                    luma::BRIGHT,
                    line_alpha,
                );

                let tick_luma = if armed_rollback {
                    luma::BRIGHT
                } else {
                    luma::TEXT
                };
                let tick_alpha = luma::scale_alpha(if armed_rollback { 235 } else { 150 }, focus);
                draw_focus_brackets_at(
                    p,
                    0.0,
                    extra_h * 0.5,
                    ROW_HALF_W * 2.0 + 8.0,
                    31.0 + extra_h,
                    5.5,
                    1.1,
                    tick_luma,
                    tick_alpha,
                );
            }
        });
    }

    /// Render the whisper-minimal right-hand scroll rail inside the clear mid-band.
    fn render_scroll_rail<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        scroll_pos: f32,
    ) {
        let rail_x = VIEWPORT_CX + ROW_HALF_W + 26.0;
        let rail_top = 66.0;
        let rail_h = 100.0;
        let rail_bottom = rail_top + rail_h;

        let frac = clamp01(scroll_pos / ((SETTINGS_COUNT - 1) as f32));
        let thumb_h = 18.0;
        let thumb_y0 = rail_top + (rail_h - thumb_h) * frac;

        painter.with_abs_depth(depth::CHROME, |p| {
            p.stroke_line(rail_x, rail_top, rail_x, rail_bottom, 1.0, true, luma::SUBTLE, 95);
            p.stroke_line(
                rail_x,
                thumb_y0,
                rail_x,
                thumb_y0 + thumb_h,
                2.0,
                true,
                luma::TEXT,
                215,
            );
        });
    }

    /// Render the minimal floating header (`Icon::AppSettings` + `"系统设置"`) above edge fade.
    fn render_header<B: RenderBackend>(&self, painter: &mut StereoPainter<'_, B>) {
        let left_x = VIEWPORT_CX - ROW_HALF_W;
        let right_x = VIEWPORT_CX + ROW_HALF_W;
        let header_y = 18.0;

        let mut idx_buf: String<12> = String::new();
        let _ = write!(idx_buf, "{} / {}", self.selected_idx + 1, SETTINGS_COUNT);

        painter.with_abs_depth(depth::CHROME, |p| {
            p.draw_icon(
                Icon::AppSettings,
                left_x + 10.0,
                header_y,
                15.0,
                0.0,
                luma::TEXT,
                235,
            );
            p.draw_text(
                "系统设置",
                left_x + 24.0,
                header_y,
                14,
                luma::TEXT,
                240,
                TextAlign::Left,
            );
            p.draw_text(
                idx_buf.as_str(),
                right_x - 8.0,
                header_y,
                12,
                luma::DIM,
                200,
                TextAlign::Right,
            );
        });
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
            imu_pointer: false,
            uses_imu_spatial: true,
            continuous_render: false,
            allow_nod_confirm: true,
        }
    }

    fn on_enter(&mut self, sys: &SystemSnapshot) {
        self.sync_snapshot(sys);
        self.rollback_armed = false;
        self.pulse_row = None;
        self.exiting = false;
        self.pitch_cooldown_s = 0.0;
        self.imu_dt_accum = 0.0;
        self.scroll_spring.snap(self.selected_idx as f32);
    }

    fn on_exit(&mut self) {
        self.rollback_armed = false;
        self.pulse_row = None;
        self.exiting = true;
        self.pitch_cooldown_s = 0.0;
        self.imu_dt_accum = 0.0;
        // Preserve current `scroll_spring` position so `CloseToHub` shrinks smoothly without a frame-0 pop.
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
            AppInput::CrownRotate(steps) => {
                self.step_selection(i32::from(steps), anim);
            }
            AppInput::CrownPress | AppInput::TempleTap | AppInput::NodConfirm => {
                self.activate_selected(sys, anim, cmds);
            }
            AppInput::ImuMotion {
                pitch_deg, dt_s, ..
            } => {
                self.handle_imu_pitch(pitch_deg, dt_s, anim);
            }
            AppInput::PointerClick(_) => {}
        }
    }

    fn tick(
        &mut self,
        dt_s: f32,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
        self.sync_snapshot(sys);

        if self.pulse_row.is_some() && anim.get(ANIM_VALUE_PULSE).is_none() {
            self.pulse_row = None;
        }

        if !dt_s.is_finite() || dt_s <= 0.0 {
            return;
        }

        let remaining_dt = (dt_s - self.imu_dt_accum).max(0.0);
        self.imu_dt_accum = 0.0;
        if self.pitch_cooldown_s > 0.0 && remaining_dt > 0.0 {
            self.pitch_cooldown_s = (self.pitch_cooldown_s - remaining_dt).max(0.0);
        }

        if !self.scroll_spring.is_settled(Spring1D::DEFAULT_EPS) {
            self.scroll_spring.step(dt_s);
            if self.scroll_spring.is_settled(Spring1D::DEFAULT_EPS) {
                self.scroll_spring.snap(self.scroll_spring.target());
            }
        }
    }

    fn state_hash(&self, hasher: &mut StateHasher) {
        hasher.write_u8(AppId::Settings.as_u8());
        hasher.write_u8(self.selected_idx as u8);
        hasher.write_f32_quantized(self.scroll_spring.value(), SCROLL_HASH_QUANT);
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
        // Only hash live AboutSystem telemetry (battery / BLE) when AboutSystem is on-screen so
        // off-screen telemetry ticks never wake the GPU needlessly.
        if project_row(SettingRow::AboutSystem.index(), self.scroll_spring.value()).is_visible() {
            hasher.write_bool(self.cached.ble_connected);
            hasher.write_u8(self.cached.battery_left_pct);
            hasher.write_u8(self.cached.battery_right_pct);
        }
    }

    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _hits: &mut HitTable<32>,
    ) {
        self.sync_snapshot(sys);

        // Keep the anim-bank scroll mirror synchronized with `scroll_spring` while active so
        // `DirtyTracker` runs at 60 Hz while moving and immediately gates to zero idle redraws
        // once settled. Skip touching `AnimBank` while rendering as an outgoing `CloseToHub` layer.
        if !self.exiting {
            if self.is_scroll_settled() {
                anim.snap(ANIM_SCROLL_SYNC, self.selected_idx as f32);
            } else {
                let _ =
                    anim.spring(ANIM_SCROLL_SYNC, self.selected_idx as f32, SpringPreset::Snappy);
            }
        }

        // Sample optional tactile value-change pulse (`1.0 -> ~1.16 -> 1.0`) without spawning
        // slots while idle or during outgoing `CloseToHub` transitions.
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

        let scroll_pos = self.scroll_spring.value();

        // Precompute projections and draw back-to-front (off-center rows first, focused row last)
        // so the elevated focal row always composites cleanly on top.
        let mut order = [0usize; SETTINGS_COUNT];
        let mut projections = [RowProjection {
            screen_y: CENTER_Y,
            scale: 1.0,
            depth: depth::SURFACE,
            opacity: 0.0,
            pitch_tilt: 0.0,
            focus_01: 0.0,
        }; SETTINGS_COUNT];

        for i in 0..SETTINGS_COUNT {
            order[i] = i;
            projections[i] = project_row(i, scroll_pos);
        }

        // Insertion sort by descending distance from `scroll_pos` (9 elements, zero allocation).
        for i in 1..SETTINGS_COUNT {
            let key = order[i];
            let key_dist = libm::fabsf((key as f32) - scroll_pos);
            let mut j = i;
            while j > 0 && libm::fabsf((order[j - 1] as f32) - scroll_pos) < key_dist {
                order[j] = order[j - 1];
                j -= 1;
            }
            order[j] = key;
        }

        for &idx in &order {
            let proj = projections[idx];
            if !proj.is_visible() {
                continue;
            }
            if let Some(row) = SettingRow::from_index(idx) {
                self.render_row(painter, row, proj, sys, value_pulse);
            }
        }

        self.render_scroll_rail(painter, scroll_pos);

        // Dissolve top/bottom scrolled rows seamlessly into waveguide air.
        painter.apply_edge_fade(0.0, 0.0, EDGE_FADE_TOP, EDGE_FADE_BOTTOM);

        // Minimal header rendered above the edge fade so title & icon remain razor-crisp.
        self.render_header(painter);
    }
}

#[cfg(test)]
mod tests {
    use std::string::String as StdString;
    use std::vec::Vec as StdVec;

    use orange_ui::{DirtyTracker, RectF};

    use super::*;

    #[derive(Debug, Clone, PartialEq)]
    enum MockCmd {
        SetTilt(Tilt25D),
        StrokeRect,
        FillRect,
        StrokeLine {
            x0: f32,
            y0: f32,
            x1: f32,
            y1: f32,
            luma: u8,
            alpha: u8,
            depth: f32,
        },
        StrokePolyline {
            pts_len: usize,
            luma: u8,
            alpha: u8,
            depth: f32,
        },
        DrawIcon {
            icon: Icon,
            cx: f32,
            cy: f32,
            size: f32,
            luma: u8,
            alpha: u8,
            depth: f32,
        },
        DrawText {
            text: StdString,
            x: f32,
            y: f32,
            size_px: u8,
            luma: u8,
            alpha: u8,
            align: TextAlign,
            depth: f32,
        },
        EdgeFade(f32, f32, f32, f32),
    }

    #[derive(Default)]
    struct MockBackend {
        cmds: StdVec<MockCmd>,
        current_depth: f32,
    }

    impl RenderBackend for MockBackend {
        fn clear(&mut self, _luma: u8) {}
        fn set_eye(&mut self, _eye_sign: f32, _parallax_scale: f32) {}
        fn set_depth(&mut self, depth_px: f32) {
            self.current_depth = depth_px;
        }
        fn set_clip(&mut self, _clip: Option<RectF>) {}
        fn set_tilt(&mut self, tilt: Tilt25D) {
            self.cmds.push(MockCmd::SetTilt(tilt));
        }
        fn fill_rect(&mut self, _r: RectF, _radius: f32, _luma: u8, _alpha: u8) {
            self.cmds.push(MockCmd::FillRect);
        }
        fn stroke_rect(
            &mut self,
            _r: RectF,
            _radius: f32,
            _stroke_w: f32,
            _luma: u8,
            _alpha: u8,
        ) {
            self.cmds.push(MockCmd::StrokeRect);
        }
        fn fill_linear_grad_rect(
            &mut self,
            _r: RectF,
            _radius: f32,
            _p0: (f32, f32),
            _p1: (f32, f32),
            _luma0: u8,
            _luma1: u8,
            _alpha0: u8,
            _alpha1: u8,
        ) {
        }
        fn fill_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _luma: u8, _alpha: u8) {}
        fn stroke_circle(
            &mut self,
            _cx: f32,
            _cy: f32,
            _r: f32,
            _stroke_w: f32,
            _luma: u8,
            _alpha: u8,
        ) {
        }
        fn stroke_arc(
            &mut self,
            _cx: f32,
            _cy: f32,
            _r: f32,
            _start_rad: f32,
            _sweep_rad: f32,
            _stroke_w: f32,
            _luma: u8,
            _alpha: u8,
        ) {
        }
        fn stroke_line(
            &mut self,
            x0: f32,
            y0: f32,
            x1: f32,
            y1: f32,
            _stroke_w: f32,
            _round_caps: bool,
            luma: u8,
            alpha: u8,
        ) {
            self.cmds.push(MockCmd::StrokeLine {
                x0,
                y0,
                x1,
                y1,
                luma,
                alpha,
                depth: self.current_depth,
            });
        }
        fn fill_poly(&mut self, _pts: &[(f32, f32)], _luma: u8, _alpha: u8) {}
        fn stroke_polyline(
            &mut self,
            pts: &[(f32, f32)],
            _stroke_w: f32,
            _closed: bool,
            luma: u8,
            alpha: u8,
        ) {
            self.cmds.push(MockCmd::StrokePolyline {
                pts_len: pts.len(),
                luma,
                alpha,
                depth: self.current_depth,
            });
        }
        fn draw_icon(
            &mut self,
            icon: Icon,
            cx: f32,
            cy: f32,
            size: f32,
            _rot_rad: f32,
            luma: u8,
            alpha: u8,
        ) {
            self.cmds.push(MockCmd::DrawIcon {
                icon,
                cx,
                cy,
                size,
                luma,
                alpha,
                depth: self.current_depth,
            });
        }
        fn draw_text(
            &mut self,
            text: &str,
            x: f32,
            y: f32,
            size_px: u8,
            luma: u8,
            alpha: u8,
            align: TextAlign,
        ) {
            self.cmds.push(MockCmd::DrawText {
                text: StdString::from(text),
                x,
                y,
                size_px,
                luma,
                alpha,
                align,
                depth: self.current_depth,
            });
        }
        fn draw_text_sweep(
            &mut self,
            _text: &str,
            _x: f32,
            _y: f32,
            _size_px: u8,
            _progress_01: f32,
            _feather_px: f32,
            _bright_luma: u8,
            _dim_luma: u8,
            _alpha: u8,
            _align: TextAlign,
        ) {
        }
        fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
            ((text.chars().count() as f32) * (size_px as f32) * 0.65, size_px as f32)
        }
        fn apply_radial_dim(
            &mut self,
            _cx: f32,
            _cy: f32,
            _outer_r: f32,
            _inner_factor: f32,
            _alpha: u8,
        ) {
        }
        fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
            self.cmds.push(MockCmd::EdgeFade(left, right, top, bottom));
        }
    }

    fn compute_hash(app: &SettingsApp) -> u64 {
        let mut h = StateHasher::new();
        app.state_hash(&mut h);
        h.finish()
    }

    fn settle_app(app: &mut SettingsApp, sys: &SystemSnapshot, anim: &mut DefaultAnimBank) {
        let mut cmds = ShellCmdQueue::new();
        for _ in 0..180 {
            anim.begin_frame(1.0 / 60.0);
            app.tick(1.0 / 60.0, sys, anim, &mut cmds);
            anim.end_frame();
        }
        assert!(app.is_scroll_settled());
    }

    #[test]
    fn metadata_and_capabilities_match_spec() {
        let app = SettingsApp::new();
        assert_eq!(app.id(), AppId::Settings);
        assert_eq!(
            app.capabilities(),
            AppCapabilities {
                imu_pointer: false,
                uses_imu_spatial: true,
                continuous_render: false,
                allow_nod_confirm: true,
            }
        );
        assert_eq!(SettingRow::ALL.len(), SETTINGS_COUNT);
        for (i, row) in SettingRow::ALL.iter().enumerate() {
            assert_eq!(SettingRow::from_index(i), Some(*row));
            assert_eq!(row.index(), i);
        }
        assert_eq!(SettingRow::from_index(SETTINGS_COUNT), None);
    }

    #[test]
    fn crown_scrolling_bounds_and_spring_settlement() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();

        app.on_enter(&sys);
        assert_eq!(app.selected_index(), 0);
        assert!(app.is_scroll_settled());

        // Clamp at lower bound (0)
        app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_index(), 0);
        assert!(app.is_scroll_settled());
        app.on_input(AppInput::CrownRotate(i16::MIN), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_index(), 0);

        // Step forward smoothly
        app.on_input(AppInput::CrownRotate(3), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_index(), 3);
        assert!(!app.is_scroll_settled());

        // Advance one frame: spring moves smoothly without teleporting
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        assert!(app.scroll_position() > 0.0 && app.scroll_position() < 3.0);

        settle_app(&mut app, &sys, &mut anim);
        assert!((app.scroll_position() - 3.0).abs() < 1e-6);

        // Clamp at upper bound (8)
        app.on_input(AppInput::CrownRotate(100), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_index(), SETTINGS_COUNT - 1);
        app.on_input(AppInput::CrownRotate(i16::MAX), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_index(), SETTINGS_COUNT - 1);

        settle_app(&mut app, &sys, &mut anim);
        assert!((app.scroll_position() - (SETTINGS_COUNT - 1) as f32).abs() < 1e-6);
    }

    #[test]
    fn imu_head_pitch_deadzone_and_cooldown() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        app.on_enter(&sys);

        // Subtle head movement & nod peak (-11.5°) inside ±12° deadzone must NOT scroll.
        for pitch in [0.0, 5.0, -8.0, -11.5, 12.0, -12.0, f32::NAN, f32::INFINITY] {
            app.on_input(
                AppInput::ImuMotion {
                    yaw_deg: 0.0,
                    pitch_deg: pitch,
                    roll_deg: 0.0,
                    yaw_rate_dps: 0.0,
                    pitch_rate_dps: 0.0,
                    dt_s: 0.016,
                },
                &sys,
                &mut anim,
                &mut cmds,
            );
        }
        assert_eq!(app.selected_index(), 0);

        // Decisive downward pitch (-15°) steps down by 1 row.
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: 0.0,
                pitch_deg: -15.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: -20.0,
                dt_s: 0.016,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        assert_eq!(app.selected_index(), 1);

        // Immediate repeated packet within cooldown must NOT step again.
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: 0.0,
                pitch_deg: -16.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: 0.10,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        assert_eq!(app.selected_index(), 1);

        // After cooldown elapses, another downward pitch steps to row 2.
        app.tick(HEAD_PITCH_COOLDOWN_S, &sys, &mut anim, &mut cmds);
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: 0.0,
                pitch_deg: -15.5,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: 0.016,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        assert_eq!(app.selected_index(), 2);

        // Wait cooldown, then decisive upward pitch (+16°) steps back up to row 1.
        app.tick(HEAD_PITCH_COOLDOWN_S, &sys, &mut anim, &mut cmds);
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: 0.0,
                pitch_deg: 16.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 18.0,
                dt_s: 0.016,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        assert_eq!(app.selected_index(), 1);
    }

    #[test]
    fn every_setting_row_emits_expected_setting_delta() {
        let mut app = SettingsApp::new();
        let mut sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        app.on_enter(&sys);

        let inputs = [AppInput::CrownPress, AppInput::TempleTap, AppInput::NodConfirm];

        // Row 0: WakeMode -> CycleWakeMode (test all 3 activation gestures)
        for &inp in &inputs {
            let mut cmds = ShellCmdQueue::new();
            app.on_input(inp, &sys, &mut anim, &mut cmds);
            assert_eq!(cmds.len(), 1);
            assert!(matches!(
                cmds[0],
                ShellCmd::UpdateSetting(SettingDelta::CycleWakeMode)
            ));
        }

        // Row 1: DistancePreset -> CycleDistancePreset
        let mut cmds = ShellCmdQueue::new();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::CycleDistancePreset)]
        ));

        // Row 2: Brightness -> StepBrightness(+35), and wrapping at peak (255 -> 45)
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        sys.brightness = 210;
        app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::StepBrightness(35))]
        ));

        cmds.clear();
        sys.brightness = 255;
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::StepBrightness(delta))] if 255 + delta == BRIGHTNESS_WRAP_MIN as i16
        ));

        // Row 3: Parallax -> CycleParallax
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        app.on_input(AppInput::NodConfirm, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::CycleParallax)]
        ));

        // Row 4: LightHome -> ToggleLightHome
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::ToggleLightHome)]
        ));

        // Row 5: TapSensitivity -> CycleTapSensitivity
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::CycleTapSensitivity)]
        ));

        // Row 6: OfflineFont -> read-only status readout (emits nothing)
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_row(), SettingRow::OfflineFont);
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(cmds.is_empty());

        // Row 7: AboutSystem -> toggles battery vs BLE right-side badge (emits no ShellCmd)
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_row(), SettingRow::AboutSystem);
        assert_eq!(app.selected_index(), 7);
        assert!(!app.about_shows_ble());
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(cmds.is_empty());
        assert!(app.about_shows_ble());
        app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
        assert!(cmds.is_empty());
        assert!(!app.about_shows_ble());

        // Row 8: StockRollback -> requires two confirmations
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_row(), SettingRow::StockRollback);
        assert_eq!(app.selected_index(), 8);
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(cmds.is_empty());
        assert!(app.is_rollback_armed());
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::RequestStockRollback)]
        ));
        assert!(!app.is_rollback_armed());
    }

    #[test]
    fn rollback_two_step_safety_cancels_on_scroll_and_exit() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();

        app.on_enter(&sys);
        app.on_input(AppInput::CrownRotate(8), &sys, &mut anim, &mut cmds);
        assert_eq!(app.selected_row(), SettingRow::StockRollback);

        // First press arms without emitting rollback.
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(app.is_rollback_armed());
        assert!(cmds.is_empty());

        // Scrolling away immediately disarms rollback.
        app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
        assert!(!app.is_rollback_armed());

        // Returning to Rollback requires two presses again!
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
        assert!(app.is_rollback_armed());
        assert!(cmds.is_empty());

        // Leaving the app also disarms rollback safely.
        app.on_exit();
        assert!(!app.is_rollback_armed());

        app.on_enter(&sys);
        app.on_input(AppInput::NodConfirm, &sys, &mut anim, &mut cmds);
        assert!(app.is_rollback_armed());
        assert!(cmds.is_empty());

        // Second confirmation emits RequestStockRollback and disarms.
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(!app.is_rollback_armed());
        assert!(matches!(
            cmds.as_slice(),
            [ShellCmd::UpdateSetting(SettingDelta::RequestStockRollback)]
        ));
    }

    #[test]
    fn idle_state_hash_stability_and_displayed_field_sensitivity() {
        let mut app = SettingsApp::new();
        let mut sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut tracker = DirtyTracker::new();

        app.on_enter(&sys);

        // Initial render commits first frame.
        let mut backend = MockBackend::default();
        let mut hits = HitTable::new();
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        let h0 = compute_hash(&app);
        tracker.update(h0, anim.has_active(), app.capabilities().continuous_render);
        assert!(tracker.needs_render());
        tracker.mark_rendered();

        // Repeated idle ticks & subtle head jitter within deadzone -> zero redraws!
        for _ in 0..30 {
            anim.begin_frame(1.0 / 60.0);
            app.on_input(
                AppInput::ImuMotion {
                    yaw_deg: 2.0,
                    pitch_deg: 4.5,
                    roll_deg: -1.0,
                    yaw_rate_dps: 0.5,
                    pitch_rate_dps: 0.2,
                    dt_s: 1.0 / 60.0,
                },
                &sys,
                &mut anim,
                &mut cmds,
            );
            app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
            anim.end_frame();

            let h = compute_hash(&app);
            assert_eq!(h, h0);
            tracker.update(h, anim.has_active(), app.capabilities().continuous_render);
            assert!(!tracker.needs_render(), "idle settings must not redraw");
        }

        // Unrelated SystemSnapshot telemetry changes must NOT invalidate hash.
        sys.second = (sys.second + 1) % 60;
        sys.ambient_lux = 999;
        sys.battery_left_pct = 55;
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        assert_eq!(compute_hash(&app), h0);

        // Every displayed setting field MUST change state_hash.
        let mut prev = h0;
        let mutations: [fn(&mut SystemSnapshot); 7] = [
            |s| s.wake_mode = WakeMode::HeadDown,
            |s| s.distance_preset = 2,
            |s| s.brightness = 140,
            |s| s.parallax_pct = 140,
            |s| s.light_home = true,
            |s| s.tap_sensitivity = 2,
            |s| s.font_ready = true,
        ];
        for mutate in mutations {
            mutate(&mut sys);
            app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
            let next = compute_hash(&app);
            assert_ne!(next, prev);
            prev = next;
        }

        // Scrolling wakes spring, changes hash, and returns to zero-redraw idle once settled.
        app.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        assert_ne!(compute_hash(&app), prev);
        assert!(anim.has_active());

        settle_app(&mut app, &sys, &mut anim);
        let settled_h = compute_hash(&app);
        tracker.update(
            settled_h,
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        tracker.mark_rendered();

        anim.begin_frame(1.0 / 60.0);
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        anim.end_frame();
        tracker.update(
            compute_hash(&app),
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        assert!(!tracker.needs_render());
    }

    #[test]
    fn mock_backend_renders_decardified_curved_list_and_header_above_edge_fade() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot {
            wake_mode: WakeMode::HeadDown,
            brightness: 210, // 82%
            parallax_pct: 120,
            ..Default::default()
        };
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut hits = HitTable::new();

        // Focus row 1 (焦平面距离) so row 0 is above and rows 2/3 are below.
        app.on_enter(&sys);
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        settle_app(&mut app, &sys, &mut anim);

        let mut backend = MockBackend::default();
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }

        // Strict de-cardified optical discipline: zero rectangular card boxes!
        assert!(
            !backend
                .cmds
                .iter()
                .any(|c| matches!(c, MockCmd::StrokeRect | MockCmd::FillRect)),
            "SettingsApp must be de-cardified with no boxed rects"
        );

        // Edge fade applied with exact (0, 0, 42, 34) bounds.
        let fade_pos = backend
            .cmds
            .iter()
            .position(|c| matches!(c, MockCmd::EdgeFade(0.0, 0.0, 42.0, 34.0)))
            .expect("apply_edge_fade(0, 0, 42, 34) must be called");

        // Header (`Icon::AppSettings` + "系统设置") must be painted AFTER edge fade.
        let header_icon_pos = backend
            .cmds
            .iter()
            .position(|c| matches!(c, MockCmd::DrawIcon { icon: Icon::AppSettings, .. }))
            .expect("header Icon::AppSettings missing");
        let header_title_pos = backend
            .cmds
            .iter()
            .position(|c| matches!(c, MockCmd::DrawText { text, .. } if text == "系统设置"))
            .expect("header title missing");
        assert!(header_icon_pos > fade_pos);
        assert!(header_title_pos > fade_pos);

        // Focused row (焦平面距离) is locked at VIEWPORT_CY + 6, ELEVATED depth, BRIGHT luma.
        let focused_label = backend
            .cmds
            .iter()
            .find_map(|c| match c {
                MockCmd::DrawText {
                    text,
                    y,
                    luma,
                    depth,
                    size_px,
                    ..
                } if text == "焦平面距离" => Some((*y, *luma, *depth, *size_px)),
                _ => None,
            })
            .expect("focused label missing");
        assert!((focused_label.0 - CENTER_Y).abs() < 0.01);
        assert_eq!(focused_label.1, luma::BRIGHT);
        assert!((focused_label.2 - depth::ELEVATED).abs() < 1e-4);

        // Off-center neighbor (自动亮屏, row 0) uses HeadDown icon, recedes in depth, dims, shrinks.
        let neighbor_label = backend
            .cmds
            .iter()
            .find_map(|c| match c {
                MockCmd::DrawText {
                    text,
                    y,
                    luma,
                    depth,
                    size_px,
                    ..
                } if text == "自动亮屏" => Some((*y, *luma, *depth, *size_px)),
                _ => None,
            })
            .expect("neighbor label missing");
        assert!(neighbor_label.0 < CENTER_Y - 30.0);
        assert!(neighbor_label.1 < focused_label.1);
        assert!(neighbor_label.2 < focused_label.2);
        assert!(neighbor_label.3 < focused_label.3);

        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawIcon {
                icon: Icon::HeadDown,
                ..
            }
        )));

        // Focused row shows minimal bottom hairline + 4 subtle corner L-ticks (`StrokePolyline`).
        let tick_count = backend
            .cmds
            .iter()
            .filter(|c| {
                matches!(
                    c,
                    MockCmd::StrokePolyline {
                        pts_len: 3,
                        depth,
                        ..
                    } if (*depth - depth::ELEVATED).abs() < 1e-4
                )
            })
            .count();
        assert_eq!(tick_count, 4);

        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::StrokeLine {
                luma: luma::BRIGHT,
                depth,
                ..
            } if (*depth - depth::ELEVATED).abs() < 1e-4
        )));

        // Scroll to bottom row (StockRollback, index 8) & arm confirmation -> renders "再次点击确认回退" + Rollback icon.
        app.on_input(AppInput::CrownRotate(7), &sys, &mut anim, &mut cmds);
        settle_app(&mut app, &sys, &mut anim);
        assert_eq!(app.selected_row(), SettingRow::StockRollback);
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(app.is_rollback_armed());

        backend.cmds.clear();
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawIcon {
                icon: Icon::Rollback,
                ..
            }
        )));
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, luma, .. } if text == "再次点击确认回退" && *luma == luma::BRIGHT
        )));
        // Neighbor row 7 (关于系统) renders above StockRollback, and row 6 (离线中文字库) remains visible.
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, .. } if text == "关于系统"
        )));
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawIcon {
                icon: Icon::AppReader,
                ..
            }
        )));
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, .. } if text == "内置回退"
        )));
    }

    #[test]
    fn all_nine_rows_render_expected_icons_labels_values_and_projection_curve() {
        // Verify curved projection optical invariants across distances.
        let p0 = project_row(3, 3.0);
        let p1 = project_row(4, 3.0);
        let p2 = project_row(5, 3.0);
        let p3 = project_row(6, 3.0);
        assert!((p0.screen_y - CENTER_Y).abs() < 1e-4);
        assert!((p0.scale - 1.05).abs() < 1e-4);
        assert!((p1.scale - 0.88).abs() < 1e-4);
        assert!(p2.scale < p1.scale);
        assert!((p0.depth - depth::ELEVATED).abs() < 1e-4);
        assert!((p1.depth - depth::SURFACE).abs() < 1e-4);
        assert!(p2.depth < p1.depth && p2.depth >= depth::CHROME);
        assert!((p0.opacity - 1.0).abs() < 1e-4);
        assert!(p1.opacity < p0.opacity && p2.opacity < p1.opacity);
        assert!(!p3.is_visible());

        // Verify brightness percentage conversion edge cases.
        assert_eq!(SettingsApp::brightness_to_pct(0), 0);
        assert_eq!(SettingsApp::brightness_to_pct(45), 18);
        assert_eq!(SettingsApp::brightness_to_pct(210), 82);
        assert_eq!(SettingsApp::brightness_to_pct(255), 100);

        // Verify exact row indices: 0..=6 unchanged, AboutSystem = 7, StockRollback = 8.
        assert_eq!(SETTINGS_COUNT, 9);
        assert_eq!(SettingRow::Brightness.index(), 2);
        assert_eq!(SettingRow::OfflineFont.index(), 6);
        assert_eq!(SettingKind::AboutSystem.index(), 7);
        assert_eq!(SettingKind::StockRollback.index(), 8);

        // Verify every single one of the 9 rows renders its icon, Chinese label, and value.
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot {
            wake_mode: WakeMode::HeadUp,
            distance_preset: 0, // 1.5m
            brightness: 210,    // 82%
            parallax_pct: 140,  // 140%
            light_home: true,   // 已开启
            tap_sensitivity: 2, // 高（灵敏）
            font_ready: true,   // 已就绪
            ble_connected: true,
            battery_left_pct: 82,
            battery_right_pct: 82,
            ..Default::default()
        };

        let expected: [(Icon, &str, &str); SETTINGS_COUNT] = [
            (Icon::HeadUp, "自动亮屏", "抬头亮屏"),
            (Icon::FocusDepth, "焦平面距离", "1.5m"),
            (Icon::Brightness, "波导亮度", "82%"),
            (Icon::Glasses, "空间视差强度", "140%"),
            (Icon::DoNotDisturb, "桌面轻打扰", "已开启"),
            (Icon::Handoff, "轻敲灵敏度", "高（灵敏）"),
            (Icon::AppReader, "离线中文字库", "已就绪"),
            (Icon::Glasses, "关于系统", "L82% R82%"),
            (Icon::Rollback, "安全回退原厂 OS", "点击回退"),
        ];

        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut hits = HitTable::new();
        app.on_enter(&sys);

        for (i, &(exp_icon, exp_label, exp_val)) in expected.iter().enumerate() {
            if i > 0 {
                app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
                settle_app(&mut app, &sys, &mut anim);
            }
            let mut backend = MockBackend::default();
            {
                let mut painter = StereoPainter::new(&mut backend);
                app.render(&mut painter, &sys, &mut anim, &mut hits);
            }

            assert!(
                backend.cmds.iter().any(|c| matches!(
                    c,
                    MockCmd::DrawIcon { icon, cy, depth, .. }
                    if *icon == exp_icon && (*cy - CENTER_Y).abs() < 0.01 && (*depth - depth::ELEVATED).abs() < 1e-4
                )),
                "row {i} missing centered icon {exp_icon:?}"
            );
            assert!(
                backend.cmds.iter().any(|c| matches!(
                    c,
                    MockCmd::DrawText { text, y, luma, .. }
                    if text == exp_label && (*y - CENTER_Y).abs() < 0.01 && *luma == luma::BRIGHT
                )),
                "row {i} missing centered label {exp_label}"
            );
            assert!(
                backend.cmds.iter().any(|c| matches!(
                    c,
                    MockCmd::DrawText { text, y, luma, .. }
                    if text == exp_val && (*y - CENTER_Y).abs() < 0.01 && *luma == luma::BRIGHT
                )),
                "row {i} missing centered value {exp_val}"
            );
        }
    }

    #[test]
    fn about_system_row_formats_live_font_ble_and_battery_and_alternates_badge() {
        let mut app = SettingsApp::new();
        let mut sys = SystemSnapshot {
            font_ready: true,
            ble_connected: true,
            battery_left_pct: 84,
            battery_right_pct: 79,
            ..Default::default()
        };
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut hits = HitTable::new();

        // Check all 4 zero-allocation summary combinations.
        let mut buf: String<48> = String::new();
        SettingsApp::format_about_summary(&sys, &mut buf);
        assert_eq!(buf.as_str(), "OS 0.5 · 中文字库 · BLE已连");

        sys.ble_connected = false;
        SettingsApp::format_about_summary(&sys, &mut buf);
        assert_eq!(buf.as_str(), "OS 0.5 · 中文字库 · BLE待机");

        sys.font_ready = false;
        SettingsApp::format_about_summary(&sys, &mut buf);
        assert_eq!(buf.as_str(), "OS 0.5 · ASCII · BLE待机");

        sys.ble_connected = true;
        SettingsApp::format_about_summary(&sys, &mut buf);
        assert_eq!(buf.as_str(), "OS 0.5 · ASCII · BLE已连");

        // Navigate to AboutSystem (index 7) and verify rendered battery badge + focused summary.
        sys.font_ready = true;
        sys.ble_connected = true;
        app.on_enter(&sys);
        app.on_input(AppInput::CrownRotate(7), &sys, &mut anim, &mut cmds);
        settle_app(&mut app, &sys, &mut anim);
        assert_eq!(app.selected_row(), SettingRow::AboutSystem);

        let mut backend = MockBackend::default();
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, .. } if text == "L84% R79%"
        )));
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, size_px, .. }
                if text == "OS 0.5 · 中文字库 · BLE已连" && *size_px <= 12
        )));
        // Strict de-cardified rule still holds on AboutSystem!
        assert!(
            !backend
                .cmds
                .iter()
                .any(|c| matches!(c, MockCmd::StrokeRect | MockCmd::FillRect))
        );

        // Clicking AboutSystem toggles right badge to live BLE status ("BLE已连" / "离线").
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert!(cmds.is_empty());
        assert!(app.about_shows_ble());
        settle_app(&mut app, &sys, &mut anim);

        backend.cmds.clear();
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, .. } if text == "BLE已连"
        )));

        // Disconnecting BLE & falling back to ASCII updates both badge ("离线"), summary, and state_hash!
        let h_before = compute_hash(&app);
        sys.ble_connected = false;
        sys.font_ready = false;
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        assert_ne!(compute_hash(&app), h_before);

        backend.cmds.clear();
        {
            let mut painter = StereoPainter::new(&mut backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, .. } if text == "离线"
        )));
        assert!(backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::DrawText { text, .. } if text == "OS 0.5 · ASCII · BLE待机"
        )));
    }

    #[test]
    fn value_change_tactile_pulse_pops_and_settles_to_zero_redraw() {
        let mut app = SettingsApp::new();
        let mut sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut hits = HitTable::new();
        let mut tracker = DirtyTracker::new();

        // Scroll to Brightness (index 2) and settle completely first.
        app.on_enter(&sys);
        app.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
        settle_app(&mut app, &sys, &mut anim);
        assert_eq!(app.selected_row(), SettingRow::Brightness);
        assert!(!anim.has_active());

        // Capture settled baseline icon size on Brightness row.
        let mut baseline_backend = MockBackend::default();
        {
            let mut painter = StereoPainter::new(&mut baseline_backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        let base_icon_size = baseline_backend
            .cmds
            .iter()
            .find_map(|c| match c {
                MockCmd::DrawIcon {
                    icon: Icon::Brightness,
                    size,
                    ..
                } => Some(*size),
                _ => None,
            })
            .expect("baseline Brightness icon missing");

        // Confirm Brightness -> emits StepBrightness AND launches ANIM_VALUE_PULSE Bouncy impulse!
        cmds.clear();
        app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
        assert_eq!(cmds.len(), 1);
        assert!(anim.has_active(), "confirming setting must wake ANIM_VALUE_PULSE");
        sys.brightness = (sys.brightness as i16 + BRIGHTNESS_STEP).min(255) as u8;

        // Sample first 0.35s (21 frames at 60 Hz): verify ~1.16x peak and visual settle near 1.0x.
        let mut max_pulse = 1.0f32;
        let mut max_icon_size = base_icon_size;
        for _ in 0..21 {
            anim.begin_frame(1.0 / 60.0);
            app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
            let mut backend = MockBackend::default();
            {
                let mut painter = StereoPainter::new(&mut backend);
                app.render(&mut painter, &sys, &mut anim, &mut hits);
            }
            anim.end_frame();

            if let Some(p) = anim.get(ANIM_VALUE_PULSE)
                && p > max_pulse
            {
                max_pulse = p;
            }
            if let Some(sz) = backend.cmds.iter().find_map(|c| match c {
                MockCmd::DrawIcon {
                    icon: Icon::Brightness,
                    size,
                    ..
                } => Some(*size),
                _ => None,
            }) && sz > max_icon_size
            {
                max_icon_size = sz;
            }
        }
        assert!(
            (1.13..=1.20).contains(&max_pulse),
            "expected Bouncy pulse peak around ~1.16x, got {max_pulse}"
        );
        assert!(
            max_icon_size > base_icon_size * 1.12,
            "expected pulsed Brightness icon to scale visibly (base={base_icon_size}, peak={max_icon_size})"
        );
        let at_350ms = anim.get(ANIM_VALUE_PULSE).unwrap_or(1.0);
        assert!(
            (at_350ms - 1.0).abs() < 0.03,
            "expected value pulse to visually settle near 1.0 within 0.35s, got {at_350ms}"
        );

        // Advance until full spring settlement -> AnimBank has zero active slots & DirtyTracker gates GPU!
        for _ in 0..60 {
            anim.begin_frame(1.0 / 60.0);
            app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
            let mut backend = MockBackend::default();
            {
                let mut painter = StereoPainter::new(&mut backend);
                app.render(&mut painter, &sys, &mut anim, &mut hits);
            }
            anim.end_frame();
        }
        assert!(
            !anim.has_active(),
            "ANIM_VALUE_PULSE must converge cleanly to has_active() == false"
        );

        let settled_h = compute_hash(&app);
        tracker.update(
            settled_h,
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        tracker.mark_rendered();

        anim.begin_frame(1.0 / 60.0);
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        anim.end_frame();
        tracker.update(
            compute_hash(&app),
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        assert!(!tracker.needs_render(), "settled pulse must yield zero idle redraws");
    }

    #[test]
    fn on_exit_preserves_mid_scroll_position_and_static_rows_skip_tilt25d() {
        let mut app = SettingsApp::new();
        let sys = SystemSnapshot::default();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        let mut hits = HitTable::new();

        app.on_enter(&sys);

        // Static / settled render must NEVER call `set_tilt`!
        let mut static_backend = MockBackend::default();
        {
            let mut painter = StereoPainter::new(&mut static_backend);
            app.render(&mut painter, &sys, &mut anim, &mut hits);
        }
        assert!(
            !static_backend
                .cmds
                .iter()
                .any(|c| matches!(c, MockCmd::SetTilt(_))),
            "static settled settings list must not needlessly emit SetTilt"
        );

        // Start scrolling to row 4 and advance 1 frame so `scroll_spring` is mid-flight.
        app.on_input(AppInput::CrownRotate(4), &sys, &mut anim, &mut cmds);
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let mid_scroll_pos = app.scroll_position();
        assert!(
            mid_scroll_pos > 0.0 && mid_scroll_pos < 4.0,
            "expected mid-flight scroll position, got {mid_scroll_pos}"
        );

        // Trigger `on_exit()` mid-scroll: MUST NOT abruptly snap `scroll_spring` to 4.0!
        app.on_exit();
        assert!(
            (app.scroll_position() - mid_scroll_pos).abs() < 1e-6,
            "on_exit() must preserve mid-scroll position for smooth CloseToHub without frame-0 pop"
        );

        // Outgoing `CloseToHub` render stays clean without setting Tilt25D or re-activating AnimBank.
        let mut fresh_anim = DefaultAnimBank::new();
        let mut exit_backend = MockBackend::default();
        {
            let mut painter = StereoPainter::new(&mut exit_backend);
            app.render(&mut painter, &sys, &mut fresh_anim, &mut hits);
        }
        assert!(
            !fresh_anim.has_active(),
            "outgoing CloseToHub render must not spawn active ANIM_SCROLL_SYNC"
        );
        assert!(
            !exit_backend
                .cmds
                .iter()
                .any(|c| matches!(c, MockCmd::SetTilt(_))),
            "outgoing CloseToHub render must not needlessly emit SetTilt"
        );

        // Re-entering later resets cleanly to settled `selected_idx`.
        app.on_enter(&sys);
        assert!((app.scroll_position() - 4.0).abs() < 1e-6);
        assert!(app.is_scroll_settled());
    }
}
