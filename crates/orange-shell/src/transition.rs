//! Global nonlinear page & power-state transition director ([`TransitionDirector`]).
//!
//! Choreographs smooth optical waveguide transitions:
//! - **Hub -> App (`OpenApp`)**: [`TransitionKind::SpatialZoom`] (`0.30 s`) rendering BOTH
//!   the outgoing Hub (gently scaling down & fading) and the incoming App (expanding smoothly
//!   from the launch icon anchor).
//! - **App -> Hub (`CloseApp`)**: inverse smooth shrink-back transition (`0.28 s`), shrinking
//!   the outgoing App back toward its launch anchor while bringing the Hub gently forward.
//! - **Wake -> Active**: crisp optical expansion (`0.24 s`).
//! - **Active -> Sleep (`Off`)**: smooth optical collapse (`0.24 s`), or brisk shake-damped
//!   collapse (`0.22 s`) for unconditional `ShakeSleep`.

use orange_anim::{EaseKind, TransitionKind, TransitionState, clamp01, lerp};
use orange_app_sdk::AppId;
use orange_ui::{VIEWPORT_CX, VIEWPORT_CY, VisualProps, depth};

/// Duration of the Hub -> App spatial zoom transition (`0.30 s`).
pub const OPEN_APP_DURATION_S: f32 = 0.30;

/// Duration of the App -> Hub inverse shrink-back transition (`0.28 s`).
pub const CLOSE_APP_DURATION_S: f32 = 0.28;

/// Duration of the cross-app spatial switch transition (`0.26 s`).
pub const SWITCH_APP_DURATION_S: f32 = 0.26;

/// Duration of the optical wake-to-Active expand transition (`0.24 s`).
pub const WAKE_ACTIVE_DURATION_S: f32 = 0.24;

/// Duration of the normal Active -> Off sleep collapse transition (`0.24 s`).
pub const SLEEP_COLLAPSE_DURATION_S: f32 = 0.24;

/// Duration of the brisk `ShakeSleep` damped collapse transition (`0.22 s`).
pub const SHAKE_SLEEP_DURATION_S: f32 = 0.22;

/// Semantic role of the currently active shell transition.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum ShellTransitionMode {
    /// No transition running; active view renders at full opacity and identity transform.
    #[default]
    Idle,
    /// Opening an app from Hub (`SpatialZoom`, `0.30 s`).
    OpenApp,
    /// Returning from an app back to Hub (inverse shrink-back).
    CloseToHub,
    /// Switching directly between two non-Hub apps (e.g. via Quick Panel or Handoff).
    SwitchApp,
    /// Optical expansion waking into `PowerState::Active`.
    WakeActive,
    /// Optical collapse exiting `PowerState::Active` into `PowerState::Off`.
    SleepCollapse { shaken: bool },
}

/// Global nonlinear view & power-state transition coordinator.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct TransitionDirector {
    state: TransitionState,
    mode: ShellTransitionMode,
    outgoing_app: Option<AppId>,
    incoming_app: AppId,
    /// Remembered Hub anchor used when opening the current app so returning shrinks back to it.
    last_launch_anchor: (f32, f32),
    /// Starting scale for [`ShellTransitionMode::SleepCollapse`] so completed Long-Press Sleep
    /// continues seamlessly from `charge_ring.screen_scale()` (`0.92`) without snapping to `1.0`.
    sleep_start_scale: f32,
}

impl Default for TransitionDirector {
    fn default() -> Self {
        Self::new()
    }
}

impl TransitionDirector {
    /// Construct an idle [`TransitionDirector`] centered on [`AppId::Hub`].
    pub const fn new() -> Self {
        Self {
            state: TransitionState::idle(),
            mode: ShellTransitionMode::Idle,
            outgoing_app: None,
            incoming_app: AppId::Hub,
            last_launch_anchor: (VIEWPORT_CX, VIEWPORT_CY),
            sleep_start_scale: 1.0,
        }
    }

    /// Begin a `0.30 s` [`TransitionKind::SpatialZoom`] from `from` (typically Hub) to `to`
    /// anchored at `anchor` in logical viewport coordinates.
    pub fn start_open_app(&mut self, from: AppId, to: AppId, anchor: (f32, f32)) {
        let safe_anchor = sanitize_anchor(anchor);
        self.last_launch_anchor = safe_anchor;
        self.outgoing_app = Some(from);
        self.incoming_app = to;
        self.mode = if from == AppId::Hub {
            ShellTransitionMode::OpenApp
        } else {
            ShellTransitionMode::SwitchApp
        };
        let duration = if from == AppId::Hub {
            OPEN_APP_DURATION_S
        } else {
            SWITCH_APP_DURATION_S
        };
        self.state.start(
            TransitionKind::SpatialZoom,
            duration,
            EaseKind::EaseOutExpo,
            safe_anchor,
        );
    }

