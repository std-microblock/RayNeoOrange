//! View and page transition choreography ([`TransitionKind`], [`TransitionState`]).
//!
//! Manages outgoing/incoming progress (`0.0..=1.0`), nonlinear easing curves,
//! directional hints, and a shared spatial anchor `(x, y)` for AR waveguide transitions.

use crate::{EaseKind, clamp01, lerp};

/// Spatial transition choreography styles for RayNeoOrange OS views and overlays.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TransitionKind {
    /// Immediate cut with zero animation duration.
    #[default]
    None,
    /// Asymmetric AR glance split transitioning between ambient HUD and focused glance cards.
    GlanceSplit,
    /// Depth zoom emerging from or receding toward a shared spatial anchor.
    SpatialZoom,
    /// Staggered opacity cross-fade tuned to minimize optical waveguide double-image ghosting.
    CrossFade,
    /// Directional horizontal slide driven by crown or gesture navigation.
    SlideHorizontal,
    /// Scale-and-collapse dismissal toward the shared anchor point.
    ScaleCollapse,
}

impl TransitionKind {
    /// Recommended default nonlinear easing curve for this transition style.
    #[inline]
    pub const fn default_ease(self) -> EaseKind {
        match self {
            TransitionKind::None => EaseKind::Linear,
            TransitionKind::GlanceSplit => EaseKind::EaseOutExpo,
            TransitionKind::SpatialZoom => EaseKind::EaseOutCubic,
            TransitionKind::CrossFade => EaseKind::EaseInOutCubic,
            TransitionKind::SlideHorizontal => EaseKind::EaseOutQuart,
            TransitionKind::ScaleCollapse => EaseKind::EaseInOutQuint,
        }
    }

    /// Recommended default duration in seconds for this transition style.
    #[inline]
    pub const fn default_duration(self) -> f32 {
        match self {
            TransitionKind::None => 0.0,
            TransitionKind::GlanceSplit => 0.32,
            TransitionKind::SpatialZoom => 0.28,
            TransitionKind::CrossFade => 0.22,
            TransitionKind::SlideHorizontal => 0.26,
            TransitionKind::ScaleCollapse => 0.24,
        }
    }
}

/// Stateful controller for an active or completed view transition.
///
/// Tracks normalized outgoing/incoming progress in `0.0..=1.0` (`0.0` at start,
/// `1.0` at completion), complementary alpha weights (`outgoing_alpha`: `1.0 -> 0.0`,
/// `incoming_alpha`: `0.0 -> 1.0`), the active nonlinear [`EaseKind`] curve,
/// directional sign, and a shared spatial anchor `(x, y)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionState {
    kind: TransitionKind,
    ease: EaseKind,
    duration: f32,
    elapsed: f32,
    direction: f32,
    anchor: (f32, f32),
    active: bool,
}

impl Default for TransitionState {
    #[inline]
    fn default() -> Self {
        Self::idle()
    }
}

impl TransitionState {
    /// Construct an idle (inactive, completed) transition state.
    #[inline]
    pub const fn idle() -> Self {
        Self {
            kind: TransitionKind::None,
            ease: EaseKind::Linear,
            duration: 0.0,
            elapsed: 0.0,
            direction: 1.0,
            anchor: (0.0, 0.0),
            active: false,
        }
    }

    /// Construct and immediately begin a transition with explicit `duration`, `ease`, and `anchor`.
    #[inline]
    pub fn new(kind: TransitionKind, duration: f32, ease: EaseKind, anchor: (f32, f32)) -> Self {
        let mut st = Self::idle();
        st.start(kind, duration, ease, anchor);
        st
    }

    /// Construct and begin a transition using [`TransitionKind::default_duration`] and
    /// [`TransitionKind::default_ease`].
    #[inline]
    pub fn with_defaults(kind: TransitionKind, anchor: (f32, f32)) -> Self {
        Self::new(kind, kind.default_duration(), kind.default_ease(), anchor)
    }

