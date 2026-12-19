//! Hardware 6-axis IMU drivers (TDK ICM45608 & ST LSM6DSR/LSM6DSO) on BEST1700 I2C,
//! plus a physically consistent `SimulatedMotionSource` fallback / test injector.

use core::f32::consts::PI;
use libm::{cosf, sinf};
use orange_hal::i2c::{BesI2c, I2cBus, I2cError};
use orange_pac::i2c_addr::{IMU_ST_LSM6DSR, IMU_TDK_ICM45608};

// --- TDK ICM45608 registers (7-bit address 0x68) ---
// Bitfields verified against TDK ICM-45608 / ICM-45605 / ICM-456xx datasheet (DS-000595):
// - ACCEL_CONFIG0 (0x1B): [6:4] ACCEL_UI_FS_SEL (1=±16g, 2=±8g, 3=±4g, 4=±2g),
//                         [3:0] ACCEL_ODR       (7=400Hz, 8=200Hz, 9=100Hz, A=50Hz, B=25Hz)
// - GYRO_CONFIG0  (0x1C): [7:4] GYRO_UI_FS_SEL  (1=±2000dps, 2=±1000dps, 3=±500dps, 4=±250dps),
//                         [3:0] GYRO_ODR        (7=400Hz, 8=200Hz, 9=100Hz, A=50Hz, B=25Hz)
// - PWR_MGMT0     (0x10): [3:2] GYRO_MODE (10=LP, 11=LN), [1:0] ACCEL_MODE (10=LP, 11=LN)
const ICM_REG_DATA_START: u8 = 0x00; // 0x00..=0x05 accel LE, 0x06..=0x0B gyro LE
const ICM_REG_PWR_MGMT0: u8 = 0x10;
const ICM_REG_ACCEL_CONFIG0: u8 = 0x1B;
const ICM_REG_GYRO_CONFIG0: u8 = 0x1C;
const ICM_REG_WHO_AM_I: u8 = 0x72;

const ICM_WHO_AM_I_EXPECTED: u8 = 0x81;
const ICM_ACCEL_CFG_4G_200HZ: u8 = 0x38; // FS=3 (±4g) | ODR=8 (200 Hz)
const ICM_GYRO_CFG_1000DPS_200HZ: u8 = 0x28; // FS=2 (±1000 dps) | ODR=8 (200 Hz)
const ICM_PWR_ACCEL_GYRO_LN: u8 = 0x0F; // GYRO=LN (11) | ACCEL=LN (11)

const ICM_ACCEL_LSB_PER_G: f32 = 8_192.0; // ±4g -> 32768 / 4 = 8192 LSB/g
const ICM_GYRO_LSB_PER_DPS: f32 = 32.8; // ±1000 dps -> 32.8 LSB/dps

// --- ST LSM6DSR / LSM6DSO registers (7-bit address 0x6A) ---
// Bitfields verified against ST LSM6DSR / LSM6DSO datasheet (XL_FS_MODE = 0):
// - CTRL1_XL (0x10): [7:4] ODR_XL (0x50 = 208 Hz), [3:2] FS_XL (00=±2g, 01=±16g, 10=±4g, 11=±8g)
// - CTRL2_G  (0x11): [7:4] ODR_G  (0x50 = 208 Hz), [3:2] FS_G  (00=±250, 01=±500, 10=±1000, 11=±2000 dps)
const LSM_REG_WHO_AM_I: u8 = 0x0F;
const LSM_REG_CTRL1_XL: u8 = 0x10;
const LSM_REG_CTRL2_G: u8 = 0x11;
const LSM_REG_CTRL3_C: u8 = 0x12;
const LSM_REG_DATA_START: u8 = 0x22; // 0x22..=0x27 gyro LE, 0x28..=0x2D accel LE

const LSM_CTRL1_XL_208HZ_4G: u8 = 0x58; // 208 Hz (0x50) | ±4g (0x08)
const LSM_CTRL2_G_208HZ_1000DPS: u8 = 0x58; // 208 Hz (0x50) | ±1000 dps (0x08)
const LSM_CTRL3_C_BDU_IF_INC: u8 = 0x44; // BDU | IF_INC

const LSM_GYRO_DPS_PER_LSB: f32 = 0.035; // 35 mdps/LSB at ±1000 dps
const LSM_ACCEL_G_PER_LSB: f32 = 0.000_122; // 0.122 mg/LSB at ±4g

