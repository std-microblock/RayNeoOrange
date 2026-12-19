#![cfg_attr(not(test), no_std)]
//! RayNeoOrange OS Spatial Declarative UI Engine (`no_std`, zero-allocation, backend-agnostic).
//!
//! Designed for dual-eye `540 × 220` monochrome green AR micro-LED waveguides where `luma::BG`
//! (`0`) is optically transparent air and continuous binocular depth planes separate ambient
//! chrome, surfaces, elevated views, hovered controls, and the floating IMU radial pointer.
//!
//! # Core Architecture
//! - [`backend`]: [`RenderBackend`] trait, [`StereoPainter`] transform/opacity/clip/depth stack,
//!   [`RectF`], [`Tilt25D`], [`VisualProps`], [`depth`] planes, and [`luma`] constants.
//! - [`pointer`]: [`WidgetId`], [`HitTarget`], [`HitTable`], and [`ImuPointer`] (2D spring
//!   smoothing, magnetic target pull, subpixel radial dimming halo, and hover lift/glow springs).
//! - [`spatial`]: [`SpatialCamera`] and [`SpatialItemTransform`] for 2.5D curved-horizon virtual
//!   canvases plus [`draw_center_focus_brackets`] optical corner reticle.
//! - [`layout`]: Zero-allocation [`RectF`] splitters, [`RowLayout`], [`ColLayout`],
//!   [`GridLayout`], [`StackAnchor`], and de-cardified optical UI primitives.
//! - [`dirty`]: [`DirtyTracker`] and [`StateHasher`] power-gating so GPU & display clocks stay
//!   OFF when state is unchanged and all animations have settled.
//!
//! Legacy demo HUD modules (`gpu_render`, `pages`, `widgets`, `HudState`, `render_hud`) remain
//! available behind the default `legacy-hud` feature so `orange-firmware` stays green during
//! the phased OS migration.

pub mod backend;
pub mod dirty;
pub mod layout;
pub mod pointer;
pub mod spatial;

pub use backend::{
    MAX_LAYER_DEPTH, RectF, RenderBackend, StereoPainter, TextAlign, Tilt25D, VIEWPORT_CX,
    VIEWPORT_CY, VIEWPORT_H, VIEWPORT_RECT, VIEWPORT_W, VisualProps, depth, luma,
};
pub use dirty::{DirtyTracker, StateHasher};
pub use layout::{
    ColLayout, GridLayout, RowLayout, StackAnchor, draw_hairline_divider, draw_minimal_battery,
    draw_progress_line, draw_ring_gauge, draw_status_pill_minimal,
};
pub use pointer::{
    HitTable, HitTarget, IMU_DEADZONE_SETTLE_S, IMU_DEADZONE_TRACK_DEG, IMU_DEADZONE_WAKE_DEG,
    ImuPointer, WidgetId, wrap_deg_180,
};
pub use spatial::{
    SpatialCamera, SpatialItemTransform, draw_center_focus_brackets, draw_focus_brackets_at,
};

#[cfg(test)]
mod tests;

// ============================================================================
// Legacy Demo HUD (gated behind `feature = "legacy-hud"` until Phase 5)
// ============================================================================

#[cfg(feature = "legacy-hud")]
pub mod gpu_render;
#[cfg(feature = "legacy-hud")]
pub mod pages;
#[cfg(feature = "legacy-hud")]
pub mod widgets;

#[cfg(feature = "legacy-hud")]
pub use gpu_render::{GpuStereoStats, render_hud_eye_gpu_async, render_hud_gpu_async};

#[cfg(feature = "legacy-hud")]
use embedded_graphics::pixelcolor::Gray4;
#[cfg(feature = "legacy-hud")]
use orange_display::{DistancePreset, Gray4Canvas, StereoCanvas, StereoFramebuffer};

/// Total number of HUD pages cycled via the optical crown.
#[cfg(feature = "legacy-hud")]
pub const PAGE_COUNT: u8 = 4;
/// Page 0: Home / Clock + Telemetry.
#[cfg(feature = "legacy-hud")]
pub const PAGE_HOME: u8 = 0;
/// Page 1: Spatial IMU Horizon & Anti-Shake Demo.
#[cfg(feature = "legacy-hud")]
pub const PAGE_IMU: u8 = 1;
/// Page 2: Distance / Depth Stereo Lab.
#[cfg(feature = "legacy-hud")]
pub const PAGE_STEREO: u8 = 2;
/// Page 3: System & Sensors Diagnostics.
#[cfg(feature = "legacy-hud")]
pub const PAGE_DIAG: u8 = 3;

