#![cfg_attr(not(test), no_std)]
//! **3D Vector & Light-Disturbance Navigation App** (`AppId::Nav`) for RayNeoOrange OS.
//!
//! Features two waveguide-optimized display modes morphed nonlinearly via the optical crown:
//! - [`NavDisplayMode::Immersive3D`]: True 3D perspective extruded wireframe city rendered
//!   back-to-front via [`StereoPainter`] with binocular depth stratification / off-axis stereo
//!   camera shift, subtle IMU head-yaw parallax, multi-pass glowing route ribbon, floating POI
//!   diamond markers + Chinese labels, ego chevron, soft waveguide edge fade, elevated focal
//!   turn header, and bottom ETA bar.
//! - [`NavDisplayMode::Lite`] (轻打扰模式): Leaves >90% of the field of view completely
//!   transparent with a single bottom status line and a de-cardified sleek junction turn banner
//!   that slides down smoothly (`y: -44 -> 18`, `opacity: 0 -> 1`, `depth::ELEVATED`) using
//!   [`SpringPreset::Snappy`] when approaching a junction (`near_junction || dist_to_turn_m <= 80`)
//!   or toggled via `CrownPress` / `TempleTap`.
//!
//! Consumes live `AppPayload::Nav(NavMessage::Summary | VectorFrame | Stop)` from the Android
//! Companion App with 60 fps ego motion/heading interpolation between 2–5 Hz BLE updates, and
//! runs a built-in Shanghai `"复兴中路"` 3D city preview (`全家便利店`, `星巴克`) until the first
//! live phone message arrives.

pub mod demo;
pub mod format;
pub mod proj;
pub mod render;

#[cfg(test)]
mod tests;

use core::f32::consts::PI;

use heapless::{String, Vec};
use libm::{expf, fabsf};
use orange_anim::{AnimId, DefaultAnimBank, Spring1D, SpringPreset, anim_id, clamp};
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot,
};
use orange_protocol::AppPayload;
use orange_protocol::nav::{Maneuver, NavDisplayMode, NavMessage, NavSummary, NavVectorFrame};
use orange_ui::{HitTable, RenderBackend, StateHasher, StereoPainter};

use crate::demo::{build_demo_summary, build_demo_vector_frame};
use crate::format::format_live_nav_hint;
use crate::proj::wrap_deg_180;
use crate::render::{
    NavRenderParams, render_idle, render_immersive_3d, render_lite, render_map_2d, render_standby,
};

pub use crate::proj::{Camera3D, ProjectedBox, ProjectedPoint};

/// Retained spring ID for nonlinear cross-morph (`0.0` = map view, `1.0` = `Lite`).
pub const ANIM_MODE_MORPH: AnimId = anim_id!("nav.mode_morph");

/// Retained spring ID for 3D <-> 2D map cross-morph (`0.0` = `Immersive3D`, `1.0` = `Map2D`).
pub const ANIM_MAP_2D_MORPH: AnimId = anim_id!("nav.map_2d_morph");

/// Retained spring ID for the Lite near-junction slide-down banner (`0.0` hidden -> `1.0` visible).
pub const ANIM_LITE_BANNER: AnimId = anim_id!("nav.lite_banner");

/// Distance threshold (meters) that automatically triggers the Lite junction turn banner.
pub const NEAR_JUNCTION_DIST_M: u32 = 80;

/// Maximum dead-reckoning extrapolation horizon (seconds) between BLE vector frames.
const MAX_EXTRAPOLATE_S: f32 = 0.55;

/// Speed threshold (m/s) above which live navigation is considered actively moving.
const MOVING_SPEED_EPS_MS: f32 = 0.15;

/// Angular deadzone (degrees) on IMU yaw deltas so stationary MEMS jitter never disturbs
/// `head_yaw_spring`, wakes `continuous_render`, or triggers GPU redraws.
const IMU_YAW_DEADZONE_DEG: f32 = 0.25;

/// Active data source feeding [`NavApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NavSource {
    /// Built-in Shanghai `"复兴中路"` 3D city preview (before first live phone packet).
    Demo,
    /// Real-time BLE navigation stream from Android Companion App (`ArtSeek` Amap collector).
    Live,
    /// Navigation explicitly stopped via `NavMessage::Stop`.
    Idle,
}

