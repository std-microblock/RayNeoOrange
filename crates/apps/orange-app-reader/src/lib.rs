#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
//! **《阅读》 Offline Book Reader App** (`AppId::Reader`) for RayNeoOrange OS.
//!
//! Designed specifically for additive monochrome green AR waveguides (`540 × 220`), combining
//! zero-allocation `no_std` typography with two head-motion reading modes:
//!
//! 1. [`ReaderMode::PitchFollow`] (**俯仰跟头滚动**):
//!    - Locks the wearer's comfortable neutral pitch (`zero_pitch_deg`) on enter or `TempleTap`.
//!    - Comfortable deadzone (`[-6.0°, +3.0°]` relative to neutral) keeps text rock-steady with
//!      zero jitter so the GPU/display pipeline can sleep.
//!    - Pitching down past `-6.0°` (full at `-20.0°`) engages a smooth nonlinear convex downward
//!      scroll; pitching up past `+3.0°` (full at `+15.0°`) gently rewinds; lifting back into the
//!      deadzone smoothly brakes to a stop via exponential damping.
//!    - Curves and thresholds are synced 1:1 with `orange_imu::gestures::ReaderHeadControl`.
//!    - Displays a minimal right-margin vertical pitch-zone indicator that softly fades away
//!      inside the deadzone.
//!
//! 2. [`ReaderMode::AutoRollSpeed`] (**自动滚动 + Roll 偏头调速**):
//!    - Continuous subpixel upward text scroll at `base_speed_px_s`.
//!    - Level head (`|roll_deg| <= 4.0°`): `1.0×` base speed.
//!    - Tilting right (`roll_deg > 4.0°` up to `+20.0°`): smoothly accelerates up to `2.6×`.
//!    - Tilting left (`roll_deg < -4.0°`): smoothly slows to a `0.0×` pause (`-14°..-17°`),
//!      and gently rewinds (`-0.35×` by `-24.0°`) past `-17°` to re-read missed sentences.
//!    - Displays a delicate bottom-center hairline speed arc showing the live multiplier,
//!      subtly dimming when the wearer's head is level.
//!
//! # Hardware Controls
//! - `CrownPress`: Toggle between [`ReaderMode::PitchFollow`] and [`ReaderMode::AutoRollSpeed`].
//! - `TempleTap`: Pause/resume in `AutoRollSpeed`, or recalibrate neutral pitch in `PitchFollow`.
//! - `CrownRotate(steps)`: Fine manual scrolling + adjusts base reading speed in `AutoRollSpeed`.
//! - [`ReaderApp::cycle_font_size`] (also wired to `AppInput::NodConfirm`): Cycles comfortable
//!   body typography (`16 -> 18 -> 14 -> 16 px`) while preserving normalized reading scroll ratio.

use core::f32::consts::FRAC_PI_2;
use core::fmt::Write as _;

use heapless::{String, Vec};
use orange_anim::{
    AnimId, DefaultAnimBank, EaseKind, Spring1D, SpringPreset, anim_id, clamp, clamp01,
};
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot,
};
use orange_icons::Icon;
use orange_protocol::AppPayload;
use orange_protocol::reader::{BookMeta, BookTextChunk, ReaderMessage, ReaderProgress};
use orange_ui::{
    HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, VIEWPORT_CX, depth,
    draw_progress_line, luma,
};

pub mod head_control;
mod sample;
pub mod wrap;

#[cfg(test)]
mod tests;

pub use head_control::{ReaderControlConfig, ReaderHeadControl};
pub use sample::{DEFAULT_CHAPTER, DEFAULT_TITLE, SAMPLE_PASSAGE};
pub use wrap::{LineSpan, MAX_LINES};

/// Fixed UTF-8 ring/sliding-window text buffer capacity (`4 KiB`).
pub const TEXT_BUF_CAP: usize = 4096;

/// Optical sweet-spot horizontal reading column left edge (`80.0 px`).
pub const CONTENT_X: f32 = 80.0;
/// Optical sweet-spot horizontal reading column width (`380.0 px`, spanning `80..460`).
pub const CONTENT_W: f32 = 380.0;
/// Optical sweet-spot horizontal reading column right edge (`460.0 px`).
pub const CONTENT_RIGHT: f32 = CONTENT_X + CONTENT_W;
/// Generous waveguide body line height at default `16 px` (`22.0 px`).
pub const LINE_HEIGHT: f32 = 22.0;
/// Compact body font size preset (`14 px`).
pub const FONT_SIZE_SMALL_PX: u8 = 14;
/// Default body text nominal font size (`16 px`).
pub const BODY_FONT_PX: u8 = 16;
/// Large body font size preset (`18 px`).
pub const FONT_SIZE_LARGE_PX: u8 = 18;
/// Minimal single-line top header font size (`12 px`).
pub const HEADER_FONT_PX: u8 = 12;
/// Delicate bottom multiplier / HUD font size (`11 px`).
pub const HUD_FONT_PX: u8 = 11;
/// Honest footer cue displayed whenever the built-in offline sample passage is active.
pub const SAMPLE_CUE_TEXT: &str = "示例样章 · 可在手机导入 TXT";

/// Top header vertical center (`14.0 px`).
const HEADER_Y: f32 = 14.0;
/// 1px progress hairline Y coordinate beneath the top header (`25.0 px`).
const HEADER_HAIRLINE_Y: f32 = 25.0;
/// Ultra-thin bottom reading progress hairline left X coordinate (`40.0 px`).
pub const BOTTOM_PROGRESS_X0: f32 = 40.0;
/// Ultra-thin bottom reading progress hairline right X coordinate (`500.0 px`).
pub const BOTTOM_PROGRESS_X1: f32 = 500.0;
/// Ultra-thin bottom reading progress hairline Y coordinate (`214.0 px`).
pub const BOTTOM_PROGRESS_Y: f32 = 214.0;
/// Ultra-thin bottom reading progress hairline stroke thickness (`1.5 px`).
pub const BOTTOM_PROGRESS_STROKE_W: f32 = 1.5;
/// Faint base track alpha (`40 / 255`) for the bottom progress hairline when HUD is awake.
pub const BOTTOM_PROGRESS_TRACK_ALPHA: u8 = 40;
/// Center Y of line 0 when `scroll_y == 0.0` (cleanly beneath top `38px` fade).
const CONTENT_FIRST_LINE_Y: f32 = 48.0;
/// Number of comfortably legible lines spanning the sweet spot (`y = 48..180`) at `16 px`.
const VISIBLE_LINES: usize = 7;

/// Top waveguide edge fade height (`38.0 px`).
pub const EDGE_FADE_TOP: f32 = 38.0;
/// Bottom waveguide edge fade height (`32.0 px`).
pub const EDGE_FADE_BOTTOM: f32 = 32.0;

// --- PitchFollow tuning constants (synced 1:1 with `orange-imu::gestures::ReaderHeadControl`) ---

/// Lower comfortable deadzone bound relative to neutral pitch (`-6.0°`).
pub const PITCH_DEADZONE_MIN_DEG: f32 = ReaderControlConfig::DEFAULT.pitch_down_deadzone_deg;
/// Upper comfortable deadzone bound relative to neutral pitch (`+3.0°`).
pub const PITCH_DEADZONE_MAX_DEG: f32 = ReaderControlConfig::DEFAULT.pitch_up_deadzone_deg;
/// Downward pitch threshold where smooth downward scroll begins (`-6.0°`, synced 1:1 with `orange-imu`).
pub const PITCH_SCROLL_START_DEG: f32 = ReaderControlConfig::DEFAULT.pitch_down_deadzone_deg;
/// Downward pitch angle reaching full scroll speed (`-20.0°`, synced 1:1 with `orange-imu`).
pub const PITCH_SCROLL_FULL_DEG: f32 = ReaderControlConfig::DEFAULT.pitch_down_full_deg;
/// Upward pitch threshold where gentle backward rewind begins (`+3.0°`, synced 1:1 with `orange-imu`).
pub const PITCH_REWIND_START_DEG: f32 = ReaderControlConfig::DEFAULT.pitch_up_deadzone_deg;
/// Upward pitch angle reaching full gentle rewind speed (`+15.0°`, synced 1:1 with `orange-imu`).
pub const PITCH_REWIND_FULL_DEG: f32 = ReaderControlConfig::DEFAULT.pitch_up_full_deg;
/// Maximum downward scroll velocity in `PitchFollow` (`135.0 px/s`, `1.0x` normalized).
pub const PITCH_DOWN_MAX_SPEED_PX_S: f32 = 135.0;
/// Maximum upward rewind velocity in `PitchFollow` (`74.25 px/s`, `0.55x` of down max, synced 1:1 with `orange-imu`).
pub const PITCH_UP_MAX_SPEED_PX_S: f32 =
    PITCH_DOWN_MAX_SPEED_PX_S * ReaderControlConfig::DEFAULT.max_up_velocity;
/// Exponential acceleration time constant in `PitchFollow` (`80 ms`).
const PITCH_ACCEL_TAU_S: f32 = 0.08;
/// Exponential braking time constant when returning to deadzone (`100 ms`).
const PITCH_BRAKE_TAU_S: f32 = 0.10;
/// Velocity snap-to-zero threshold while braking (strictly below `0.05` continuous-render threshold).
const VELOCITY_STOP_EPS: f32 = 0.04;

// --- AutoRollSpeed tuning constants (synced 1:1 with `orange-imu::gestures::ReaderHeadControl`) ---

