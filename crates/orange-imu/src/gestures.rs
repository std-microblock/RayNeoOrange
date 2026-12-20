//! Unified head & temple-tap gesture engine (`GestureEngine`) and hands-free reader
//! tilt controller (`ReaderHeadControl`) for RayNeoOrange OS.
//!
//! Supported OS gestures:
//! - [`GestureEvent::Wake`]: brisk `HeadUp` or `HeadDown` pitch past `wake_angle_deg`
//!   (controlled by [`WakeMode`], with hysteresis re-arming and cooldown).
//! - [`GestureEvent::ShakeSleep`]: fast alternating horizontal yaw (`gz_dps`) reversals
//!   with low pitch coupling (`|gz| > 1.3 * |gx|`) and `1.2 s` cooldown.
//! - [`GestureEvent::NodConfirm`]: deliberate quick downward-then-upward pitch nod
//!   (`gx < -45 dps` then `gx > +35 dps` within `550 ms`) with low yaw coupling.
//! - [`GestureEvent::TempleTap`]: sharp `< 45 ms` high-pass / jerk accelerometer impulse
//!   strictly gated by low angular velocity (`||gyro|| < 40 dps`) and `320 ms` debounce.

use libm::{fabsf, sqrtf};

use crate::driver::RawImuSample;
use crate::stabilizer::Attitude;

/// Pitch-based screen wake mode for [`GestureEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum WakeMode {
    /// Disable pitch-based wake gestures.
    Off,
    /// Wake on a brisk upward head pitch past `+wake_angle_deg`.
    #[default]
    HeadUp,
    /// Wake on a brisk downward head pitch past `-wake_angle_deg`.
    HeadDown,
}

/// High-level OS interaction gestures emitted by [`GestureEngine`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GestureEvent {
    /// Wake gesture triggered by `HeadUp` or `HeadDown` according to active [`WakeMode`].
    Wake,
    /// Fast alternating horizontal yaw shake to sleep / dismiss HUD.
    ShakeSleep,
    /// Deliberate quick downward-then-upward pitch nod to confirm / select.
    NodConfirm,
    /// Crisp fingertip tap on the temple frame (accel impulse with quiet gyro).
    TempleTap,
}

/// Tunable thresholds and timings for [`GestureEngine`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GestureConfig {
    /// Active pitch-based wake mode (`Off`, `HeadUp`, or `HeadDown`).
    pub wake_mode: WakeMode,
    /// Pitch angle magnitude threshold in degrees for `Wake` (default: `19.0°`).
    pub wake_angle_deg: f32,
    /// High-pass X accelerometer impulse threshold in `g` for `TempleTap` (default: `0.75 g`).
    pub tap_threshold_g: f32,
    /// Minimum yaw angular rate peak `|gz_dps|` for `ShakeSleep` (default: `115.0 dps`).
    pub shake_threshold_dps: f32,

    /// Pitch angle hysteresis threshold in degrees to re-arm `Wake` (default: `8.0°`).
    pub wake_hysteresis_deg: f32,
    /// Minimum mean `|gx|` across the 3-sample wake window in dps (default: `2.3 dps`).
    pub wake_min_rate_dps: f32,
    /// Maximum allowed `|roll_deg|` during `Wake` (default: `20.0°`).
    pub wake_max_roll_deg: f32,
    /// Cooldown between `Wake` events in microseconds (default: `2_000_000` = `2.0 s`).
    pub wake_cooldown_us: u64,

    /// Maximum interval between opposing yaw peaks for `ShakeSleep` in us (default: `650_000`).
    pub shake_window_us: u64,
    /// Minimum yaw-to-pitch ratio `|gz| > ratio * |gx|` for `ShakeSleep` (default: `1.3`).
    pub shake_yaw_dominance: f32,
    /// Cooldown between `ShakeSleep` events in microseconds (default: `1_200_000` = `1.2 s`).
    pub shake_cooldown_us: u64,

    /// Downward pitch rate magnitude (`gx < -nod_down_dps`) for `NodConfirm` (default: `45.0`).
    pub nod_down_dps: f32,
    /// Upward return pitch rate (`gx > nod_up_dps`) for `NodConfirm` (default: `35.0`).
    pub nod_up_dps: f32,
    /// Maximum time from down-peak to up-return for `NodConfirm` in us (default: `550_000`).
    pub nod_window_us: u64,
    /// Minimum pitch-to-yaw ratio `|gx| > ratio * |gz|` for `NodConfirm` (default: `1.3`).
    pub nod_pitch_dominance: f32,
    /// Cooldown between `NodConfirm` events in microseconds (default: `800_000` = `800 ms`).
    pub nod_cooldown_us: u64,

    /// Jerk norm threshold (`||da/dt||` in `g/s`) that triggers a tap impulse alongside
    /// elevated high-pass acceleration (default: `90.0 g/s`).
    pub tap_jerk_threshold_g_per_s: f32,
    /// Maximum impulse duration in us to qualify as a crisp tap (default: `45_000` = `45 ms`).
    pub tap_max_duration_us: u64,
    /// Strict angular-rate ceiling `||gyro|| < limit` for `TempleTap` (default: `40.0 dps`).
    pub tap_max_gyro_norm_dps: f32,
    /// Debounce cooldown between `TempleTap` events in us (default: `320_000` = `320 ms`).
    pub tap_cooldown_us: u64,
}

impl Default for GestureConfig {
    fn default() -> Self {
        Self {
            wake_mode: WakeMode::HeadUp,
            wake_angle_deg: 19.0,
            tap_threshold_g: 0.75,
            shake_threshold_dps: 115.0,

            wake_hysteresis_deg: 8.0,
            wake_min_rate_dps: 2.3,
            wake_max_roll_deg: 20.0,
            wake_cooldown_us: 2_000_000,

            shake_window_us: 650_000,
            shake_yaw_dominance: 1.3,
            shake_cooldown_us: 1_200_000,

            nod_down_dps: 45.0,
            nod_up_dps: 35.0,
            nod_window_us: 550_000,
            nod_pitch_dominance: 1.3,
            nod_cooldown_us: 800_000,

            tap_jerk_threshold_g_per_s: 90.0,
            tap_max_duration_us: 45_000,
            tap_max_gyro_norm_dps: 40.0,
            tap_cooldown_us: 320_000,
        }
    }
}

/// Minimum separation between opposite-direction peaks for shake/nod to reject single-sample glitches.
const MIN_REVERSAL_GAP_US: u64 = 35_000;
/// Low-pass baseline gravity time constant (seconds) for high-pass temple-tap extraction.
const ACCEL_LP_TAU_S: f32 = 0.10;

#[derive(Debug, Clone, Copy, Default)]
struct WakePoint {
    pitch_deg: f32,
    roll_deg: f32,
    wx_dps: f32,
    wz_dps: f32,
}

/// Unified stateful detector for `Wake`, `ShakeSleep`, `NodConfirm`, and `TempleTap`.
///
/// Feed mount-calibrated, gyro-bias-corrected body-frame samples (e.g.
/// `stabilizer.last_body_sample()`) alongside `Attitude` at 50–208 Hz.
#[derive(Debug, Clone, Copy)]
pub struct GestureEngine {
    config: GestureConfig,
    tap_enabled: bool,
    last_ts_us: Option<u64>,

    // Wake 3-sample sliding window
    wake_window: [WakePoint; 3],
    wake_count: u8,
    wake_latched: bool,
    last_wake_us: Option<u64>,

    // ShakeSleep state
    shake_last_dir: i8,
    shake_peak_us: u64,
    shake_peak_abs_gz: f32,
    last_shake_us: Option<u64>,

    // NodConfirm state
    nod_down_us: Option<u64>,
    nod_down_min_gx: f32,
    last_nod_us: Option<u64>,