/// RayNeoOrange OS 3D Vector & Light-Disturbance Navigation Application (`AppId::Nav`).
#[derive(Debug, Clone)]
pub struct NavApp {
    source: NavSource,
    /// Whether `Idle` / cold-start allows falling back to the built-in Shanghai `"复兴中路"` demo.
    /// `true` in [`NavApp::new`] (sim/tests), `false` in [`NavApp::new_standby`] (real glasses firmware).
    allow_demo_fallback: bool,
    mode: NavDisplayMode,
    /// Last mode sent by the Companion App so local Crown overrides aren't clobbered by 1 Hz packets.
    last_phone_mode: Option<NavDisplayMode>,

    summary: NavSummary,
    frame: NavVectorFrame,

    // --- Built-in Shanghai demo clock ---
    demo_elapsed_s: f32,
    demo_seq: u16,

    // --- Smooth 60 fps ego interpolation between 2–5 Hz BLE vector updates ---
    has_live_frame: bool,
    has_emitted_live_hint: bool,
    time_since_frame_s: f32,
    smooth_speed_ms: f32,
    target_speed_ms: f32,
    interp_z_err_m: f32,
    interp_heading_err_rad: f32,
    prev_frame_heading_cdeg: i16,
    route_pulse_phase: f32,

    // --- Subtle IMU head-yaw parallax coupling ---
    head_yaw_spring: Spring1D,
    imu_yaw_origin_deg: Option<f32>,
    last_imu_yaw_deg: f32,

    // --- Retained spring mirrors for `capabilities()` & `state_hash()` ---
    mode_morph: f32,
    map_2d_morph: f32,
    mode_transitioning: bool,
    banner_t: f32,
    banner_animating: bool,
    lite_junction_preview: bool,
}

impl Default for NavApp {
    fn default() -> Self {
        Self::new()
    }
}

impl NavApp {
    /// Create a new [`NavApp`] initialized with the built-in Shanghai `"复兴中路"` 3D city preview.
    pub fn new() -> Self {
        let mode = NavDisplayMode::Immersive3D;
        let summary = build_demo_summary(0.0, mode);
        let frame = build_demo_vector_frame(0.0, 0);
        Self {
            source: NavSource::Demo,
            allow_demo_fallback: true,
            mode,
            last_phone_mode: None,
            summary,
            frame,
            demo_elapsed_s: 0.0,
            demo_seq: 0,
            has_live_frame: false,
            has_emitted_live_hint: false,
            time_since_frame_s: 0.0,
            smooth_speed_ms: 0.0,
            target_speed_ms: 0.0,
            interp_z_err_m: 0.0,
            interp_heading_err_rad: 0.0,
            prev_frame_heading_cdeg: 0,
            route_pulse_phase: 0.0,
            head_yaw_spring: Spring1D::new(0.0, SpringPreset::Gentle),
            imu_yaw_origin_deg: None,
            last_imu_yaw_deg: 0.0,
            mode_morph: 0.0,
            map_2d_morph: 0.0,
            mode_transitioning: false,
            banner_t: 0.0,
            banner_animating: false,
            lite_junction_preview: false,
        }
    }

    /// Create a new [`NavApp`] in honest standby mode without any fake `"复兴中路"` demo route
    /// or buildings (`source == NavSource::Idle`, empty summary/frame, zero idle GPU/IMU wakeups).
    ///
    /// Renders a crisp standby prompt (`"未在导航"` / `"手机打开高德或百度导航后自动同步"`)
    /// until live [`NavMessage::Summary`] / [`NavMessage::VectorFrame`] packets arrive from the
    /// Companion App, and returns cleanly to standby on [`NavMessage::Stop`].
    pub fn new_standby() -> Self {
        Self {
            source: NavSource::Idle,
            allow_demo_fallback: false,
            mode: NavDisplayMode::Immersive3D,
            last_phone_mode: None,
            summary: Self::empty_summary(NavDisplayMode::Immersive3D),
            frame: Self::empty_frame(),
            demo_elapsed_s: 0.0,
            demo_seq: 0,
            has_live_frame: false,
            has_emitted_live_hint: false,
            time_since_frame_s: 0.0,
            smooth_speed_ms: 0.0,
            target_speed_ms: 0.0,
            interp_z_err_m: 0.0,
            interp_heading_err_rad: 0.0,
            prev_frame_heading_cdeg: 0,
            route_pulse_phase: 0.0,
            head_yaw_spring: Spring1D::new(0.0, SpringPreset::Gentle),
            imu_yaw_origin_deg: None,
            last_imu_yaw_deg: 0.0,
            mode_morph: 0.0,
            map_2d_morph: 0.0,
            mode_transitioning: false,
            banner_t: 0.0,
            banner_animating: false,
            lite_junction_preview: false,
        }
    }

