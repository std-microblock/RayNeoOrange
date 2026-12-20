//! 3DoF Spatial Floating HUD Stabilization Engine.
//!
//! Fuses 6-axis IMU samples (mount-calibrated and gyro-bias-corrected) into:
//! 1. **3DoF Attitude** (`pitch_deg`, `roll_deg`, `yaw_deg`) via a shock-gated
//!    complementary filter;
//! 2. **Center-locked 1:1 optical stabilizer with progressive hydraulic edge damping**
//!    (`dx_f32`, `dy_f32`, `dx_px`, `dy_px`, `roll_deg`, `hw_row_offset`) mapped through
//!    RayNeo iO's optical scale (`540 px / 23.5° ≈ 23.0 px/°`).
//!
//! Dynamics (per axis, with normalized excursion `u = min(|x| / max_abs, 1)`):
//! ```text
//! u3      = u^3
//! cushion = (1 - 0.85 * u3)  if pushing outward (x * cv > 0), else 1.0
//! dx/dt   = follow_gain * cushion * cv_filt - (center_damping + edge_damping * u3) * x
//! ```
//! - Near center (`u <= 0.35`, small shakes `0.1°–0.6°`): `u³ ≈ 0`, giving **true 1:1 optical
//!   counter-shift** (`~80%` retinal stabilization at `2–3 Hz`) so micro-jitter visibly locks in space.
//! - Toward the margin (`u = 0.5..1.0`, casual `2°–10°` shakes & head turns): cubic hydraulic
//!   damping (`edge_damping * u³`) and outward cushioning smoothly resist slamming the stop,
//!   then glide back to `(0.0, 0.0)` in `~0.65 s` with zero overshoot.

use core::f32::consts::PI;
use libm::{atan2f, fabsf, floorf, roundf, sqrtf};

use crate::calibration::{GyroBiasConfig, GyroBiasEstimator, MountMatrix};
use crate::driver::RawImuSample;

/// RayNeo iO optical horizontal field of view in degrees.
pub const DEFAULT_FOV_H_DEG: f32 = 23.5;
/// Logical panel width in pixels.
pub const DEFAULT_PANEL_WIDTH_PX: f32 = 540.0;
/// Optical angular pixel density (`540.0 / 23.5 ≈ 22.98 px/deg`).
pub const DEFAULT_PX_PER_DEG: f32 = DEFAULT_PANEL_WIDTH_PX / DEFAULT_FOV_H_DEG;
/// Default centered hardware row offset inside the panel's 60-row margin (`0..=60`).
pub const DEFAULT_HW_ROW_CENTER: u16 = 30;
/// Maximum hardware row offset for the panel's 60-row margin (`280 - 220 = 60`).
pub const DEFAULT_HW_ROW_MAX: u16 = 60;
/// Stationary yaw-rate deadzone floor in dps (`|gz| <= 0.20 dps` integrates as `0.0`).
pub const YAW_DEADZONE_LOW_DPS: f32 = 0.20;
/// Upper ceiling of the smooth stationary yaw-rate ramp in dps (`|gz| >= 0.40 dps` is 1:1).
pub const YAW_DEADZONE_HIGH_DPS: f32 = 0.40;

const RAD_TO_DEG: f32 = 180.0 / PI;
const MAX_STEP_S: f32 = 0.005; // 200 Hz internal integration sub-step ceiling for heavy damping
const YAW_QUIET_GYRO_NORM_DPS: f32 = 1.0;

/// Estimated 3DoF head orientation in degrees.
///
/// - `pitch_deg`: `+` looking UP, `-` looking DOWN (`[-90°, +90°]`)
/// - `roll_deg`: `+` tilting right ear down (CW), `-` tilting left ear down (`[-180°, +180°]`)
/// - `yaw_deg`: `+` turning LEFT (CCW from above), `-` turning RIGHT (`[-180°, +180°]`)
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Attitude {
    pub pitch_deg: f32,
    pub roll_deg: f32,
    pub yaw_deg: f32,
}

