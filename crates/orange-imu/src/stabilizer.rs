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
use libm::{atan2f, fabsf, roundf, sqrtf};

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

const RAD_TO_DEG: f32 = 180.0 / PI;
const MAX_STEP_S: f32 = 0.005; // 200 Hz internal integration sub-step ceiling for heavy damping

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
        let gyro_corr = self.bias.update(accel, rotated.gyro_vec(), dt);

        self.last_body_sample =
            RawImuSample::from_vectors(accel, gyro_corr, sample.timestamp_us);

        // 2. Update 3DoF attitude via shock-gated complementary filter.
        let accel_norm = sqrtf(
            accel[0] * accel[0] + accel[1] * accel[1] + accel[2] * accel[2],
        );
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

        if !self.initialized {
            if accel_norm > 0.5 && accel_norm < 1.5 {
                self.attitude.pitch_deg = acc_pitch.clamp(-90.0, 90.0);
                self.attitude.roll_deg = wrap_angle_180(acc_roll);
            }
            self.attitude.yaw_deg = 0.0;
            self.initialized = true;
            return (self.attitude, self.hud_offset);
        }

        if dt <= 0.0 {
            return (self.attitude, self.hud_offset);
        }

        let pitch_pred = self.attitude.pitch_deg + gyro_corr[0] * dt;
        let roll_pred = wrap_angle_180(self.attitude.roll_deg + gyro_corr[1] * dt);
        let yaw_next = wrap_angle_180(self.attitude.yaw_deg + gyro_corr[2] * dt);

        let tau = self.config.accel_tau_s.max(0.02);
        let base_corr_gain = dt / (tau + dt);
        let corr_gain = base_corr_gain * accel_trust;

        self.attitude.pitch_deg = (pitch_pred
            + corr_gain * wrap_angle_180(acc_pitch - pitch_pred))
        .clamp(-90.0, 90.0);
        self.attitude.roll_deg =
            wrap_angle_180(roll_pred + corr_gain * wrap_angle_180(acc_roll - roll_pred));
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

/// Wrap an angle in degrees into `[-180.0, 180.0)`.
#[inline]
fn wrap_angle_180(mut deg: f32) -> f32 {
    while deg >= 180.0 {
        deg -= 360.0;
    }
    while deg < -180.0 {
        deg += 360.0;
    }
    deg
}