    // TempleTap high-pass / jerk impulse state
    accel_initialized: bool,
    accel_lp: [f32; 3],
    prev_accel: [f32; 3],
    prev_gyro_norm: f32,
    last_accel_hp: [f32; 3],
    last_jerk_g_per_s: f32,
    tap_active: bool,
    tap_start_us: u64,
    tap_gyro_violated: bool,
    tap_suppressed_until_quiet: bool,
    last_tap_us: Option<u64>,
}

impl Default for GestureEngine {
    fn default() -> Self {
        Self::new(GestureConfig::default())
    }
}

impl GestureEngine {
    /// Create a new `GestureEngine` with the given configuration.
    pub const fn new(config: GestureConfig) -> Self {
        const ZERO_PT: WakePoint = WakePoint {
            pitch_deg: 0.0,
            roll_deg: 0.0,
            wx_dps: 0.0,
            wz_dps: 0.0,
        };
        Self {
            config,
            tap_enabled: true,
            last_ts_us: None,

            wake_window: [ZERO_PT; 3],
            wake_count: 0,
            wake_latched: false,
            last_wake_us: None,

            shake_last_dir: 0,
            shake_peak_us: 0,
            shake_peak_abs_gz: 0.0,
            last_shake_us: None,

            nod_down_us: None,
            nod_down_min_gx: 0.0,
            last_nod_us: None,

            accel_initialized: false,
            accel_lp: [0.0, 0.0, 1.0],
            prev_accel: [0.0, 0.0, 1.0],
            prev_gyro_norm: 0.0,
            last_accel_hp: [0.0, 0.0, 0.0],
            last_jerk_g_per_s: 0.0,
            tap_active: false,
            tap_start_us: 0,
            tap_gyro_violated: false,
            tap_suppressed_until_quiet: false,
            last_tap_us: None,
        }
    }

    /// Process the latest 3DoF `Attitude` and body-frame IMU sample (typically
    /// `stabilizer.last_body_sample()`), deriving `dt_s` from `body_sample.timestamp_us`.
    pub fn update(
        &mut self,
        attitude: Attitude,
        body_sample: &RawImuSample,
    ) -> Option<GestureEvent> {
        let dt_s = match self.last_ts_us {
            Some(prev) if body_sample.timestamp_us > prev => {
                ((body_sample.timestamp_us - prev) as f32 * 1e-6).clamp(0.001, 0.1)
            }
            _ => 0.0,
        };
        self.update_with_dt(attitude, body_sample, dt_s)
    }

    /// Process the latest `Attitude` and body-frame IMU sample with an explicit step duration `dt_s`.
    pub fn update_with_dt(
        &mut self,
        attitude: Attitude,
        body_sample: &RawImuSample,
        dt_s: f32,
    ) -> Option<GestureEvent> {
        if !body_sample.ax_g.is_finite()
            || !body_sample.ay_g.is_finite()
            || !body_sample.az_g.is_finite()
            || !body_sample.gx_dps.is_finite()
            || !body_sample.gy_dps.is_finite()
            || !body_sample.gz_dps.is_finite()
            || !attitude.pitch_deg.is_finite()
            || !attitude.roll_deg.is_finite()
        {
            return None;
        }

        let ts = body_sample.timestamp_us;
        self.last_ts_us = Some(ts);
        let dt = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s.min(0.1)
        } else {
            0.0
        };

        // Advance all sub-detectors unconditionally so filters and windows never go stale.
        let shake = self.update_shake(body_sample.gx_dps, body_sample.gz_dps, ts);
        let wake = self.update_wake(attitude, body_sample.gx_dps, body_sample.gz_dps, ts);
        let nod = self.update_nod(
            body_sample.gx_dps,
            body_sample.gy_dps,
            body_sample.gz_dps,
            ts,
        );
        let tap = self.update_tap(body_sample.accel_vec(), body_sample.gyro_vec(), dt, ts);