/// Stabilized HUD counter-shift parameters for rendering and display scanout.
///
/// - `dx_f32`: continuous subpixel horizontal HUD shift (`+` right when head yaws left)
/// - `dy_f32`: continuous subpixel vertical HUD shift (`+` down when head pitches up)
/// - `dx_px`: rounded integer horizontal HUD shift in pixels
/// - `dy_px`: rounded integer vertical HUD shift in pixels
/// - `roll_deg`: HUD counter-roll in degrees (`-` CCW when head rolls CW)
/// - `hw_row_offset`: panel row-window start offset in `0..=60` (centered at `30`)
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HudOffset {
    pub dx_px: i16,
    pub dy_px: i16,
    pub dx_f32: f32,
    pub dy_f32: f32,
    pub roll_deg: f32,
    pub hw_row_offset: u16,
}

impl Default for HudOffset {
    #[inline]
    fn default() -> Self {
        Self {
            dx_px: 0,
            dy_px: 0,
            dx_f32: 0.0,
            dy_f32: 0.0,
            roll_deg: 0.0,
            hw_row_offset: DEFAULT_HW_ROW_CENTER,
        }
    }
}

/// Tuning parameters for `SpatialStabilizer`.
#[derive(Debug, Clone, Copy)]
pub struct StabilizerConfig {
    /// Optical scale in pixels per degree (`540 / 23.5 ≈ 22.98 px/deg`).
    pub px_per_deg: f32,
    /// Horizontal excursion limit in pixels (default: `20.0`, fits HUD safe margin).
    pub max_x_px: f32,
    /// Vertical excursion limit in pixels (default: `12.0`, fits HUD safe margin).
    pub max_y_px: f32,
    /// Counter-roll limit in degrees (default: `4.0`).
    pub max_roll_deg: f32,
    /// Center recentering decay rate `λ₀` in `s⁻¹` (default: `2.8` -> crisp 1:1 center stabilization).
    pub spring_stiffness: f32,
    /// Progressive cubic hydraulic edge damping `λ_edge` in `s⁻¹` (default: `55.0` at `|x| = max`).
    pub spring_damping: f32,
    /// Center optical counter-shift gain (`0.0..=1.2`, default: `1.0` = true 1:1 world-lock near center).
    pub follow_gain: f32,
    /// Complementary filter time constant in seconds for accel pitch/roll fusion (default: `0.45`).
    pub accel_tau_s: f32,
    /// Neutral hardware row offset inside the panel margin (default: `30`).
    pub hw_row_center: u16,
    /// Maximum allowed hardware row offset (default: `60`).
    pub hw_row_max: u16,
    /// Temple mount calibration rotation matrix (default: `MountMatrix::identity()`).
    pub mount_matrix: MountMatrix,
    /// Runtime stationary gyro bias estimator parameters.
    pub gyro_bias: GyroBiasConfig,
}

impl Default for StabilizerConfig {
    fn default() -> Self {
        Self {
            px_per_deg: DEFAULT_PX_PER_DEG,
            max_x_px: 20.0,
            max_y_px: 12.0,
            max_roll_deg: 4.0,
            spring_stiffness: 2.8,  // center decay λ₀ (s⁻¹): true 1:1 micro-shake lock
            spring_damping: 55.0,   // progressive cubic hydraulic edge damping λ_edge (s⁻¹)
            follow_gain: 1.0,       // 1:1 optical counter-shift near center
            accel_tau_s: 0.45,
            hw_row_center: DEFAULT_HW_ROW_CENTER,
            hw_row_max: DEFAULT_HW_ROW_MAX,
            mount_matrix: MountMatrix::identity(),
            gyro_bias: GyroBiasConfig::default(),
        }
    }
}

impl StabilizerConfig {
    /// Convenience constructor loading temple mount calibration from factory NOR flash.
    pub fn with_factory_calibration() -> Self {
        Self {
            mount_matrix: MountMatrix::from_factory_flash(),
            ..Self::default()
        }
    }

    /// Return a copy with an updated `MountMatrix`.
    #[inline]
    pub const fn with_mount_matrix(mut self, mount_matrix: MountMatrix) -> Self {
        self.mount_matrix = mount_matrix;
        self
    }

    /// Return a copy configured with natural frequency `freq_hz` and damping ratio `zeta`
    /// (`zeta = 1.0` for critically damped zero-overshoot recentering).
    pub fn with_spring(mut self, freq_hz: f32, zeta: f32) -> Self {
        let wn = 2.0 * PI * freq_hz.max(0.05);
        self.spring_stiffness = wn * wn;
        self.spring_damping = 2.0 * zeta.max(0.1) * wn;
        self
    }
}