const DEG_TO_RAD: f32 = PI / 180.0;

#[cfg(target_arch = "arm")]
#[inline]
fn driver_now_us() -> u64 {
    orange_hal::time::now_us()
}

#[cfg(not(target_arch = "arm"))]
#[inline]
fn driver_now_us() -> u64 {
    0
}

/// Detected or configured IMU backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImuKind {
    /// TDK ICM45608 at I2C 0x68 (`WHO_AM_I == 0x81`).
    Icm45608,
    /// ST LSM6DSR (`0x6B`) / LSM6DSO (`0x6C`) at I2C 0x6A.
    Lsm6dsr,
    /// Software motion generator / test injector (no hardware IMU required).
    Simulated,
    /// No IMU detected on the probed I2C bus.
    None,
}

impl ImuKind {
    /// Short human-readable label for UART logs and diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            ImuKind::Icm45608 => "ICM45608",
            ImuKind::Lsm6dsr => "LSM6DSR/O",
            ImuKind::Simulated => "SIMULATED",
            ImuKind::None => "NONE",
        }
    }
}

/// A single 6-axis IMU measurement in physical units.
///
/// Body coordinate frame (right-handed, glasses worn normally):
/// - `+X`: right (out the right temple); `+gx` = pitch UP (nodding chin up)
/// - `+Y`: forward (along optical axis); `+gy` = roll right-ear-down (CW)
/// - `+Z`: up (out the top of the head); `+gz` = yaw LEFT (CCW from above)
///
/// At rest level: `accel ≈ (0, 0, +1.0 g)`, `gyro ≈ (0, 0, 0 dps)`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RawImuSample {
    pub ax_g: f32,
    pub ay_g: f32,
    pub az_g: f32,
    pub gx_dps: f32,
    pub gy_dps: f32,
    pub gz_dps: f32,
    pub timestamp_us: u64,
}

impl RawImuSample {
    /// Construct a sample from 3-element acceleration (g) and angular-rate (dps) arrays.
    #[inline]
    pub const fn from_vectors(accel_g: [f32; 3], gyro_dps: [f32; 3], timestamp_us: u64) -> Self {
        Self {
            ax_g: accel_g[0],
            ay_g: accel_g[1],
            az_g: accel_g[2],
            gx_dps: gyro_dps[0],
            gy_dps: gyro_dps[1],
            gz_dps: gyro_dps[2],
            timestamp_us,
        }
    }

    /// Accelerometer vector `[ax_g, ay_g, az_g]` in g.
    #[inline]
    pub const fn accel_vec(&self) -> [f32; 3] {
        [self.ax_g, self.ay_g, self.az_g]
    }

    /// Gyroscope vector `[gx_dps, gy_dps, gz_dps]` in degrees/sec.
    #[inline]
    pub const fn gyro_vec(&self) -> [f32; 3] {
        [self.gx_dps, self.gy_dps, self.gz_dps]
    }
}

/// Built-in synthetic motion scenarios for `SimulatedMotionSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimMotionProfile {
    /// Level and completely still (`a = [0, 0, 1g]`, `g = [0, 0, 0]`).
    Stationary,
    /// Realistic ~2 Hz walking pitch bob + ~1 Hz subtle yaw sway + slight roll cadence.
    WalkingJitter,
    /// Periodic 8 s demo: walking jitter, then a crisp rising Head-Up nod (>20 deg),
    /// hold, and smooth Head-Down return (exercises both stabilization and HeadUpDetector).
    HeadNodDemo,
    /// Deliberate slow ±25 deg left/right head turns plus light walking tremor
    /// (exercises spring-damped lazy-follow recentering).
    HeadTurnSweep,
    /// Returns the manually injected sample configured via `set_manual_*`.
    Manual,
}

/// Deterministic synthetic gesture motion bursts injectable into `SimulatedMotionSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimGestureBurst {
    /// Crisp right-temple fingertip tap (~20 ms lateral `+X` impulse peaking ~1.65 g,
    /// minimal angular velocity `< 10 dps`).
    TempleTap,
    /// Fast alternating horizontal yaw shake (`+180 / -190 / +165 dps` over 500 ms).
    HeadShake,
    /// Deliberate quick downward-then-upward pitch nod (`0 -> -11.5° -> 0°`,
    /// `-90 dps` down then `+90 dps` up over 400 ms).
    HeadNod,
    /// Crisp rising head-up motion (`0 -> +25°`, hold, smooth return over 1.4 s).
    HeadUp,
    /// Crisp falling head-down motion (`0 -> -25°`, hold, smooth return over 1.4 s).
    HeadDown,
}