        if shake {
            Some(GestureEvent::ShakeSleep)
        } else if wake {
            Some(GestureEvent::Wake)
        } else if nod {
            Some(GestureEvent::NodConfirm)
        } else if tap {
            Some(GestureEvent::TempleTap)
        } else {
            None
        }
    }

    /// Enable or disable software `TempleTap` detection (disable when hardware APEX/Tap is active).
    #[inline]
    pub fn set_tap_enabled(&mut self, enabled: bool) {
        self.tap_enabled = enabled;
        if !enabled {
            self.tap_active = false;
            self.tap_suppressed_until_quiet = false;
        }
    }

    /// Returns `true` if software `TempleTap` detection is enabled.
    #[inline]
    pub const fn tap_enabled(&self) -> bool {
        self.tap_enabled
    }

    /// Current configuration.
    #[inline]
    pub const fn config(&self) -> &GestureConfig {
        &self.config
    }

    /// Update configuration parameters live.
    #[inline]
    pub fn set_config(&mut self, config: GestureConfig) {
        if self.config.wake_mode != config.wake_mode {
            self.wake_latched = false;
        }
        self.config = config;
    }

    /// Active pitch-wake mode.
    #[inline]
    pub const fn wake_mode(&self) -> WakeMode {
        self.config.wake_mode
    }

    /// Change active pitch-wake mode (`Off`, `HeadUp`, or `HeadDown`) live.
    #[inline]
    pub fn set_wake_mode(&mut self, mode: WakeMode) {
        if self.config.wake_mode != mode {
            self.config.wake_mode = mode;
            self.wake_latched = false;
        }
    }

    /// Most recent high-pass body-frame acceleration `[ax_hp, ay_hp, az_hp]` in `g`.
    #[inline]
    pub const fn last_accel_hp_g(&self) -> [f32; 3] {
        self.last_accel_hp
    }

    /// Most recent accelerometer jerk norm `||da/dt||` in `g/s`.
    #[inline]
    pub const fn last_jerk_g_per_s(&self) -> f32 {
        self.last_jerk_g_per_s
    }

    /// Reset all gesture windows, baseline filters, latches, and cooldown timers.
    pub fn reset(&mut self) {
        *self = Self::new(self.config);
    }

    fn update_wake(&mut self, attitude: Attitude, wx_dps: f32, wz_dps: f32, ts: u64) -> bool {
        let pt = WakePoint {
            pitch_deg: attitude.pitch_deg,
            roll_deg: attitude.roll_deg,
            wx_dps,
            wz_dps,
        };

        if self.wake_count < 3 {
            self.wake_window[self.wake_count as usize] = pt;
            self.wake_count += 1;
            if self.wake_count < 3 {
                return false;
            }
        } else {
            self.wake_window[0] = self.wake_window[1];
            self.wake_window[1] = self.wake_window[2];
            self.wake_window[2] = pt;
        }

        if self.config.wake_mode == WakeMode::Off {
            self.wake_latched = false;
            return false;
        }

        let s0 = self.wake_window[0];
        let s1 = self.wake_window[1];
        let s2 = self.wake_window[2];

        let mean_abs_wx = (fabsf(s0.wx_dps) + fabsf(s1.wx_dps) + fabsf(s2.wx_dps)) / 3.0;
        let mean_abs_wz = (fabsf(s0.wz_dps) + fabsf(s1.wz_dps) + fabsf(s2.wz_dps)) / 3.0;
        let roll_ok = fabsf(s2.roll_deg) < self.config.wake_max_roll_deg;
        let brisk_nod = mean_abs_wx >= self.config.wake_min_rate_dps && mean_abs_wx > mean_abs_wz;

        let thresh = fabsf(self.config.wake_angle_deg);
        let hyst = fabsf(self.config.wake_hysteresis_deg).min(thresh);

        match self.config.wake_mode {
            WakeMode::Off => false,
            WakeMode::HeadUp => {
                let rising_3 = s2.pitch_deg > s1.pitch_deg && s1.pitch_deg > s0.pitch_deg;
                if !self.wake_latched {
                    if rising_3
                        && s2.pitch_deg > thresh
                        && brisk_nod
                        && roll_ok
                        && cooldown_ready(self.last_wake_us, ts, self.config.wake_cooldown_us)
                    {
                        self.wake_latched = true;
                        self.last_wake_us = Some(ts);
                        return true;
                    }
                } else if s0.pitch_deg < hyst && s1.pitch_deg < hyst && s2.pitch_deg < hyst {
                    self.wake_latched = false;
                }
                false
            }
            WakeMode::HeadDown => {
                let falling_3 = s2.pitch_deg < s1.pitch_deg && s1.pitch_deg < s0.pitch_deg;
                if !self.wake_latched {
                    if falling_3
                        && s2.pitch_deg < -thresh
                        && brisk_nod
                        && roll_ok
                        && cooldown_ready(self.last_wake_us, ts, self.config.wake_cooldown_us)
                    {
                        self.wake_latched = true;
                        self.last_wake_us = Some(ts);
                        return true;
                    }
                } else if s0.pitch_deg > -hyst && s1.pitch_deg > -hyst && s2.pitch_deg > -hyst {
                    self.wake_latched = false;
                }
                false
            }
        }
    }

    fn update_shake(&mut self, gx_dps: f32, gz_dps: f32, ts: u64) -> bool {
        if !cooldown_ready(self.last_shake_us, ts, self.config.shake_cooldown_us) {
            self.shake_last_dir = 0;
            self.shake_peak_abs_gz = 0.0;
            return false;
        }

        if self.shake_last_dir != 0
            && ts.saturating_sub(self.shake_peak_us) > self.config.shake_window_us
        {
            self.shake_last_dir = 0;
            self.shake_peak_abs_gz = 0.0;
        }

        let abs_gz = fabsf(gz_dps);
        let abs_gx = fabsf(gx_dps);
        if abs_gz < self.config.shake_threshold_dps
            || abs_gz <= self.config.shake_yaw_dominance * abs_gx
        {
            return false;
        }

        let dir: i8 = if gz_dps > 0.0 { 1 } else { -1 };

        if self.shake_last_dir == 0 {
            self.shake_last_dir = dir;
            self.shake_peak_us = ts;
            self.shake_peak_abs_gz = abs_gz;
            return false;
        }

        if dir == self.shake_last_dir {
            // Track the peak timestamp of the ongoing lobe.
            if abs_gz >= self.shake_peak_abs_gz {
                self.shake_peak_abs_gz = abs_gz;
                self.shake_peak_us = ts;
            }
            return false;
        }

        // Opposite-direction yaw peak observed!
        let elapsed = ts.saturating_sub(self.shake_peak_us);
        if elapsed >= MIN_REVERSAL_GAP_US && elapsed <= self.config.shake_window_us {
            self.shake_last_dir = 0;
            self.shake_peak_abs_gz = 0.0;
            self.last_shake_us = Some(ts);
            return true;
        }

        false
    }

    fn update_nod(&mut self, gx_dps: f32, gy_dps: f32, gz_dps: f32, ts: u64) -> bool {
        if !cooldown_ready(self.last_nod_us, ts, self.config.nod_cooldown_us) {
            self.nod_down_us = None;
            self.nod_down_min_gx = 0.0;
            return false;
        }

        if let Some(down_us) = self.nod_down_us
            && ts.saturating_sub(down_us) > self.config.nod_window_us
        {
            self.nod_down_us = None;
            self.nod_down_min_gx = 0.0;
        }

        let abs_gx = fabsf(gx_dps);
        let abs_gy = fabsf(gy_dps);
        let abs_gz = fabsf(gz_dps);
        let pitch_dominant = abs_gx > self.config.nod_pitch_dominance * abs_gz
            && abs_gx > self.config.nod_pitch_dominance * abs_gy;

        if !pitch_dominant {
            return false;
        }

        // Phase 1: detect downward pitch stroke (`gx < -nod_down_dps`).
        if gx_dps < -self.config.nod_down_dps {
            match self.nod_down_us {
                None => {
                    self.nod_down_us = Some(ts);
                    self.nod_down_min_gx = gx_dps;
                }
                Some(_) => {
                    if gx_dps <= self.nod_down_min_gx {
                        self.nod_down_min_gx = gx_dps;
                        self.nod_down_us = Some(ts);
                    }
                }
            }
            return false;
        }

        // Phase 2: detect brisk upward return (`gx > +nod_up_dps`) within nod_window_us.
        if gx_dps > self.config.nod_up_dps
            && let Some(down_us) = self.nod_down_us
        {
            let elapsed = ts.saturating_sub(down_us);
            if elapsed >= MIN_REVERSAL_GAP_US && elapsed <= self.config.nod_window_us {
                self.nod_down_us = None;
                self.nod_down_min_gx = 0.0;
                self.last_nod_us = Some(ts);
                return true;
            }
        }

        false
    }

    fn update_tap(&mut self, accel_g: [f32; 3], gyro_dps: [f32; 3], dt_s: f32, ts: u64) -> bool {
        if !self.tap_enabled {
            return false;
        }
        let gyro_norm = vec3_norm(gyro_dps);

        if !self.accel_initialized {
            self.accel_lp = accel_g;
            self.prev_accel = accel_g;
            self.prev_gyro_norm = gyro_norm;
            self.last_accel_hp = [0.0, 0.0, 0.0];
            self.last_jerk_g_per_s = 0.0;
            self.accel_initialized = true;
            return false;
        }

        let accel_hp = [
            accel_g[0] - self.accel_lp[0],
            accel_g[1] - self.accel_lp[1],
            accel_g[2] - self.accel_lp[2],
        ];
        let accel_hp_norm = vec3_norm(accel_hp);
        let jerk_norm = if dt_s > 1e-4 {
            vec3_dist(accel_g, self.prev_accel) / dt_s
        } else {
            0.0
        };

        self.last_accel_hp = accel_hp;
        self.last_jerk_g_per_s = jerk_norm;

        let hp_x_hit = fabsf(accel_hp[0]) > self.config.tap_threshold_g;
        let jerk_hit = jerk_norm > self.config.tap_jerk_threshold_g_per_s
            && accel_hp_norm > 0.5 * self.config.tap_threshold_g;
        let impulse_high = hp_x_hit || jerk_hit;
        // Return-to-baseline hysteresis checks high-pass accel magnitude (a sharp falling-edge
        // jerk marks the tap settling back to gravity, not an ongoing impact).
        let impulse_low = accel_hp_norm < 0.45 * self.config.tap_threshold_g;

        let gyro_quiet = gyro_norm < self.config.tap_max_gyro_norm_dps;
        let entry_gyro_quiet = gyro_quiet && self.prev_gyro_norm < self.config.tap_max_gyro_norm_dps;
        let ready = cooldown_ready(self.last_tap_us, ts, self.config.tap_cooldown_us);

        let mut triggered = false;

        if self.tap_suppressed_until_quiet {
            if impulse_low {
                self.tap_suppressed_until_quiet = false;
            }
        } else if self.tap_active {
            if !gyro_quiet {
                self.tap_gyro_violated = true;
            }
            let elapsed = ts.saturating_sub(self.tap_start_us);
            if elapsed >= self.config.tap_max_duration_us {
                // Impulse lasted >= 45 ms: sustained bump/vibration, not a crisp finger tap.
                self.tap_active = false;
                self.tap_suppressed_until_quiet = true;
            } else if impulse_low {
                self.tap_active = false;
                if !self.tap_gyro_violated && ready {
                    self.last_tap_us = Some(ts);
                    triggered = true;
                }
            }
        } else if impulse_high {
            if entry_gyro_quiet && ready {
                self.tap_active = true;
                self.tap_start_us = ts;
                self.tap_gyro_violated = false;
            } else {
                // Suppress trailing edge of a rejected impulse (moving head or in cooldown).
                self.tap_suppressed_until_quiet = true;
            }
        }

        // Track baseline gravity smoothly whenever not mid-impulse so sharp taps don't drag LP.
        if !self.tap_active && dt_s > 0.0 {
            let alpha = dt_s / (ACCEL_LP_TAU_S + dt_s);
            for (lp, &acc) in self.accel_lp.iter_mut().zip(accel_g.iter()) {
                *lp += alpha * (acc - *lp);
            }
        }

        self.prev_accel = accel_g;
        self.prev_gyro_norm = gyro_norm;

        triggered
    }
}