    fn empty_summary(mode: NavDisplayMode) -> NavSummary {
        NavSummary {
            maneuver: Maneuver::Straight,
            dist_to_turn_m: 0,
            remaining_m: 0,
            remaining_min: 0,
            near_junction: false,
            mode,
            road_name: String::new(),
            eta_text: String::new(),
        }
    }

    fn empty_frame() -> NavVectorFrame {
        NavVectorFrame {
            seq: 0,
            heading_cdeg: 0,
            speed_cms: 0,
            route: Vec::new(),
            buildings: Vec::new(),
            pois: Vec::new(),
        }
    }

    /// Returns `true` when navigation guidance (`Demo` or `Live`) is currently active.
    #[inline]
    pub const fn is_active(&self) -> bool {
        !matches!(self.source, NavSource::Idle)
    }

    /// Current active data source (`Demo`, `Live`, or `Idle`).
    #[inline]
    pub const fn source(&self) -> NavSource {
        self.source
    }

    /// Current target display mode (`Immersive3D` or `Lite`).
    #[inline]
    pub const fn mode(&self) -> NavDisplayMode {
        self.mode
    }

    /// Current active [`NavSummary`].
    #[inline]
    pub const fn summary(&self) -> &NavSummary {
        &self.summary
    }

    /// Current active [`NavVectorFrame`].
    #[inline]
    pub const fn vector_frame(&self) -> &NavVectorFrame {
        &self.frame
    }

    /// Current nonlinear mode morph progress (`0.0` = map view, `1.0` = `Lite`).
    #[inline]
    pub const fn mode_morph(&self) -> f32 {
        self.mode_morph
    }

    /// Current 3D <-> 2D map morph progress (`0.0` = `Immersive3D`, `1.0` = `Map2D`).
    #[inline]
    pub const fn map_2d_morph(&self) -> f32 {
        self.map_2d_morph
    }

    /// Current Lite junction banner spring value (`0.0` hidden at `y = -44`, `1.0` shown at `y = 18`).
    #[inline]
    pub const fn banner_t(&self) -> f32 {
        self.banner_t
    }

    /// Current smoothed IMU head-yaw parallax angle (degrees).
    #[inline]
    pub const fn head_yaw_deg(&self) -> f32 {
        self.head_yaw_spring.value()
    }

    /// Current interpolated forward offset (meters) applied between BLE vector frames.
    #[inline]
    pub fn current_ego_dz_m(&self) -> f32 {
        match self.source {
            NavSource::Live => {
                self.smooth_speed_ms * self.time_since_frame_s.min(MAX_EXTRAPOLATE_S)
                    + self.interp_z_err_m
            }
            NavSource::Demo | NavSource::Idle => 0.0,
        }
    }

    /// Returns `true` if the Lite slide-down junction turn banner should currently be visible.
    #[inline]
    pub const fn should_show_lite_junction_banner(&self) -> bool {
        matches!(self.source, NavSource::Demo | NavSource::Live)
            && matches!(self.mode, NavDisplayMode::Lite)
            && (self.summary.near_junction
                || self.summary.dist_to_turn_m <= NEAR_JUNCTION_DIST_M
                || self.lite_junction_preview)
    }

    /// Returns `true` while live navigation has non-zero speed or active residual interpolation.
    #[inline]
    pub fn is_live_moving(&self) -> bool {
        if self.source != NavSource::Live {
            return false;
        }
        let speed_moving =
            self.target_speed_ms > MOVING_SPEED_EPS_MS || self.smooth_speed_ms > MOVING_SPEED_EPS_MS;
        let extrapolating = speed_moving && self.time_since_frame_s < MAX_EXTRAPOLATE_S;
        let residual_active =
            fabsf(self.interp_z_err_m) > 0.01 || fabsf(self.interp_heading_err_rad) > 0.002;
        extrapolating || residual_active || self.target_speed_ms > MOVING_SPEED_EPS_MS
    }

