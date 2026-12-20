//! Damped harmonic spring physics ([`SpringPreset`], [`Spring1D`], [`Spring2D`]).
//!
//! Uses semi-implicit (symplectic) Euler integration with frame-time clamping
//! (`dt <= 0.05 s`) and automatic sub-stepping whenever `dt > 0.016 s` or when
//! custom stiffness/damping parameters require finer steps for numerical stability.

/// Pre-tuned spring physics profiles for RayNeoOrange OS UI interactions.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub enum SpringPreset {
    /// Crisp, responsive UI motion (`k = 280`, `c = 26`, zeta ≈ 0.78).
    #[default]
    Snappy,
    /// Soft, calm transition (`k = 150`, `c = 20`, zeta ≈ 0.82).
    Gentle,
    /// Expressive, playful bounce (`k = 240`, `c = 16`, zeta ≈ 0.52).
    Bouncy,
    /// Critically damped zero-overshoot settle (`k = 200`, `c = 28.3`, zeta ≈ 1.00).
    Critical,
    /// Slow, ambient motion (`k = 90`, `c = 17`, zeta ≈ 0.90).
    Slow,
    /// Caller-supplied spring stiffness (`k`) and damping (`c`).
    Custom { stiffness: f32, damping: f32 },
}

impl SpringPreset {
    /// Return `(stiffness, damping)` for this preset.
    #[inline]
    pub const fn params(self) -> (f32, f32) {
        match self {
            SpringPreset::Snappy => (280.0, 26.0),
            SpringPreset::Gentle => (150.0, 20.0),
            SpringPreset::Bouncy => (240.0, 16.0),
            SpringPreset::Critical => (200.0, 28.3),
            SpringPreset::Slow => (90.0, 17.0),
            SpringPreset::Custom { stiffness, damping } => (stiffness, damping),
        }
    }

    /// Return stiffness `k` for this preset.
    #[inline]
    pub const fn stiffness(self) -> f32 {
        self.params().0
    }

    /// Return damping `c` for this preset.
    #[inline]
    pub const fn damping(self) -> f32 {
        self.params().1
    }

    /// Construct a critically damped [`SpringPreset::Custom`] for any positive `stiffness`
    /// (`damping = 2 * sqrt(stiffness)`).
    #[inline]
    pub fn critical_for(stiffness: f32) -> Self {
        let k = if stiffness.is_finite() && stiffness > 0.0 {
            stiffness
        } else {
            0.0
        };
        SpringPreset::Custom {
            stiffness: k,
            damping: 2.0 * libm::sqrtf(k),
        }
    }
}

/// 1D unit-mass damped harmonic oscillator spring.
///
/// Integrates `a = -k * (x - target) - c * v` with semi-implicit Euler and
/// automatic sub-stepping to guarantee stability across variable frame rates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Spring1D {
    value: f32,
    velocity: f32,
    target: f32,
    stiffness: f32,
    damping: f32,
}

impl Default for Spring1D {
    #[inline]
    fn default() -> Self {
        Self::new(0.0, SpringPreset::Snappy)
    }
}

impl Spring1D {
    /// Maximum accepted delta-time per [`Self::step`] call (`50 ms` = 20 Hz floor).
    /// Larger spikes (e.g., wake from deep sleep) are clamped to prevent energy injection.
    pub const MAX_DT: f32 = 0.05;

    /// Maximum substep interval (`16 ms` ≈ 62.5 Hz). Any `dt > MAX_SUBSTEP_DT` is
    /// evenly subdivided into multiple substeps.
    pub const MAX_SUBSTEP_DT: f32 = 0.016;

    /// Recommended default settling tolerance for [`Self::is_settled`].
    pub const DEFAULT_EPS: f32 = 1e-3;

    /// Internal denormal snap threshold to prevent subnormal float stalls on Cortex-M55.
    const DENORMAL_SNAP_EPS: f32 = 1e-6;

    /// Maximum stability substeps per frame for extreme custom spring parameters.
    const MAX_SUBSTEPS: u32 = 64;