/// Configuration for [`ReaderHeadControl`] (《阅读》 App hands-free pitch/roll control).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReaderControlConfig {
    /// Lower (downward) bound of the comfortable pitch deadzone in degrees (default: `-6.0°`).
    pub pitch_down_deadzone_deg: f32,
    /// Upper (upward) bound of the comfortable pitch deadzone in degrees (default: `+3.0°`).
    pub pitch_up_deadzone_deg: f32,
    /// Relative pitch angle reaching full down-scroll velocity (default: `-20.0°`).
    pub pitch_down_full_deg: f32,
    /// Relative pitch angle reaching full back-scroll velocity (default: `+15.0°`).
    pub pitch_up_full_deg: f32,
    /// Maximum forward/downward normalized scroll velocity (default: `1.0`).
    pub max_down_velocity: f32,
    /// Maximum gentle upward/back-scroll velocity magnitude (default: `0.55`).
    pub max_up_velocity: f32,

    /// Symmetric roll deadzone half-width in degrees where speed is `1.0x` (default: `4.0°`).
    pub roll_deadzone_deg: f32,
    /// Right-tilt roll angle reaching `max_roll_multiplier` (default: `+20.0°`).
    pub roll_right_full_deg: f32,
    /// Maximum right-tilt acceleration multiplier (default: `2.6`).
    pub max_roll_multiplier: f32,
    /// Left-tilt roll angle where speed smoothly reaches `0.0x` pause (default: `-14.0°`).
    pub roll_left_pause_deg: f32,
    /// Left-tilt roll angle past which gentle reverse scroll begins (default: `-17.0°`).
    pub roll_left_reverse_start_deg: f32,
    /// Left-tilt roll angle reaching `max_reverse_multiplier` (default: `-24.0°`).
    pub roll_left_reverse_full_deg: f32,
    /// Maximum gentle reverse multiplier magnitude (default: `0.35`, outputs `-0.35`).
    pub max_reverse_multiplier: f32,
}

impl Default for ReaderControlConfig {
    fn default() -> Self {
        Self {
            pitch_down_deadzone_deg: -6.0,
            pitch_up_deadzone_deg: 3.0,
            pitch_down_full_deg: -20.0,
            pitch_up_full_deg: 15.0,
            max_down_velocity: 1.0,
            max_up_velocity: 0.55,

            roll_deadzone_deg: 4.0,
            roll_right_full_deg: 20.0,
            max_roll_multiplier: 2.6,
            roll_left_pause_deg: -14.0,
            roll_left_reverse_start_deg: -17.0,
            roll_left_reverse_full_deg: -24.0,
            max_reverse_multiplier: 0.35,
        }
    }
}

/// Hands-free head-tilt controller for the 《阅读》 (Reader) App.
///
/// - Call [`calibrate_zero`](Self::calibrate_zero) to lock the user's comfortable neutral
///   reading pitch.
/// - [`pitch_scroll_velocity`](Self::pitch_scroll_velocity) maps relative head pitch to a
///   smooth nonlinear scroll velocity (`0.0` in `[-6.0°, +3.0°]`, positive down-scroll
///   past `-6.5°`, gentle negative back-scroll past `+3.5°`).
/// - [`roll_speed_multiplier`](Self::roll_speed_multiplier) maps head roll to an auto-scroll
///   speed multiplier (`1.0x` inside `±4.0°`, smooth acceleration up to `2.6x` tilting right,
///   smooth deceleration to `0.0x` pause tilting left, gentle `-0.35x` reverse past `-17°`).
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReaderHeadControl {
    config: ReaderControlConfig,
    zero_pitch_deg: f32,
    calibrated: bool,
}

impl Default for ReaderHeadControl {
    fn default() -> Self {
        Self::new()
    }
}

impl ReaderHeadControl {
    /// Create a new `ReaderHeadControl` with default ergonomic curves and `0.0°` neutral pitch.
    pub const fn new() -> Self {
        Self::with_config(ReaderControlConfig {
            pitch_down_deadzone_deg: -6.0,
            pitch_up_deadzone_deg: 3.0,
            pitch_down_full_deg: -20.0,
            pitch_up_full_deg: 15.0,
            max_down_velocity: 1.0,
            max_up_velocity: 0.55,

            roll_deadzone_deg: 4.0,
            roll_right_full_deg: 20.0,
            max_roll_multiplier: 2.6,
            roll_left_pause_deg: -14.0,
            roll_left_reverse_start_deg: -17.0,
            roll_left_reverse_full_deg: -24.0,
            max_reverse_multiplier: 0.35,
        })
    }

    /// Create a new `ReaderHeadControl` with custom configuration.
    pub const fn with_config(config: ReaderControlConfig) -> Self {
        Self {
            config,
            zero_pitch_deg: 0.0,
            calibrated: false,
        }
    }

    /// Lock the current neutral reading pitch angle (degrees).
    #[inline]
    pub fn calibrate_zero(&mut self, pitch_deg: f32) {
        if pitch_deg.is_finite() {
            self.zero_pitch_deg = pitch_deg;
            self.calibrated = true;
        }
    }

    /// Currently locked neutral reading pitch angle in degrees.
    #[inline]
    pub const fn zero_pitch_deg(&self) -> f32 {
        self.zero_pitch_deg
    }

    /// Returns `true` if [`calibrate_zero`](Self::calibrate_zero) has been called.
    #[inline]
    pub const fn is_calibrated(&self) -> bool {
        self.calibrated
    }

    /// Reset neutral pitch back to `0.0°` and clear calibration flag.
    #[inline]
    pub fn reset(&mut self) {
        self.zero_pitch_deg = 0.0;
        self.calibrated = false;
    }

    /// Pitch relative to the calibrated neutral reading posture (`pitch_deg - zero_pitch_deg`).
    #[inline]
    pub fn relative_pitch_deg(&self, pitch_deg: f32) -> f32 {
        pitch_deg - self.zero_pitch_deg
    }

    /// Compute normalized pitch scroll velocity in `[-max_up_velocity, +max_down_velocity]`.
    ///
    /// - Returns `0.0` strictly inside the comfortable deadzone `[-6.0°, +3.0°]` around zero.
    /// - Returns positive (`> 0.0`) smooth nonlinear down-scroll velocity when pitching down.
    /// - Returns negative (`< 0.0`) gentler smooth nonlinear back-scroll velocity when pitching up.
    pub fn pitch_scroll_velocity(&self, pitch_deg: f32) -> f32 {
        if !pitch_deg.is_finite() {
            return 0.0;
        }

        let rel = pitch_deg - self.zero_pitch_deg;

        if rel >= self.config.pitch_down_deadzone_deg && rel <= self.config.pitch_up_deadzone_deg {
            return 0.0;
        }

        if rel < self.config.pitch_down_deadzone_deg {
            let span = (self.config.pitch_down_deadzone_deg - self.config.pitch_down_full_deg)
                .max(0.5);
            let u = ((self.config.pitch_down_deadzone_deg - rel) / span).clamp(0.0, 1.0);
            // Smooth convex nonlinear quadratic curve: gentle start past -6.5°, crisp acceleration.
            return self.config.max_down_velocity * (u * u);
        }

        let span = (self.config.pitch_up_full_deg - self.config.pitch_up_deadzone_deg).max(0.5);
        let u = ((rel - self.config.pitch_up_deadzone_deg) / span).clamp(0.0, 1.0);
        -self.config.max_up_velocity * (u * u)
    }