/// Level head roll deadzone (`|roll_deg| <= 4.0°` -> exact `1.0×`).
pub const ROLL_LEVEL_DEADZONE_DEG: f32 = ReaderControlConfig::DEFAULT.roll_deadzone_deg;
/// Right head roll angle reaching maximum `2.6×` multiplier (`+20.0°`, synced 1:1 with `orange-imu`).
pub const ROLL_FAST_FULL_DEG: f32 = ReaderControlConfig::DEFAULT.roll_right_full_deg;
/// Left head roll angle entering the `0.0×` pause band (`-14.0°`, synced 1:1 with `orange-imu`).
pub const ROLL_PAUSE_START_DEG: f32 = ReaderControlConfig::DEFAULT.roll_left_pause_deg;
/// Left head roll angle exiting pause into gentle `-0.35×` rewind (`-17.0°`, synced 1:1 with `orange-imu`).
pub const ROLL_REWIND_START_DEG: f32 = ReaderControlConfig::DEFAULT.roll_left_reverse_start_deg;
/// Left head roll angle reaching full `-0.35×` rewind (`-24.0°`, synced 1:1 with `orange-imu`).
pub const ROLL_REWIND_FULL_DEG: f32 = ReaderControlConfig::DEFAULT.roll_left_reverse_full_deg;
/// Maximum rightward acceleration multiplier (`2.6×`).
pub const ROLL_MAX_SPEED_MULT: f32 = ReaderControlConfig::DEFAULT.max_roll_multiplier;
/// Maximum leftward rewind multiplier (`-0.35×`).
pub const ROLL_REWIND_MULT: f32 = -ReaderControlConfig::DEFAULT.max_reverse_multiplier;
/// Exponential roll multiplier smoothing time constant (`80 ms`).
const ROLL_FILTER_TAU_S: f32 = 0.08;
/// Exponential scroll velocity ramp-up time constant in `AutoRollSpeed` (`80 ms`).
const AUTO_VEL_RAMP_TAU_S: f32 = 0.08;
/// Settling tolerance (px) for the smooth optical-crown [`Spring1D`] glide.
const CROWN_SCROLL_EPS: f32 = 0.05;
/// Top/EOF clamping threshold (px) used to gate `continuous_render` at document boundaries.
const BOUNDARY_CLAMP_EPS: f32 = 0.1;

/// Uninterrupted reading duration (`3.0 s`) before subtle top/bottom reading HUD gently auto-fades.
pub const HUD_FADE_DELAY_S: f32 = 3.0;
/// Awake top/bottom reading HUD opacity (`190 / 255`).
pub const HUD_ALPHA_AWAKE: u8 = 190;
/// Faded top/bottom reading HUD opacity after uninterrupted reading (`60 / 255`).
pub const HUD_ALPHA_FADED: u8 = 60;
/// Duration (`0.65 s`) of the smooth HUD auto-fade tween (`190 -> 60`).
const HUD_FADE_OUT_DURATION_S: f32 = 0.65;
/// Duration (`0.22 s`) of the smooth HUD wake-up tween (`cur -> 190`).
const HUD_WAKE_DURATION_S: f32 = 0.22;
/// Maximum wall-time step (`0.50 s`) credited to the HUD auto-fade timer per idle tick.
const MAX_HUD_DT_S: f32 = 0.50;
/// Retained tween ID for subtle top/bottom reading HUD auto-fade.
const ID_HUD_ALPHA: AnimId = anim_id!("reader_hud_alpha");

/// Default base auto-scroll speed (`14.0 px/s` ≈ 0.64 lines/s).
pub const DEFAULT_BASE_SPEED_PX_S: f32 = 14.0;
/// Minimum configurable base auto-scroll speed (`6.0 px/s`).
pub const MIN_BASE_SPEED_PX_S: f32 = 6.0;
/// Maximum configurable base auto-scroll speed (`48.0 px/s`).
pub const MAX_BASE_SPEED_PX_S: f32 = 48.0;
/// Base speed delta per optical crown detent in `AutoRollSpeed` (`2.0 px/s`).
const CROWN_SPEED_STEP_PX_S: f32 = 2.0;

// --- BLE telemetry & prefetch tuning ---

/// Minimum progress change in permille (`20‰` = 2%) before emitting `SendReaderProgress`.
pub const PROGRESS_REPORT_STEP_PERMILLE: u16 = 20;
/// Minimum cooldown between consecutive `SendReaderProgress` emissions (`0.25 s`).
const PROGRESS_REPORT_COOLDOWN_S: f32 = 0.25;
/// Remaining scrollable pixels below viewport that triggers `RequestReaderChunk` prefetch (`4 lines`).
const PREFETCH_THRESHOLD_PX: f32 = 4.0 * LINE_HEIGHT;
/// Retry cooldown if an in-flight chunk request has not yet arrived (`1.5 s`).
const CHUNK_REQ_COOLDOWN_S: f32 = 1.5;

/// Maximum per-step physics delta-time (`0.10 s`) to guard against wake-from-sleep spikes.
const MAX_DT_S: f32 = 0.10;
/// Duration of brief subtle recalibration highlight (`0.9 s`).
const RECAL_FLASH_DURATION_S: f32 = 0.9;
/// Duration of brief subtle mode-switch highlight (`1.2 s`).
const MODE_FLASH_DURATION_S: f32 = 1.2;
/// Duration of brief subtle font-size cycle highlight (`1.0 s`).
const FONT_FLASH_DURATION_S: f32 = 1.0;
/// Default assumed CJK character width at `BODY_FONT_PX` before backend measurement.
const DEFAULT_CJK_WIDTH: f32 = BODY_FONT_PX as f32;

/// Head-motion reading control modes for [`ReaderApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum ReaderMode {
    /// **俯仰跟头滚动**: deadzone `[-6.0°, +3.0°]` stationary; pitch down past `-6.5°`
    /// smoothly scrolls downward with a nonlinear convex curve; return to deadzone brakes smoothly.
    #[default]
    PitchFollow,
    /// **自动滚动 + Roll 偏头调速**: smooth continuous upward scroll; level = `1.0×`,
    /// roll right accelerates up to `2.6×`, roll left slows to `0.0×` pause (`-14°..-17°`)
    /// and gently rewinds (`-0.35×`) past `-17°`.
    AutoRollSpeed,
}

impl ReaderMode {
    #[inline]
    pub const fn toggle(self) -> Self {
        match self {
            Self::PitchFollow => Self::AutoRollSpeed,
            Self::AutoRollSpeed => Self::PitchFollow,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::PitchFollow => "俯仰",
            Self::AutoRollSpeed => "自动",
        }
    }
}

/// Compute target vertical scroll velocity (`px/s`, `+` = scroll down the page) from
/// relative head pitch `rel_pitch_deg = pitch_deg - zero_pitch_deg`.
///
/// Synced 1:1 with `orange_imu::gestures::ReaderHeadControl::pitch_scroll_velocity`:
/// - `[-6.0°, +3.0°]` comfortable deadzone: exact `0.0`.
/// - `< -6.0°`: smooth quadratic convex downward scroll curve up to `135.0 px/s` at `-20.0°`.
/// - `> +3.0°`: gentler quadratic convex upward rewind up to `-74.25 px/s` (`-0.55×`) at `+15.0°`.
#[inline]
pub fn pitch_target_velocity(rel_pitch_deg: f32) -> f32 {
    ReaderHeadControl::new().pitch_scroll_velocity(rel_pitch_deg) * PITCH_DOWN_MAX_SPEED_PX_S
}

/// Compute target reading speed multiplier in [`ReaderMode::AutoRollSpeed`] from head `roll_deg`.
///
/// Synced 1:1 with `orange_imu::gestures::ReaderHeadControl::roll_speed_multiplier`:
/// - `|roll_deg| <= 4.0°`: exact `1.0×`.
/// - `roll_deg > 4.0°`: smoothly accelerates up to `2.6×` (reached at `+20.0°`).
/// - `-14.0° <= roll_deg < -4.0°`: smoothly slows from `1.0×` down to `0.0×`.
/// - `-17.0° <= roll_deg < -14.0°`: exact `0.0×` pause plateau.
/// - `roll_deg < -17.0°`: smoothly ramps into gentle `-0.35×` rewind (reached at `-24.0°`).
#[inline]
pub fn roll_target_multiplier(roll_deg: f32) -> f32 {
    ReaderHeadControl::new().roll_speed_multiplier(roll_deg)
}

/// Offline & BLE-streamed Chinese book reader application (`AppId::Reader`).
#[derive(Debug, Clone)]
pub struct ReaderApp {
    // --- Book & sliding UTF-8 text buffer ---
    is_sample: bool,
    book_id: u32,
    total_bytes: u32,
    buf_start_offset: u32,
    title: String<64>,
    chapter: String<48>,
    cached_header: String<128>,
    header_dirty: bool,
    text_buf: [u8; TEXT_BUF_CAP],
    text_len: usize,
    lines: Vec<LineSpan, MAX_LINES>,
    font_size_px: u8,
    layout_dirty: bool,
    last_font_ready: bool,
    last_cjk_width: f32,
    text_revision: u32,

    // --- Reading mode & smooth subpixel scroll state ---
    mode: ReaderMode,
    paused: bool,
    scroll_y: f32,
    scroll_velocity: f32,
    crown_scroll_spring: Spring1D,
    base_speed_px_s: f32,
    roll_multiplier: f32,
    last_roll_target_mult: f32,

    // --- 3DoF head-motion tracking (synced 1:1 with `orange-imu::gestures::ReaderHeadControl`) ---
    head_control: ReaderHeadControl,
    last_pitch_deg: f32,
    last_roll_deg: f32,
    has_imu_sample: bool,
    needs_pitch_calibration: bool,
    imu_credit_s: f32,

    // --- Subtle UI feedback, HUD auto-fade & BLE sync throttling ---
    recal_flash_s: f32,
    mode_flash_s: f32,
    font_flash_s: f32,
    hud_idle_s: f32,
    hud_dimmed: bool,
    last_reported_permille: u16,
    progress_cooldown_s: f32,
    requested_offset: Option<u32>,
    chunk_req_cooldown_s: f32,
}