    /// Begin the inverse shrink-back transition returning from `from` back to [`AppId::Hub`],
    /// shrinking toward the saved launch anchor.
    pub fn start_close_to_hub(&mut self, from: AppId) {
        self.outgoing_app = Some(from);
        self.incoming_app = AppId::Hub;
        self.mode = ShellTransitionMode::CloseToHub;
        self.state.start(
            TransitionKind::ScaleCollapse,
            CLOSE_APP_DURATION_S,
            EaseKind::EaseOutCubic,
            self.last_launch_anchor,
        );
    }

    /// Begin an optical expansion entering `PowerState::Active` on `app`.
    pub fn start_wake_active(&mut self, app: AppId) {
        self.outgoing_app = None;
        self.incoming_app = app;
        self.mode = ShellTransitionMode::WakeActive;
        self.state.start(
            TransitionKind::SpatialZoom,
            WAKE_ACTIVE_DURATION_S,
            EaseKind::EaseOutExpo,
            (VIEWPORT_CX, VIEWPORT_CY),
        );
    }

    /// Begin an optical collapse exiting `PowerState::Active` into `PowerState::Off`.
    ///
    /// When `shaken` is `true` (`ShakeSleep`), overlays a fast damped horizontal oscillation
    /// as the view collapses and fades out.
    pub fn start_sleep_collapse(&mut self, app: AppId, shaken: bool) {
        self.start_sleep_collapse_from_scale(app, shaken, 1.0);
    }

    /// Begin an optical collapse exiting `PowerState::Active` into `PowerState::Off`, starting
    /// seamlessly from `start_scale` (e.g. `0.92` at completion of a Long-Press charge hold so
    /// the viewport never snaps `0.92 -> 1.00` before collapsing).
    pub fn start_sleep_collapse_from_scale(
        &mut self,
        app: AppId,
        shaken: bool,
        start_scale: f32,
    ) {
        self.outgoing_app = Some(app);
        self.incoming_app = app;
        self.mode = ShellTransitionMode::SleepCollapse { shaken };
        self.sleep_start_scale = if start_scale.is_finite() {
            orange_anim::clamp(start_scale, 0.5, 1.2)
        } else {
            1.0
        };
        let (dur, ease) = if shaken {
            (SHAKE_SLEEP_DURATION_S, EaseKind::EaseOutExpo)
        } else {
            (SLEEP_COLLAPSE_DURATION_S, EaseKind::EaseInOutCubic)
        };
        self.state.start(
            TransitionKind::ScaleCollapse,
            dur,
            ease,
            (VIEWPORT_CX, VIEWPORT_CY),
        );
    }

    /// Immediately abort/complete any active transition (e.g. hard temple-fold power cut).
    pub fn finish_immediate(&mut self) {
        self.state.finish();
        self.mode = ShellTransitionMode::Idle;
        self.outgoing_app = None;
    }

    /// Advance the active transition by `dt_s` seconds. Returns `true` while still running.
    pub fn step(&mut self, dt_s: f32) -> bool {
        if !self.state.is_active() {
            self.mode = ShellTransitionMode::Idle;
            self.outgoing_app = None;
            return false;
        }
        let active = self.state.step(dt_s);
        if !active {
            self.mode = ShellTransitionMode::Idle;
            self.outgoing_app = None;
        }
        active
    }

    /// Returns `true` while any page or power-state transition is animating.
    #[inline]
    pub const fn is_active(&self) -> bool {
        self.state.is_active()
    }

    /// Current semantic transition mode.
    #[inline]
    pub const fn mode(&self) -> ShellTransitionMode {
        self.mode
    }

    /// Underlying [`TransitionState`] from `orange-anim`.
    #[inline]
    pub const fn state(&self) -> &TransitionState {
        &self.state
    }

    /// Outgoing application rendered underneath/behind during a cross-page transition, if any.
    #[inline]
    pub const fn outgoing_app(&self) -> Option<AppId> {
        if self.state.is_active() {
            self.outgoing_app
        } else {
            None
        }
    }

    /// Returns `true` if a cross-page transition between two distinct apps is currently running.
    #[inline]
    pub fn is_page_transition(&self) -> bool {
        self.state.is_active()
            && matches!(
                self.mode,
                ShellTransitionMode::OpenApp
                    | ShellTransitionMode::CloseToHub
                    | ShellTransitionMode::SwitchApp
            )
    }

    /// Returns `true` while a sleep-collapse exit animation is actively running.
    #[inline]
    pub fn is_sleep_collapsing(&self) -> bool {
        self.state.is_active() && matches!(self.mode, ShellTransitionMode::SleepCollapse { .. })
    }