impl SimGestureBurst {
    /// Total duration of this synthetic motion burst in microseconds.
    #[inline]
    pub const fn duration_us(self) -> u64 {
        match self {
            SimGestureBurst::TempleTap => 25_000,
            SimGestureBurst::HeadShake => 500_000,
            SimGestureBurst::HeadNod => 400_000,
            SimGestureBurst::HeadUp => 1_400_000,
            SimGestureBurst::HeadDown => 1_400_000,
        }
    }
}

/// Deterministic, physically self-consistent 6-axis IMU simulator and test injector.
///
/// Used as a fallback when no AP-side hardware IMU responds on `I2cBus::Bus1`
/// (e.g. in stock Renode `best1700-ap.repl`) or for deterministic unit/bench tests.
#[derive(Debug, Clone, Copy)]
pub struct SimulatedMotionSource {
    profile: SimMotionProfile,
    origin_us: u64,
    gyro_bias_dps: [f32; 3],
    manual_sample: RawImuSample,
    burst: Option<(SimGestureBurst, u64)>,
}

impl SimulatedMotionSource {
    /// Create a new motion generator anchored at `origin_us`.
    pub const fn new(profile: SimMotionProfile, origin_us: u64) -> Self {
        Self {
            profile,
            origin_us,
            gyro_bias_dps: [0.0, 0.0, 0.0],
            manual_sample: RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: 0.0,
                timestamp_us: origin_us,
            },
            burst: None,
        }
    }

    /// Active synthetic motion profile.
    #[inline]
    pub const fn profile(&self) -> SimMotionProfile {
        self.profile
    }

    /// Switch motion profile and reset its phase origin to `origin_us`.
    #[inline]
    pub fn set_profile(&mut self, profile: SimMotionProfile, origin_us: u64) {
        self.profile = profile;
        self.origin_us = origin_us;
    }

    /// Inject a synthetic constant gyroscope bias (dps) to test runtime bias cancellation.
    #[inline]
    pub fn set_injected_gyro_bias(&mut self, bias_dps: [f32; 3]) {
        self.gyro_bias_dps = bias_dps;
    }

    /// Inject a one-shot synthetic gesture burst starting at `start_us`.
    ///
    /// While `timestamp_us` falls inside `[start_us, start_us + burst.duration_us())`,
    /// `sample_at(timestamp_us)` synthesizes the burst motion; outside that window it
    /// returns the normal configured `SimMotionProfile`.
    #[inline]
    pub fn inject_burst(&mut self, burst: SimGestureBurst, start_us: u64) {
        self.burst = Some((burst, start_us));
    }

    /// Inject a synthetic crisp temple tap impulse starting at `start_us`.
    #[inline]
    pub fn inject_temple_tap(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::TempleTap, start_us);
    }

    /// Inject a synthetic fast alternating yaw head shake starting at `start_us`.
    #[inline]
    pub fn inject_head_shake(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadShake, start_us);
    }

    /// Inject a synthetic deliberate down-then-up confirmation nod starting at `start_us`.
    #[inline]
    pub fn inject_head_nod(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadNod, start_us);
    }

    /// Inject a synthetic head-up wake motion (`0 -> +25° -> 0°`) starting at `start_us`.
    #[inline]
    pub fn inject_head_up(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadUp, start_us);
    }

    /// Inject a synthetic head-down wake motion (`0 -> -25° -> 0°`) starting at `start_us`.
    #[inline]
    pub fn inject_head_down(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadDown, start_us);
    }

    /// Clear any pending or active injected gesture burst.
    #[inline]
    pub fn clear_burst(&mut self) {
        self.burst = None;
    }

    /// Currently configured gesture burst, if any.
    #[inline]
    pub const fn active_burst(&self) -> Option<SimGestureBurst> {
        match self.burst {
            Some((b, _)) => Some(b),
            None => None,
        }
    }

    /// Switch to `SimMotionProfile::Manual` and set an exact raw sample.
    #[inline]
    pub fn set_manual_sample(&mut self, sample: RawImuSample) {
        self.profile = SimMotionProfile::Manual;
        self.manual_sample = sample;
    }

    /// Switch to `SimMotionProfile::Manual` and synthesize a gravity-consistent sample
    /// for the specified head orientation and angular rates.
    pub fn set_manual_pose(
        &mut self,
        pitch_deg: f32,
        roll_deg: f32,
        gyro_dps: [f32; 3],
        timestamp_us: u64,
    ) {
        let accel = gravity_body_from_pitch_roll(pitch_deg, roll_deg);
        self.profile = SimMotionProfile::Manual;
        self.manual_sample = RawImuSample::from_vectors(accel, gyro_dps, timestamp_us);
    }

    /// Sample the motion source at the current hardware timestamp (`orange_hal::time::now_us()`).
    #[inline]
    pub fn read_now(&self) -> RawImuSample {
        self.sample_at(driver_now_us())
    }

    /// Evaluate the motion source deterministically at an arbitrary timestamp in microseconds.
    pub fn sample_at(&self, timestamp_us: u64) -> RawImuSample {
        if let Some((burst, start_us)) = self.burst
            && timestamp_us >= start_us
        {
            let rel_us = timestamp_us - start_us;
            if rel_us < burst.duration_us() {
                return self.sample_burst(burst, rel_us, timestamp_us);
            }
        }

        self.sample_profile_at(timestamp_us)
    }

    fn sample_burst(&self, burst: SimGestureBurst, rel_us: u64, timestamp_us: u64) -> RawImuSample {
        let t = rel_us as f32 * 1e-6;
        match burst {
            SimGestureBurst::TempleTap => {
                // Crisp ~20 ms fingertip impulse on right temple (+X) superimposed on current pose.
                let mut base = self.sample_profile_at(timestamp_us);
                if t <= 0.020 {
                    let env = sinf(PI * (t / 0.020));
                    base.ax_g += 1.65 * env;
                    base.ay_g += 0.25 * env;
                    base.az_g += 0.15 * env;
                    // Tiny mechanical ring (< 6 dps) far below the 40 dps stillness gate.
                    base.gz_dps += 4.5 * env;
                }
                base
            }

            SimGestureBurst::HeadShake => {
                // 3-lobe alternating yaw shake: +180 dps (0..160ms), -190 dps (160..340ms),
                // +165 dps (340..500ms). Pure yaw around vertical Z keeps gravity at [0, 0, 1g].
                let wz = if t < 0.16 {
                    180.0 * sinf(PI * (t / 0.16))
                } else if t < 0.34 {
                    -190.0 * sinf(PI * ((t - 0.16) / 0.18))
                } else {
                    165.0 * sinf(PI * ((t - 0.34) / 0.16))
                };
                let accel = gravity_body_from_pitch_roll(0.0, 0.0);
                RawImuSample {
                    ax_g: accel[0],
                    ay_g: accel[1],
                    az_g: accel[2],
                    gx_dps: self.gyro_bias_dps[0],
                    gy_dps: self.gyro_bias_dps[1],
                    gz_dps: wz + self.gyro_bias_dps[2],
                    timestamp_us,
                }
            }

            SimGestureBurst::HeadNod => {
                // Quick deliberate pitch down-then-up nod: 0 -> -11.5° (0..200ms) -> 0° (200..400ms).
                // Peak rates: -90.3 dps down at t=100ms, +90.3 dps up at t=300ms.
                let amp = -11.5_f32;
                let (pitch, wx) = if t < 0.20 {
                    let u = t / 0.20;
                    let p = amp * 0.5 * (1.0 - cosf(PI * u));
                    let w = amp * 0.5 * (PI / 0.20) * sinf(PI * u);
                    (p, w)
                } else {
                    let u = (t - 0.20) / 0.20;
                    let p = amp * 0.5 * (1.0 + cosf(PI * u));
                    let w = -amp * 0.5 * (PI / 0.20) * sinf(PI * u);
                    (p, w)
                };
                let accel = gravity_body_from_pitch_roll(pitch, 0.0);
                RawImuSample {
                    ax_g: accel[0],
                    ay_g: accel[1],
                    az_g: accel[2],
                    gx_dps: wx + self.gyro_bias_dps[0],
                    gy_dps: self.gyro_bias_dps[1],
                    gz_dps: self.gyro_bias_dps[2],
                    timestamp_us,
                }
            }

            SimGestureBurst::HeadUp | SimGestureBurst::HeadDown => {
                // Crisp 0 -> ±25° wake gesture (0..450ms), hold (450..900ms), return (900..1400ms).
                let amp = if burst == SimGestureBurst::HeadUp {
                    25.0_f32
                } else {
                    -25.0_f32
                };
                let (pitch, wx) = if t < 0.45 {
                    let u = t / 0.45;
                    let p = amp * 0.5 * (1.0 - cosf(PI * u));
                    let w = amp * 0.5 * (PI / 0.45) * sinf(PI * u);
                    (p, w)
                } else if t < 0.90 {
                    (amp, 0.0)
                } else {
                    let u = (t - 0.90) / 0.50;
                    let p = amp * 0.5 * (1.0 + cosf(PI * u));
                    let w = -amp * 0.5 * (PI / 0.50) * sinf(PI * u);
                    (p, w)
                };
                let accel = gravity_body_from_pitch_roll(pitch, 0.0);
                RawImuSample {
                    ax_g: accel[0],
                    ay_g: accel[1],
                    az_g: accel[2],
                    gx_dps: wx + self.gyro_bias_dps[0],
                    gy_dps: self.gyro_bias_dps[1],
                    gz_dps: self.gyro_bias_dps[2],
                    timestamp_us,
                }
            }
        }
    }

    fn sample_profile_at(&self, timestamp_us: u64) -> RawImuSample {
        if self.profile == SimMotionProfile::Manual {
            let mut s = self.manual_sample;
            s.timestamp_us = timestamp_us;
            s.gx_dps += self.gyro_bias_dps[0];
            s.gy_dps += self.gyro_bias_dps[1];
            s.gz_dps += self.gyro_bias_dps[2];
            return s;
        }

        let (pitch_deg, roll_deg, wx_dps, wy_dps, wz_dps) = match self.profile {
            SimMotionProfile::Stationary => (0.0, 0.0, 0.0, 0.0, 0.0),

            SimMotionProfile::WalkingJitter => {
                // Exact 2.0 s periodic loop (4×2.0 Hz, 2×1.0 Hz, 9×4.5 Hz) to prevent f32 phase drift.
                let t_loop = (timestamp_us.saturating_sub(self.origin_us) % 2_000_000) as f32 * 1e-6;
                let w_step = 2.0 * PI * 2.0;
                let w_sway = 2.0 * PI * 1.0;
                let w_tremor = 2.0 * PI * 4.5;

                let pitch = 0.9 * sinf(w_step * t_loop) + 0.18 * sinf(w_tremor * t_loop);
                let wx = 0.9 * w_step * cosf(w_step * t_loop)
                    + 0.18 * w_tremor * cosf(w_tremor * t_loop);

                let roll = 0.4 * sinf(w_step * t_loop + 0.6);
                let wy = 0.4 * w_step * cosf(w_step * t_loop + 0.6);

                let wz = 0.8 * w_sway * cosf(w_sway * t_loop)
                    + 0.15 * w_tremor * cosf(w_tremor * t_loop + 1.1);
                (pitch, roll, wx, wy, wz)
            }

            SimMotionProfile::HeadNodDemo => {
                // 8-second repeating choreography (exact u64 modulo avoids f32 drift):
                //   0.0..3.0 s: walking jitter
                //   3.0..3.6 s: crisp raised-cosine head-up nod (0 -> +26 deg)
                //   3.6..5.0 s: hold at +26 deg with subtle micro-sway
                //   5.0..5.6 s: crisp raised-cosine head-down return (+26 -> 0 deg)
                //   5.6..8.0 s: walking jitter
                let cycle = (timestamp_us.saturating_sub(self.origin_us) % 8_000_000) as f32 * 1e-6;
                let w_step = 2.0 * PI * 2.0;
                let w_sway = 2.0 * PI * 1.0;

                if !(3.0..5.6).contains(&cycle) {
                    let pitch = 0.85 * sinf(w_step * cycle);
                    let wx = 0.85 * w_step * cosf(w_step * cycle);
                    let roll = 0.35 * sinf(w_step * cycle + 0.5);
                    let wy = 0.35 * w_step * cosf(w_step * cycle + 0.5);
                    let wz = 0.75 * w_sway * cosf(w_sway * cycle);
                    (pitch, roll, wx, wy, wz)
                } else if cycle < 3.6 {
                    let u = (cycle - 3.0) / 0.6;
                    let amp = 26.0;
                    let pitch = amp * 0.5 * (1.0 - cosf(PI * u));
                    let wx = amp * 0.5 * (PI / 0.6) * sinf(PI * u);
                    (pitch, 0.5 * sinf(PI * u), wx, 0.5 * (PI / 0.6) * cosf(PI * u), 0.5)
                } else if cycle < 5.0 {
                    let hold_t = cycle - 3.6;
                    let w_hold = 2.0 * PI * 0.8;
                    let pitch = 26.0 + 0.3 * sinf(w_hold * hold_t);
                    let wx = 0.3 * w_hold * cosf(w_hold * hold_t);
                    (pitch, 0.0, wx, 0.0, 0.4 * cosf(w_hold * hold_t))
                } else {
                    let u = (cycle - 5.0) / 0.6;
                    let amp = 26.0;
                    let pitch = amp * 0.5 * (1.0 + cosf(PI * u));
                    let wx = -amp * 0.5 * (PI / 0.6) * sinf(PI * u);
                    (pitch, 0.0, wx, 0.0, -0.4)
                }
            }

            SimMotionProfile::HeadTurnSweep => {
                // Exact 20.0 s periodic loop: 0.15 Hz (3 cycles) ±25 deg intentional yaw sweep
                // + 2.1 Hz (42 cycles) micro-jitter.
                let t_loop =
                    (timestamp_us.saturating_sub(self.origin_us) % 20_000_000) as f32 * 1e-6;
                let w_turn = 2.0 * PI * 0.15;
                let w_jit = 2.0 * PI * 2.1;
                let pitch = 0.6 * sinf(w_jit * t_loop);
                let wx = 0.6 * w_jit * cosf(w_jit * t_loop);
                let roll = 0.3 * sinf(w_jit * t_loop + 0.4);
                let wy = 0.3 * w_jit * cosf(w_jit * t_loop + 0.4);
                let wz = 25.0 * w_turn * cosf(w_turn * t_loop) + 0.5 * w_jit * cosf(w_jit * t_loop);
                (pitch, roll, wx, wy, wz)
            }

            SimMotionProfile::Manual => unreachable!(),
        };

        let accel = gravity_body_from_pitch_roll(pitch_deg, roll_deg);
        RawImuSample {
            ax_g: accel[0],
            ay_g: accel[1],
            az_g: accel[2],
            gx_dps: wx_dps + self.gyro_bias_dps[0],
            gy_dps: wy_dps + self.gyro_bias_dps[1],
            gz_dps: wz_dps + self.gyro_bias_dps[2],
            timestamp_us,
        }
    }
}