impl Default for ReaderApp {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ReaderApp {
    /// Create a new [`ReaderApp`] preloaded with the built-in offline Chinese sample chapter.
    pub fn new() -> Self {
        let mut app = Self {
            is_sample: true,
            book_id: 0,
            total_bytes: 0,
            buf_start_offset: 0,
            title: String::new(),
            chapter: String::new(),
            cached_header: String::new(),
            header_dirty: true,
            text_buf: [0u8; TEXT_BUF_CAP],
            text_len: 0,
            lines: Vec::new(),
            font_size_px: BODY_FONT_PX,
            layout_dirty: true,
            last_font_ready: false,
            last_cjk_width: DEFAULT_CJK_WIDTH,
            text_revision: 1,

            mode: ReaderMode::PitchFollow,
            paused: false,
            scroll_y: 0.0,
            scroll_velocity: 0.0,
            crown_scroll_spring: Spring1D::new(0.0, SpringPreset::Critical),
            base_speed_px_s: DEFAULT_BASE_SPEED_PX_S,
            roll_multiplier: 1.0,
            last_roll_target_mult: 1.0,

            head_control: ReaderHeadControl::new(),
            last_pitch_deg: 0.0,
            last_roll_deg: 0.0,
            has_imu_sample: false,
            needs_pitch_calibration: false,
            imu_credit_s: 0.0,

            recal_flash_s: 0.0,
            mode_flash_s: 0.0,
            font_flash_s: 0.0,
            hud_idle_s: 0.0,
            hud_dimmed: false,
            last_reported_permille: 0,
            progress_cooldown_s: 0.0,
            requested_offset: None,
            chunk_req_cooldown_s: 0.0,
        };
        app.load_sample_passage();
        app
    }

    /// Load the built-in poetic Chinese sample passage so 《阅读》 works immediately offline.
    fn load_sample_passage(&mut self) {
        self.is_sample = true;
        self.book_id = 0;
        self.buf_start_offset = 0;
        self.title.clear();
        let _ = self.title.push_str(DEFAULT_TITLE);
        self.chapter.clear();
        let _ = self.chapter.push_str(DEFAULT_CHAPTER);

        self.set_text_raw(SAMPLE_PASSAGE);
        self.total_bytes = self.text_len as u32;
        self.scroll_y = 0.0;
        self.scroll_velocity = 0.0;
        self.crown_scroll_spring.snap(0.0);
        self.wake_hud();
        self.last_reported_permille = 0;
        self.requested_offset = None;
        self.chunk_req_cooldown_s = 0.0;
        self.rewrap_estimated();
        self.layout_dirty = true;
        self.header_dirty = true;
        self.text_revision = self.text_revision.wrapping_add(1);
    }

    // --- Public state queries ---

    #[inline]
    pub const fn mode(&self) -> ReaderMode {
        self.mode
    }

    /// Explicitly switch reading mode while preserving safe head-tracking ergonomics.
    pub fn set_mode(&mut self, mode: ReaderMode) {
        if self.mode == mode {
            return;
        }
        self.mode = mode;
        self.mode_flash_s = MODE_FLASH_DURATION_S;
        self.wake_hud();
        match mode {
            ReaderMode::AutoRollSpeed => {
                self.paused = false;
                let target_mult = self.head_control.roll_speed_multiplier(self.last_roll_deg);
                self.roll_multiplier = target_mult;
                self.last_roll_target_mult = target_mult;
                // Ramp smoothly from 0.0 instead of snapping velocity instantaneously.
                self.scroll_velocity = 0.0;
            }
            ReaderMode::PitchFollow => {
                self.paused = false;
                self.scroll_velocity = 0.0;
                if self.has_imu_sample {
                    self.head_control.calibrate_zero(self.last_pitch_deg);
                    self.needs_pitch_calibration = false;
                } else {
                    self.needs_pitch_calibration = true;
                }
            }
        }
    }

    #[inline]
    pub const fn is_paused(&self) -> bool {
        self.paused
    }

    #[inline]
    pub const fn is_sample(&self) -> bool {
        self.is_sample
    }

    #[inline]
    pub const fn book_id(&self) -> u32 {
        self.book_id
    }

    #[inline]
    pub fn title(&self) -> &str {
        self.title.as_str()
    }

    #[inline]
    pub fn chapter(&self) -> &str {
        self.chapter.as_str()
    }

    #[inline]
    pub fn text(&self) -> &str {
        core::str::from_utf8(&self.text_buf[..self.text_len]).unwrap_or("")
    }

    #[inline]
    pub fn line_count(&self) -> usize {
        self.lines.len()
    }

    #[inline]
    pub fn line_text(&self, idx: usize) -> Option<&str> {
        let span = *self.lines.get(idx)?;
        Some(span.slice(self.text()))
    }

    #[inline]
    pub const fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    /// Projected landing vertical scroll offset including any in-flight smooth crown spring glide.
    #[inline]
    pub fn scroll_target_y(&self) -> f32 {
        let rem = self.crown_scroll_spring.target() - self.crown_scroll_spring.value();
        clamp(self.scroll_y + rem, 0.0, self.max_scroll_y())
    }

    /// Whether the subtle top/bottom reading HUD has entered its auto-faded state (`alpha 60`).
    #[inline]
    pub const fn is_hud_dimmed(&self) -> bool {
        self.hud_dimmed
    }

    /// Reset the uninterrupted reading timer and wake the top/bottom reading HUD back to `190`.
    #[inline]
    fn wake_hud(&mut self) {
        self.hud_idle_s = 0.0;
        self.hud_dimmed = false;
    }

    /// Returns `true` while the smooth optical-crown [`Spring1D`] glide is still settling.
    #[inline]
    fn is_crown_scrolling(&self) -> bool {
        !self.crown_scroll_spring.is_settled(CROWN_SCROLL_EPS)
    }

    /// Queue a clamped smooth vertical scroll delta driven by `crown_scroll_spring`.
    fn add_crown_scroll_delta(&mut self, delta_y: f32) {
        if !delta_y.is_finite() || delta_y == 0.0 {
            return;
        }
        let max_y = self.max_scroll_y();
        let rem = self.crown_scroll_spring.target() - self.crown_scroll_spring.value();
        let target_y = clamp(self.scroll_y + rem + delta_y, 0.0, max_y);
        let new_rem = target_y - self.scroll_y;
        if libm::fabsf(new_rem) <= CROWN_SCROLL_EPS && !self.is_crown_scrolling() {
            self.crown_scroll_spring.snap(0.0);
            return;
        }
        let cur = self.crown_scroll_spring.value();
        self.crown_scroll_spring.set_target(cur + new_rem);
    }

    /// Advance the optical-crown scroll spring by `dt` and return the incremental pixel delta.
    fn step_crown_spring(&mut self, dt: f32) -> f32 {
        if !self.is_crown_scrolling() {
            return 0.0;
        }
        let prev = self.crown_scroll_spring.value();
        let mut rem_dt = dt;
        while rem_dt > 1e-6 {
            let h = if rem_dt > Spring1D::MAX_DT {
                Spring1D::MAX_DT
            } else {
                rem_dt
            };
            self.crown_scroll_spring.step(h);
            rem_dt -= h;
        }
        if self.crown_scroll_spring.is_settled(CROWN_SCROLL_EPS) {
            let total_dy = self.crown_scroll_spring.target() - prev;
            self.crown_scroll_spring.snap(0.0);
            total_dy
        } else {
            self.crown_scroll_spring.value() - prev
        }
    }

    /// Returns `true` only when vertical text motion is genuinely advancing (excluding roll
    /// pause plateaus and boundary-clamped top/EOF stalls so GPU & display clocks can sleep).
    fn needs_continuous_render(&self) -> bool {
        if self.is_crown_scrolling() {
            return true;
        }

        let max_y = self.max_scroll_y();
        let can_scroll_down = self.scroll_y < max_y - BOUNDARY_CLAMP_EPS;
        let can_scroll_up = self.scroll_y > BOUNDARY_CLAMP_EPS;

        if self.scroll_velocity > 0.05 && can_scroll_down {
            return true;
        }
        if self.scroll_velocity < -0.05 && can_scroll_up {
            return true;
        }

        if self.mode == ReaderMode::AutoRollSpeed && !self.paused {
            let target_mult = self.head_control.roll_speed_multiplier(self.last_roll_deg);
            if target_mult > 0.005 && can_scroll_down {
                return true;
            }
            if target_mult < -0.005 && can_scroll_up {
                return true;
            }
        }

        false
    }

    /// Active waveguide body font size in pixels (`14`, `16`, or `18`).
    #[inline]
    pub const fn font_size_px(&self) -> u8 {
        self.font_size_px
    }

    /// Active line height in pixels corresponding to [`Self::font_size_px`].
    #[inline]
    pub const fn line_height(&self) -> f32 {
        match self.font_size_px {
            FONT_SIZE_SMALL_PX => 20.0,
            FONT_SIZE_LARGE_PX => 25.0,
            _ => LINE_HEIGHT,
        }
    }

    /// Number of comfortably legible lines spanning the sweet spot for the active font size.
    #[inline]
    const fn visible_lines(&self) -> usize {
        match self.font_size_px {
            FONT_SIZE_SMALL_PX => 8,
            FONT_SIZE_LARGE_PX => 6,
            _ => VISIBLE_LINES,
        }
    }

    /// Cycle comfortable body font size (`16 -> 18 -> 14 -> 16 px`), re-wrapping the active
    /// text buffer while preserving the normalized reading scroll ratio (`scroll_y / max_scroll_y`).
    pub fn cycle_font_size(&mut self) {
        let old_max = self.max_scroll_y();
        let scroll_ratio = if old_max > 0.0 {
            clamp01(self.scroll_y / old_max)
        } else {
            0.0
        };

        self.font_size_px = match self.font_size_px {
            BODY_FONT_PX => FONT_SIZE_LARGE_PX,
            FONT_SIZE_LARGE_PX => FONT_SIZE_SMALL_PX,
            _ => BODY_FONT_PX,
        };

        // Cancel any in-flight crown spring delta scaled for the prior line height.
        self.crown_scroll_spring.snap(0.0);
        self.rewrap_estimated();
        let new_max = self.max_scroll_y();
        self.scroll_y = clamp(scroll_ratio * new_max, 0.0, new_max);
        self.layout_dirty = true;
        self.text_revision = self.text_revision.wrapping_add(1);
        self.font_flash_s = FONT_FLASH_DURATION_S;
        self.wake_hud();
    }