    /// Create a new spring already resting at `initial` (`value == target == initial`, `velocity == 0`).
    #[inline]
    pub const fn new(initial: f32, preset: SpringPreset) -> Self {
        let (stiffness, damping) = preset.params();
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness,
            damping,
        }
    }

    /// Create a new spring starting at `initial` and moving toward `target`.
    #[inline]
    pub const fn with_target(initial: f32, target: f32, preset: SpringPreset) -> Self {
        let (stiffness, damping) = preset.params();
        Self {
            value: initial,
            velocity: 0.0,
            target,
            stiffness,
            damping,
        }
    }

    /// Create a new spring resting at `initial` with explicit `stiffness` and `damping`.
    #[inline]
    pub const fn from_params(initial: f32, stiffness: f32, damping: f32) -> Self {
        Self {
            value: initial,
            velocity: 0.0,
            target: initial,
            stiffness,
            damping,
        }
    }

    /// Update the spring target position while preserving current value and velocity.
    ///
    /// Non-finite targets are ignored to protect simulation state.
    #[inline]
    pub fn set_target(&mut self, target: f32) {
        if target.is_finite() {
            self.target = target;
        }
    }

    /// Update spring stiffness and damping from a [`SpringPreset`] without disturbing motion.
    #[inline]
    pub fn set_preset(&mut self, preset: SpringPreset) {
        let (k, c) = preset.params();
        self.set_params(k, c);
    }

    /// Update explicit stiffness and damping parameters.
    #[inline]
    pub fn set_params(&mut self, stiffness: f32, damping: f32) {
        if stiffness.is_finite() && stiffness >= 0.0 {
            self.stiffness = stiffness;
        }
        if damping.is_finite() && damping >= 0.0 {
            self.damping = damping;
        }
    }

    /// Immediately snap the spring to `value`, setting `target = value` and `velocity = 0.0`.
    ///
    /// Non-finite values are ignored.
    #[inline]
    pub fn snap(&mut self, value: f32) {
        if value.is_finite() {
            self.value = value;
            self.target = value;
            self.velocity = 0.0;
        }
    }

    /// Inject an instantaneous velocity impulse `dv` (units per second).
    ///
    /// Non-finite impulses are ignored.
    #[inline]
    pub fn impulse(&mut self, dv: f32) {
        if dv.is_finite() {
            self.velocity += dv;
        }
    }

    /// Current simulated position value.
    #[inline]
    pub const fn value(&self) -> f32 {
        self.value
    }

    /// Current simulated velocity (units per second).
    #[inline]
    pub const fn velocity(&self) -> f32 {
        self.velocity
    }

    /// Current target equilibrium value.
    #[inline]
    pub const fn target(&self) -> f32 {
        self.target
    }

    /// Current spring stiffness `k`.
    #[inline]
    pub const fn stiffness(&self) -> f32 {
        self.stiffness
    }

    /// Current spring damping `c`.
    #[inline]
    pub const fn damping(&self) -> f32 {
        self.damping
    }

    /// Returns `true` when BOTH displacement `|value - target| <= eps`
    /// and velocity `|velocity| <= eps`.
    #[inline]
    pub fn is_settled(&self, eps: f32) -> bool {
        let tol = if eps.is_finite() && eps >= 0.0 {
            eps
        } else {
            0.0
        };
        libm::fabsf(self.value - self.target) <= tol && libm::fabsf(self.velocity) <= tol
    }

    /// Advance the spring simulation by `dt` seconds and return the updated value.
    ///
    /// - Non-finite or non-positive `dt` is a no-op.
    /// - `dt` is clamped to `<= 0.05` s.
    /// - Sub-steps automatically when `dt > 0.016` s (or when custom parameters demand
    ///   smaller steps for semi-implicit Euler stability).
    pub fn step(&mut self, dt: f32) -> f32 {
        if !self.value.is_finite() || !self.velocity.is_finite() || !self.target.is_finite() {
            let safe = if self.target.is_finite() {
                self.target
            } else {
                0.0
            };
            self.value = safe;
            self.target = safe;
            self.velocity = 0.0;
            return self.value;
        }

        if !dt.is_finite() || dt <= 0.0 {
            return self.value;
        }

        // Fast path: already resting exactly at target.
        if self.value == self.target && self.velocity == 0.0 {
            return self.value;
        }

        let k = if self.stiffness.is_finite() && self.stiffness > 0.0 {
            self.stiffness
        } else {
            0.0
        };
        let c = if self.damping.is_finite() && self.damping > 0.0 {
            self.damping
        } else {
            0.0
        };

        let dt_clamped = if dt > Self::MAX_DT { Self::MAX_DT } else { dt };

        // Base substep count for dt > 0.016s.
        let mut steps: u32 = if dt_clamped > Self::MAX_SUBSTEP_DT {
            libm::ceilf(dt_clamped / Self::MAX_SUBSTEP_DT) as u32
        } else {
            1
        };
        if steps < 1 {
            steps = 1;
        }

        // Adaptive stability guard for extreme custom parameters: keep c*h <= 0.8 and k*h^2 <= 0.5.
        let mut h = dt_clamped / (steps as f32);
        if c * h > 0.8 || k * h * h > 0.5 {
            let steps_c = libm::ceilf((dt_clamped * c) / 0.8) as u32;
            let steps_k = libm::ceilf(dt_clamped * libm::sqrtf(k / 0.5)) as u32;
            let needed = if steps_c > steps_k { steps_c } else { steps_k };
            if needed > steps {
                steps = if needed > Self::MAX_SUBSTEPS {
                    Self::MAX_SUBSTEPS
                } else {
                    needed
                };
                h = dt_clamped / (steps as f32);
            }
        }

        // Semi-implicit (symplectic) Euler integration.
        for _ in 0..steps {
            let displacement = self.value - self.target;
            let accel = -k * displacement - c * self.velocity;
            self.velocity += accel * h;
            self.value += self.velocity * h;
        }

        // Recover gracefully if absurd user parameters overflowed float range.
        if !self.value.is_finite() || !self.velocity.is_finite() {
            self.value = self.target;
            self.velocity = 0.0;
            return self.value;
        }

        // Snap out of subnormal tail near equilibrium.
        if libm::fabsf(self.value - self.target) <= Self::DENORMAL_SNAP_EPS
            && libm::fabsf(self.velocity) <= Self::DENORMAL_SNAP_EPS
        {
            self.value = self.target;
            self.velocity = 0.0;
        }

        self.value
    }
}