    /// Restart the built-in Shanghai `"复兴中路"` preview scene (e.g. from `Idle` state).
    pub fn restart_demo(&mut self) {
        self.source = NavSource::Demo;
        self.demo_elapsed_s = 0.0;
        self.demo_seq = 0;
        self.has_live_frame = false;
        self.has_emitted_live_hint = false;
        self.summary = build_demo_summary(0.0, self.mode);
        self.frame = build_demo_vector_frame(0.0, 0);
        self.smooth_speed_ms = 0.0;
        self.target_speed_ms = 0.0;
        self.interp_z_err_m = 0.0;
        self.interp_heading_err_rad = 0.0;
        self.lite_junction_preview = false;
    }

    /// Render the navigation UI using an explicit stereoscopic camera `eye_sign`
    /// (`+1.0` = Left eye, `-1.0` = Right eye, `0.0` = backend-managed `set_depth` disparity).
    ///
    /// When `eye_sign != 0.0`, every 3D world vertex receives true off-axis stereoscopic camera-X
    /// shift directly in world space while HUD overlays retain their optical depth planes.
    pub fn render_for_eye<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _hits: &mut HitTable<32>,
        eye_sign: f32,
    ) {
        let morph_target = mode_to_morph(self.mode);
        let morph_val = anim.spring_from(
            ANIM_MODE_MORPH,
            self.mode_morph,
            morph_target,
            SpringPreset::Snappy,
        );
        self.mode_morph = morph_val;

        let map_2d_target = mode_to_map_2d(self.mode);
        let map_2d_val = anim.spring_from(
            ANIM_MAP_2D_MORPH,
            self.map_2d_morph,
            map_2d_target,
            SpringPreset::Snappy,
        );
        self.map_2d_morph = map_2d_val;

        let banner_target = if self.should_show_lite_junction_banner() {
            1.0
        } else {
            0.0
        };
        let banner_val = anim.spring_from(
            ANIM_LITE_BANNER,
            self.banner_t,
            banner_target,
            SpringPreset::Snappy,
        );
        self.banner_t = banner_val;

        if self.source == NavSource::Idle {
            if self.allow_demo_fallback {
                render_idle(painter);
            } else {
                render_standby(painter);
            }
            return;
        }

        let params = NavRenderParams {
            mode_morph: self.mode_morph,
            map_2d_morph: self.map_2d_morph,
            banner_t: self.banner_t,
            ego_dz_m: self.current_ego_dz_m(),
            ego_yaw_rad: self.interp_heading_err_rad,
            head_yaw_deg: self.head_yaw_spring.value(),
            route_pulse_phase: self.route_pulse_phase,
            eye_sign,
            is_moving: (self.source == NavSource::Demo && self.frame.speed_cms > 0)
                || self.is_live_moving(),
        };

        render_immersive_3d(painter, &self.summary, &self.frame, sys, &params);
        render_map_2d(painter, &self.summary, &self.frame, sys, &params);
        render_lite(painter, &self.summary, sys, &params);
    }

    fn cycle_mode(&mut self, delta: i32, anim: &mut DefaultAnimBank) {
        let old_morph = self.mode_morph;
        let old_map_2d = self.map_2d_morph;
        if anim.get(ANIM_MODE_MORPH).is_none() {
            anim.snap(ANIM_MODE_MORPH, old_morph);
        }
        if anim.get(ANIM_MAP_2D_MORPH).is_none() {
            anim.snap(ANIM_MAP_2D_MORPH, old_map_2d);
        }
        let was_banner = self.should_show_lite_junction_banner();

        self.mode = if delta >= 0 {
            match self.mode {
                NavDisplayMode::Immersive3D => NavDisplayMode::Map2D,
                NavDisplayMode::Map2D => NavDisplayMode::Lite,
                NavDisplayMode::Lite => NavDisplayMode::Immersive3D,
            }
        } else {
            match self.mode {
                NavDisplayMode::Immersive3D => NavDisplayMode::Lite,
                NavDisplayMode::Lite => NavDisplayMode::Map2D,
                NavDisplayMode::Map2D => NavDisplayMode::Immersive3D,
            }
        };
        self.summary.mode = self.mode;
        if self.mode == NavDisplayMode::Lite {
            self.imu_yaw_origin_deg = None;
            self.head_yaw_spring.set_target(0.0);
        }

        let new_target = mode_to_morph(self.mode);
        self.mode_morph = anim.spring(ANIM_MODE_MORPH, new_target, SpringPreset::Snappy);
        let new_2d_target = mode_to_map_2d(self.mode);
        self.map_2d_morph = anim.spring(ANIM_MAP_2D_MORPH, new_2d_target, SpringPreset::Snappy);
        self.mode_transitioning = true;

        let now_banner = self.should_show_lite_junction_banner();
        if was_banner != now_banner {
            if anim.get(ANIM_LITE_BANNER).is_none() {
                anim.snap(ANIM_LITE_BANNER, self.banner_t);
            }
            let b_target = if now_banner { 1.0 } else { 0.0 };
            self.banner_t = anim.spring(ANIM_LITE_BANNER, b_target, SpringPreset::Snappy);
            self.banner_animating = true;
        }
    }

    fn emit_live_hint(&mut self, cmds: &mut ShellCmdQueue) {
        let hint = format_live_nav_hint(&self.summary);
        let _ = cmds.push(ShellCmd::SetLiveNavHint(hint));
        self.has_emitted_live_hint = true;
    }
}