    /// Read-only access to the synced [`ReaderHeadControl`] instance.
    #[inline]
    pub const fn head_control(&self) -> &ReaderHeadControl {
        &self.head_control
    }

    #[inline]
    pub fn max_scroll_y(&self) -> f32 {
        let scrollable_lines = self.lines.len().saturating_sub(self.visible_lines());
        (scrollable_lines as f32) * self.line_height()
    }

    #[inline]
    pub const fn scroll_velocity(&self) -> f32 {
        self.scroll_velocity
    }

    #[inline]
    pub const fn zero_pitch_deg(&self) -> f32 {
        self.head_control.zero_pitch_deg()
    }

    #[inline]
    pub const fn relative_pitch_deg(&self) -> f32 {
        self.head_control.relative_pitch_deg(self.last_pitch_deg)
    }

    #[inline]
    pub const fn base_speed_px_s(&self) -> f32 {
        self.base_speed_px_s
    }

    #[inline]
    pub const fn roll_speed_multiplier(&self) -> f32 {
        self.roll_multiplier
    }

    #[inline]
    pub fn target_roll_multiplier(&self) -> f32 {
        if self.paused {
            0.0
        } else {
            self.head_control.roll_speed_multiplier(self.last_roll_deg)
        }
    }

    /// Returns `true` when the wearer's relative pitch lies inside the comfortable `[-6.0°, +3.0°]` deadzone.
    #[inline]
    pub fn is_in_pitch_deadzone(&self) -> bool {
        let rel = self.relative_pitch_deg();
        (PITCH_DEADZONE_MIN_DEG..=PITCH_DEADZONE_MAX_DEG).contains(&rel)
    }

    /// Returns `true` when head roll is level (`|roll_deg| <= 4.0°`).
    #[inline]
    pub fn is_roll_level(&self) -> bool {
        libm::fabsf(self.last_roll_deg) <= ROLL_LEVEL_DEADZONE_DEG
    }

    /// Recalibrate neutral head pitch to the latest observed IMU pitch (or the next IMU sample).
    pub fn recalibrate_pitch(&mut self) {
        if self.has_imu_sample {
            self.head_control.calibrate_zero(self.last_pitch_deg);
            self.needs_pitch_calibration = false;
        } else {
            self.needs_pitch_calibration = true;
        }
        self.scroll_velocity = 0.0;
        self.recal_flash_s = RECAL_FLASH_DURATION_S;
        self.wake_hud();
    }

    #[inline]
    pub const fn buf_start_offset(&self) -> u32 {
        self.buf_start_offset
    }

    #[inline]
    pub const fn buf_end_offset(&self) -> u32 {
        self.buf_start_offset.saturating_add(self.text_len as u32)
    }

    /// Approximate UTF-8 byte offset within the full book corresponding to the current scroll position.
    pub fn current_byte_offset(&self) -> u32 {
        if self.lines.is_empty() || self.text_len == 0 {
            return self.buf_start_offset;
        }
        let max_y = self.max_scroll_y();
        let offset_in_buf: u32 = if max_y <= 0.0 {
            if self.buf_end_offset() >= self.total_bytes && self.scroll_y > 0.0 {
                self.text_len as u32
            } else {
                0
            }
        } else {
            let frac_scroll = clamp01(self.scroll_y / max_y);
            let line_pos = frac_scroll * (self.lines.len() as f32);
            let idx = (libm::floorf(line_pos) as usize).min(self.lines.len());
            if idx >= self.lines.len() {
                self.text_len as u32
            } else {
                let span = self.lines[idx];
                let sub_frac = clamp01(line_pos - (idx as f32));
                let span_len = span.end.saturating_sub(span.start) as f32;
                (span.start as u32) + (libm::roundf(span_len * sub_frac) as u32)
            }
        };
        let abs = self.buf_start_offset.saturating_add(offset_in_buf);
        if self.total_bytes > 0 {
            abs.min(self.total_bytes)
        } else {
            abs
        }
    }

    /// Reading progress across the book in permille (`0..=1000`).
    pub fn progress_permille(&self) -> u16 {
        let total = self.total_bytes.max(self.buf_end_offset());
        if total == 0 {
            return 0;
        }
        let cur = self.current_byte_offset().min(total);
        let permille = ((cur as u64) * 1000 + (total as u64) / 2) / (total as u64);
        permille.min(1000) as u16
    }

    /// Normalized reading progress in `0.0..=1.0`.
    #[inline]
    pub fn progress_01(&self) -> f32 {
        (self.progress_permille() as f32) * 0.001
    }

    // --- Internal buffer & wrapping helpers ---

    fn set_text_raw(&mut self, s: &str) {
        let end = truncate_utf8_len(s, TEXT_BUF_CAP);
        self.text_buf[..end].copy_from_slice(&s.as_bytes()[..end]);
        self.text_len = end;
    }

    fn rewrap_estimated(&mut self) {
        let mut lines = Vec::new();
        {
            let text = self.text();
            wrap::wrap_lines_estimated(text, CONTENT_W, self.font_size_px, &mut lines);
        }
        self.lines = lines;
        self.scroll_y = clamp(self.scroll_y, 0.0, self.max_scroll_y());
    }

    fn rewrap_with_backend<B: RenderBackend>(&mut self, backend: &B) {
        let lh = self.line_height();
        // Capture current top-line byte anchor before re-wrapping so reading position never jumps.
        let anchor: Option<(u16, f32)> = if self.scroll_y > 0.0 && !self.lines.is_empty() {
            let line_f = (self.scroll_y / lh).max(0.0);
            let idx = (libm::floorf(line_f) as usize).min(self.lines.len() - 1);
            let frac = clamp01(line_f - (idx as f32));
            Some((self.lines[idx].start, frac))
        } else {
            None
        };

        let mut lines = Vec::new();
        {
            let text = self.text();
            wrap::wrap_lines_with_backend(backend, text, CONTENT_W, self.font_size_px, &mut lines);
        }
        self.lines = lines;

        if let Some((anchor_byte, frac)) = anchor {
            let mut new_idx = 0usize;
            for (i, span) in self.lines.iter().enumerate() {
                if span.start <= anchor_byte {
                    new_idx = i;
                } else {
                    break;
                }
            }
            self.scroll_y = clamp(((new_idx as f32) + frac) * lh, 0.0, self.max_scroll_y());
        } else {
            self.scroll_y = 0.0;
        }
    }

    /// Compact the front of `text_buf` by at least `min_drop` bytes on a clean line/UTF-8 boundary,
    /// shifting `buf_start_offset` and `scroll_y` together so visible lines do not visually jump.
    fn compact_front(&mut self, min_drop: usize) {
        if self.text_len == 0 || min_drop == 0 {
            return;
        }
        let target = min_drop.min(self.text_len);

        // Prefer dropping whole wrapped lines so the remaining text wraps identically.
        let mut drop_bytes: Option<(usize, usize)> = None;
        for (idx, span) in self.lines.iter().enumerate() {
            let start = span.start as usize;
            if start >= target && start <= self.text_len {
                drop_bytes = Some((start, idx));
                break;
            }
        }

        let (bytes_to_drop, dropped_lines) = if let Some(pair) = drop_bytes {
            pair
        } else {
            let text = self.text();
            let mut b = target.min(text.len());
            while b < text.len() && !text.is_char_boundary(b) {
                b += 1;
            }
            let lines_before = self
                .lines
                .iter()
                .take_while(|span| (span.end as usize) <= b)
                .count();
            (b, lines_before)
        };

        if bytes_to_drop == 0 {
            return;
        }

        self.text_buf.copy_within(bytes_to_drop..self.text_len, 0);
        self.text_len -= bytes_to_drop;
        self.buf_start_offset = self.buf_start_offset.saturating_add(bytes_to_drop as u32);
        self.scroll_y = (self.scroll_y - (dropped_lines as f32) * self.line_height()).max(0.0);
        self.rewrap_estimated();
    }

    /// Append valid UTF-8 `extra` bytes to the sliding text window, compacting already-read
    /// bytes/lines from the front when nearing buffer or line-table capacity.
    fn append_utf8(&mut self, extra: &str) {
        if extra.is_empty() {
            return;
        }

        // Guard against hitting `MAX_LINES` on dialogue-heavy chapters with many short lines.
        let top_line = (libm::floorf((self.scroll_y / self.line_height()).max(0.0)) as usize)
            .min(self.lines.len());
        if self.lines.len() >= MAX_LINES.saturating_sub(16) && top_line >= 16 {
            let drop_idx = top_line.saturating_sub(8);
            if let Some(span) = self.lines.get(drop_idx) {
                let b = span.start as usize;
                if b > 0 {
                    self.compact_front(b);
                }
            }
        }

        let add = extra.as_bytes();
        if add.len() >= TEXT_BUF_CAP {
            // Degenerate oversized slice: keep trailing valid UTF-8 suffix fitting `TEXT_BUF_CAP`.
            let start_raw = add.len() - TEXT_BUF_CAP;
            let mut start = start_raw;
            while start < extra.len() && !extra.is_char_boundary(start) {
                start += 1;
            }
            let skipped = self.text_len + start;
            let tail = &extra.as_bytes()[start..];
            self.text_buf[..tail.len()].copy_from_slice(tail);
            self.text_len = tail.len();
            self.buf_start_offset = self.buf_start_offset.saturating_add(skipped as u32);
            self.scroll_y = 0.0;
        } else {
            if self.text_len + add.len() > TEXT_BUF_CAP {
                let needed = self.text_len + add.len() - TEXT_BUF_CAP;
                self.compact_front(needed);
            }
            let end = self.text_len + add.len();
            if end <= TEXT_BUF_CAP {
                self.text_buf[self.text_len..end].copy_from_slice(add);
                self.text_len = end;
            }
        }

        self.rewrap_estimated();
        self.layout_dirty = true;
        self.header_dirty = true;
        self.text_revision = self.text_revision.wrapping_add(1);
    }