    /// Begin a new transition from `progress = 0.0`.
    ///
    /// If `kind == TransitionKind::None` or `duration <= 0.0` (or non-finite), the
    /// transition completes immediately (`is_active() == false`).
    pub fn start(
        &mut self,
        kind: TransitionKind,
        duration: f32,
        ease: EaseKind,
        anchor: (f32, f32),
    ) {
        self.kind = kind;
        self.ease = ease;
        self.anchor = (
            if anchor.0.is_finite() { anchor.0 } else { 0.0 },
            if anchor.1.is_finite() { anchor.1 } else { 0.0 },
        );

        if kind == TransitionKind::None || !duration.is_finite() || duration <= 0.0 {
            self.duration = 0.0;
            self.elapsed = 0.0;
            self.active = false;
        } else {
            self.duration = duration;
            self.elapsed = 0.0;
            self.active = true;
        }
    }

    /// Begin a new directional transition (`direction >= 0.0` -> `+1.0`, `< 0.0` -> `-1.0`).
    #[inline]
    pub fn start_directional(
        &mut self,
        kind: TransitionKind,
        duration: f32,
        ease: EaseKind,
        anchor: (f32, f32),
        direction: f32,
    ) {
        self.set_direction(direction);
        self.start(kind, duration, ease, anchor);
    }

    /// Set the directional sign (`+1.0` forward/next, `-1.0` backward/previous).
    #[inline]
    pub fn set_direction(&mut self, direction: f32) {
        self.direction = if direction.is_finite() && direction < 0.0 {
            -1.0
        } else {
            1.0
        };
    }

    /// Update the shared spatial anchor `(x, y)`.
    #[inline]
    pub fn set_anchor(&mut self, anchor: (f32, f32)) {
        if anchor.0.is_finite() && anchor.1.is_finite() {
            self.anchor = anchor;
        }
    }

    /// Immediately complete the transition (`is_active() -> false`).
    #[inline]
    pub fn finish(&mut self) {
        self.elapsed = self.duration;
        self.active = false;
    }

    /// Advance the transition by `dt` seconds.
    ///
    /// Returns `true` if the transition is still active after stepping, or `false` once finished.
    pub fn step(&mut self, dt: f32) -> bool {
        if !self.active {
            return false;
        }
        if self.duration <= 0.0 {
            self.active = false;
            return false;
        }
        if dt.is_finite() && dt > 0.0 {
            self.elapsed += dt;
            if self.elapsed >= self.duration {
                self.elapsed = self.duration;
                self.active = false;
            }
        }
        self.active
    }

    /// Returns `true` while the transition is still in progress.
    #[inline]
    pub const fn is_active(&self) -> bool {
        self.active
    }

    /// Active transition choreography kind.
    #[inline]
    pub const fn kind(&self) -> TransitionKind {
        self.kind
    }

    /// Active nonlinear easing curve.
    #[inline]
    pub const fn ease(&self) -> EaseKind {
        self.ease
    }

    /// Shared spatial anchor `(x, y)` used for zoom, split, and collapse origins.
    #[inline]
    pub const fn anchor(&self) -> (f32, f32) {
        self.anchor
    }

    /// Directional sign (`+1.0` or `-1.0`).
    #[inline]
    pub const fn direction(&self) -> f32 {
        self.direction
    }

    /// Total duration in seconds.
    #[inline]
    pub const fn duration(&self) -> f32 {
        self.duration
    }

    /// Elapsed time in seconds.
    #[inline]
    pub const fn elapsed(&self) -> f32 {
        self.elapsed
    }

    /// Raw linear progress in `[0.0, 1.0]` (`1.0` when inactive/finished).
    #[inline]
    pub fn raw_progress(&self) -> f32 {
        if !self.active || self.duration <= 0.0 {
            1.0
        } else {
            clamp01(self.elapsed / self.duration)
        }
    }

    /// Nonlinear eased progress sampled via `self.ease`.
    ///
    /// Note: may briefly exceed `1.0` when `ease == EaseKind::EaseOutBack`.
    #[inline]
    pub fn eased_progress(&self) -> f32 {
        self.ease.sample(self.raw_progress())
    }