#[inline]
const fn mode_to_morph(mode: NavDisplayMode) -> f32 {
    match mode {
        NavDisplayMode::Immersive3D | NavDisplayMode::Map2D => 0.0,
        NavDisplayMode::Lite => 1.0,
    }
}

#[inline]
const fn mode_to_map_2d(mode: NavDisplayMode) -> f32 {
    match mode {
        NavDisplayMode::Map2D => 1.0,
        NavDisplayMode::Immersive3D | NavDisplayMode::Lite => 0.0,
    }
}

impl OrangeApp for NavApp {
    fn id(&self) -> AppId {
        AppId::Nav
    }

    fn capabilities(&self) -> AppCapabilities {
        let uses_imu_spatial = self.source != NavSource::Idle
            && (matches!(self.mode, NavDisplayMode::Immersive3D | NavDisplayMode::Map2D)
                || self.mode_transitioning);

        let demo_moving = self.source == NavSource::Demo && self.frame.speed_cms > 0;
        let active_map_motion = self.source != NavSource::Idle
            && matches!(self.mode, NavDisplayMode::Immersive3D | NavDisplayMode::Map2D)
            && (demo_moving
                || self.is_live_moving()
                || !self.head_yaw_spring.is_settled(0.05));

        let continuous_render =
            self.mode_transitioning || self.banner_animating || active_map_motion;

        AppCapabilities {
            imu_pointer: false,
            uses_imu_spatial,
            continuous_render,
            allow_nod_confirm: false,
        }
    }

    fn on_enter(&mut self, _sys: &SystemSnapshot) {
        // Recenter IMU yaw reference cleanly upon entering NavApp.
        self.imu_yaw_origin_deg = None;
        self.head_yaw_spring.snap(0.0);
        // If previously stopped in demo-capable builds, keep Demo ready on manual re-entry.
        // In standby firmware builds (`new_standby`), stay honestly in standby until phone streams.
        if self.source == NavSource::Idle && self.allow_demo_fallback {
            self.restart_demo();
        }
    }

    fn on_exit(&mut self) {
        self.lite_junction_preview = false;
    }

