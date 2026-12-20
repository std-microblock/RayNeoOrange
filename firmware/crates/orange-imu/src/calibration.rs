//! Temple mount-angle rotation calibration (`MountMatrix`) and online stationary
//! gyroscope drift cancellation (`GyroBiasEstimator`).

use core::f32::consts::PI;
use libm::{cosf, fabsf, sinf, sqrtf};
use orange_pac::mem::FACTORY_MOUNT_ANGLES;

use crate::driver::RawImuSample;

const DEG_TO_RAD: f32 = PI / 180.0;
const ERASED_WORD: u32 = 0xFFFF_FFFF;

/// Default RayNeo iO (Venus) right-temple IMU mount Euler angles in degrees
/// (`[roll, pitch, yaw]`, verified from Stock `1.0.8.13` AP `0x181DC954` & BTH `0x0C0C1124`).
pub const VENUS_DEFAULT_MOUNT_EULER_DEG: [f32; 3] = [101.0, -65.0, -65.0];

/// Per-unit factory IMU mount tolerance around [`VENUS_DEFAULT_MOUNT_EULER_DEG`] (Stock AP rule).
const VENUS_MOUNT_TOLERANCE_DEG: f32 = 15.0;

/// Factory calibration sector magic at `0x30FF_2000 + 0x1FFC` (verified from Stock `1.0.8.13` AP).
const FACTORY_IMU_SECTOR_MAGIC_OFF: u32 = 0x1FFC;
const FACTORY_IMU_SECTOR_MAGIC: u32 = 0x0135_011B;
/// Comma-separated ASCII mount Euler angles `"roll,pitch,yaw"` at `0x30FF_2000 + 0x81` (64 bytes).
const FACTORY_IMU_MOUNT_CSV_OFF: u32 = 0x81;
const FACTORY_IMU_MOUNT_CSV_LEN: usize = 64;

/// 3×3 orthogonal rotation matrix (`Rz(yaw) * Ry(pitch) * Rx(roll)`) mapping raw
/// temple-mounted IMU vectors into the aligned head/optical body frame.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct MountMatrix {
    m: [[f32; 3]; 3],
}

impl Default for MountMatrix {
    #[inline]
    fn default() -> Self {
        Self::identity()
    }
}