/// Compute body-frame specific force (gravity vector in g) for a given pitch & roll (deg).
#[inline]
pub(crate) fn gravity_body_from_pitch_roll(pitch_deg: f32, roll_deg: f32) -> [f32; 3] {
    let p = pitch_deg * DEG_TO_RAD;
    let r = roll_deg * DEG_TO_RAD;
    let sp = sinf(p);
    let cp = cosf(p);
    let sr = sinf(r);
    let cr = cosf(r);
    [-sr * cp, sp, cr * cp]
}

/// Unified 6-axis IMU driver supporting TDK ICM45608 (`0x68`), ST LSM6DSR/LSM6DSO (`0x6A`),
/// and an optional `SimulatedMotionSource` fallback / injector.
pub struct ImuDriver {
    i2c: Option<BesI2c>,
    kind: ImuKind,
    who_am_i: u8,
    sim: SimulatedMotionSource,
}

impl ImuDriver {
    /// Probe `bus` (typically `I2cBus::Bus1`) for ICM45608 (`0x68`) and LSM6DSR/O (`0x6A`),
    /// initializing the first matching hardware sensor.
    ///
    /// If neither chip ACKs with a valid `WHO_AM_I`, returns a driver with `ImuKind::None`.
    /// Call `enable_simulated(...)` or use `probe_or_simulated(...)` to engage the fallback.
    pub fn probe_and_init(bus: I2cBus) -> Self {
        let i2c = BesI2c::new(bus);
        let sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, driver_now_us());