    fn on_input(
        &mut self,
        input: AppInput,
        _sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
        if self.source == NavSource::Idle && !self.allow_demo_fallback {
            return;
        }
        match input {
            AppInput::CrownRotate(delta) if delta != 0 => {
                self.cycle_mode(delta as i32, anim);
            }
            AppInput::CrownPress | AppInput::TempleTap => match self.mode {
                NavDisplayMode::Lite => {
                    if self.source == NavSource::Idle {
                        self.restart_demo();
                    }
                    if anim.get(ANIM_LITE_BANNER).is_none() {
                        anim.snap(ANIM_LITE_BANNER, self.banner_t);
                    }
                    self.lite_junction_preview = !self.lite_junction_preview;
                    let b_target = if self.should_show_lite_junction_banner() {
                        1.0
                    } else {
                        0.0
                    };
                    self.banner_t =
                        anim.spring(ANIM_LITE_BANNER, b_target, SpringPreset::Snappy);
                    self.banner_animating = true;
                }
                NavDisplayMode::Immersive3D | NavDisplayMode::Map2D => {
                    if self.source == NavSource::Idle {
                        self.restart_demo();
                    } else {
                        // Recenter heading / head-yaw parallax smoothly back to center.
                        self.imu_yaw_origin_deg = Some(self.last_imu_yaw_deg);
                        self.head_yaw_spring.set_target(0.0);
                    }
                }
            },
            AppInput::ImuMotion { yaw_deg, dt_s, .. } => {
                // Ignore IMU motion completely in settled Lite mode or Idle state;
                // both 3D drone view and 2D map follow head yaw smoothly 1:1.
                if self.source == NavSource::Idle
                    || (self.mode == NavDisplayMode::Lite && !self.mode_transitioning)
                {
                    return;
                }
                if yaw_deg.is_finite() {
                    if let Some(origin) = self.imu_yaw_origin_deg {
                        let delta = wrap_deg_180(yaw_deg - self.last_imu_yaw_deg);
                        if fabsf(delta) >= IMU_YAW_DEADZONE_DEG {
                            self.last_imu_yaw_deg = yaw_deg;
                            let raw_rel = wrap_deg_180(yaw_deg - origin);
                            // True 1:1 full-360° drone look-around: turning your head lets you
                            // naturally inspect surrounding 3D buildings & shops on all sides.
                            let next_target = if fabsf(raw_rel) < IMU_YAW_DEADZONE_DEG {
                                0.0
                            } else {
                                wrap_deg_180(raw_rel)
                            };
                            if fabsf(next_target - self.head_yaw_spring.target()) > 1e-4 {
                                // Prevent long-way-around spring wrap across the ±180° seam.
                                let cur = self.head_yaw_spring.value();
                                let shortest = wrap_deg_180(next_target - cur);
                                self.head_yaw_spring.set_target(cur + shortest);
                            }
                        }
                        if dt_s.is_finite()
                            && dt_s > 0.0
                            && !self.head_yaw_spring.is_settled(0.05)
                        {
                            self.head_yaw_spring.step(dt_s);
                            if self.head_yaw_spring.is_settled(0.05) {
                                let target = self.head_yaw_spring.target();
                                self.head_yaw_spring.snap(target);
                            }
                        }
                    } else {
                        self.imu_yaw_origin_deg = Some(yaw_deg);
                        self.last_imu_yaw_deg = yaw_deg;
                    }
                }
            }
            AppInput::CrownRotate(_)
            | AppInput::NodConfirm
            | AppInput::PointerClick(_)
            | AppInput::PointerHover(_) => {}
        }
    }