impl MountMatrix {
    /// Identity 3×3 rotation matrix (no temple mount offset).
    #[inline]
    pub const fn identity() -> Self {
        Self {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Construct from explicit Euler angles in radians: `Rz(yaw) * Ry(pitch) * Rx(roll)`.
    pub fn from_euler_rad(roll_rad: f32, pitch_rad: f32, yaw_rad: f32) -> Self {
        let cr = cosf(roll_rad);
        let sr = sinf(roll_rad);
        let cp = cosf(pitch_rad);
        let sp = sinf(pitch_rad);
        let cy = cosf(yaw_rad);
        let sy = sinf(yaw_rad);

        Self {
            m: [
                [
                    cy * cp,
                    cy * sp * sr - sy * cr,
                    cy * sp * cr + sy * sr,
                ],
                [
                    sy * cp,
                    sy * sp * sr + cy * cr,
                    sy * sp * cr - cy * sr,
                ],
                [
                    -sp,
                    cp * sr,
                    cp * cr,
                ],
            ],
        }
    }

    /// Construct from explicit Euler angles in degrees: `Rz(yaw) * Ry(pitch) * Rx(roll)`.
    #[inline]
    pub fn from_euler_deg(roll_deg: f32, pitch_deg: f32, yaw_deg: f32) -> Self {
        Self::from_euler_rad(
            roll_deg * DEG_TO_RAD,
            pitch_deg * DEG_TO_RAD,
            yaw_deg * DEG_TO_RAD,
        )
    }

    /// Safely parse three 32-bit words representing `[roll_deg, pitch_deg, yaw_deg]`.
    ///
    /// Falls back cleanly to `MountMatrix::identity()` if any word is erased (`0xFFFF_FFFF`),
    /// non-finite, subnormal garbage, or outside `[-180.0, 180.0]` degrees.
    pub fn from_factory_words(words: [u32; 3]) -> Self {
        if words[0] == ERASED_WORD || words[1] == ERASED_WORD || words[2] == ERASED_WORD {
            return Self::identity();
        }
        let roll = f32::from_bits(words[0]);
        let pitch = f32::from_bits(words[1]);
        let yaw = f32::from_bits(words[2]);

        let valid = |a: f32| -> bool {
            a.is_finite() && (a == 0.0 || fabsf(a) >= 1e-6) && fabsf(a) <= 180.0
        };

        if !valid(roll) || !valid(pitch) || !valid(yaw) {
            return Self::identity();
        }

        if roll == 0.0 && pitch == 0.0 && yaw == 0.0 {
            return Self::identity();
        }

        Self::from_euler_deg(roll, pitch, yaw)
    }

    /// Parse comma-separated ASCII mount Euler angles `"roll,pitch,yaw"` (Stock `1.0.8.13`
    /// factory format at `0x30FF_2000 + 0x81`) and validate each angle lies within `±15°` of
    /// [`VENUS_DEFAULT_MOUNT_EULER_DEG`].
    pub fn parse_factory_mount_csv(bytes: &[u8]) -> Option<[f32; 3]> {
        let end = bytes
            .iter()
            .position(|&b| b == 0 || b == 0xFF)
            .unwrap_or(bytes.len());
        let s = core::str::from_utf8(&bytes[..end]).ok()?.trim();
        let mut parts = s.split(',');
        let roll = parse_f32_ascii(parts.next()?)?;
        let pitch = parse_f32_ascii(parts.next()?)?;
        let yaw = parse_f32_ascii(parts.next()?)?;
        let angles = [roll, pitch, yaw];
        for i in 0..3 {
            if !angles[i].is_finite()
                || fabsf(angles[i] - VENUS_DEFAULT_MOUNT_EULER_DEG[i]) > VENUS_MOUNT_TOLERANCE_DEG
            {
                return None;
            }
        }
        Some(angles)
    }

    /// Read per-unit factory mount Euler angles from uncached NOR (`0x30FF_2000`),
    /// returning `(euler_deg, from_factory_csv)`.
    ///
    /// Checks sector magic `0x0135_011B` at `+0x1FFC` and parses the ASCII CSV at `+0x81`.
    /// When absent or out of tolerance, falls back cleanly to [`VENUS_DEFAULT_MOUNT_EULER_DEG`].
    pub fn read_factory_euler_deg() -> ([f32; 3], bool) {
        let magic = unsafe { orange_pac::read32(FACTORY_MOUNT_ANGLES + FACTORY_IMU_SECTOR_MAGIC_OFF) };
        if magic == FACTORY_IMU_SECTOR_MAGIC {
            let mut raw = [0u8; FACTORY_IMU_MOUNT_CSV_LEN];
            for (i, slot) in raw.iter_mut().enumerate() {
                *slot = unsafe {
                    orange_pac::read8(FACTORY_MOUNT_ANGLES + FACTORY_IMU_MOUNT_CSV_OFF + i as u32)
                };
            }
            if let Some(angles) = Self::parse_factory_mount_csv(&raw) {
                return (angles, true);
            }
        }
        (VENUS_DEFAULT_MOUNT_EULER_DEG, false)
    }

    /// Construct the nominal RayNeo iO (Venus) right-temple mount rotation matrix
    /// `Rz(-65°) * Ry(-65°) * Rx(101°)`.
    #[inline]
    pub fn venus_default() -> Self {
        Self::from_euler_deg(
            VENUS_DEFAULT_MOUNT_EULER_DEG[0],
            VENUS_DEFAULT_MOUNT_EULER_DEG[1],
            VENUS_DEFAULT_MOUNT_EULER_DEG[2],
        )
    }

    /// Read factory temple mount calibration angles from uncached NOR flash (`0x30FF_2000`),
    /// falling back to the physical RayNeo iO temple mount [`VENUS_DEFAULT_MOUNT_EULER_DEG`]
    /// (`[101.0°, -65.0°, -65.0°]`) when uncalibrated.
    pub fn from_factory_flash() -> Self {
        let (euler, _) = Self::read_factory_euler_deg();
        Self::from_euler_deg(euler[0], euler[1], euler[2])
    }

    /// Raw row-major 3×3 matrix entries.
    #[inline]
    pub const fn matrix(&self) -> [[f32; 3]; 3] {
        self.m
    }

    /// Returns `true` if this matrix is exact identity.
    #[inline]
    pub fn is_identity(&self) -> bool {
        self.m == [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]]
    }

    /// Rotate a 3D vector from IMU sensor frame into the aligned head body frame.
    #[inline]
    pub fn apply(&self, v: [f32; 3]) -> [f32; 3] {
        [
            self.m[0][0] * v[0] + self.m[0][1] * v[1] + self.m[0][2] * v[2],
            self.m[1][0] * v[0] + self.m[1][1] * v[1] + self.m[1][2] * v[2],
            self.m[2][0] * v[0] + self.m[2][1] * v[1] + self.m[2][2] * v[2],
        ]
    }

    /// Apply the mount rotation to both accelerometer and gyroscope vectors of a `RawImuSample`.
    #[inline]
    pub fn apply_sample(&self, sample: RawImuSample) -> RawImuSample {
        let a = self.apply(sample.accel_vec());
        let g = self.apply(sample.gyro_vec());
        RawImuSample::from_vectors(a, g, sample.timestamp_us)
    }
}

/// Configuration for `GyroBiasEstimator`.
#[derive(Debug, Clone, Copy)]
pub struct GyroBiasConfig {
    /// Maximum bias-corrected gyro norm (dps) considered stationary (default: `3.0`).
    pub max_gyro_norm_dps: f32,
    /// Maximum sample-to-sample gyro change norm (dps) considered stationary (default: `0.8`).
    pub max_gyro_delta_dps: f32,
    /// Maximum deviation of `||accel||` from `1.0 g` considered stationary (default: `0.08`).
    pub accel_norm_tol_g: f32,
    /// Maximum sample-to-sample accel change norm (g) considered stationary (default: `0.035`).
    pub max_accel_delta_g: f32,
    /// Continuous stationary time required (seconds) before updating bias (default: `0.35`).
    pub stationary_hold_s: f32,
    /// Exponential moving average time constant (seconds) while stationary (default: `2.0`).
    pub ema_tau_s: f32,
    /// Per-axis safety clamp on estimated bias in dps (default: `6.0`).
    pub max_bias_dps: f32,
}

impl Default for GyroBiasConfig {
    fn default() -> Self {
        Self {
            max_gyro_norm_dps: 3.0,
            max_gyro_delta_dps: 0.8,
            accel_norm_tol_g: 0.08,
            max_accel_delta_g: 0.035,
            stationary_hold_s: 0.35,
            ema_tau_s: 2.0,
            max_bias_dps: 6.0,
        }
    }
}

/// Runtime stationary gyroscope bias estimator.
///
/// Detects quiet, non-accelerating intervals using both accelerometer magnitude/stability
/// and gyroscope smoothness, then slowly adapts the per-axis zero-rate offset so MEMS
/// thermal drift does not cause steady HUD wander.
#[derive(Debug, Clone, Copy)]
pub struct GyroBiasEstimator {
    config: GyroBiasConfig,
    bias_dps: [f32; 3],
    prev_accel_g: [f32; 3],
    prev_gyro_dps: [f32; 3],
    has_prev: bool,
    stationary_time_s: f32,
    calibrated_time_s: f32,
    is_stationary: bool,
}

impl Default for GyroBiasEstimator {
    fn default() -> Self {
        Self::new(GyroBiasConfig::default())
    }
}

impl GyroBiasEstimator {
    /// Create a new estimator initialized with zero bias.
    pub const fn new(config: GyroBiasConfig) -> Self {
        Self {
            config,
            bias_dps: [0.0, 0.0, 0.0],
            prev_accel_g: [0.0, 0.0, 1.0],
            prev_gyro_dps: [0.0, 0.0, 0.0],
            has_prev: false,
            stationary_time_s: 0.0,
            calibrated_time_s: 0.0,
            is_stationary: false,
        }
    }