        // 1. Probe TDK ICM45608 at 0x68 (WHO_AM_I reg 0x72 == 0x81)
        if let Ok(id) = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_WHO_AM_I)
            && id == ICM_WHO_AM_I_EXPECTED
        {
            let ok = i2c
                .write_reg(
                    IMU_TDK_ICM45608,
                    ICM_REG_ACCEL_CONFIG0,
                    ICM_ACCEL_CFG_4G_200HZ,
                )
                .and_then(|()| {
                    i2c.write_reg(
                        IMU_TDK_ICM45608,
                        ICM_REG_GYRO_CONFIG0,
                        ICM_GYRO_CFG_1000DPS_200HZ,
                    )
                })
                .and_then(|()| {
                    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_PWR_MGMT0, ICM_PWR_ACCEL_GYRO_LN)
                })
                .is_ok();

            if ok {
                return Self {
                    i2c: Some(i2c),
                    kind: ImuKind::Icm45608,
                    who_am_i: id,
                    sim,
                };
            }
        }

        // 2. Probe ST LSM6DSR (0x6B) / LSM6DSO (0x6C) at 0x6A (WHO_AM_I reg 0x0F)
        if let Ok(id) = i2c.read_reg(IMU_ST_LSM6DSR, LSM_REG_WHO_AM_I)
            && id != 0x00
            && id != 0xFF
        {
            let ok = i2c
                .write_reg(IMU_ST_LSM6DSR, LSM_REG_CTRL3_C, LSM_CTRL3_C_BDU_IF_INC)
                .and_then(|()| {
                    i2c.write_reg(IMU_ST_LSM6DSR, LSM_REG_CTRL1_XL, LSM_CTRL1_XL_208HZ_4G)
                })
                .and_then(|()| {
                    i2c.write_reg(
                        IMU_ST_LSM6DSR,
                        LSM_REG_CTRL2_G,
                        LSM_CTRL2_G_208HZ_1000DPS,
                    )
                })
                .is_ok();

            if ok {
                return Self {
                    i2c: Some(i2c),
                    kind: ImuKind::Lsm6dsr,
                    who_am_i: id,
                    sim,
                };
            }
        }

        Self {
            i2c: Some(i2c),
            kind: ImuKind::None,
            who_am_i: 0,
            sim,
        }
    }

    /// Probe hardware on `bus`, falling back automatically to `ImuKind::Simulated`
    /// with `fallback_profile` when no hardware IMU is attached (such as in stock Renode).
    pub fn probe_or_simulated(bus: I2cBus, fallback_profile: SimMotionProfile) -> Self {
        let mut drv = Self::probe_and_init(bus);
        if drv.kind == ImuKind::None {
            drv.enable_simulated(fallback_profile);
        }
        drv
    }

    /// Create a purely simulated `ImuDriver` without touching I2C hardware.
    pub fn new_simulated(profile: SimMotionProfile) -> Self {
        Self {
            i2c: None,
            kind: ImuKind::Simulated,
            who_am_i: 0,
            sim: SimulatedMotionSource::new(profile, driver_now_us()),
        }
    }

    /// Switch this driver into `ImuKind::Simulated` mode with the requested motion profile.
    pub fn enable_simulated(&mut self, profile: SimMotionProfile) {
        self.kind = ImuKind::Simulated;
        self.sim.set_profile(profile, driver_now_us());
    }

    /// Active IMU backend type.
    #[inline]
    pub const fn kind(&self) -> ImuKind {
        self.kind
    }

    /// Raw `WHO_AM_I` register value read during probe (`0` if simulated or absent).
    #[inline]
    pub const fn who_am_i(&self) -> u8 {
        self.who_am_i
    }

    /// Shared reference to the built-in `SimulatedMotionSource`.
    #[inline]
    pub const fn simulated(&self) -> &SimulatedMotionSource {
        &self.sim
    }

    /// Mutable reference to the built-in `SimulatedMotionSource` (for runtime profile changes
    /// or manual sample injection).
    #[inline]
    pub fn simulated_mut(&mut self) -> &mut SimulatedMotionSource {
        &mut self.sim
    }

    /// Read a 6-axis sample from the active IMU (or `SimulatedMotionSource`).
    ///
    /// Returns `Err(I2cError::Nack)` if `kind() == ImuKind::None`.
    pub fn read_sample(&self) -> Result<RawImuSample, I2cError> {
        match self.kind {
            ImuKind::Icm45608 => self.read_icm45608(),
            ImuKind::Lsm6dsr => self.read_lsm6dsr(),
            ImuKind::Simulated => Ok(self.sim.read_now()),
            ImuKind::None => Err(I2cError::Nack),
        }
    }

    fn read_icm45608(&self) -> Result<RawImuSample, I2cError> {
        let i2c = self.i2c.as_ref().ok_or(I2cError::InvalidBus)?;
        let mut buf = [0u8; 12];
        i2c.write_read(IMU_TDK_ICM45608, &[ICM_REG_DATA_START], &mut buf)?;
        let ts = driver_now_us();

        let ax = i16::from_le_bytes([buf[0], buf[1]]) as f32 / ICM_ACCEL_LSB_PER_G;
        let ay = i16::from_le_bytes([buf[2], buf[3]]) as f32 / ICM_ACCEL_LSB_PER_G;
        let az = i16::from_le_bytes([buf[4], buf[5]]) as f32 / ICM_ACCEL_LSB_PER_G;
        let gx = i16::from_le_bytes([buf[6], buf[7]]) as f32 / ICM_GYRO_LSB_PER_DPS;
        let gy = i16::from_le_bytes([buf[8], buf[9]]) as f32 / ICM_GYRO_LSB_PER_DPS;
        let gz = i16::from_le_bytes([buf[10], buf[11]]) as f32 / ICM_GYRO_LSB_PER_DPS;

        Ok(RawImuSample {
            ax_g: ax,
            ay_g: ay,
            az_g: az,
            gx_dps: gx,
            gy_dps: gy,
            gz_dps: gz,
            timestamp_us: ts,
        })
    }

    fn read_lsm6dsr(&self) -> Result<RawImuSample, I2cError> {
        let i2c = self.i2c.as_ref().ok_or(I2cError::InvalidBus)?;
        let mut buf = [0u8; 12];
        i2c.write_read(IMU_ST_LSM6DSR, &[LSM_REG_DATA_START], &mut buf)?;
        let ts = driver_now_us();

        let gx = i16::from_le_bytes([buf[0], buf[1]]) as f32 * LSM_GYRO_DPS_PER_LSB;
        let gy = i16::from_le_bytes([buf[2], buf[3]]) as f32 * LSM_GYRO_DPS_PER_LSB;
        let gz = i16::from_le_bytes([buf[4], buf[5]]) as f32 * LSM_GYRO_DPS_PER_LSB;
        let ax = i16::from_le_bytes([buf[6], buf[7]]) as f32 * LSM_ACCEL_G_PER_LSB;
        let ay = i16::from_le_bytes([buf[8], buf[9]]) as f32 * LSM_ACCEL_G_PER_LSB;
        let az = i16::from_le_bytes([buf[10], buf[11]]) as f32 * LSM_ACCEL_G_PER_LSB;

        Ok(RawImuSample {
            ax_g: ax,
            ay_g: ay,
            az_g: az,
            gx_dps: gx,
            gy_dps: gy,
            gz_dps: gz,
            timestamp_us: ts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn imu_register_encodings_match_4g_200hz_datasheets() {
        // ICM45608: ACCEL_CONFIG0 [6:4]=3 (±4g), [3:0]=8 (200 Hz) => 0x38, 8192 LSB/g
        assert_eq!(ICM_ACCEL_CFG_4G_200HZ, 0x38);
        assert_eq!(ICM_ACCEL_CFG_4G_200HZ >> 4, 0x03);
        assert_eq!(ICM_ACCEL_CFG_4G_200HZ & 0x0F, 0x08);
        assert!((ICM_ACCEL_LSB_PER_G - 8192.0).abs() < 1e-3);

        // ICM45608: GYRO_CONFIG0 [7:4]=2 (±1000 dps), [3:0]=8 (200 Hz) => 0x28
        assert_eq!(ICM_GYRO_CFG_1000DPS_200HZ, 0x28);
        assert_eq!(ICM_GYRO_CFG_1000DPS_200HZ >> 4, 0x02);
        assert_eq!(ICM_GYRO_CFG_1000DPS_200HZ & 0x0F, 0x08);
        assert_eq!(ICM_PWR_ACCEL_GYRO_LN, 0x0F);

        // ST LSM6DSR/O: CTRL1_XL = 208 Hz (0x50) | ±4g (0x08) => 0x58, 0.122 mg/LSB
        assert_eq!(LSM_CTRL1_XL_208HZ_4G, 0x58);
        assert!((LSM_ACCEL_G_PER_LSB - 0.000_122).abs() < 1e-7);

        // ST LSM6DSR/O: CTRL2_G = 208 Hz (0x50) | ±1000 dps (0x08) => 0x58, 35 mdps/LSB
        assert_eq!(LSM_CTRL2_G_208HZ_1000DPS, 0x58);
        assert!((LSM_GYRO_DPS_PER_LSB - 0.035).abs() < 1e-6);
    }
}
