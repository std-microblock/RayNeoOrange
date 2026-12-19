#![no_std]
//! RayNeoOrange AR HUD UI engine with IMU anti-shake viewport offset and layered binocular depth.
//!
//! Renders sharp 4-bit grayscale (`Gray4`) pages optimized for the dual-eye `540 x 220`
//! green micro-LED waveguide optical engine where `Gray4::BLACK` is optically transparent.

pub mod gpu_render;
pub mod pages;
pub mod widgets;

pub use gpu_render::{GpuStereoStats, render_hud_eye_gpu_async, render_hud_gpu_async};

use embedded_graphics::pixelcolor::Gray4;
use orange_display::{DistancePreset, Gray4Canvas, StereoCanvas, StereoFramebuffer};

/// Total number of HUD pages cycled via the optical crown.
pub const PAGE_COUNT: u8 = 4;
/// Page 0: Home / Clock + Telemetry.
pub const PAGE_HOME: u8 = 0;
/// Page 1: Spatial IMU Horizon & Anti-Shake Demo.
pub const PAGE_IMU: u8 = 1;
/// Page 2: Distance / Depth Stereo Lab.
pub const PAGE_STEREO: u8 = 2;
/// Page 3: System & Sensors Diagnostics.
pub const PAGE_DIAG: u8 = 3;

/// High-contrast `Gray4` waveguide palette (`0` = transparent, `15` = peak luminance).
pub const C_BG: Gray4 = Gray4::new(0);
pub const C_FAINT: Gray4 = Gray4::new(2);
pub const C_BORDER: Gray4 = Gray4::new(4);
pub const C_DIM: Gray4 = Gray4::new(7);
pub const C_TEXT: Gray4 = Gray4::new(10);
pub const C_BRIGHT: Gray4 = Gray4::new(15);

/// Snapshot of system, sensor, and UI state rendered by [`render_hud`].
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
///
/// - Clears both canvases to transparent black (`Gray4::BLACK`).
/// - Applies `state.stabilizer_dx` / `state.stabilizer_dy` smoothly across the viewport
///   so IMU anti-shake visibly stabilizes the floating HUD.
/// - Applies subtle per-layer horizontal binocular disparity (`0 px` background chrome,
///   `+2..+3 px` mid cards, `+4..+6 px` focal foreground cards) on top of the global
///   focal plane set on [`orange_display::DisplayController::set_distance`].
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
#[inline]
pub fn render_hud_stereo(fb: &mut StereoFramebuffer, state: &HudState) {
    render_hud(&mut fb.left, &mut fb.right, state);
}
