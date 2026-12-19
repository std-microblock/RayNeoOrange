//! Nonlinear easing curves ([`EaseKind`]) and duration-based timed animations ([`Tween`]).

use crate::{clamp01, lerp};

/// Normalization factor for `2^(-10 * t)` exponential easing so curves are
/// strictly continuous (`C^0`) at both `t = 0.0` and `t = 1.0`.
const EXPO_MIN: f32 = 1.0 / 1024.0;
const EXPO_NORM: f32 = 1024.0 / 1023.0;

/// Standard Robert Penner overshoot constants for [`EaseKind::EaseOutBack`].
const BACK_C1: f32 = 1.701_58;
const BACK_C3: f32 = BACK_C1 + 1.0;

/// Nonlinear easing curves for timed animations and view transitions.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum EaseKind {
    /// Constant velocity `f(t) = t`.
    #[default]
    Linear,
    /// Rapid initial burst that decelerates exponentially into rest.
    EaseOutExpo,
    /// Slow exponential ramp-up that accelerates into the end.
    EaseInExpo,
    /// Symmetric cubic ease-in, ease-out.
    EaseInOutCubic,
    /// Smooth cubic deceleration.
    EaseOutCubic,
    /// Deceleration with a crisp spring-like overshoot (~10%) before settling at `1.0`.
    EaseOutBack,
    /// High-contrast symmetric quintic ease-in, ease-out.
    EaseInOutQuint,
    /// Stronger quartic deceleration ideal for horizontal slides and cards.
    EaseOutQuart,
}

impl EaseKind {
    /// All [`EaseKind`] variants in declaration order (useful for exhaustive testing/inspection).
    pub const ALL: [EaseKind; 8] = [
        EaseKind::Linear,
        EaseKind::EaseOutExpo,
        EaseKind::EaseInExpo,
        EaseKind::EaseInOutCubic,
        EaseKind::EaseOutCubic,
        EaseKind::EaseOutBack,
        EaseKind::EaseInOutQuint,
        EaseKind::EaseOutQuart,
    ];

    /// Sample the easing curve at normalized time `t`.
    ///
    /// Inputs are clamped to `[0.0, 1.0]` (non-finite inputs map to `0.0`).
    /// Guarantees `sample(0.0) == 0.0` and `sample(1.0) == 1.0` for every variant.
    /// Note that [`EaseKind::EaseOutBack`] intentionally overshoots above `1.0`
    /// for intermediate values of `t`.
    #[inline]
    pub fn sample(self, t: f32) -> f32 {
        if !t.is_finite() || t <= 0.0 {
            return 0.0;
        }
        if t >= 1.0 {
            return 1.0;
        }

        match self {
            EaseKind::Linear => t,
            EaseKind::EaseOutExpo => (1.0 - libm::exp2f(-10.0 * t)) * EXPO_NORM,
            EaseKind::EaseInExpo => (libm::exp2f(10.0 * (t - 1.0)) - EXPO_MIN) * EXPO_NORM,
            EaseKind::EaseInOutCubic => {
                if t < 0.5 {
                    4.0 * t * t * t
                } else {
                    let u = -2.0 * t + 2.0;
                    1.0 - (u * u * u) * 0.5
                }
            }
            EaseKind::EaseOutCubic => {
                let u = 1.0 - t;
                1.0 - u * u * u
            }
            EaseKind::EaseOutBack => {
                let u = t - 1.0;
                1.0 + BACK_C3 * u * u * u + BACK_C1 * u * u
            }
            EaseKind::EaseInOutQuint => {
                if t < 0.5 {
                    let t2 = t * t;
                    16.0 * t2 * t2 * t
                } else {
                    let u = -2.0 * t + 2.0;
                    let u2 = u * u;
                    1.0 - (u2 * u2 * u) * 0.5
                }
            }
            EaseKind::EaseOutQuart => {
                let u = 1.0 - t;
                let u2 = u * u;
                1.0 - u2 * u2
            }
        }
    }
}