    /// Feed a body-frame `(accel_g, gyro_dps)` sample and step duration `dt_s`.
    ///
    /// Returns the bias-corrected angular velocity `[gx, gy, gz]` in dps.
    pub fn update(&mut self, accel_g: [f32; 3], gyro_dps: [f32; 3], dt_s: f32) -> [f32; 3] {
        let valid_dt = dt_s.is_finite() && dt_s > 0.0;
        let dt = if valid_dt { dt_s.min(0.1) } else { 0.0 };

        if !self.has_prev {
            self.prev_accel_g = accel_g;
            self.prev_gyro_dps = gyro_dps;
            self.has_prev = true;
            return [
                gyro_dps[0] - self.bias_dps[0],
                gyro_dps[1] - self.bias_dps[1],
                gyro_dps[2] - self.bias_dps[2],
            ];
        }

        let accel_norm = vec3_norm(accel_g);
        let accel_delta = vec3_dist(accel_g, self.prev_accel_g);
        let gyro_delta = vec3_dist(gyro_dps, self.prev_gyro_dps);

        let corrected_pre = [
            gyro_dps[0] - self.bias_dps[0],
            gyro_dps[1] - self.bias_dps[1],
            gyro_dps[2] - self.bias_dps[2],
        ];
        let gyro_norm = vec3_norm(corrected_pre);
        let raw_gyro_norm = vec3_norm(gyro_dps);

        self.prev_accel_g = accel_g;
        self.prev_gyro_dps = gyro_dps;

        let quiet_accel = fabsf(accel_norm - 1.0) <= self.config.accel_norm_tol_g
            && accel_delta <= self.config.max_accel_delta_g;
        let quiet_gyro = gyro_delta <= self.config.max_gyro_delta_dps
            && gyro_norm <= self.config.max_gyro_norm_dps
            && raw_gyro_norm <= self.config.max_bias_dps;

        if quiet_accel && quiet_gyro && valid_dt {
            self.stationary_time_s += dt;
            if self.stationary_time_s >= self.config.stationary_hold_s {
                self.is_stationary = true;
                self.calibrated_time_s += dt;

                // Smooth exponential moving average towards the observed stationary rate.
                let tau = if self.config.ema_tau_s > 0.01 {
                    self.config.ema_tau_s
                } else {
                    0.01
                };
                let alpha = dt / (tau + dt);
                let limit = self.config.max_bias_dps;

                for (bias, &rate) in self.bias_dps.iter_mut().zip(gyro_dps.iter()) {
                    let next = *bias + alpha * (rate - *bias);
                    *bias = next.clamp(-limit, limit);
                }
            }
        } else {
            self.stationary_time_s = 0.0;
            self.is_stationary = false;
        }

        [
            gyro_dps[0] - self.bias_dps[0],
            gyro_dps[1] - self.bias_dps[1],
            gyro_dps[2] - self.bias_dps[2],
        ]
    }