    fn handle_book_meta(&mut self, meta: &BookMeta, cmds: &mut ShellCmdQueue) {
        let same_book_in_window = !self.is_sample
            && self.book_id == meta.book_id
            && meta.cur_offset >= self.buf_start_offset
            && meta.cur_offset <= self.buf_end_offset()
            && self.text_len > 0;

        if same_book_in_window {
            self.title = meta.title.clone();
            self.chapter = meta.chapter.clone();
            self.total_bytes = meta.total_bytes.max(self.buf_end_offset());
            self.header_dirty = true;
            self.text_revision = self.text_revision.wrapping_add(1);
            return;
        }

        // New book, replacing offline sample, or seeking outside current sliding window.
        self.is_sample = false;
        self.book_id = meta.book_id;
        self.total_bytes = meta.total_bytes;
        self.buf_start_offset = meta.cur_offset;
        self.title = meta.title.clone();
        self.chapter = meta.chapter.clone();
        self.text_len = 0;
        self.lines.clear();
        self.scroll_y = 0.0;
        self.scroll_velocity = 0.0;
        self.crown_scroll_spring.snap(0.0);
        self.wake_hud();
        self.layout_dirty = true;
        self.header_dirty = true;
        self.text_revision = self.text_revision.wrapping_add(1);
        self.last_reported_permille = self.progress_permille();
        self.progress_cooldown_s = 0.0;
        self.requested_offset = None;
        self.chunk_req_cooldown_s = 0.0;

        if (meta.total_bytes == 0 || meta.cur_offset < meta.total_bytes)
            && cmds
                .push(ShellCmd::RequestReaderChunk {
                    book_id: meta.book_id,
                    offset: meta.cur_offset,
                })
                .is_ok()
        {
            self.requested_offset = Some(meta.cur_offset);
            self.chunk_req_cooldown_s = CHUNK_REQ_COOLDOWN_S;
        }
    }

    fn handle_book_chunk(&mut self, chunk: &BookTextChunk) {
        if self.is_sample {
            // Seamlessly switch from offline sample into streamed Companion book even if Chunk arrives first.
            self.is_sample = false;
            self.book_id = chunk.book_id;
            self.buf_start_offset = chunk.offset;
            self.text_len = 0;
            self.lines.clear();
            self.scroll_y = 0.0;
            self.scroll_velocity = 0.0;
            self.crown_scroll_spring.snap(0.0);
            self.total_bytes = chunk.offset.saturating_add(chunk.text.len() as u32);
            self.last_reported_permille = 0;
        } else if chunk.book_id != self.book_id {
            // Ignore stale chunk from a different book.
            return;
        }

        if self.requested_offset == Some(chunk.offset) {
            self.requested_offset = None;
            self.chunk_req_cooldown_s = 0.0;
        }

        let buf_end = self.buf_end_offset();
        if self.text_len == 0 {
            self.buf_start_offset = chunk.offset;
            self.append_utf8(chunk.text.as_str());
        } else if chunk.offset == buf_end {
            // Exact contiguous append.
            self.append_utf8(chunk.text.as_str());
        } else if chunk.offset >= self.buf_start_offset && chunk.offset < buf_end {
            // Partially or fully overlapping chunk: append only the non-overlapping suffix.
            let overlap = (buf_end - chunk.offset) as usize;
            if overlap < chunk.text.len() {
                let mut start = overlap;
                while start < chunk.text.len() && !chunk.text.is_char_boundary(start) {
                    start += 1;
                }
                if start < chunk.text.len() {
                    self.append_utf8(&chunk.text.as_str()[start..]);
                }
            }
        } else {
            // Non-contiguous seek jump: replace buffer at new offset.
            self.buf_start_offset = chunk.offset;
            self.text_len = 0;
            self.lines.clear();
            self.scroll_y = 0.0;
            self.scroll_velocity = 0.0;
            self.crown_scroll_spring.snap(0.0);
            self.append_utf8(chunk.text.as_str());
        }

        self.total_bytes = self.total_bytes.max(self.buf_end_offset());
    }

    // --- Core physics & BLE telemetry ---

    fn step_physics(&mut self, dt: f32, hud_dt: f32, cmds: &mut ShellCmdQueue) {
        self.recal_flash_s = (self.recal_flash_s - dt).max(0.0);
        self.mode_flash_s = (self.mode_flash_s - dt).max(0.0);
        self.font_flash_s = (self.font_flash_s - dt).max(0.0);
        self.progress_cooldown_s = (self.progress_cooldown_s - dt).max(0.0);

        if !self.hud_dimmed && hud_dt > 0.0 {
            self.hud_idle_s += hud_dt;
            if self.hud_idle_s >= HUD_FADE_DELAY_S {
                self.hud_idle_s = HUD_FADE_DELAY_S;
                self.hud_dimmed = true;
            }
        }

        if self.chunk_req_cooldown_s > 0.0 {
            self.chunk_req_cooldown_s = (self.chunk_req_cooldown_s - dt).max(0.0);
            if self.chunk_req_cooldown_s == 0.0 {
                // Allow retrying if a BLE chunk packet was lost in transit.
                self.requested_offset = None;
            }
        }

        let max_y = self.max_scroll_y();
        match self.mode {
            ReaderMode::PitchFollow => {
                let target_vel = self
                    .head_control
                    .pitch_scroll_velocity(self.last_pitch_deg)
                    * PITCH_DOWN_MAX_SPEED_PX_S;
                let blocked_down = target_vel > 0.0 && self.scroll_y >= max_y - BOUNDARY_CLAMP_EPS;
                let blocked_up = target_vel < 0.0 && self.scroll_y <= BOUNDARY_CLAMP_EPS;
                if blocked_down {
                    self.scroll_y = max_y;
                    self.scroll_velocity = 0.0;
                } else if blocked_up {
                    self.scroll_y = 0.0;
                    self.scroll_velocity = 0.0;
                } else if target_vel == 0.0 {
                    if libm::fabsf(self.scroll_velocity) > 0.0 {
                        // Smooth exponential braking inside comfortable deadzone.
                        let decay = libm::expf(-dt / PITCH_BRAKE_TAU_S);
                        self.scroll_velocity *= decay;
                        if libm::fabsf(self.scroll_velocity) < VELOCITY_STOP_EPS {
                            self.scroll_velocity = 0.0;
                        }
                    }
                } else {
                    let alpha = 1.0 - libm::expf(-dt / PITCH_ACCEL_TAU_S);
                    self.scroll_velocity += (target_vel - self.scroll_velocity) * alpha;
                }
            }
            ReaderMode::AutoRollSpeed => {
                if self.paused {
                    self.scroll_velocity = 0.0;
                    let alpha = 1.0 - libm::expf(-dt / ROLL_FILTER_TAU_S);
                    self.roll_multiplier += (0.0 - self.roll_multiplier) * alpha;
                    if libm::fabsf(self.roll_multiplier) < 0.005 {
                        self.roll_multiplier = 0.0;
                    }
                } else {
                    let target_mult = self.head_control.roll_speed_multiplier(self.last_roll_deg);
                    let alpha = 1.0 - libm::expf(-dt / ROLL_FILTER_TAU_S);
                    self.roll_multiplier += (target_mult - self.roll_multiplier) * alpha;
                    if libm::fabsf(self.roll_multiplier - target_mult) < 0.002 {
                        self.roll_multiplier = target_mult;
                    }
                    let target_vel = self.base_speed_px_s * self.roll_multiplier;
                    let blocked_down =
                        target_vel > 0.0 && self.scroll_y >= max_y - BOUNDARY_CLAMP_EPS;
                    let blocked_up = target_vel < 0.0 && self.scroll_y <= BOUNDARY_CLAMP_EPS;
                    if blocked_down {
                        self.scroll_y = max_y;
                        self.scroll_velocity = 0.0;
                    } else if blocked_up {
                        self.scroll_y = 0.0;
                        self.scroll_velocity = 0.0;
                    } else {
                        let vel_alpha = 1.0 - libm::expf(-dt / AUTO_VEL_RAMP_TAU_S);
                        self.scroll_velocity += (target_vel - self.scroll_velocity) * vel_alpha;
                        if target_mult == 0.0
                            && libm::fabsf(self.scroll_velocity) < VELOCITY_STOP_EPS
                        {
                            self.scroll_velocity = 0.0;
                        }
                    }
                }
            }
        }

        // Advance smooth optical-crown scroll spring and integrate combined subpixel motion.
        let spring_dy = self.step_crown_spring(dt);
        let vel_dy = self.scroll_velocity * dt;
        let total_dy = vel_dy + spring_dy;
        if total_dy != 0.0 {
            let next_y = self.scroll_y + total_dy;
            if next_y <= 0.0 {
                self.scroll_y = 0.0;
                if self.scroll_velocity < 0.0 {
                    self.scroll_velocity = 0.0;
                }
                if spring_dy < 0.0 {
                    self.crown_scroll_spring.snap(0.0);
                }
            } else if next_y >= max_y {
                self.scroll_y = max_y;
                if self.scroll_velocity > 0.0 {
                    self.scroll_velocity = 0.0;
                }
                if spring_dy > 0.0 {
                    self.crown_scroll_spring.snap(0.0);
                }
            } else {
                self.scroll_y = next_y;
            }
        }

        self.maybe_emit_telemetry(cmds);
    }