/// Duration-based timed scalar animation driven by an [`EaseKind`] curve.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Tween {
    from: f32,
    to: f32,
    duration: f32,
    elapsed: f32,
    ease: EaseKind,
}

impl Default for Tween {
    #[inline]
    fn default() -> Self {
        Self::completed(0.0)
    }
}

impl Tween {
    /// Create and immediately start a tween interpolating from `from` to `to`
    /// over `duration` seconds using `ease`.
    ///
    /// If `duration <= 0.0` (or non-finite), the tween starts already completed at `to`.
    #[inline]
    pub fn new(from: f32, to: f32, duration: f32, ease: EaseKind) -> Self {
        let mut tw = Self::completed(0.0);
        tw.start(from, to, duration, ease);
        tw
    }

    /// Create an already-completed tween resting at `value`.
    #[inline]
    pub const fn completed(value: f32) -> Self {
        Self {
            from: value,
            to: value,
            duration: 0.0,
            elapsed: 0.0,
            ease: EaseKind::Linear,
        }
    }

    /// Start or restart the tween from `from` to `to` over `duration` seconds.
    #[inline]
    pub fn start(&mut self, from: f32, to: f32, duration: f32, ease: EaseKind) {
        let safe_from = if from.is_finite() { from } else { 0.0 };
        let safe_to = if to.is_finite() { to } else { safe_from };
        let safe_duration = if duration.is_finite() && duration > 0.0 {
            duration
        } else {
            0.0
        };

        self.from = safe_from;
        self.to = safe_to;
        self.duration = safe_duration;
        self.elapsed = 0.0;
        self.ease = ease;
    }

    /// Reset elapsed time to `0.0` while keeping the current endpoints, duration, and easing.
    #[inline]
    pub fn restart(&mut self) {
        self.elapsed = 0.0;
    }

    /// Immediately jump to `value` and mark the tween done.
    #[inline]
    pub fn snap(&mut self, value: f32) {
        if !value.is_finite() {
            return;
        }
        self.from = value;
        self.to = value;
        self.duration = 0.0;
        self.elapsed = 0.0;
    }

    /// Advance the tween by `dt` seconds and return the new interpolated value.
    ///
    /// Non-finite or non-positive `dt` values are ignored without mutating state.
    #[inline]
    pub fn step(&mut self, dt: f32) -> f32 {
        if dt.is_finite() && dt > 0.0 && self.elapsed < self.duration {
            let next = self.elapsed + dt;
            self.elapsed = if next >= self.duration {
                self.duration
            } else {
                next
            };
        }
        self.value()
    }

    /// Normalized linear progress in `[0.0, 1.0]`.
    #[inline]
    pub fn progress(&self) -> f32 {
        if self.duration <= 0.0 {
            1.0
        } else {
            clamp01(self.elapsed / self.duration)
        }
    }

    /// Eased progress sampled via the configured [`EaseKind`].
    #[inline]
    pub fn eased_progress(&self) -> f32 {
        self.ease.sample(self.progress())
    }

    /// Current interpolated scalar value.
    #[inline]
    pub fn value(&self) -> f32 {
        if self.is_done() {
            self.to
        } else {
            lerp(self.from, self.to, self.eased_progress())
        }
    }

    /// Returns `true` once `elapsed >= duration` (or when `duration <= 0.0`).
    #[inline]
    pub fn is_done(&self) -> bool {
        self.duration <= 0.0 || self.elapsed >= self.duration
    }

    /// Starting value of the tween.
    #[inline]
    pub const fn from(&self) -> f32 {
        self.from
    }

    /// Target value of the tween.
    #[inline]
    pub const fn to(&self) -> f32 {
        self.to
    }

    /// Configured duration in seconds.
    #[inline]
    pub const fn duration(&self) -> f32 {
        self.duration
    }

    /// Elapsed time in seconds (`<= duration`).
    #[inline]
    pub const fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// Configured easing curve.
    #[inline]
    pub const fn ease(&self) -> EaseKind {
        self.ease
    }
}