/// High-contrast `Gray4` waveguide palette (`0` = transparent, `15` = peak luminance).
#[cfg(feature = "legacy-hud")]
pub const C_BG: Gray4 = Gray4::new(0);
#[cfg(feature = "legacy-hud")]
pub const C_FAINT: Gray4 = Gray4::new(2);
#[cfg(feature = "legacy-hud")]
pub const C_BORDER: Gray4 = Gray4::new(4);
#[cfg(feature = "legacy-hud")]
pub const C_DIM: Gray4 = Gray4::new(7);
#[cfg(feature = "legacy-hud")]
pub const C_TEXT: Gray4 = Gray4::new(10);
#[cfg(feature = "legacy-hud")]
pub const C_BRIGHT: Gray4 = Gray4::new(15);

/// Snapshot of system, sensor, and UI state rendered by [`render_hud`].
#[cfg(feature = "legacy-hud")]
#[derive(Debug, Clone, Copy)]
pub struct HudState {
    // RTC clock & date
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
    pub year: u16,
    pub month: u8,
    pub day: u8,

    // Dual fuel gauges & pack voltage
    pub battery_left_pct: u8,
    pub battery_right_pct: u8,
    pub battery_mv: u16,

    // Bluetooth status
    pub ble_connected: bool,
    pub ble_ready: bool,
    pub ble_status: &'static str,

    // Optical crown input & page navigation (0..=3)
    pub crown_pos: i32,
    pub active_page: u8,

    // 6-DOF IMU attitude & anti-shake viewport stabilization offset
    pub imu_pitch_deg: f32,
    pub imu_roll_deg: f32,
    pub imu_yaw_deg: f32,
    pub stabilizer_dx: i16,
    pub stabilizer_dy: i16,
    pub stabilizer_dx_f32: f32,
    pub stabilizer_dy_f32: f32,

    // Binocular convergence preset
    pub distance_mode: DistancePreset,

    // Hall sensor & ambient light sensor
    pub temple_open: bool,
    pub light_lux: u16,

    // Hardware 2.5D Vector GPU (GC265) status & frame telemetry
    pub gpu_hw: bool,
    pub gpu_chip_id: u16,
    pub gpu_freq_mhz: u16,
    pub gpu_last_build_us: u32,
    pub gpu_last_us: u32,
    pub gpu_last_pack_us: u32,
    pub disp_last_scan_us: u32,
    pub gpu_last_draws: u16,
    pub fps_x10: u16,
    pub frame_total_us: u32,
}

#[cfg(feature = "legacy-hud")]
impl Default for HudState {
    fn default() -> Self {
        Self {
            hour: 0,
            minute: 0,
            second: 0,
            year: 2026,
            month: 1,
            day: 1,
            battery_left_pct: 82,
            battery_right_pct: 82,
            battery_mv: 4000,
            ble_connected: false,
            ble_ready: false,
            ble_status: "INIT",
            crown_pos: 0,
            active_page: PAGE_HOME,
            imu_pitch_deg: 0.0,
            imu_roll_deg: 0.0,
            imu_yaw_deg: 0.0,
            stabilizer_dx: 0,
            stabilizer_dy: 0,
            stabilizer_dx_f32: 0.0,
            stabilizer_dy_f32: 0.0,
            distance_mode: DistancePreset::Medium,
            temple_open: true,
            light_lux: 250,
            gpu_hw: false,
            gpu_chip_id: 0,
            gpu_freq_mhz: 0,
            gpu_last_build_us: 0,
            gpu_last_us: 0,
            gpu_last_pack_us: 0,
            disp_last_scan_us: 0,
            gpu_last_draws: 0,
            fps_x10: 0,
            frame_total_us: 0,
        }
    }
}

/// Render the full RayNeoOrange stereo HUD into `left` and `right` [`Gray4Canvas`]es.
#[cfg(feature = "legacy-hud")]
pub fn render_hud(left: &mut Gray4Canvas, right: &mut Gray4Canvas, state: &HudState) {
    left.clear_black();
    right.clear_black();

    // Lock HUD viewport strictly to (0, 0); IMU anti-shake shifting disabled.
    let dx = 0;
    let dy = 0;

    let mut stereo = StereoCanvas::new(left, right, dx, dy, 0);

    widgets::draw_status_bar(&mut stereo, state);

    match state.active_page % PAGE_COUNT {
        PAGE_HOME => pages::draw_page_home(&mut stereo, state),
        PAGE_IMU => pages::draw_page_imu(&mut stereo, state),
        PAGE_STEREO => pages::draw_page_stereo(&mut stereo, state),
        _ => pages::draw_page_diag(&mut stereo, state),
    }

    widgets::draw_nav_bar(&mut stereo, state);
}

/// Convenience helper to render directly into a [`StereoFramebuffer`].
#[cfg(feature = "legacy-hud")]
#[inline]
pub fn render_hud_stereo(fb: &mut StereoFramebuffer, state: &HudState) {
    render_hud(&mut fb.left, &mut fb.right, state);
}