    fn maybe_emit_telemetry(&mut self, cmds: &mut ShellCmdQueue) {
        if self.is_sample {
            return;
        }

        // 1. Throttled progress report back to Companion Bookshelf (every >= 2% = 20‰).
        let permille = self.progress_permille();
        let delta = permille.abs_diff(self.last_reported_permille);
        let reached_end = permille == 1000 && self.last_reported_permille < 1000;
        if (delta >= PROGRESS_REPORT_STEP_PERMILLE || reached_end)
            && self.progress_cooldown_s <= 0.0
        {
            let progress = ReaderProgress {
                book_id: self.book_id,
                offset: self.current_byte_offset(),
                progress_permille: permille,
            };
            if cmds.push(ShellCmd::SendReaderProgress(progress)).is_ok() {
                self.last_reported_permille = permille;
                self.progress_cooldown_s = PROGRESS_REPORT_COOLDOWN_S;
            }
        }

        // 2. Chunk prefetch when approaching the end of the currently buffered UTF-8 window.
        let buf_end = self.buf_end_offset();
        if buf_end < self.total_bytes
            && self.chunk_req_cooldown_s <= 0.0
            && self.requested_offset != Some(buf_end)
        {
            let remaining_px = (self.max_scroll_y() - self.scroll_y).max(0.0);
            let prefetch_px = (4.0 * self.line_height()).max(PREFETCH_THRESHOLD_PX);
            if remaining_px <= prefetch_px
                && cmds
                    .push(ShellCmd::RequestReaderChunk {
                        book_id: self.book_id,
                        offset: buf_end,
                    })
                    .is_ok()
            {
                self.requested_offset = Some(buf_end);
                self.chunk_req_cooldown_s = CHUNK_REQ_COOLDOWN_S;
            }
        }
    }

    // --- Rendering helpers ---

    fn render_body<B: RenderBackend>(&self, painter: &mut StereoPainter<'_, B>) {
        let clip_top = HEADER_HAIRLINE_Y + 1.0;
        let clip_bot = BOTTOM_PROGRESS_Y - 6.0;
        let clip_rect = RectF::new(
            CONTENT_X - 4.0,
            clip_top,
            CONTENT_W + 8.0,
            clip_bot - clip_top,
        );

        painter.with_abs_depth(depth::SURFACE, |p| {
            p.with_clip(clip_rect, |p| {
                if self.lines.is_empty() {
                    p.draw_text(
                        "正在同步章节内容...",
                        VIEWPORT_CX,
                        114.0,
                        14,
                        luma::DIM,
                        210,
                        TextAlign::Center,
                    );
                    return;
                }

                let text = self.text();
                let lh = self.line_height();
                let half_h = f32::from(self.font_size_px) * 0.6;
                let top_cull_y = clip_top - half_h;
                let bot_cull_y = clip_bot + half_h;
                let first_idx = libm::floorf(
                    ((top_cull_y + self.scroll_y - CONTENT_FIRST_LINE_Y) / lh).max(0.0),
                ) as usize;

                for (idx, span) in self.lines.iter().enumerate().skip(first_idx) {
                    let y = CONTENT_FIRST_LINE_Y + (idx as f32) * lh - self.scroll_y;
                    if y < top_cull_y {
                        continue;
                    }
                    if y > bot_cull_y {
                        break;
                    }
                    let line = span.slice(text);
                    if !line.is_empty() {
                        p.draw_text(
                            line,
                            CONTENT_X,
                            y,
                            self.font_size_px,
                            luma::TEXT,
                            255,
                            TextAlign::Left,
                        );
                    }
                }
            });
        });

        // Soft top/bottom waveguide gradient fade so scrolling lines dissolve cleanly into air.
        painter.apply_edge_fade(0.0, 0.0, EDGE_FADE_TOP, EDGE_FADE_BOTTOM);
    }

    /// Sample the smooth auto-fade tween (`190 -> 60` after `3.0 s` uninterrupted reading,
    /// waking cleanly back to `190` on interaction) without leaving `has_active()` stuck `true`.
    fn sample_hud_alpha(&self, anim: &mut DefaultAnimBank) -> u8 {
        let awake = f32::from(HUD_ALPHA_AWAKE);
        let faded = f32::from(HUD_ALPHA_FADED);
        let alpha_f = if anim.get(ID_HUD_ALPHA).is_none() && !self.hud_dimmed {
            anim.tween(ID_HUD_ALPHA, awake, awake, 0.0, EaseKind::Linear)
        } else if self.hud_dimmed {
            anim.tween(
                ID_HUD_ALPHA,
                awake,
                faded,
                HUD_FADE_OUT_DURATION_S,
                EaseKind::EaseOutCubic,
            )
        } else {
            anim.tween(
                ID_HUD_ALPHA,
                faded,
                awake,
                HUD_WAKE_DURATION_S,
                EaseKind::EaseOutCubic,
            )
        };
        clamp(libm::roundf(alpha_f), 0.0, 255.0) as u8
    }

    fn render_header<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        anim: &mut DefaultAnimBank,
        hud_alpha: u8,
    ) {
        painter.with_abs_depth(depth::CHROME, |p| {
            // Left: cached minimal single-line title + chapter (`《三体》 · 第三章`), zero boxes!
            p.draw_text(
                self.cached_header.as_str(),
                CONTENT_X,
                HEADER_Y,
                HEADER_FONT_PX,
                luma::BRIGHT,
                hud_alpha,
                TextAlign::Left,
            );

            // Right: progress `%` + active mode icon & label.
            let pct = ((self.progress_permille() as u32 + 5) / 10).min(100);
            let mut prog_str: String<8> = String::new();
            let _ = write!(prog_str, "{}%", pct);
            p.draw_text(
                prog_str.as_str(),
                CONTENT_RIGHT,
                HEADER_Y,
                HEADER_FONT_PX,
                luma::TEXT,
                luma::scale_alpha(hud_alpha, 0.94),
                TextAlign::Right,
            );

            let prog_w = {
                let w = p.measure_text(prog_str.as_str(), HEADER_FONT_PX).0;
                if w > 1.0 { w } else { 26.0 }
            };

            let (mode_icon, mode_text) = if self.font_flash_s > 0.0 {
                let sz_label = match self.font_size_px {
                    FONT_SIZE_SMALL_PX => "14px",
                    FONT_SIZE_LARGE_PX => "18px",
                    _ => "16px",
                };
                (Icon::AppReader, sz_label)
            } else {
                match self.mode {
                    ReaderMode::PitchFollow => (
                        Icon::HeadDown,
                        if self.recal_flash_s > 0.0 {
                            "已校平"
                        } else {
                            self.mode.label()
                        },
                    ),
                    ReaderMode::AutoRollSpeed => {
                        if self.paused {
                            (Icon::Pause, "暂停")
                        } else {
                            (Icon::Play, self.mode.label())
                        }
                    }
                }
            };

            let mode_boost_target =
                if self.mode_flash_s > 0.0 || self.recal_flash_s > 0.0 || self.font_flash_s > 0.0 {
                    1.0
                } else {
                    0.0
                };
            let mode_boost =
                anim.spring(anim_id!("reader_mode_boost"), mode_boost_target, SpringPreset::Gentle);
            let mode_luma = luma::lerp_luma(luma::DIM, luma::BRIGHT, mode_boost);
            let mode_alpha = luma::lerp_luma(hud_alpha, 230, mode_boost);

            let mode_label_x = CONTENT_RIGHT - prog_w - 10.0;
            p.draw_text(
                mode_text,
                mode_label_x,
                HEADER_Y,
                HEADER_FONT_PX,
                mode_luma,
                mode_alpha,
                TextAlign::Right,
            );

            let label_w = {
                let w = p.measure_text(mode_text, HEADER_FONT_PX).0;
                if w > 1.0 { w } else { 24.0 }
            };
            let icon_cx = mode_label_x - label_w - 8.0;
            p.draw_icon(mode_icon, icon_cx, HEADER_Y, 11.0, 0.0, mode_luma, mode_alpha);

            // 1px optical progress hairline spanning the exact reading column.
            draw_progress_line(
                p,
                CONTENT_X,
                HEADER_HAIRLINE_Y,
                CONTENT_W,
                self.progress_01(),
                1.0,
                luma::SUBTLE,
                luma::TEXT,
                luma::scale_alpha(hud_alpha, 0.90),
            );
        });
    }