    fn on_protocol(
        &mut self,
        payload: &AppPayload,
        _sys: &SystemSnapshot,
        cmds: &mut ShellCmdQueue,
    ) {
        let AppPayload::Nav(msg) = payload else {
            return;
        };

        match msg {
            NavMessage::Summary(summary) => {
                let was_banner = self.should_show_lite_junction_banner();
                self.source = NavSource::Live;
                self.summary = summary.clone();

                // Honor phone mode changes while preserving local Crown toggles across 1 Hz repeats.
                if self.last_phone_mode != Some(summary.mode) {
                    self.last_phone_mode = Some(summary.mode);
                    if self.mode != summary.mode {
                        self.mode = summary.mode;
                        self.mode_transitioning = true;
                        if self.mode == NavDisplayMode::Lite {
                            self.imu_yaw_origin_deg = None;
                            self.head_yaw_spring.set_target(0.0);
                        }
                    }
                }
                self.summary.mode = self.mode;

                let now_banner = self.should_show_lite_junction_banner();
                if was_banner != now_banner {
                    self.banner_animating = true;
                }

                self.emit_live_hint(cmds);
            }
            NavMessage::VectorFrame(frame) => {
                let old_visual_z = self.current_ego_dz_m();
                let dt_pkt = clamp(self.time_since_frame_s, 0.0, 0.5);

                self.source = NavSource::Live;

                if self.has_live_frame && frame.seq != self.frame.seq {
                    // Fold dead-reckoning residual smoothly so 2–5 Hz BLE steps never pop.
                    let expected_step_m = self.smooth_speed_ms * dt_pkt;
                    self.interp_z_err_m = clamp(old_visual_z - expected_step_m, -3.5, 3.5);

                    let d_deg = wrap_deg_180(
                        ((frame.heading_cdeg as f32) - (self.prev_frame_heading_cdeg as f32))
                            * 0.01,
                    );
                    if fabsf(d_deg) < 35.0 {
                        self.interp_heading_err_rad = clamp(
                            self.interp_heading_err_rad - d_deg * (PI / 180.0),
                            -0.45,
                            0.45,
                        );
                    }
                } else if !self.has_live_frame {
                    self.interp_z_err_m = 0.0;
                    self.interp_heading_err_rad = 0.0;
                    self.smooth_speed_ms = clamp((frame.speed_cms as f32) * 0.01, 0.0, 45.0);
                }

                self.prev_frame_heading_cdeg = frame.heading_cdeg;
                self.target_speed_ms = clamp((frame.speed_cms as f32) * 0.01, 0.0, 45.0);
                self.frame = frame.clone();
                self.has_live_frame = true;
                self.time_since_frame_s = 0.0;

                if !self.has_emitted_live_hint
                    && (!self.summary.road_name.is_empty()
                        || self.summary.dist_to_turn_m > 0
                        || self.summary.remaining_m > 0)
                {
                    self.emit_live_hint(cmds);
                }
            }
            NavMessage::Stop => {
                self.source = NavSource::Idle;
                self.has_live_frame = false;
                self.has_emitted_live_hint = false;
                self.last_phone_mode = None;
                self.target_speed_ms = 0.0;
                self.smooth_speed_ms = 0.0;
                self.interp_z_err_m = 0.0;
                self.interp_heading_err_rad = 0.0;
                self.lite_junction_preview = false;
                self.mode_transitioning = false;
                self.banner_animating = false;
                self.banner_t = 0.0;
                self.imu_yaw_origin_deg = None;
                self.head_yaw_spring.snap(0.0);
                if !self.allow_demo_fallback {
                    self.mode = NavDisplayMode::Immersive3D;
                    self.mode_morph = 0.0;
                    self.map_2d_morph = 0.0;
                    self.summary = Self::empty_summary(NavDisplayMode::Immersive3D);
                    self.frame = Self::empty_frame();
                }
                let _ = cmds.push(ShellCmd::SetLiveNavHint(String::new()));
            }
        }
    }