    /// Compute auto-scroll speed multiplier from head roll (`+` right-ear-down, `-` left-ear-down).
    ///
    /// - Returns `1.0` strictly inside `[-4.0°, +4.0°]`.
    /// - Tilting right (`> +4.0°`): smooth nonlinear acceleration from `1.0x` up to `2.6x`.
    /// - Tilting left (`-14.0° .. -4.0°`): smooth nonlinear deceleration from `1.0x` down to `0.0x`.
    /// - Pause plateau (`-17.0° .. -14.0°`): exact `0.0x` pause.
    /// - Past `-17.0°`: smooth gentle reverse down to `-0.35x`.
    pub fn roll_speed_multiplier(&self, roll_deg: f32) -> f32 {
        if !roll_deg.is_finite() {
            return 1.0;
        }

        let dz = fabsf(self.config.roll_deadzone_deg);
        if fabsf(roll_deg) <= dz {
            return 1.0;
        }

        if roll_deg > dz {
            let span = (self.config.roll_right_full_deg - dz).max(0.5);
            let u = ((roll_deg - dz) / span).clamp(0.0, 1.0);
            return 1.0 + (self.config.max_roll_multiplier - 1.0) * smoothstep(u);
        }

        // Left tilt: smooth deceleration to 0.0x pause.
        if roll_deg >= self.config.roll_left_pause_deg {
            let span = (-dz - self.config.roll_left_pause_deg).max(0.5);
            let u = ((-dz - roll_deg) / span).clamp(0.0, 1.0);
            return 1.0 - smoothstep(u);
        }

        // Comfortable pause plateau before engaging reverse.
        if roll_deg >= self.config.roll_left_reverse_start_deg {
            return 0.0;
        }

        // Gentle reverse past -17°.
        let span = (self.config.roll_left_reverse_start_deg
            - self.config.roll_left_reverse_full_deg)
            .max(0.5);
        let u = ((self.config.roll_left_reverse_start_deg - roll_deg) / span).clamp(0.0, 1.0);
        -self.config.max_reverse_multiplier * smoothstep(u)
    }

    /// Current reader head control configuration.
    #[inline]
    pub const fn config(&self) -> &ReaderControlConfig {
        &self.config
    }

    /// Update reader head control configuration live.
    #[inline]
    pub fn set_config(&mut self, config: ReaderControlConfig) {
        self.config = config;
    }
}

#[inline]
fn smoothstep(u: f32) -> f32 {
    let x = u.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}

#[inline]
fn cooldown_ready(last_us: Option<u64>, now_us: u64, cooldown_us: u64) -> bool {
    match last_us {
        None => true,
        Some(prev) => now_us.saturating_sub(prev) >= cooldown_us,
    }
}

#[inline]
fn vec3_norm(v: [f32; 3]) -> f32 {
    sqrtf(v[0] * v[0] + v[1] * v[1] + v[2] * v[2])
}