/// 1D spring-damped high-pass / lazy-follow stabilizer axis.
#[derive(Debug, Clone, Copy, Default)]
struct SpringAxis {
    pos: f32,
    vel: f32,
}

impl SpringAxis {
    /// Advance the center-locked 1:1 optical stabilizer with progressive cubic hydraulic
    /// edge damping and outward cushioning, returning continuous subpixel offset in `[-max_abs, max_abs]`.
    fn step(
        &mut self,
        counter_vel: f32,
        lam0: f32,
        lam_edge: f32,
        follow_gain: f32,
        max_abs: f32,
        dt_s: f32,
    ) -> f32 {
        if max_abs <= 0.0 || dt_s <= 0.0 {
            self.pos = 0.0;
            self.vel = 0.0;
            return 0.0;
        }

        // Sub-step at <= 5 ms so strong progressive edge damping stays unconditionally smooth.
        let steps = if dt_s > MAX_STEP_S {
            let n = (dt_s / MAX_STEP_S) as u32 + 1;
            n.min(20)
        } else {
            1
        };
        let h = dt_s / (steps as f32);
        // Light 5 ms low-pass on raw gyro rate (`self.vel` stores filtered counter_vel) to strip
        // 100 Hz MEMS noise with negligible phase lag (< 4 deg at 2 Hz).
        let alpha = h / (0.005 + h);
        let gain = follow_gain.clamp(0.0, 1.2);
        let inv_max = 1.0 / max_abs;

        for _ in 0..steps {
            self.vel += alpha * (counter_vel - self.vel);
            let u = (fabsf(self.pos) * inv_max).min(1.0);
            let u3 = u * u * u;
            let pushing_out = (self.pos * self.vel) > 0.0;
            let cushion = if pushing_out { 1.0 - 0.85 * u3 } else { 1.0 };
            let drive = gain * cushion * self.vel;
            let damp = (lam0 + lam_edge * u3) * self.pos;
            self.pos = (self.pos + (drive - damp) * h).clamp(-max_abs, max_abs);
        }

        self.pos
    }

    #[inline]
    fn reset(&mut self) {
        self.pos = 0.0;
        self.vel = 0.0;
    }
}

/// Core 3DoF spatial floating HUD anti-shake stabilizer.
pub struct SpatialStabilizer {
    config: StabilizerConfig,
    bias: GyroBiasEstimator,
    attitude: Attitude,
    hud_offset: HudOffset,
    last_body_sample: RawImuSample,
    axis_x: SpringAxis,
    axis_y: SpringAxis,
    axis_roll: SpringAxis,
    initialized: bool,
}

impl Default for SpatialStabilizer {
    fn default() -> Self {
        Self::new(StabilizerConfig::default())
    }
}

impl SpatialStabilizer {
    /// Create a new stabilizer with the given configuration.
    pub fn new(config: StabilizerConfig) -> Self {
        Self {
            bias: GyroBiasEstimator::new(config.gyro_bias),
            hud_offset: HudOffset {
                dx_px: 0,
                dy_px: 0,
                dx_f32: 0.0,
                dy_f32: 0.0,
                roll_deg: 0.0,
                hw_row_offset: config.hw_row_center.min(config.hw_row_max),
            },
            config,
            attitude: Attitude::default(),
            last_body_sample: RawImuSample::default(),
            axis_x: SpringAxis::default(),
            axis_y: SpringAxis::default(),
            axis_roll: SpringAxis::default(),
            initialized: false,
        }
    }

    /// Create a stabilizer pre-loaded with factory temple mount angles from `0x30FF_2000`.
    pub fn with_factory_calibration() -> Self {
        Self::new(StabilizerConfig::with_factory_calibration())
    }

    /// Process a raw 6-axis IMU sample and step duration `dt_s` (seconds).
    ///
    /// Returns the updated `(Attitude, HudOffset)`.
    pub fn update(&mut self, sample: RawImuSample, dt_s: f32) -> (Attitude, HudOffset) {
        if !sample.ax_g.is_finite()
            || !sample.ay_g.is_finite()
            || !sample.az_g.is_finite()
            || !sample.gx_dps.is_finite()
            || !sample.gy_dps.is_finite()
            || !sample.gz_dps.is_finite()
        {
            return (self.attitude, self.hud_offset);
        }

        let dt = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s.min(0.1)
        } else {
            0.0
        };

