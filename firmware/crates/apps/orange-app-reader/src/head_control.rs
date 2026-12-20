//! Hands-free head-tilt controller ([`ReaderHeadControl`]) synced 1:1 with
//! `orange_imu::gestures::ReaderHeadControl` (`crates/orange-imu/src/gestures.rs`).
//!
//! # Why Mirrored Instead of Depending on `orange-imu`
//! `orange-imu` depends on `orange-pac` and `orange-hal` (which enable embedded
//! `cortex-m` / `critical-section` targets), whereas `orange-app-reader` must stay
//! pure platform-agnostic `no_std` so `orange-desktop-sim` can compile on host targets
//! without `critical-section` feature unification conflicts.
//!
//! Every default threshold, deadzone, plateau, and nonlinear curve below is kept in
//! strict 1:1 parity with `crates/orange-imu/src/gestures.rs` (`ReaderControlConfig`
//! and `ReaderHeadControl`):
//! - Pitch deadzone: `[-6.0°, +3.0°]` -> `0.0`
//! - Pitch downward full scroll: `-20.0°` -> `+1.0` (`u^2` convex curve)
//! - Pitch upward full rewind: `+15.0°` -> `-0.55` (`-0.55 * u^2` convex curve)
//! - Roll deadzone: `[-4.0°, +4.0°]` -> `1.0x`
//! - Roll right full acceleration: `+20.0°` -> `2.6x` (`smoothstep`)
//! - Roll left deceleration to pause: `-14.0°` -> `0.0x` (`1.0 - smoothstep`)
//! - Roll left pause plateau: `[-17.0°, -14.0°]` -> `0.0x`
//! - Roll left reverse full: `-24.0°` -> `-0.35x` (`-0.35 * smoothstep`)

use libm::fabsf;

/// Configuration for [`ReaderHeadControl`] (1:1 mirror of `orange_imu::gestures::ReaderControlConfig`).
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
        Self::DEFAULT
    }
}

impl ReaderControlConfig {
    /// Canonical default configuration matching `orange_imu::gestures::ReaderControlConfig::default()`.
    pub const DEFAULT: Self = Self {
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
    };
}

/// Hands-free head-tilt controller for 《阅读》 (1:1 mirror of `orange_imu::gestures::ReaderHeadControl`).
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
    /// Create a new [`ReaderHeadControl`] with default ergonomic curves and `0.0°` neutral pitch.
    pub const fn new() -> Self {
        Self::with_config(ReaderControlConfig::DEFAULT)
    }

    /// Create a new [`ReaderHeadControl`] with custom configuration.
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
    pub const fn relative_pitch_deg(&self, pitch_deg: f32) -> f32 {
        pitch_deg - self.zero_pitch_deg
    }

    /// Compute normalized pitch scroll velocity in `[-max_up_velocity, +max_down_velocity]`.
    ///
    /// - Returns `0.0` strictly inside `[-6.0°, +3.0°]` around neutral pitch.
    /// - Returns positive (`> 0.0`) smooth convex quadratic down-scroll velocity when pitching down.
    /// - Returns negative (`< 0.0`) gentler smooth convex back-scroll velocity when pitching up.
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
            return self.config.max_down_velocity * (u * u);
        }

        let span = (self.config.pitch_up_full_deg - self.config.pitch_up_deadzone_deg).max(0.5);
        let u = ((rel - self.config.pitch_up_deadzone_deg) / span).clamp(0.0, 1.0);
        -self.config.max_up_velocity * (u * u)
    }

    /// Compute auto-scroll speed multiplier from head roll (`+` right-ear-down, `-` left-ear-down).
    ///
    /// - Returns `1.0` strictly inside `[-4.0°, +4.0°]`.
    /// - Tilting right (`> +4.0°` up to `+20.0°`): smooth acceleration `1.0x -> 2.6x`.
    /// - Tilting left (`-14.0° .. -4.0°`): smooth deceleration `1.0x -> 0.0x`.
    /// - Pause plateau (`-17.0° .. -14.0°`): exact `0.0x` pause.
    /// - Past `-17.0°` down to `-24.0°`: smooth gentle reverse `0.0x -> -0.35x`.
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
            return 1.0 + (self.config.max_roll_multiplier - 1.0) * smoothstep01(u);
        }

        if roll_deg >= self.config.roll_left_pause_deg {
            let span = (-dz - self.config.roll_left_pause_deg).max(0.5);
            let u = ((-dz - roll_deg) / span).clamp(0.0, 1.0);
            return 1.0 - smoothstep01(u);
        }

        if roll_deg >= self.config.roll_left_reverse_start_deg {
            return 0.0;
        }

        let span = (self.config.roll_left_reverse_start_deg
            - self.config.roll_left_reverse_full_deg)
            .max(0.5);
        let u = ((self.config.roll_left_reverse_start_deg - roll_deg) / span).clamp(0.0, 1.0);
        -self.config.max_reverse_multiplier * smoothstep01(u)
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
fn smoothstep01(u: f32) -> f32 {
    let x = u.clamp(0.0, 1.0);
    x * x * (3.0 - 2.0 * x)
}