#[inline]
fn vec3_dist(a: [f32; 3], b: [f32; 3]) -> f32 {
    let dx = a[0] - b[0];
    let dy = a[1] - b[1];
    let dz = a[2] - b[2];
    sqrtf(dx * dx + dy * dy + dz * dz)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::driver::{SimMotionProfile, SimulatedMotionSource};
    use crate::headup::{HeadGesture, HeadUpDetector};
    use crate::stabilizer::SpatialStabilizer;

    /// Drive `SimulatedMotionSource` -> `SpatialStabilizer` -> `GestureEngine` for `steps`
    /// ticks of `step_us` and collect all emitted `(timestamp_us, GestureEvent)` pairs.
    fn run_sim(
        sim: &SimulatedMotionSource,
        stab: &mut SpatialStabilizer,
        engine: &mut GestureEngine,
        start_us: u64,
        steps: usize,
        step_us: u64,
    ) -> [(u64, GestureEvent); 16] {
        // Fixed-size buffer keeps test helpers `no_std` friendly.
        let mut out = [(0u64, GestureEvent::Wake); 16];
        let mut count = 0usize;
        let dt_s = step_us as f32 * 1e-6;
        for i in 0..steps {
            let ts = start_us + (i as u64) * step_us;
            let raw = sim.sample_at(ts);
            let (att, _) = stab.update(raw, dt_s);
            let body = stab.last_body_sample();
            if let Some(ev) = engine.update(att, &body) {
                if count < out.len() {
                    out[count] = (ts, ev);
                }
                count += 1;
            }
        }
        // Encode actual count by zeroing unused slots (ts == 0 means unused when start_us > 0).
        let _ = count;
        out
    }

    fn collect_events(
        sim: &SimulatedMotionSource,
        stab: &mut SpatialStabilizer,
        engine: &mut GestureEngine,
        start_us: u64,
        steps: usize,
        step_us: u64,
    ) -> ([GestureEvent; 16], usize) {
        let mut events = [GestureEvent::Wake; 16];
        let mut n = 0usize;
        let dt_s = step_us as f32 * 1e-6;
        for i in 0..steps {
            let ts = start_us + (i as u64) * step_us;
            let raw = sim.sample_at(ts);
            let (att, _) = stab.update(raw, dt_s);
            let body = stab.last_body_sample();
            if let Some(ev) = engine.update(att, &body) {
                assert!(n < events.len(), "too many gesture events emitted");
                events[n] = ev;
                n += 1;
            }
        }
        (events, n)
    }

    #[test]
    fn walking_jitter_produces_zero_false_gestures() {
        let sim = SimulatedMotionSource::new(SimMotionProfile::WalkingJitter, 0);
        let mut stab = SpatialStabilizer::default();
        let mut engine = GestureEngine::default();

        // 10 seconds at 200 Hz (2000 samples)
        let (events, n) = collect_events(&sim, &mut stab, &mut engine, 5_000, 2000, 5_000);
        assert_eq!(n, 0, "unexpected gestures during WalkingJitter: {:?}", &events[..n]);

        // Also test aggressive vertical footsteps (±0.45g vertical bounce + 25 dps bob)
        let mut stab2 = SpatialStabilizer::default();
        let mut engine2 = GestureEngine::default();
        let dt_s = 0.005_f32;
        for i in 0..1000u64 {
            let ts = 10_000 + i * 5_000;
            let t = i as f32 * dt_s;
            let w = 2.0 * core::f32::consts::PI * 2.2;
            let raw = RawImuSample {
                ax_g: 0.05 * libm::sinf(w * t),
                ay_g: 0.08 * libm::sinf(w * t + 0.4),
                az_g: 1.0 + 0.45 * libm::sinf(w * t),
                gx_dps: 22.0 * libm::cosf(w * t),
                gy_dps: 12.0 * libm::cosf(w * t + 0.5),
                gz_dps: 18.0 * libm::cosf(0.5 * w * t),
                timestamp_us: ts,
            };
            let (att, _) = stab2.update(raw, dt_s);
            let ev = engine2.update(att, &stab2.last_body_sample());
            assert_eq!(ev, None, "footstep jitter falsely triggered {:?} at step {}", ev, i);
        }

        // Also verify slow intentional head turning produces zero false ShakeSleep / tap / nod
        let turn_sim = SimulatedMotionSource::new(SimMotionProfile::HeadTurnSweep, 0);
        let mut stab3 = SpatialStabilizer::default();
        let mut engine3 = GestureEngine::default();
        let (events3, n3) = collect_events(&turn_sim, &mut stab3, &mut engine3, 5_000, 2000, 5_000);
        assert_eq!(n3, 0, "HeadTurnSweep falsely triggered {:?}", &events3[..n3]);
    }

    #[test]
    fn synthetic_temple_tap_triggers_reliably_and_respects_gates() {
        let mut sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
        let mut stab = SpatialStabilizer::default();
        let mut engine = GestureEngine::default();

        // Warm up baseline for 200 ms at 200 Hz
        let (_, n0) = collect_events(&sim, &mut stab, &mut engine, 5_000, 40, 5_000);
        assert_eq!(n0, 0);

        // Inject crisp TempleTap at t = 250 ms
        sim.inject_temple_tap(250_000);
        let (events, n) = collect_events(&sim, &mut stab, &mut engine, 205_000, 60, 5_000);
        assert_eq!(n, 1, "expected exactly 1 TempleTap, got {:?}", &events[..n]);
        assert_eq!(events[0], GestureEvent::TempleTap);

        // Debounce check: second tap 150 ms later (< 320 ms cooldown) must be suppressed
        sim.inject_temple_tap(400_000);
        let (events_deb, n_deb) = collect_events(&sim, &mut stab, &mut engine, 380_000, 30, 5_000);
        assert_eq!(n_deb, 0, "tap inside 320ms debounce should be suppressed: {:?}", &events_deb[..n_deb]);

        // After 320 ms cooldown has elapsed (t = 700 ms), next tap must trigger cleanly
        sim.inject_temple_tap(700_000);
        let (events2, n2) = collect_events(&sim, &mut stab, &mut engine, 680_000, 30, 5_000);
        assert_eq!(n2, 1, "expected second TempleTap after cooldown, got {:?}", &events2[..n2]);
        assert_eq!(events2[0], GestureEvent::TempleTap);

        // Strict gyro stillness gate: sharp 1.5 g impulse while turning head at 55 dps -> ZERO taps
        let mut engine_gate = GestureEngine::default();
        let mut stab_gate = SpatialStabilizer::default();
        for i in 0..40u64 {
            let ts = 10_000 + i * 5_000;
            let raw = RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: 0.0,
                timestamp_us: ts,
            };
            let (att, _) = stab_gate.update(raw, 0.005);
            assert_eq!(engine_gate.update(att, &stab_gate.last_body_sample()), None);
        }
        for i in 40..60u64 {
            let ts = 10_000 + i * 5_000;
            let spike = if (42..=44).contains(&i) { 1.5 } else { 0.0 };
            let raw = RawImuSample {
                ax_g: spike,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: 55.0, // >= 40 dps violates stillness gate
                timestamp_us: ts,
            };
            let (att, _) = stab_gate.update(raw, 0.005);
            assert_eq!(
                engine_gate.update(att, &stab_gate.last_body_sample()),
                None,
                "impulse during head turn must not trigger TempleTap"
            );
        }

        // Duration gate: sustained 75 ms (> 45 ms) 1.3 g acceleration while still -> ZERO taps
        let mut engine_dur = GestureEngine::default();
        let mut stab_dur = SpatialStabilizer::default();
        for i in 0..80u64 {
            let ts = 10_000 + i * 5_000;
            let ax = if (30..45).contains(&i) { 1.3 } else { 0.0 }; // 15 * 5 ms = 75 ms
            let raw = RawImuSample {
                ax_g: ax,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: 0.0,
                timestamp_us: ts,
            };
            let (att, _) = stab_dur.update(raw, 0.005);
            assert_eq!(
                engine_dur.update(att, &stab_dur.last_body_sample()),
                None,
                "sustained >45ms acceleration must not trigger TempleTap"
            );
        }

        // Jerk path check: off-X sharp 15 ms tap (ay = 0.65 g, |ax| < 0.75 g, jerk > 90 g/s)
        let mut engine_jerk = GestureEngine::default();
        let mut stab_jerk = SpatialStabilizer::default();
        let mut jerk_hits = 0usize;
        for i in 0..60u64 {
            let ts = 10_000 + i * 5_000;
            let ay = match i {
                30 => 0.55,
                31 => 0.65,
                32 => 0.40,
                _ => 0.0,
            };
            let raw = RawImuSample {
                ax_g: 0.20 * if (30..=32).contains(&i) { 1.0 } else { 0.0 },
                ay_g: ay,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: 2.0,
                timestamp_us: ts,
            };
            let (att, _) = stab_jerk.update(raw, 0.005);
            if let Some(ev) = engine_jerk.update(att, &stab_jerk.last_body_sample()) {
                assert_eq!(ev, GestureEvent::TempleTap);
                jerk_hits += 1;
            }
        }
        assert_eq!(jerk_hits, 1, "sharp off-X jerk impulse should trigger TempleTap once");

        // 100 Hz sample rate compatibility check for synthetic TempleTap
        let mut sim_100 = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
        let mut stab_100 = SpatialStabilizer::default();
        let mut engine_100 = GestureEngine::default();
        sim_100.inject_temple_tap(200_000);
        let (ev_100, n_100) = collect_events(&sim_100, &mut stab_100, &mut engine_100, 10_000, 40, 10_000);
        assert_eq!(n_100, 1, "expected 1 TempleTap at 100 Hz, got {:?}", &ev_100[..n_100]);
        assert_eq!(ev_100[0], GestureEvent::TempleTap);
    }

    #[test]
    fn shake_and_nod_reject_single_glances_and_expired_windows() {
        // Single glance left (+150 dps), pause 800 ms (> 650 ms), glance right (-150 dps) -> ZERO ShakeSleep
        let mut stab = SpatialStabilizer::default();
        let mut engine = GestureEngine::default();
        for i in 0..240u64 {
            let ts = 10_000 + i * 5_000;
            let gz = if (10..20).contains(&i) {
                150.0
            } else if (185..195).contains(&i) {
                -150.0
            } else {
                0.0
            };
            let raw = RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: gz,
                timestamp_us: ts,
            };
            let (att, _) = stab.update(raw, 0.005);
            assert_eq!(engine.update(att, &stab.last_body_sample()), None);
        }

        // Right-first fast shake (-150 dps then +150 dps within 200 ms) -> triggers ShakeSleep
        let mut stab_r = SpatialStabilizer::default();
        let mut engine_r = GestureEngine::default();
        let mut saw_shake = false;
        for i in 0..80u64 {
            let ts = 10_000 + i * 5_000;
            let gz = if (10..22).contains(&i) {
                -150.0
            } else if (32..44).contains(&i) {
                150.0
            } else {
                0.0
            };
            let raw = RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: gz,
                timestamp_us: ts,
            };
            let (att, _) = stab_r.update(raw, 0.005);
            if engine_r.update(att, &stab_r.last_body_sample()) == Some(GestureEvent::ShakeSleep) {
                saw_shake = true;
            }
        }
        assert!(saw_shake, "right-first fast yaw shake must trigger ShakeSleep");

        // Slow nod: down (-70 dps) then 700 ms pause (> 550 ms) then up (+70 dps) -> ZERO NodConfirm
        let mut stab_n = SpatialStabilizer::default();
        let mut engine_n = GestureEngine::new(GestureConfig {
            wake_mode: WakeMode::Off,
            ..GestureConfig::default()
        });
        for i in 0..220u64 {
            let ts = 10_000 + i * 5_000;
            let gx = if (10..20).contains(&i) {
                -70.0
            } else if (165..175).contains(&i) {
                70.0
            } else {
                0.0
            };
            let raw = RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: gx,
                gy_dps: 0.0,
                gz_dps: 0.0,
                timestamp_us: ts,
            };
            let (att, _) = stab_n.update(raw, 0.005);
            assert_eq!(engine_n.update(att, &stab_n.last_body_sample()), None);
        }

        // Up-then-down pitch motion must NOT trigger NodConfirm
        let mut stab_ud = SpatialStabilizer::default();
        let mut engine_ud = GestureEngine::new(GestureConfig {
            wake_mode: WakeMode::Off,
            ..GestureConfig::default()
        });
        for i in 0..80u64 {
            let ts = 10_000 + i * 5_000;
            let gx = if (10..20).contains(&i) {
                70.0
            } else if (30..40).contains(&i) {
                -70.0
            } else {
                0.0
            };
            let raw = RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: gx,
                gy_dps: 0.0,
                gz_dps: 0.0,
                timestamp_us: ts,
            };
            let (att, _) = stab_ud.update(raw, 0.005);
            assert_eq!(engine_ud.update(att, &stab_ud.last_body_sample()), None);
        }
    }

    #[test]
    fn synthetic_head_shake_triggers_shake_sleep_and_respects_cooldown() {
        let mut sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
        let mut stab = SpatialStabilizer::default();
        let mut engine = GestureEngine::default();

        // Warm up 100 ms
        let (_, n0) = collect_events(&sim, &mut stab, &mut engine, 5_000, 20, 5_000);
        assert_eq!(n0, 0);

        // Inject HeadShake at 200 ms (500 ms duration)
        sim.inject_head_shake(200_000);
        let (events, n) = collect_events(&sim, &mut stab, &mut engine, 105_000, 160, 5_000);
        assert_eq!(n, 1, "expected exactly 1 ShakeSleep, got {:?}", &events[..n]);
        assert_eq!(events[0], GestureEvent::ShakeSleep);

        // Second shake 600 ms after start (inside 1.2 s cooldown) must be suppressed
        sim.inject_head_shake(950_000);
        let (events_cd, n_cd) = collect_events(&sim, &mut stab, &mut engine, 905_000, 120, 5_000);
        assert_eq!(n_cd, 0, "shake inside 1.2 s cooldown should be suppressed: {:?}", &events_cd[..n_cd]);

        // Third shake well after 1.2 s cooldown (at 2.0 s) triggers again
        sim.inject_head_shake(2_000_000);
        let (events2, n2) = collect_events(&sim, &mut stab, &mut engine, 1_900_000, 140, 5_000);
        assert_eq!(n2, 1, "expected ShakeSleep after cooldown, got {:?}", &events2[..n2]);
        assert_eq!(events2[0], GestureEvent::ShakeSleep);

        // Pitch-dominant motion (|gz| <= 1.3 * |gx|) must NOT trigger ShakeSleep
        let mut stab_dom = SpatialStabilizer::default();
        let mut engine_dom = GestureEngine::default();
        for i in 0..80u64 {
            let ts = 10_000 + i * 5_000;
            let gz = if (10..25).contains(&i) {
                140.0
            } else if (35..50).contains(&i) {
                -140.0
            } else {
                0.0
            };
            let raw = RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 120.0, // |gz| = 140 <= 1.3 * 120 = 156
                gy_dps: 0.0,
                gz_dps: gz,
                timestamp_us: ts,
            };
            let (att, _) = stab_dom.update(raw, 0.005);
            let ev = engine_dom.update(att, &stab_dom.last_body_sample());
            assert_ne!(ev, Some(GestureEvent::ShakeSleep));
        }
    }

    #[test]
    fn synthetic_head_up_and_head_down_follow_active_wake_mode() {
        // 1. WakeMode::HeadUp: HeadUp -> Wake, HeadDown -> no Wake (and no NodConfirm)
        {
            let mut sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
            let mut stab = SpatialStabilizer::default();
            let mut engine = GestureEngine::new(GestureConfig {
                wake_mode: WakeMode::HeadUp,
                ..GestureConfig::default()
            });

            sim.inject_head_up(100_000);
            let (ev_up, n_up) = collect_events(&sim, &mut stab, &mut engine, 5_000, 320, 5_000);
            assert_eq!(n_up, 1, "HeadUp under WakeMode::HeadUp got {:?}", &ev_up[..n_up]);
            assert_eq!(ev_up[0], GestureEvent::Wake);

            sim.inject_head_down(4_000_000);
            let (ev_dn, n_dn) = collect_events(&sim, &mut stab, &mut engine, 3_900_000, 340, 5_000);
            assert_eq!(
                n_dn, 0,
                "HeadDown must not trigger Wake under WakeMode::HeadUp: {:?}",
                &ev_dn[..n_dn]
            );
        }

        // 2. WakeMode::HeadDown: HeadDown -> Wake, HeadUp -> no Wake
        {
            let mut sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
            let mut stab = SpatialStabilizer::default();
            let mut engine = GestureEngine::new(GestureConfig {
                wake_mode: WakeMode::HeadDown,
                ..GestureConfig::default()
            });

            sim.inject_head_down(100_000);
            let (ev_dn, n_dn) = collect_events(&sim, &mut stab, &mut engine, 5_000, 320, 5_000);
            assert_eq!(n_dn, 1, "HeadDown under WakeMode::HeadDown got {:?}", &ev_dn[..n_dn]);
            assert_eq!(ev_dn[0], GestureEvent::Wake);

            sim.inject_head_up(4_000_000);
            let (ev_up, n_up) = collect_events(&sim, &mut stab, &mut engine, 3_900_000, 340, 5_000);
            assert_eq!(
                n_up, 0,
                "HeadUp must not trigger Wake under WakeMode::HeadDown: {:?}",
                &ev_up[..n_up]
            );
        }

        // 3. WakeMode::Off: neither HeadUp nor HeadDown triggers Wake
        {
            let mut sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
            let mut stab = SpatialStabilizer::default();
            let mut engine = GestureEngine::new(GestureConfig {
                wake_mode: WakeMode::Off,
                ..GestureConfig::default()
            });

            sim.inject_head_up(100_000);
            let (ev_up, n_up) = collect_events(&sim, &mut stab, &mut engine, 5_000, 320, 5_000);
            assert_eq!(n_up, 0, "WakeMode::Off must not fire on HeadUp: {:?}", &ev_up[..n_up]);

            sim.inject_head_down(4_000_000);
            let (ev_dn, n_dn) = collect_events(&sim, &mut stab, &mut engine, 3_900_000, 340, 5_000);
            assert_eq!(n_dn, 0, "WakeMode::Off must not fire on HeadDown: {:?}", &ev_dn[..n_dn]);
        }
    }

    #[test]
    fn synthetic_head_nod_triggers_nod_confirm_cleanly() {
        let mut sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, 0);
        let mut stab = SpatialStabilizer::default();
        // Test under WakeMode::HeadDown too to verify quick -11.5° nod doesn't false-wake
        let mut engine = GestureEngine::new(GestureConfig {
            wake_mode: WakeMode::HeadDown,
            ..GestureConfig::default()
        });

        sim.inject_head_nod(100_000);
        let (events, n) = collect_events(&sim, &mut stab, &mut engine, 5_000, 140, 5_000);
        assert_eq!(n, 1, "expected exactly 1 NodConfirm, got {:?}", &events[..n]);
        assert_eq!(events[0], GestureEvent::NodConfirm);

        // Cooldown check: second nod 400 ms after first trigger (< 800 ms) suppressed
        sim.inject_head_nod(750_000);
        let (events_cd, n_cd) = collect_events(&sim, &mut stab, &mut engine, 705_000, 90, 5_000);
        assert_eq!(n_cd, 0, "nod inside 800ms cooldown should be suppressed: {:?}", &events_cd[..n_cd]);

        // After 800 ms cooldown (at 1.5 s), second nod triggers cleanly
        sim.inject_head_nod(1_500_000);
        let (events2, n2) = collect_events(&sim, &mut stab, &mut engine, 1_450_000, 120, 5_000);
        assert_eq!(n2, 1, "expected second NodConfirm after cooldown, got {:?}", &events2[..n2]);
        assert_eq!(events2[0], GestureEvent::NodConfirm);

        // Verify `run_sim` helper compiles and returns deterministic timestamped event
        let mut stab_ts = SpatialStabilizer::default();
        let mut engine_ts = GestureEngine::default();
        sim.inject_head_nod(200_000);
        let out = run_sim(&sim, &mut stab_ts, &mut engine_ts, 5_000, 140, 5_000);
        assert!(out[0].0 >= 200_000 && out[0].0 <= 600_000);
        assert_eq!(out[0].1, GestureEvent::NodConfirm);
    }

    #[test]
    fn reader_head_control_deadzones_and_nonlinear_curves() {
        let mut reader = ReaderHeadControl::new();
        assert!(!reader.is_calibrated());
        assert_eq!(reader.zero_pitch_deg(), 0.0);

        // 1. Pitch deadzone [-6.0°, +3.0°] strictly returns 0.0
        for &p in &[-6.0_f32, -4.5, -2.0, 0.0, 1.5, 3.0] {
            assert_eq!(reader.pitch_scroll_velocity(p), 0.0, "pitch {} must be in deadzone", p);
        }

        // 2. Pitching down past -6.5° -> smooth positive nonlinear accelerating down-scroll
        let v_down_1 = reader.pitch_scroll_velocity(-6.6);
        let v_down_2 = reader.pitch_scroll_velocity(-11.0);
        let v_down_3 = reader.pitch_scroll_velocity(-16.0);
        let v_down_full = reader.pitch_scroll_velocity(-25.0);
        assert!(v_down_1 > 0.0);
        assert!(v_down_2 > v_down_1);
        assert!(v_down_3 > v_down_2);
        assert!((v_down_full - 1.0).abs() < 1e-5);
        // Convexity check: midpoint (-13.0°) must be less than half of full velocity (0.5)
        let v_down_mid = reader.pitch_scroll_velocity(-13.0);
        assert!(v_down_mid > 0.0 && v_down_mid < 0.5, "expected nonlinear convex ramp, got {}", v_down_mid);

        // 3. Pitching up past +3.5° -> gentler smooth negative nonlinear back-scroll
        let v_up_1 = reader.pitch_scroll_velocity(3.6);
        let v_up_2 = reader.pitch_scroll_velocity(9.0);
        let v_up_full = reader.pitch_scroll_velocity(20.0);
        assert!(v_up_1 < 0.0);
        assert!(v_up_2 < v_up_1);
        assert!((v_up_full - (-0.55)).abs() < 1e-5);
        assert!(v_up_full.abs() < v_down_full.abs(), "back-scroll should be gentler than down-scroll");

        // 4. calibrate_zero shifts neutral pitch cleanly
        reader.calibrate_zero(-8.0);
        assert!(reader.is_calibrated());
        assert_eq!(reader.pitch_scroll_velocity(-8.0), 0.0);
        assert_eq!(reader.pitch_scroll_velocity(-14.0), 0.0); // -8.0 - 6.0 = -14.0
        assert_eq!(reader.pitch_scroll_velocity(-5.0), 0.0); // -8.0 + 3.0 = -5.0
        assert!(reader.pitch_scroll_velocity(-15.0) > 0.0); // -7.0 relative -> down-scroll
        assert!(reader.pitch_scroll_velocity(-4.0) < 0.0); // +4.0 relative -> back-scroll

        // 5. Roll deadzone [-4.0°, +4.0°] strictly returns 1.0x
        for &r in &[-4.0_f32, -2.0, 0.0, 2.5, 4.0] {
            assert_eq!(reader.roll_speed_multiplier(r), 1.0, "roll {} must be in deadzone", r);
        }

        // 6. Tilting right (> +4.0°): smooth nonlinear acceleration up to 2.6x
        let m_r1 = reader.roll_speed_multiplier(8.0);
        let m_r2 = reader.roll_speed_multiplier(12.0);
        let m_r3 = reader.roll_speed_multiplier(16.0);
        let m_r_full = reader.roll_speed_multiplier(25.0);
        assert!(m_r1 > 1.0 && m_r1 < 1.4, "gentle onset at +8°: {}", m_r1);
        assert!(m_r2 > m_r1 && m_r3 > m_r2);
        assert!((m_r_full - 2.6).abs() < 1e-5);

        // 7. Tilting left (< -4.0°): smooth deceleration down to 0.0x pause
        let m_l1 = reader.roll_speed_multiplier(-7.0);
        let m_l2 = reader.roll_speed_multiplier(-11.0);
        let m_pause_a = reader.roll_speed_multiplier(-14.0);
        let m_pause_b = reader.roll_speed_multiplier(-17.0);
        assert!(m_l1 < 1.0 && m_l1 > m_l2 && m_l2 > 0.0);
        assert_eq!(m_pause_a, 0.0);
        assert_eq!(m_pause_b, 0.0);

        // 8. Tilting left past -17°: gentle reverse down to -0.35x
        let m_rev_1 = reader.roll_speed_multiplier(-19.0);
        let m_rev_2 = reader.roll_speed_multiplier(-21.0);
        let m_rev_full = reader.roll_speed_multiplier(-30.0);
        assert!(m_rev_1 < 0.0 && m_rev_2 < m_rev_1);
        assert!((m_rev_full - (-0.35)).abs() < 1e-5);

        // 9. Fine-grid monotonicity & C0/C1 smoothness across [-30°, +30°]
        let reader_zero = ReaderHeadControl::new();
        let mut prev_p = reader_zero.pitch_scroll_velocity(-30.0);
        let mut prev_r = reader_zero.roll_speed_multiplier(-30.0);
        for k in -59..=60 {
            let deg = k as f32 * 0.5;
            let cur_p = reader_zero.pitch_scroll_velocity(deg);
            let cur_r = reader_zero.roll_speed_multiplier(deg);
            assert!(
                cur_p <= prev_p + 1e-6,
                "pitch_scroll_velocity not monotone at {}°: {} -> {}",
                deg,
                prev_p,
                cur_p
            );
            assert!(
                (cur_p - prev_p).abs() < 0.12,
                "pitch_scroll_velocity jump at {}°: {} -> {}",
                deg,
                prev_p,
                cur_p
            );
            assert!(
                cur_r >= prev_r - 1e-6,
                "roll_speed_multiplier not monotone at {}°: {} -> {}",
                deg,
                prev_r,
                cur_r
            );
            assert!(
                (cur_r - prev_r).abs() < 0.25,
                "roll_speed_multiplier jump at {}°: {} -> {}",
                deg,
                prev_r,
                cur_r
            );
            prev_p = cur_p;
            prev_r = cur_r;
        }

        // 10. NaN safety
        assert_eq!(reader.pitch_scroll_velocity(f32::NAN), 0.0);
        assert_eq!(reader.roll_speed_multiplier(f32::NAN), 1.0);
    }

    #[test]
    fn legacy_headup_detector_remains_backward_compatible() {
        let sim = SimulatedMotionSource::new(SimMotionProfile::HeadNodDemo, 0);
        let mut stab = SpatialStabilizer::default();
        let mut legacy = HeadUpDetector::default();

        let mut saw_up = false;
        let mut saw_down = false;
        for i in 0..800u64 {
            let ts = 10_000 + i * 10_000; // 100 Hz over 8 seconds
            let raw = sim.sample_at(ts);
            let (att, _) = stab.update(raw, 0.01);
            if let Some(g) = legacy.update_from_sample(att, &stab.last_body_sample()) {
                match g {
                    HeadGesture::HeadUp => saw_up = true,
                    HeadGesture::HeadDown => saw_down = true,
                }
            }
        }
        assert!(saw_up, "legacy HeadUpDetector must still detect HeadUp");
        assert!(saw_down, "legacy HeadUpDetector must still detect HeadDown");
    }
}