        // 1. Rotate raw sensor sample into aligned head/optical body frame.
        let rotated = self.config.mount_matrix.apply_sample(sample);
        let accel = rotated.accel_vec();
        let accel_norm = sqrtf(
            accel[0] * accel[0] + accel[1] * accel[1] + accel[2] * accel[2],
        );

        // Seed initial pitch/roll directly from gravity on the VERY FIRST valid sample
        // (`0.5g < |accel| < 1.8g`) so tilted startups (e.g. -60° on a desk) settle
        // immediately instead of exponentially ramping from 0° over 3 seconds.
        if !self.initialized {
            if accel_norm > 0.5 && accel_norm < 1.8 {
                let horiz = sqrtf(accel[0] * accel[0] + accel[2] * accel[2]);
                let acc_pitch = atan2f(accel[1], horiz) * RAD_TO_DEG;
                let acc_roll = if horiz > 0.1 {
                    atan2f(-accel[0], accel[2]) * RAD_TO_DEG
                } else {
                    0.0
                };
                let gyro_corr = self.bias.update(accel, rotated.gyro_vec(), dt);
                self.last_body_sample =
                    RawImuSample::from_vectors(accel, gyro_corr, sample.timestamp_us);
                self.attitude.pitch_deg = acc_pitch.clamp(-90.0, 90.0);
                self.attitude.roll_deg = wrap_deg_180(acc_roll);
                self.attitude.yaw_deg = 0.0;
                self.initialized = true;
            }
            return (self.attitude, self.hud_offset);
        }

        let gyro_corr = self.bias.update(accel, rotated.gyro_vec(), dt);

        self.last_body_sample =
            RawImuSample::from_vectors(accel, gyro_corr, sample.timestamp_us);

        // 2. Update 3DoF attitude via shock-gated complementary filter.
        let accel_trust = accel_trust_weight(accel_norm);
        let (acc_pitch, acc_roll) = if accel_norm > 0.1 {
            let horiz = sqrtf(accel[0] * accel[0] + accel[2] * accel[2]);
            let pitch = atan2f(accel[1], horiz) * RAD_TO_DEG;
            // Guard roll against gimbal-lock noise when looking nearly straight up/down.
            let roll = if horiz > 0.1 {
                atan2f(-accel[0], accel[2]) * RAD_TO_DEG
            } else {
                self.attitude.roll_deg
            };
            (pitch, roll)
        } else {
            (self.attitude.pitch_deg, self.attitude.roll_deg)
        };

        if dt <= 0.0 {
            return (self.attitude, self.hud_offset);
        }

        // Apply a smooth stationary yaw deadzone when stationary or gyro magnitude is tiny
        // so MEMS desk/seated white noise never random-walks yaw_deg, while real head turns
        // ramp smoothly through 0.20..0.40 dps and integrate 1:1 above 0.40 dps.
        let gyro_norm = sqrtf(
            gyro_corr[0] * gyro_corr[0]
                + gyro_corr[1] * gyro_corr[1]
                + gyro_corr[2] * gyro_corr[2],
        );
        let yaw_rate_dps = if self.bias.is_stationary() || gyro_norm <= YAW_QUIET_GYRO_NORM_DPS {
            smooth_yaw_deadzone(gyro_corr[2])
        } else {
            gyro_corr[2]
        };

        let pitch_pred = self.attitude.pitch_deg + gyro_corr[0] * dt;
        let roll_pred = wrap_deg_180(self.attitude.roll_deg + gyro_corr[1] * dt);
        let yaw_next = wrap_deg_180(self.attitude.yaw_deg + yaw_rate_dps * dt);

        let tau = self.config.accel_tau_s.max(0.02);
        let base_corr_gain = dt / (tau + dt);
        let corr_gain = base_corr_gain * accel_trust;

        self.attitude.pitch_deg = (pitch_pred
            + corr_gain * wrap_deg_180(acc_pitch - pitch_pred))
        .clamp(-90.0, 90.0);
        self.attitude.roll_deg =
            wrap_deg_180(roll_pred + corr_gain * wrap_deg_180(acc_roll - roll_pred));
        self.attitude.yaw_deg = yaw_next;