    /// Saved launch anchor `(x, y)` of the currently open app.
    #[inline]
    pub const fn last_launch_anchor(&self) -> (f32, f32) {
        self.last_launch_anchor
    }

    /// Compute [`VisualProps`] for the outgoing view during a cross-page transition.
    pub fn outgoing_visual_props(&self) -> VisualProps {
        if !self.state.is_active() {
            return VisualProps::IDENTITY.with_opacity(0.0);
        }
        let raw = self.state.raw_progress();
        let (ax, ay) = self.state.anchor();

        match self.mode {
            ShellTransitionMode::OpenApp | ShellTransitionMode::SwitchApp => {
                // Outgoing Hub gently scales slightly back & recedes in depth while fading out.
                let p = EaseKind::EaseOutCubic.sample(clamp01(raw / 0.75));
                let scale = lerp(1.0, 0.90, p);
                let opacity = clamp01(1.0 - p);
                VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, scale)
                    .with_opacity(opacity)
                    .with_depth(-1.2 * p)
            }
            ShellTransitionMode::CloseToHub => {
                // Outgoing App shrinks smoothly back toward its launch anchor & fades out.
                let p = EaseKind::EaseOutCubic.sample(clamp01(raw / 0.80));
                let scale = lerp(1.0, 0.72, p);
                let opacity = clamp01(1.0 - p);
                VisualProps::scaled_around(ax, ay, scale)
                    .with_opacity(opacity)
                    .with_depth(lerp(0.0, -1.5, p))
            }
            ShellTransitionMode::SleepCollapse { shaken } => self.sleep_collapse_props(shaken),
            ShellTransitionMode::WakeActive | ShellTransitionMode::Idle => {
                VisualProps::IDENTITY.with_opacity(0.0)
            }
        }
    }

    /// Compute [`VisualProps`] for the incoming view during a cross-page or wake transition.
    pub fn incoming_visual_props(&self) -> VisualProps {
        if !self.state.is_active() {
            return VisualProps::IDENTITY;
        }
        let raw = self.state.raw_progress();
        let (ax, ay) = self.state.anchor();

        match self.mode {
            ShellTransitionMode::OpenApp | ShellTransitionMode::SwitchApp => {
                // Incoming App expands smoothly from the anchor (`0.72 -> 1.0`) and fades in.
                let p = EaseKind::EaseOutExpo.sample(raw);
                let alpha = EaseKind::EaseOutCubic.sample(clamp01((raw - 0.08) / 0.72));
                let scale = lerp(0.72, 1.0, p);
                VisualProps::scaled_around(ax, ay, scale)
                    .with_opacity(alpha)
                    .with_depth(lerp(-depth::SURFACE * 0.5, 0.0, p))
            }
            ShellTransitionMode::CloseToHub => {
                // Incoming Hub expands softly forward from `0.90 -> 1.0` as the app shrinks away.
                let p = EaseKind::EaseOutCubic.sample(clamp01((raw - 0.12) / 0.88));
                let scale = lerp(0.90, 1.0, p);
                VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, scale)
                    .with_opacity(p)
                    .with_depth(lerp(-1.0, 0.0, p))
            }
            ShellTransitionMode::WakeActive => {
                let p = EaseKind::EaseOutExpo.sample(raw);
                let scale = lerp(0.90, 1.0, p);
                VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, scale)
                    .with_opacity(p)
                    .with_depth(lerp(-1.2, 0.0, p))
            }
            ShellTransitionMode::SleepCollapse { shaken } => self.sleep_collapse_props(shaken),
            ShellTransitionMode::Idle => VisualProps::IDENTITY,
        }
    }

    fn sleep_collapse_props(&self, shaken: bool) -> VisualProps {
        let raw = self.state.raw_progress();
        let p = self.state.eased_progress();
        let end_scale = if shaken { 0.84 } else { 0.88 };
        let target_end = if end_scale < self.sleep_start_scale {
            end_scale
        } else {
            self.sleep_start_scale * 0.92
        };
        let scale = lerp(self.sleep_start_scale, target_end, p);
        let opacity = clamp01(1.0 - p);
        let mut props = VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, scale)
            .with_opacity(opacity)
            .with_depth(-2.0 * p);
        if shaken {
            let tremor = libm::sinf(raw * 28.0) * (1.0 - raw) * 8.0;
            props.offset_x += tremor;
        }
        props
    }
}

#[inline]
fn sanitize_anchor(anchor: (f32, f32)) -> (f32, f32) {
    let x = if anchor.0.is_finite() {
        anchor.0
    } else {
        VIEWPORT_CX
    };
    let y = if anchor.1.is_finite() {
        anchor.1
    } else {
        VIEWPORT_CY
    };
    (x, y)
}