    /// Current estimated gyroscope zero-rate bias `[bx, by, bz]` in dps.
    #[inline]
    pub const fn bias_dps(&self) -> [f32; 3] {
        self.bias_dps
    }

    /// Returns `true` when the glasses are currently detected as stationary and bias is adapting.
    #[inline]
    pub const fn is_stationary(&self) -> bool {
        self.is_stationary
    }

    /// Duration of the current continuous stationary interval in seconds.
    #[inline]
    pub const fn stationary_duration_s(&self) -> f32 {
        self.stationary_time_s
    }

    /// Total accumulated stationary adaptation time in seconds since reset.
    #[inline]
    pub const fn calibrated_seconds(&self) -> f32 {
        self.calibrated_time_s
    }

    /// Seed the bias estimate manually (e.g. from stored calibration).
    #[inline]
    pub fn set_bias(&mut self, bias_dps: [f32; 3]) {
        let limit = self.config.max_bias_dps;
        self.bias_dps = [
            bias_dps[0].clamp(-limit, limit),
            bias_dps[1].clamp(-limit, limit),
            bias_dps[2].clamp(-limit, limit),
        ];
    }

    /// Clear estimated bias and stationary history.
    pub fn reset(&mut self) {
        self.bias_dps = [0.0, 0.0, 0.0];
        self.has_prev = false;
        self.stationary_time_s = 0.0;
        self.calibrated_time_s = 0.0;
        self.is_stationary = false;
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

/// Minimal `no_std` ASCII decimal float parser (`[+-]ddd[.ddd]`) for factory mount CSV strings.
fn parse_f32_ascii(s: &str) -> Option<f32> {
    let bytes = s.trim().as_bytes();
    if bytes.is_empty() {
        return None;
    }
    let mut i = 0usize;
    let neg = match bytes[0] {
        b'-' => {
            i = 1;
            true
        }
        b'+' => {
            i = 1;
            false
        }
        _ => false,
    };
    let mut int_part: f32 = 0.0;
    let mut frac_part: f32 = 0.0;
    let mut frac_scale: f32 = 0.1;
    let mut seen_dot = false;
    let mut seen_digit = false;

    while i < bytes.len() {
        let b = bytes[i];
        if b.is_ascii_digit() {
            seen_digit = true;
            let d = (b - b'0') as f32;
            if !seen_dot {
                int_part = int_part * 10.0 + d;
            } else {
                frac_part += d * frac_scale;
                frac_scale *= 0.1;
            }
        } else if b == b'.' && !seen_dot {
            seen_dot = true;
        } else {
            return None;
        }
        i += 1;
    }

    if !seen_digit {
        return None;
    }
    let val = int_part + frac_part;
    Some(if neg { -val } else { val })
}