    /// Subtle minimal vertical pitch-zone indicator on the right margin (`x = 486.0`):
    /// hairline bar + neutral/threshold ticks + tiny glowing dot, softly fading out in deadzone!
    fn render_pitch_indicator<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        anim: &mut DefaultAnimBank,
    ) {
        let active = !self.is_in_pitch_deadzone()
            || libm::fabsf(self.scroll_velocity) > 0.05
            || self.recal_flash_s > 0.0;
        let vis_target = if active { 1.0 } else { 0.0 };
        let vis = anim.spring(
            anim_id!("reader_pitch_ind_vis"),
            vis_target,
            SpringPreset::Gentle,
        );
        if vis <= 0.02 {
            return;
        }

        const BAR_X: f32 = 486.0;
        const BAR_TOP: f32 = 66.0;
        const BAR_BOT: f32 = 158.0;
        const PITCH_MAX_UP: f32 = PITCH_REWIND_FULL_DEG;
        const PITCH_MAX_DOWN: f32 = PITCH_SCROLL_FULL_DEG;

        let map_pitch_y = |deg: f32| -> f32 {
            let t = clamp01((PITCH_MAX_UP - deg) / (PITCH_MAX_UP - PITCH_MAX_DOWN));
            BAR_TOP + (BAR_BOT - BAR_TOP) * t
        };

        let rel_pitch = self.relative_pitch_deg();
        let raw_dot_y = map_pitch_y(rel_pitch);
        let dot_y = anim.spring(
            anim_id!("reader_pitch_dot_y"),
            raw_dot_y,
            SpringPreset::Snappy,
        );

        let neutral_y = map_pitch_y(0.0);
        let down_thresh_y = map_pitch_y(PITCH_DEADZONE_MIN_DEG);
        let up_thresh_y = map_pitch_y(PITCH_DEADZONE_MAX_DEG);

        painter.with_abs_depth(depth::CHROME, |p| {
            // Vertical hairline bar
            let track_a = luma::scale_alpha(190, vis);
            p.stroke_line(BAR_X, BAR_TOP, BAR_X, BAR_BOT, 1.0, true, luma::SUBTLE, track_a);

            // Neutral 0° micro-tick
            let tick_a = luma::scale_alpha(200, vis);
            p.stroke_line(
                BAR_X - 2.5,
                neutral_y,
                BAR_X + 2.5,
                neutral_y,
                1.0,
                true,
                luma::DIM,
                tick_a,
            );

            // Upper deadzone hairline tick (+3.0°)
            p.stroke_line(
                BAR_X - 2.0,
                up_thresh_y,
                BAR_X + 2.0,
                up_thresh_y,
                1.0,
                true,
                luma::SUBTLE,
                tick_a,
            );

            // Lower engagement threshold tick (-6.0°): highlights when scrolling downward
            let engaged_down = rel_pitch < PITCH_DEADZONE_MIN_DEG;
            let thresh_luma = if engaged_down {
                luma::BRIGHT
            } else {
                luma::TEXT
            };
            p.stroke_line(
                BAR_X - 4.0,
                down_thresh_y,
                BAR_X + 4.0,
                down_thresh_y,
                1.2,
                true,
                thresh_luma,
                luma::scale_alpha(235, vis),
            );

            // Active luminous fill segment beyond threshold
            if dot_y > down_thresh_y + 0.5 {
                p.stroke_line(
                    BAR_X,
                    down_thresh_y,
                    BAR_X,
                    dot_y,
                    1.6,
                    true,
                    luma::TEXT,
                    luma::scale_alpha(230, vis),
                );
            } else if dot_y < up_thresh_y - 0.5 {
                p.stroke_line(
                    BAR_X,
                    dot_y,
                    BAR_X,
                    up_thresh_y,
                    1.4,
                    true,
                    luma::TEXT,
                    luma::scale_alpha(210, vis),
                );
            }

            // Tiny glowing pitch dot with soft waveguide halo
            p.fill_circle(
                BAR_X,
                dot_y,
                4.4,
                luma::TEXT,
                luma::scale_alpha(72, vis),
            );
            p.fill_circle(
                BAR_X,
                dot_y,
                2.2,
                luma::BRIGHT,
                luma::scale_alpha(255, vis),
            );
        });
    }

    /// Delicate bottom-center hairline speed arc/scale in `AutoRollSpeed` showing live
    /// multiplier (`1.0x`), subtly dimming when the wearer's head is level.
    fn render_roll_speed_arc<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        anim: &mut DefaultAnimBank,
        hud_alpha: u8,
    ) {
        let level_playing = !self.paused && self.is_roll_level();
        let vis_target = if level_playing { 0.38 } else { 1.0 };
        let vis = anim.spring(
            anim_id!("reader_roll_arc_vis"),
            vis_target,
            SpringPreset::Gentle,
        );

        let mult = if self.paused {
            0.0
        } else {
            self.roll_multiplier
        };

        // Map multiplier into [-1.0, +1.0]: 1.0x -> 0.0, 2.6x -> +1.0, 0.0x -> -0.68, -0.35x -> -1.0.
        let raw_norm = if mult >= 1.0 {
            clamp01((mult - 1.0) / (ROLL_MAX_SPEED_MULT - 1.0))
        } else if mult >= 0.0 {
            -0.68 * (1.0 - mult)
        } else {
            -0.68 - 0.32 * clamp01((-mult) / (-ROLL_REWIND_MULT))
        };
        let norm = anim.spring(
            anim_id!("reader_roll_arc_norm"),
            raw_norm,
            SpringPreset::Snappy,
        );

        const ARC_CX: f32 = VIEWPORT_CX;
        const ARC_R: f32 = 160.0;
        const ARC_CY: f32 = 356.0; // Apex at y = 356 - 160 = 196.0 (clears y = 214 bottom hairline)
        const HALF_SPAN: f32 = 0.34; // ±19.5° shallow optical smile arc

        painter.with_abs_depth(depth::CHROME, |p| {
            let track_a = luma::scale_alpha(hud_alpha, vis * 0.80);
            p.stroke_arc(
                ARC_CX,
                ARC_CY,
                ARC_R,
                -FRAC_PI_2 - HALF_SPAN,
                2.0 * HALF_SPAN,
                1.0,
                luma::SUBTLE,
                track_a,
            );

            // Center 1.0x neutral tick at arc apex
            let apex_y = ARC_CY - ARC_R;
            p.stroke_line(
                ARC_CX,
                apex_y - 2.2,
                ARC_CX,
                apex_y + 2.2,
                1.0,
                true,
                luma::DIM,
                luma::scale_alpha(hud_alpha, vis * 0.88),
            );

            // Active sweep arc from 1.0x center to current multiplier (always positive clockwise sweep!)
            let sweep_delta = norm * HALF_SPAN;
            if libm::fabsf(sweep_delta) > 0.015 {
                let (start_rad, sweep_rad) = if sweep_delta > 0.0 {
                    (-FRAC_PI_2, sweep_delta)
                } else {
                    (-FRAC_PI_2 + sweep_delta, -sweep_delta)
                };
                p.stroke_arc(
                    ARC_CX,
                    ARC_CY,
                    ARC_R,
                    start_rad,
                    sweep_rad,
                    1.6,
                    luma::BRIGHT,
                    luma::scale_alpha(hud_alpha, vis),
                );
            }

            // Luminous indicator dot along the arc
            let theta = -FRAC_PI_2 + sweep_delta;
            let dot_x = ARC_CX + ARC_R * libm::cosf(theta);
            let dot_y = ARC_CY + ARC_R * libm::sinf(theta);
            p.fill_circle(
                dot_x,
                dot_y,
                2.0,
                luma::BRIGHT,
                luma::scale_alpha(hud_alpha, vis),
            );

            // Compact multiplier readout (`1.0x`, `2.6x`, `0.0x`, `-0.35x`, or `暂停`)
            let mut mult_str: String<16> = String::new();
            if self.paused {
                let _ = mult_str.push_str("暂停");
            } else {
                format_multiplier(&mut mult_str, mult);
            }

            let text_luma = if level_playing {
                luma::TEXT
            } else {
                luma::BRIGHT
            };
            p.draw_text(
                mult_str.as_str(),
                ARC_CX,
                206.5,
                HUD_FONT_PX,
                text_luma,
                luma::scale_alpha(hud_alpha, vis),
                TextAlign::Center,
            );
        });
    }

    /// Subtle footer cue displayed whenever the built-in offline sample passage is active,
    /// harmoniously following the reading HUD's auto-fade opacity (`190 -> 60`) and clearing
    /// the bottom speed arc in `AutoRollSpeed`.
    fn render_sample_cue<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        hud_alpha: u8,
    ) {
        if !self.is_sample || hud_alpha == 0 {
            return;
        }
        let cue_alpha = luma::scale_alpha(hud_alpha, 0.85);
        if cue_alpha == 0 {
            return;
        }
        let (x, y, align) = match self.mode {
            ReaderMode::PitchFollow => (VIEWPORT_CX, 203.0, TextAlign::Center),
            ReaderMode::AutoRollSpeed => (BOTTOM_PROGRESS_X0, 204.5, TextAlign::Left),
        };
        painter.with_abs_depth(depth::CHROME, |p| {
            p.draw_text(
                SAMPLE_CUE_TEXT,
                x,
                y,
                HUD_FONT_PX,
                luma::DIM,
                cue_alpha,
                align,
            );
        });
    }

    /// Ultra-thin bottom reading progress hairline (`1.5 px`, `x = 40..500`, `y = 214.0`):
    /// faint `alpha = 40` track with a glowing `luma::BRIGHT` progress fill smoothly modulated
    /// by the reading HUD's auto-fade opacity (`190 -> 60`).
    fn render_bottom_progress_hairline<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        hud_alpha: u8,
    ) {
        if hud_alpha == 0 {
            return;
        }
        let hud_norm = clamp01(f32::from(hud_alpha) / f32::from(HUD_ALPHA_AWAKE));
        let track_alpha = luma::scale_alpha(BOTTOM_PROGRESS_TRACK_ALPHA, hud_norm);
        let prog = self.progress_01();

        painter.with_abs_depth(depth::CHROME, |p| {
            p.stroke_line(
                BOTTOM_PROGRESS_X0,
                BOTTOM_PROGRESS_Y,
                BOTTOM_PROGRESS_X1,
                BOTTOM_PROGRESS_Y,
                BOTTOM_PROGRESS_STROKE_W,
                true,
                luma::SUBTLE,
                track_alpha,
            );
            if prog > 0.002 {
                let fill_x1 =
                    BOTTOM_PROGRESS_X0 + (BOTTOM_PROGRESS_X1 - BOTTOM_PROGRESS_X0) * prog;
                p.stroke_line(
                    BOTTOM_PROGRESS_X0,
                    BOTTOM_PROGRESS_Y,
                    fill_x1,
                    BOTTOM_PROGRESS_Y,
                    BOTTOM_PROGRESS_STROKE_W,
                    true,
                    luma::BRIGHT,
                    hud_alpha,
                );
            }
        });
    }
}

impl OrangeApp for ReaderApp {
    #[inline]
    fn id(&self) -> AppId {
        AppId::Reader
    }

    #[inline]
    fn capabilities(&self) -> AppCapabilities {
        AppCapabilities {
            imu_pointer: false,
            uses_imu_spatial: true,
            continuous_render: self.needs_continuous_render(),
            allow_nod_confirm: false,
        }
    }

    fn on_enter(&mut self, _sys: &SystemSnapshot) {
        // Lock the wearer's current comfortable head pitch on the first incoming IMU sample.
        self.needs_pitch_calibration = true;
        self.scroll_velocity = 0.0;
        self.crown_scroll_spring.snap(0.0);
        self.imu_credit_s = 0.0;
        self.recal_flash_s = 0.0;
        self.wake_hud();
        if self.mode == ReaderMode::AutoRollSpeed {
            let target_mult = self.head_control.roll_speed_multiplier(self.last_roll_deg);
            self.roll_multiplier = target_mult;
            self.last_roll_target_mult = target_mult;
        }
    }

    fn on_exit(&mut self) {
        self.scroll_velocity = 0.0;
        self.imu_credit_s = 0.0;
    }