    /// Normalized outgoing exit progress in `[0.0, 1.0]` (`0.0` = still present, `1.0` = fully exited).
    ///
    /// For [`TransitionKind::CrossFade`] and [`TransitionKind::GlanceSplit`], outgoing
    /// finishes earlier than the incoming view to minimize double-image overlap on AR waveguides.
    #[inline]
    pub fn outgoing_progress(&self) -> f32 {
        if !self.active || self.kind == TransitionKind::None {
            return 1.0;
        }
        let t = self.raw_progress();
        let phased = match self.kind {
            TransitionKind::CrossFade => clamp01(t / 0.60),
            TransitionKind::GlanceSplit => clamp01(t / 0.55),
            TransitionKind::SpatialZoom
            | TransitionKind::SlideHorizontal
            | TransitionKind::ScaleCollapse
            | TransitionKind::None => t,
        };
        clamp01(self.ease.sample(phased))
    }

    /// Normalized incoming entrance progress in `[0.0, 1.0]` (`0.0` = hidden, `1.0` = fully entered).
    #[inline]
    pub fn incoming_progress(&self) -> f32 {
        if !self.active || self.kind == TransitionKind::None {
            return 1.0;
        }
        let t = self.raw_progress();
        let phased = match self.kind {
            TransitionKind::CrossFade => clamp01((t - 0.25) / 0.75),
            TransitionKind::GlanceSplit => clamp01((t - 0.15) / 0.85),
            TransitionKind::SpatialZoom
            | TransitionKind::SlideHorizontal
            | TransitionKind::ScaleCollapse
            | TransitionKind::None => t,
        };
        clamp01(self.ease.sample(phased))
    }

    /// Suggested visibility/opacity weight for the outgoing view (`1.0` -> `0.0`).
    #[inline]
    pub fn outgoing_alpha(&self) -> f32 {
        1.0 - self.outgoing_progress()
    }

    /// Suggested visibility/opacity weight for the incoming view (`0.0` -> `1.0`).
    #[inline]
    pub fn incoming_alpha(&self) -> f32 {
        self.incoming_progress()
    }

    /// Suggested scale factor for the outgoing view around [`Self::anchor`].
    #[inline]
    pub fn outgoing_scale(&self) -> f32 {
        let p = self.outgoing_progress();
        match self.kind {
            TransitionKind::SpatialZoom => lerp(1.0, 0.88, p),
            TransitionKind::ScaleCollapse => lerp(1.0, 0.0, p),
            TransitionKind::GlanceSplit => lerp(1.0, 0.92, p),
            TransitionKind::None
            | TransitionKind::CrossFade
            | TransitionKind::SlideHorizontal => 1.0,
        }
    }

    /// Suggested scale factor for the incoming view around [`Self::anchor`].
    #[inline]
    pub fn incoming_scale(&self) -> f32 {
        match self.kind {
            TransitionKind::SpatialZoom => lerp(0.85, 1.0, self.eased_progress()),
            TransitionKind::ScaleCollapse => lerp(0.92, 1.0, self.incoming_progress()),
            TransitionKind::GlanceSplit => lerp(0.90, 1.0, self.incoming_progress()),
            TransitionKind::None
            | TransitionKind::CrossFade
            | TransitionKind::SlideHorizontal => 1.0,
        }
    }

    /// Suggested horizontal pixel offset for the outgoing view across a viewport of width `viewport_w`.
    #[inline]
    pub fn outgoing_offset_x(&self, viewport_w: f32) -> f32 {
        match self.kind {
            TransitionKind::SlideHorizontal => -self.direction * viewport_w * self.outgoing_progress(),
            _ => 0.0,
        }
    }

    /// Suggested horizontal pixel offset for the incoming view across a viewport of width `viewport_w`.
    #[inline]
    pub fn incoming_offset_x(&self, viewport_w: f32) -> f32 {
        match self.kind {
            TransitionKind::SlideHorizontal => {
                self.direction * viewport_w * (1.0 - self.eased_progress())
            }
            _ => 0.0,
        }
    }
}