/// 2D coupled-preset damped harmonic spring over independent `x` and `y` axes.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Spring2D {
    pub x: Spring1D,
    pub y: Spring1D,
}

impl Spring2D {
    /// Create a new 2D spring resting at `(x, y)`.
    #[inline]
    pub const fn new(x: f32, y: f32, preset: SpringPreset) -> Self {
        Self {
            x: Spring1D::new(x, preset),
            y: Spring1D::new(y, preset),
        }
    }

    /// Create a new 2D spring starting at `(x, y)` and moving toward `(tx, ty)`.
    #[inline]
    pub const fn with_target(
        x: f32,
        y: f32,
        tx: f32,
        ty: f32,
        preset: SpringPreset,
    ) -> Self {
        Self {
            x: Spring1D::with_target(x, tx, preset),
            y: Spring1D::with_target(y, ty, preset),
        }
    }

    /// Update the 2D target position `(tx, ty)`.
    #[inline]
    pub fn set_target(&mut self, tx: f32, ty: f32) {
        self.x.set_target(tx);
        self.y.set_target(ty);
    }

    /// Update spring physics preset on both axes.
    #[inline]
    pub fn set_preset(&mut self, preset: SpringPreset) {
        self.x.set_preset(preset);
        self.y.set_preset(preset);
    }

    /// Immediately snap both axes to `(x, y)` with zero velocity.
    #[inline]
    pub fn snap(&mut self, x: f32, y: f32) {
        self.x.snap(x);
        self.y.snap(y);
    }

    /// Inject a 2D velocity impulse `(dvx, dvy)`.
    #[inline]
    pub fn impulse(&mut self, dvx: f32, dvy: f32) {
        self.x.impulse(dvx);
        self.y.impulse(dvy);
    }

    /// Current `(x, y)` position.
    #[inline]
    pub const fn value(&self) -> (f32, f32) {
        (self.x.value(), self.y.value())
    }

    /// Current `(vx, vy)` velocity.
    #[inline]
    pub const fn velocity(&self) -> (f32, f32) {
        (self.x.velocity(), self.y.velocity())
    }

    /// Current `(tx, ty)` target.
    #[inline]
    pub const fn target(&self) -> (f32, f32) {
        (self.x.target(), self.y.target())
    }

    /// Returns `true` only when both `x` and `y` axes are settled within `eps`.
    #[inline]
    pub fn is_settled(&self, eps: f32) -> bool {
        self.x.is_settled(eps) && self.y.is_settled(eps)
    }

    /// Advance both axes by `dt` seconds and return the updated `(x, y)` position.
    #[inline]
    pub fn step(&mut self, dt: f32) -> (f32, f32) {
        (self.x.step(dt), self.y.step(dt))
    }
}