    fn on_input(
        &mut self,
        input: AppInput,
        _sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        match input {
            AppInput::CrownPress => {
                self.set_mode(self.mode.toggle());
            }
            AppInput::TempleTap => match self.mode {
                ReaderMode::AutoRollSpeed => {
                    self.paused = !self.paused;
                    self.wake_hud();
                    if self.paused {
                        self.scroll_velocity = 0.0;
                    } else {
                        let target_mult =
                            self.head_control.roll_speed_multiplier(self.last_roll_deg);
                        self.roll_multiplier = target_mult;
                        self.last_roll_target_mult = target_mult;
                        // Ramp smoothly from 0.0 instead of snapping velocity instantaneously.
                        self.scroll_velocity = 0.0;
                    }
                }
                ReaderMode::PitchFollow => {
                    self.recalibrate_pitch();
                }
            },
            AppInput::CrownRotate(steps) => {
                if steps == 0 {
                    return;
                }
                self.wake_hud();
                let s = steps as f32;
                let lh = self.line_height();
                match self.mode {
                    ReaderMode::PitchFollow => {
                        self.add_crown_scroll_delta(s * lh);
                    }
                    ReaderMode::AutoRollSpeed => {
                        self.base_speed_px_s = clamp(
                            self.base_speed_px_s + s * CROWN_SPEED_STEP_PX_S,
                            MIN_BASE_SPEED_PX_S,
                            MAX_BASE_SPEED_PX_S,
                        );
                        let step_px = if self.paused { lh } else { lh * 0.5 };
                        self.add_crown_scroll_delta(s * step_px);
                    }
                }
                self.maybe_emit_telemetry(cmds);
            }
            AppInput::ImuMotion {
                pitch_deg,
                roll_deg,
                dt_s,
                ..
            } => {
                if pitch_deg.is_finite() {
                    self.last_pitch_deg = pitch_deg;
                }
                if roll_deg.is_finite() {
                    self.last_roll_deg = roll_deg;
                }
                self.has_imu_sample = true;

                if self.mode == ReaderMode::AutoRollSpeed && !self.paused {
                    let new_target_mult =
                        self.head_control.roll_speed_multiplier(self.last_roll_deg);
                    if libm::fabsf(new_target_mult - self.last_roll_target_mult) > 0.05 {
                        self.last_roll_target_mult = new_target_mult;
                        self.wake_hud();
                    }
                }

                if self.needs_pitch_calibration {
                    self.head_control.calibrate_zero(self.last_pitch_deg);
                    self.needs_pitch_calibration = false;
                }

                if dt_s.is_finite() && dt_s > 0.0 {
                    let dt = clamp(dt_s, 0.0, MAX_DT_S);
                    let hud_dt = clamp(dt_s, 0.0, MAX_HUD_DT_S);
                    self.step_physics(dt, hud_dt, cmds);
                    self.imu_credit_s = clamp(self.imu_credit_s + hud_dt, 0.0, MAX_HUD_DT_S);
                }
            }
            AppInput::NodConfirm => {
                self.cycle_font_size();
            }
            AppInput::PointerClick(_) => {}
        }
    }

    fn on_protocol(
        &mut self,
        payload: &AppPayload,
        _sys: &SystemSnapshot,
        cmds: &mut ShellCmdQueue,
    ) {
        if let AppPayload::Reader(msg) = payload {
            match msg {
                ReaderMessage::Meta(meta) => self.handle_book_meta(meta, cmds),
                ReaderMessage::Chunk(chunk) => self.handle_book_chunk(chunk),
                ReaderMessage::Progress(_) | ReaderMessage::RequestChunk { .. } => {}
            }
        }
    }

    fn tick(
        &mut self,
        dt_s: f32,
        _sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return;
        }
        let hud_dt_raw = clamp(dt_s, 0.0, MAX_HUD_DT_S);
        let credit = self.imu_credit_s.min(hud_dt_raw);
        self.imu_credit_s = (self.imu_credit_s - credit).max(0.0);
        let rem_hud_dt = (hud_dt_raw - credit).max(0.0);
        let rem_phys_dt = rem_hud_dt.min(MAX_DT_S);

        if rem_hud_dt > 1e-5 {
            self.step_physics(rem_phys_dt, rem_hud_dt, cmds);
        } else {
            self.maybe_emit_telemetry(cmds);
        }
    }

    fn state_hash(&self, hasher: &mut StateHasher) {
        hasher.write_u8(self.mode as u8);
        hasher.write_bool(self.paused);
        hasher.write_bool(self.is_sample);
        hasher.write_u32(self.book_id);
        hasher.write_u32(self.total_bytes);
        hasher.write_u32(self.buf_start_offset);
        hasher.write_u32(self.text_revision);
        hasher.write_u8(self.font_size_px);
        hasher.write_u16(self.lines.len() as u16);
        hasher.write_str(self.title.as_str());
        hasher.write_str(self.chapter.as_str());
        hasher.write_f32_quantized(self.scroll_y, 0.1);
        hasher.write_f32_quantized(self.scroll_target_y(), 0.1);
        hasher.write_u16(self.progress_permille());
        hasher.write_f32_quantized(self.base_speed_px_s, 0.5);
        hasher.write_bool(self.recal_flash_s > 0.0);
        hasher.write_bool(self.mode_flash_s > 0.0);
        hasher.write_bool(self.font_flash_s > 0.0);
        hasher.write_bool(self.hud_dimmed);

        match self.mode {
            ReaderMode::PitchFollow => {
                // Deliberately ignore sub-deadzone head jitter when stationary so GPU sleeps!
                let active = !self.is_in_pitch_deadzone()
                    || libm::fabsf(self.scroll_velocity) > 0.05
                    || self.recal_flash_s > 0.0;
                hasher.write_bool(active);
                if active {
                    hasher.write_f32_quantized(self.relative_pitch_deg(), 0.25);
                } else {
                    hasher.write_i32(0);
                }
            }
            ReaderMode::AutoRollSpeed => {
                hasher.write_bool(self.is_roll_level());
                hasher.write_f32_quantized(self.roll_multiplier, 0.05);
            }
        }
    }

    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _hits: &mut HitTable<32>,
    ) {
        // Lazily refine pre-wrapped line table ONLY when text, font size, or font metrics change
        // (never on steady-state or scrolling frames).
        let font_ready_changed = self.last_font_ready != sys.font_ready;
        let measured_cjk = painter.measure_text("汉", self.font_size_px).0;
        let effective_cjk = if measured_cjk.is_finite() && measured_cjk > 1.0 {
            measured_cjk
        } else {
            f32::from(self.font_size_px)
        };
        if self.layout_dirty
            || font_ready_changed
            || libm::fabsf(effective_cjk - self.last_cjk_width) > 0.25
        {
            self.rewrap_with_backend(painter.backend());
            self.last_font_ready = sys.font_ready;
            self.last_cjk_width = effective_cjk;
            self.layout_dirty = false;
            self.header_dirty = true;
        }

        if self.header_dirty {
            self.cached_header.clear();
            let _ = self.cached_header.push_str(self.title.as_str());
            if !self.chapter.is_empty() {
                if !self.cached_header.is_empty() {
                    let _ = self.cached_header.push_str(" · ");
                }
                let _ = self.cached_header.push_str(self.chapter.as_str());
            }
            truncate_to_width(
                painter.backend(),
                &mut self.cached_header,
                HEADER_FONT_PX,
                245.0,
            );
            self.header_dirty = false;
        }

        // Sample smooth top/bottom reading HUD auto-fade opacity (`190 -> 60`).
        let hud_alpha = self.sample_hud_alpha(anim);

        // 1. Scrolling body text + top/bottom optical edge fade.
        self.render_body(painter);

        // 2. Minimal single-line top header + 1px progress hairline (zero cards/boxes).
        self.render_header(painter, anim, hud_alpha);

        // 3. Mode-specific subtle peripheral motion indicator.
        match self.mode {
            ReaderMode::PitchFollow => self.render_pitch_indicator(painter, anim),
            ReaderMode::AutoRollSpeed => self.render_roll_speed_arc(painter, anim, hud_alpha),
        }

        // 4. Honest footer sample cue while built-in offline sample passage is active.
        self.render_sample_cue(painter, hud_alpha);

        // 5. Ultra-thin bottom reading progress hairline (`y = 214`, `x = 40..500`, `1.5 px`).
        self.render_bottom_progress_hairline(painter, hud_alpha);
    }
}

/// Format a speed multiplier (`1.0x`, `2.6x`, `0.0x`, `-0.35x`) with zero heap allocation.
fn format_multiplier<const N: usize>(out: &mut String<N>, mult: f32) {
    if !mult.is_finite() || libm::fabsf(mult) < 0.005 {
        let _ = out.push_str("0.0x");
        return;
    }
    if mult < 0.0 {
        let centis = (libm::roundf((-mult) * 100.0) as u32).max(1);
        let _ = write!(out, "-{}.{:02}x", centis / 100, centis % 100);
    } else {
        let tenths = libm::roundf(mult * 10.0) as u32;
        let _ = write!(out, "{}.{}x", tenths / 10, tenths % 10);
    }
}

/// Find the largest UTF-8 char boundary `<= max_bytes` in `s`.
#[inline]
fn truncate_utf8_len(s: &str, max_bytes: usize) -> usize {
    if s.len() <= max_bytes {
        return s.len();
    }
    let mut end = max_bytes;
    while end > 0 && !s.is_char_boundary(end) {
        end -= 1;
    }
    end
}

/// Truncate `label` in-place with an ellipsis (`…`) if its measured width exceeds `max_w`.
fn truncate_to_width<const N: usize, B: RenderBackend>(
    backend: &B,
    label: &mut String<N>,
    size_px: u8,
    max_w: f32,
) {
    let cur_w = backend.measure_text(label.as_str(), size_px).0;
    if !cur_w.is_finite() || cur_w <= 0.0 || cur_w <= max_w {
        return;
    }
    let ellipsis_w = backend.measure_text("…", size_px).0.max(6.0);
    let target_w = (max_w - ellipsis_w).max(16.0);
    while !label.is_empty() && backend.measure_text(label.as_str(), size_px).0 > target_w {
        let _ = label.pop();
    }
    let _ = label.push('…');
}