        // 3. Center-locked 1:1 optical stabilizer with progressive hydraulic edge damping.
        //    - Head yaw LEFT  (+gz) -> world object shifts RIGHT (+dx)
        //    - Head pitch UP  (+gx) -> world object shifts DOWN  (+dy, higher hw_row_offset)
        //    - Head roll CW   (+gy) -> world rotates CCW         (-roll_deg)
        let lam0 = self.config.spring_stiffness.max(0.0);
        let lam_edge = self.config.spring_damping.max(0.0);
        let gain = self.config.follow_gain.clamp(0.0, 1.2);
        let px_per_deg = self.config.px_per_deg;

        let vx_counter = px_per_deg * gyro_corr[2];
        let vy_counter = px_per_deg * gyro_corr[0];
        let vroll_counter = -gyro_corr[1];

        let dx_f32 = self
            .axis_x
            .step(vx_counter, lam0, lam_edge, gain, self.config.max_x_px, dt);
        let dy_f32 = self
            .axis_y
            .step(vy_counter, lam0, lam_edge, gain, self.config.max_y_px, dt);
        let roll_deg = self
            .axis_roll
            .step(vroll_counter, lam0, lam_edge, gain, self.config.max_roll_deg, dt);

        let max_x_i = roundf(self.config.max_x_px.max(0.0)) as i32;
        let max_y_i = roundf(self.config.max_y_px.max(0.0)) as i32;
        let dx_i = (roundf(dx_f32) as i32).clamp(-max_x_i, max_x_i);
        let dy_i = (roundf(dy_f32) as i32).clamp(-max_y_i, max_y_i);

        let hw_row = (self.config.hw_row_center as i32 + dy_i)
            .clamp(0, self.config.hw_row_max as i32) as u16;

        self.hud_offset = HudOffset {
            dx_px: dx_i as i16,
            dy_px: dy_i as i16,
            dx_f32,
            dy_f32,
            roll_deg,
            hw_row_offset: hw_row,
        };

        (self.attitude, self.hud_offset)
    }

    /// Whether the stabilizer has received its first valid gravity sample (`0.5g..1.8g`).
    #[inline]
    pub const fn is_initialized(&self) -> bool {
        self.initialized
    }

    /// Most recent estimated 3DoF attitude.
    #[inline]
    pub const fn attitude(&self) -> Attitude {
        self.attitude
    }

    /// Most recent stabilized HUD counter-shift offset.
    #[inline]
    pub const fn hud_offset(&self) -> HudOffset {
        self.hud_offset
    }

    /// Most recent mount-calibrated and gyro-bias-corrected body-frame sample.
    ///
    /// Pass directly to `HeadUpDetector::update_from_sample(attitude, &body_sample)`.
    #[inline]
    pub const fn last_body_sample(&self) -> RawImuSample {
        self.last_body_sample
    }

    /// Current online-estimated gyroscope bias in dps.
    #[inline]
    pub const fn gyro_bias_dps(&self) -> [f32; 3] {
        self.bias.bias_dps()
    }

    /// Whether the runtime gyro bias estimator currently considers the glasses stationary.
    #[inline]
    pub const fn is_stationary(&self) -> bool {
        self.bias.is_stationary()
    }

    /// Re-center the floating HUD offset and relative yaw while preserving tilt and gyro bias.
    pub fn recenter(&mut self) {
        self.attitude.yaw_deg = 0.0;
        self.axis_x.reset();
        self.axis_y.reset();
        self.axis_roll.reset();
        self.hud_offset = HudOffset {
            dx_px: 0,
            dy_px: 0,
            dx_f32: 0.0,
            dy_f32: 0.0,
            roll_deg: 0.0,
            hw_row_offset: self.config.hw_row_center.min(self.config.hw_row_max),
        };
    }

    /// Full reset of attitude, HUD springs, and gyro bias state.
    pub fn reset(&mut self) {
        self.bias.reset();
        self.attitude = Attitude::default();
        self.last_body_sample = RawImuSample::default();
        self.initialized = false;
        self.recenter();
    }

    /// Inspect current stabilizer configuration.
    #[inline]
    pub const fn config(&self) -> &StabilizerConfig {
        &self.config
    }

    /// Update configuration parameters live without losing attitude or gyro bias state.
    pub fn set_config(&mut self, config: StabilizerConfig) {
        self.config = config;
    }
}