    fn tick(
        &mut self,
        dt_s: f32,
        _sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
        let dt = clamp(dt_s, 0.0, 0.1);

        // 1. Sync & detect settling of mode morph springs.
        let prev_morph = self.mode_morph;
        let morph_target = mode_to_morph(self.mode);
        let morph_val = anim.spring_from(
            ANIM_MODE_MORPH,
            prev_morph,
            morph_target,
            SpringPreset::Snappy,
        );
        self.mode_morph = morph_val;

        let prev_2d = self.map_2d_morph;
        let map_2d_target = mode_to_map_2d(self.mode);
        let map_2d_val = anim.spring_from(
            ANIM_MAP_2D_MORPH,
            prev_2d,
            map_2d_target,
            SpringPreset::Snappy,
        );
        self.map_2d_morph = map_2d_val;

        self.mode_transitioning = fabsf(morph_val - morph_target) > 1e-3
            || fabsf(morph_val - prev_morph) > 1e-4
            || fabsf(map_2d_val - map_2d_target) > 1e-3
            || fabsf(map_2d_val - prev_2d) > 1e-4;

        // 2. Sync & detect settling of Lite near-junction banner spring.
        let prev_banner = self.banner_t;
        let banner_target = if self.should_show_lite_junction_banner() {
            1.0
        } else {
            0.0
        };
        let banner_val = anim.spring_from(
            ANIM_LITE_BANNER,
            prev_banner,
            banner_target,
            SpringPreset::Snappy,
        );
        self.banner_t = banner_val;
        self.banner_animating =
            fabsf(banner_val - banner_target) > 1e-3 || fabsf(banner_val - prev_banner) > 1e-4;

        // 3. Advance head-yaw spring while 3D or 2D head-tracked map is active.
        if self.source == NavSource::Idle
            || (self.mode == NavDisplayMode::Lite && !self.mode_transitioning)
        {
            if !self.head_yaw_spring.is_settled(1e-4) || fabsf(self.head_yaw_spring.value()) > 1e-4
            {
                self.head_yaw_spring.snap(0.0);
            }
        } else if dt > 0.0 && !self.head_yaw_spring.is_settled(0.05) {
            self.head_yaw_spring.step(dt);
            if self.head_yaw_spring.is_settled(0.05) {
                let target = self.head_yaw_spring.target();
                self.head_yaw_spring.snap(target);
            }
        }

        // 4. Advance built-in Shanghai 3D Demo OR smooth 60 fps Live interpolation.
        match self.source {
            NavSource::Demo => {
                if dt > 0.0
                    && self.frame.speed_cms > 0
                    && (matches!(self.mode, NavDisplayMode::Immersive3D | NavDisplayMode::Map2D)
                        || self.mode_transitioning)
                {
                    self.demo_elapsed_s += dt;
                    self.demo_seq = self.demo_seq.wrapping_add(1);
                    self.summary = build_demo_summary(self.demo_elapsed_s, self.mode);
                    self.frame = build_demo_vector_frame(self.demo_elapsed_s, self.demo_seq);
                    self.route_pulse_phase = (self.route_pulse_phase + dt * 0.72) % 1.0;
                }
            }
            NavSource::Live => {
                if dt > 0.0 {
                    self.time_since_frame_s = (self.time_since_frame_s + dt).min(10.0);

                    let alpha_spd = 1.0 - expf(-dt * 8.0);
                    self.smooth_speed_ms +=
                        (self.target_speed_ms - self.smooth_speed_ms) * alpha_spd;
                    if self.target_speed_ms <= 0.05 && self.smooth_speed_ms < 0.05 {
                        self.smooth_speed_ms = 0.0;
                    }

                    let decay = expf(-dt * 10.0);
                    self.interp_z_err_m *= decay;
                    self.interp_heading_err_rad *= decay;
                    if fabsf(self.interp_z_err_m) < 0.005 {
                        self.interp_z_err_m = 0.0;
                    }
                    if fabsf(self.interp_heading_err_rad) < 0.001 {
                        self.interp_heading_err_rad = 0.0;
                    }

                    if self.smooth_speed_ms > MOVING_SPEED_EPS_MS {
                        let rate = clamp(self.smooth_speed_ms * 0.24, 0.35, 1.5);
                        self.route_pulse_phase = (self.route_pulse_phase + dt * rate) % 1.0;
                    }
                }
            }
            NavSource::Idle => {}
        }
    }

    fn state_hash(&self, hasher: &mut StateHasher) {
        hasher.write_u8(self.source as u8);
        hasher.write_u8(self.mode.to_u8());
        hasher.write_f32_quantized(self.mode_morph, 0.004);
        hasher.write_f32_quantized(self.map_2d_morph, 0.004);
        hasher.write_f32_quantized(self.banner_t, 0.004);
        hasher.write_bool(self.lite_junction_preview);

        hasher.write_u8(self.summary.maneuver.to_u8());
        hasher.write_u32(self.summary.dist_to_turn_m);
        hasher.write_u32(self.summary.remaining_m);
        hasher.write_u16(self.summary.remaining_min);
        hasher.write_bool(self.summary.near_junction);
        hasher.write_str(self.summary.road_name.as_str());
        hasher.write_str(self.summary.eta_text.as_str());

        // Only hash 3D world pose & IMU yaw while any 3D layer is visible so static Lite mode sleeps.
        if self.mode_morph < 0.99 && self.source != NavSource::Idle {
            hasher.write_u16(self.frame.seq);
            hasher.write_i32(self.frame.heading_cdeg as i32);
            hasher.write_u16(self.frame.speed_cms);
            hasher.write_f32_quantized(self.current_ego_dz_m(), 0.02);
            hasher.write_f32_quantized(self.interp_heading_err_rad, 0.002);
            hasher.write_f32_quantized(self.head_yaw_spring.value(), 0.05);
            hasher.write_f32_quantized(self.route_pulse_phase, 0.01);
            if self.source == NavSource::Demo {
                hasher.write_f32_quantized(self.demo_elapsed_s, 0.016);
            }
        }
    }

    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    ) {
        self.render_for_eye(painter, sys, anim, hits, 0.0);
    }
}