/// Smoothly down-weight accelerometer fusion when `||accel||` deviates from `1.0 g`
/// (e.g. during sharp footstep impacts), dropping to `0.0` at `|‖a‖ - 1| >= 0.30 g`.
#[inline]
fn accel_trust_weight(accel_norm_g: f32) -> f32 {
    let err = fabsf(accel_norm_g - 1.0);
    if err <= 0.05 {
        1.0
    } else if err >= 0.30 {
        0.0
    } else {
        1.0 - (err - 0.05) / 0.25
    }
}

/// Smooth stationary yaw-rate deadzone:
/// - `|gz| <= 0.20 dps` -> `0.0` (suppresses stationary MEMS white-noise random walk)
/// - `0.20 < |gz| < 0.40 dps` -> C¹ smoothstep gain ramp `0.0 -> 1.0` (no step jump)
/// - `|gz| >= 0.40 dps` -> exact `gz` (1:1 integration for real head turns)
#[inline]
fn smooth_yaw_deadzone(gz_dps: f32) -> f32 {
    let mag = fabsf(gz_dps);
    if mag <= YAW_DEADZONE_LOW_DPS {
        0.0
    } else if mag >= YAW_DEADZONE_HIGH_DPS {
        gz_dps
    } else {
        let t = (mag - YAW_DEADZONE_LOW_DPS) / (YAW_DEADZONE_HIGH_DPS - YAW_DEADZONE_LOW_DPS);
        let gain = t * t * (3.0 - 2.0 * t);
        gz_dps * gain
    }
}

/// Wrap an angle in degrees into `[-180.0, 180.0)`.
///
/// Returns `0.0` for non-finite inputs (`NaN` / `±inf`).
#[inline]
pub fn wrap_deg_180(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut wrapped = deg - 360.0 * floorf((deg + 180.0) / 360.0);
    if wrapped >= 180.0 {
        wrapped -= 360.0;
    } else if wrapped < -180.0 {
        wrapped += 360.0;
    }
    if wrapped == 0.0 { 0.0 } else { wrapped }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_with_gyro(gx: f32, gy: f32, gz: f32, ts_us: u64) -> RawImuSample {
        RawImuSample {
            ax_g: 0.0,
            ay_g: 0.0,
            az_g: 1.0,
            gx_dps: gx,
            gy_dps: gy,
            gz_dps: gz,
            timestamp_us: ts_us,
        }
    }

    #[test]
    fn stationary_yaw_noise_has_zero_drift_and_real_turn_integrates_accurately() {
        let mut stab = SpatialStabilizer::default();
        let dt = 0.005; // 200 Hz
        let mut ts_us: u64 = 0;

        // Deterministic pseudo-random stationary white noise in [-0.12, +0.12] dps for 10 s.
        let mut lcg: u32 = 0x1234_5678;
        let mut next_noise = || -> f32 {
            lcg = lcg.wrapping_mul(1664525).wrapping_add(1013904223);
            let unit = ((lcg >> 8) as f32) / ((1u32 << 24) as f32); // [0, 1)
            (unit * 2.0 - 1.0) * 0.12
        };

        // Prime initialization sample + 10 seconds (2000 samples) of stationary ±0.12 dps noise.
        for _ in 0..=2000 {
            let gx = next_noise();
            let gy = next_noise();
            let gz = next_noise();
            let (att, _) = stab.update(sample_with_gyro(gx, gy, gz, ts_us), dt);
            assert_eq!(
                att.yaw_deg, 0.0,
                "stationary ±0.12 dps noise must produce 0.0° yaw drift (got {})",
                att.yaw_deg
            );
            ts_us += 5_000;
        }
        assert!(
            stab.is_stationary(),
            "bias estimator should report stationary after 10 s of quiet noise"
        );

        // Now perform a real 15.0 dps left head turn for 2.0 s -> expected +30.0°.
        let mut att = stab.attitude();
        for _ in 0..400 {
            let (next_att, _) = stab.update(sample_with_gyro(0.0, 0.0, 15.0, ts_us), dt);
            att = next_att;
            ts_us += 5_000;
        }
        assert!(
            !stab.is_stationary(),
            "active 15 dps turn must exit stationary state"
        );
        assert!(
            fabsf(att.yaw_deg - 30.0) < 0.15,
            "expected ~30.0° after 2 s at 15 dps, got {}°",
            att.yaw_deg
        );

        // Fresh stabilizer without residual bias should integrate 15 dps for 2 s to exact 30.0°.
        let mut clean = SpatialStabilizer::default();
        clean.update(sample_with_gyro(0.0, 0.0, 0.0, 0), dt);
        let mut clean_att = clean.attitude();
        for i in 1..=400 {
            let (next_att, _) = clean.update(sample_with_gyro(0.0, 0.0, 15.0, i * 5_000), dt);
            clean_att = next_att;
        }
        assert!(
            fabsf(clean_att.yaw_deg - 30.0) < 1e-3,
            "clean 15 dps turn for 2 s should integrate to 30.0°, got {}°",
            clean_att.yaw_deg
        );
    }

    #[test]
    fn smooth_yaw_deadzone_ramps_monotonically_without_step_jump() {
        assert_eq!(smooth_yaw_deadzone(0.0), 0.0);
        assert_eq!(smooth_yaw_deadzone(0.12), 0.0);
        assert_eq!(smooth_yaw_deadzone(-0.12), 0.0);
        assert_eq!(smooth_yaw_deadzone(0.20), 0.0);
        assert_eq!(smooth_yaw_deadzone(-0.20), 0.0);

        // Midpoint of 0.20..0.40 ramp: smoothstep(0.5) = 0.5 -> 0.30 * 0.5 = 0.15
        assert!(fabsf(smooth_yaw_deadzone(0.30) - 0.15) < 1e-6);
        assert!(fabsf(smooth_yaw_deadzone(-0.30) + 0.15) < 1e-6);

        // Exact 1:1 above 0.40 dps
        assert_eq!(smooth_yaw_deadzone(0.40), 0.40);
        assert_eq!(smooth_yaw_deadzone(-0.40), -0.40);
        assert_eq!(smooth_yaw_deadzone(15.0), 15.0);
        assert_eq!(smooth_yaw_deadzone(-15.0), -15.0);

        // Monotonic and continuous across 0.00..=1.00 dps in 0.01 dps increments
        let mut prev = 0.0_f32;
        for step in 1..=100 {
            let gz = (step as f32) * 0.01;
            let out = smooth_yaw_deadzone(gz);
            assert!(out >= prev, "deadzone output must be monotonic at gz={gz}");
            assert!(
                out - prev < 0.05,
                "deadzone must not have a step jump at gz={gz}: delta={}",
                out - prev
            );
            assert!(
                fabsf(smooth_yaw_deadzone(-gz) + out) < 1e-6,
                "deadzone must be odd-symmetric at gz={gz}"
            );
            prev = out;
        }
    }

    #[test]
    fn wrap_deg_180_keeps_angles_in_canonical_range() {
        assert_eq!(wrap_deg_180(0.0), 0.0);
        assert_eq!(wrap_deg_180(-0.0), 0.0);
        assert_eq!(wrap_deg_180(179.5), 179.5);
        assert_eq!(wrap_deg_180(-180.0), -180.0);
        assert_eq!(wrap_deg_180(180.0), -180.0);
        assert!(fabsf(wrap_deg_180(181.0) - (-179.0)) < 1e-5);
        assert!(fabsf(wrap_deg_180(-181.0) - 179.0) < 1e-5);
        assert_eq!(wrap_deg_180(540.0), -180.0);
        assert_eq!(wrap_deg_180(-540.0), -180.0);
        assert_eq!(wrap_deg_180(f32::NAN), 0.0);
        assert_eq!(wrap_deg_180(f32::INFINITY), 0.0);
        assert_eq!(wrap_deg_180(f32::NEG_INFINITY), 0.0);

        // Turning 15 dps for 15 s = +225° -> must wrap to -135.0° within [-180, 180)
        let mut stab = SpatialStabilizer::default();
        let dt = 0.005;
        stab.update(sample_with_gyro(0.0, 0.0, 0.0, 0), dt);
        let mut att = stab.attitude();
        for i in 1..=3000 {
            let (next_att, _) = stab.update(sample_with_gyro(0.0, 0.0, 15.0, i * 5_000), dt);
            assert!(
                next_att.yaw_deg >= -180.0 && next_att.yaw_deg < 180.0,
                "yaw_deg out of [-180, 180): {}",
                next_att.yaw_deg
            );
            att = next_att;
        }
        assert!(
            fabsf(att.yaw_deg - (-135.0)) < 0.02,
            "expected -135.0° after +225° turn, got {}°",
            att.yaw_deg
        );
    }

    #[test]
    fn initial_gravity_alignment_settles_immediately_on_tilted_boot() {
        // -60° pitch, +15° roll gravity vector (|accel| = 1.0g).
        let pitch_rad = -60.0_f32 * PI / 180.0;
        let roll_rad = 15.0_f32 * PI / 180.0;
        let horiz = libm::cosf(pitch_rad);
        let tilted_sample = RawImuSample {
            ax_g: -horiz * libm::sinf(roll_rad),
            ay_g: libm::sinf(pitch_rad),
            az_g: horiz * libm::cosf(roll_rad),
            gx_dps: 0.0,
            gy_dps: 0.0,
            gz_dps: 0.0,
            timestamp_us: 10_000,
        };

        // 1. Direct tilted first sample settles immediately with zero ramp.
        let mut stab = SpatialStabilizer::default();
        assert!(!stab.is_initialized());
        let (att0, _) = stab.update(tilted_sample, 0.005);
        assert!(stab.is_initialized());
        assert!(
            fabsf(att0.pitch_deg - (-60.0)) < 0.05,
            "expected immediate -60.0° pitch on first sample, got {}°",
            att0.pitch_deg
        );
        assert!(
            fabsf(att0.roll_deg - 15.0) < 0.05,
            "expected immediate +15.0° roll on first sample, got {}°",
            att0.roll_deg
        );
        assert_eq!(att0.yaw_deg, 0.0);

        // Subsequent stationary tilted samples stay rock-steady at (-60°, +15°) with zero drift/ramp.
        for i in 1..=200 {
            let mut s = tilted_sample;
            s.timestamp_us = 10_000 + i * 5_000;
            let (att, _) = stab.update(s, 0.005);
            assert!(
                fabsf(att.pitch_deg - (-60.0)) < 0.05,
                "pitch drifted during stationary hold at step {i}: {}°",
                att.pitch_deg
            );
            assert!(
                fabsf(att.roll_deg - 15.0) < 0.05,
                "roll drifted during stationary hold at step {i}: {}°",
                att.roll_deg
            );
        }

        // 2. Leading invalid startup samples (0.0g zeros or 2.2g shock) must NOT lock 0°;
        //    the very first valid sample within (0.5g..1.8g) (including 1.65g) seeds immediately!
        let mut stab2 = SpatialStabilizer::default();
        let zero_sample = RawImuSample::default();
        let shock_sample = RawImuSample {
            ax_g: 0.0,
            ay_g: -2.2,
            az_g: 0.0,
            ..RawImuSample::default()
        };
        let _ = stab2.update(zero_sample, 0.005);
        assert!(!stab2.is_initialized(), "0.0g startup sample must not initialize attitude");
        let _ = stab2.update(shock_sample, 0.005);
        assert!(!stab2.is_initialized(), "2.2g shock sample must not initialize attitude");

        // Slightly elevated 1.65g tilted sample (inside 0.5g..1.8g) seeds immediately to -60°!
        let scaled_tilted = RawImuSample {
            ax_g: tilted_sample.ax_g * 1.65,
            ay_g: tilted_sample.ay_g * 1.65,
            az_g: tilted_sample.az_g * 1.65,
            ..tilted_sample
        };
        let (att_init, _) = stab2.update(scaled_tilted, 0.005);
        assert!(stab2.is_initialized());
        assert!(
            fabsf(att_init.pitch_deg - (-60.0)) < 0.05,
            "expected immediate -60.0° seed on first valid 1.65g sample, got {}°",
            att_init.pitch_deg
        );
        assert!(
            fabsf(att_init.roll_deg - 15.0) < 0.05,
            "expected immediate +15.0° roll seed, got {}°",
            att_init.roll_deg
        );
    }
}
