//! Long-Press Exit Charge Ring overlay (`0.0 -> 1.0` over `0.85 s` with `EaseOutCubic` arc,
//! gentle `1.0 -> 0.92` screen scale-down, and elastic spring rebound on early release).

use orange_anim::{EaseKind, Spring1D, SpringPreset, clamp, clamp01, lerp};
use orange_icons::Icon;
use orange_ui::{
    RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, VIEWPORT_CX, VIEWPORT_CY,
    VisualProps, depth, draw_ring_gauge, luma,
};

/// Hold duration required to trigger the long-press exit action (`0.85 s`).
pub const LONG_PRESS_DURATION_S: f32 = 0.85;

/// Minimum global screen scale factor at full charge (`0.92`).
pub const LONG_PRESS_MIN_SCREEN_SCALE: f32 = 0.92;

/// Contextual action preview displayed inside the Long-Press Exit Charge Ring.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LongPressTarget {
    /// End active phone handoff projection & return cleanly to Hub.
    EndHandoff,
    /// Exit active foreground application back to Hub.
    ExitToHub,
    /// Already on Hub (or Glance): enter `PowerState::Off` sleep.
    Sleep,
}

impl LongPressTarget {
    #[inline]
    pub const fn icon(self) -> Icon {
        match self {
            Self::EndHandoff => Icon::Handoff,
            Self::ExitToHub => Icon::AppHome,
            Self::Sleep => Icon::SleepMoon,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::EndHandoff => "结束投屏",
            Self::ExitToHub => "返回主页",
            Self::Sleep => "长按熄屏",
        }
    }
}

/// Stateful controller for the crown long-press exit charge ring & screen scale-down.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct LongPressCharge {
    holding: bool,
    hold_elapsed_s: f32,
    triggered_this_hold: bool,
    /// Smooth visual progress in `[0.0, 1.0]`: tracks `EaseOutCubic(raw)` while holding and
    /// spring-rebounds smoothly back to `0.0` if released before completion.
    rebound_spring: Spring1D,
    /// Guard against double-stepping when caller uses `CrownHoldProgress { dt_s }` plus `tick(dt_s)`.
    stepped_by_input: bool,
}

impl Default for LongPressCharge {
    fn default() -> Self {
        Self::new()
    }
}

impl LongPressCharge {
    /// Construct an idle, zero-charge [`LongPressCharge`].
    pub const fn new() -> Self {
        Self {
            holding: false,
            hold_elapsed_s: 0.0,
            triggered_this_hold: false,
            rebound_spring: Spring1D::new(0.0, SpringPreset::Bouncy),
            stepped_by_input: false,
        }
    }

    /// Begin holding the crown (`CrownLongPressStart`).
    pub fn begin_hold(&mut self) {
        if !self.holding {
            self.holding = true;
            self.hold_elapsed_s = 0.0;
            self.triggered_this_hold = false;
        }
    }

    /// Release the crown (`CrownLongPressEnd`); initiates spring rebound if released early.
    pub fn end_hold(&mut self) {
        if self.holding {
            self.holding = false;
            self.hold_elapsed_s = 0.0;
            self.rebound_spring.set_target(0.0);
        }
    }

    /// Feed incremental hold state (`CrownHoldProgress { holding, dt_s }`).
    ///
    /// Returns `true` on the exact step when charge reaches `1.0` (fires at most once per hold).
    pub fn update_hold_progress(&mut self, holding: bool, dt_s: f32) -> bool {
        if holding {
            if !self.holding {
                self.begin_hold();
            }
        } else if self.holding {
            self.end_hold();
        }
        self.stepped_by_input = true;
        self.step_internal(dt_s)
    }

    /// Advance hold charge or early-release spring rebound during `Shell::tick(dt_s)`.
    ///
    /// Returns `true` on the tick when charge crosses `1.0`.
    pub fn tick(&mut self, dt_s: f32) -> bool {
        if self.stepped_by_input {
            self.stepped_by_input = false;
            return false;
        }
        self.step_internal(dt_s)
    }

    fn step_internal(&mut self, dt_s: f32) -> bool {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return false;
        }
        if self.holding {
            if self.triggered_this_hold {
                // Already fired; let ring fade smoothly out while user releases.
                self.rebound_spring.set_target(0.0);
                self.rebound_spring.step(dt_s);
                return false;
            }
            self.hold_elapsed_s += dt_s;
            let raw = clamp01(self.hold_elapsed_s / LONG_PRESS_DURATION_S);
            let eased = EaseKind::EaseOutCubic.sample(raw);
            self.rebound_spring.snap(eased);

            if raw >= 1.0 {
                self.triggered_this_hold = true;
                self.rebound_spring.set_target(0.0);
                return true;
            }
            false
        } else {
            if !self.rebound_spring.is_settled(Spring1D::DEFAULT_EPS) {
                self.rebound_spring.step(dt_s);
                if self.rebound_spring.is_settled(Spring1D::DEFAULT_EPS) {
                    self.rebound_spring.snap(0.0);
                }
            }
            false
        }
    }

    /// Immediately cancel & reset the charge ring (used by `ShakeSleep` / hard power cut).
    pub fn cancel_immediate(&mut self) {
        self.holding = false;
        self.hold_elapsed_s = 0.0;
        self.triggered_this_hold = false;
        self.rebound_spring.snap(0.0);
        self.stepped_by_input = false;
    }

    /// Returns `true` while the crown is currently being held down.
    #[inline]
    pub const fn is_holding(&self) -> bool {
        self.holding
    }

    /// Raw linear charge progress in `[0.0, 1.0]` (`hold_elapsed_s / 0.85`).
    #[inline]
    pub fn raw_progress(&self) -> f32 {
        if self.holding {
            clamp01(self.hold_elapsed_s / LONG_PRESS_DURATION_S)
        } else {
            0.0
        }
    }

    /// Visual eased/rebounding progress (`EaseOutCubic` while charging, spring-damped on release).
    #[inline]
    pub fn display_progress(&self) -> f32 {
        clamp01(self.rebound_spring.value())
    }

    /// Global viewport scale factor gently scaling down `1.00 -> 0.92` while holding,
    /// rebounding smoothly back to `1.00` if released early!
    #[inline]
    pub fn screen_scale(&self) -> f32 {
        // Allow gentle spring overshoot slightly past 1.0 on bouncy rebound while clamping safely.
        let clamped_v = clamp(self.rebound_spring.value(), -0.15, 1.0);
        lerp(1.0, LONG_PRESS_MIN_SCREEN_SCALE, clamped_v)
    }

    /// Returns `true` while the charge ring or screen scale rebound is visibly active.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.display_progress() > 0.008
            || (self.holding && !self.triggered_this_hold)
            || self.is_animating()
    }

    /// Returns `true` while charging or spring-rebounding.
    #[inline]
    pub fn is_animating(&self) -> bool {
        (self.holding && !self.triggered_this_hold)
            || !self.rebound_spring.is_settled(Spring1D::DEFAULT_EPS)
    }

    /// Contribute charge-ring state to [`StateHasher`].
    pub fn state_hash(&self, h: &mut StateHasher) {
        h.write_bool(self.holding);
        h.write_f32_quantized(self.rebound_spring.value(), 0.005);
    }

    /// Render the crisp radial Long-Press Exit Charge Ring on [`depth::HOVER`].
    pub fn render<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        target: LongPressTarget,
    ) {
        let p = self.display_progress();
        if p <= 0.01 {
            return;
        }

        let opacity = clamp01(p * 1.45);
        let ring_scale = lerp(0.86, 1.0, p);
        let layer = VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, ring_scale)
            .with_depth(depth::HOVER)
            .with_opacity(opacity);

        let ring_cx = VIEWPORT_CX;
        let ring_cy = VIEWPORT_CY - 6.0;
        let ring_r = 26.0;
        let label_y = VIEWPORT_CY + 34.0;
        let label = target.label();

        painter.with_layer(layer, |pr| {
            // Wide dark radial dimming halo attenuating surrounding content
            pr.apply_radial_dim(VIEWPORT_CX, VIEWPORT_CY, 56.0, 0.22, 235);

            // Crisp dark circular matte disk (`outer_r + 12 px`) behind the ring so underlying
            // Quick Panel icons/text never collide with the glowing arc (layer scales alpha).
            pr.fill_circle(ring_cx, ring_cy, ring_r + 12.0, luma::BG, 215);

            // Clean dark matte capsule pill behind the centered action caption
            let (label_w, _) = pr.measure_text(label, 12);
            let pill_w = label_w.max(54.0) + 20.0;
            let pill_h = 20.0;
            let pill_rect = RectF::new(
                VIEWPORT_CX - pill_w * 0.5,
                label_y - pill_h * 0.5,
                pill_w,
                pill_h,
            );
            pr.fill_rect(pill_rect, pill_h * 0.5, luma::BG, 224);

            // Crisp EaseOutCubic radial charge gauge
            draw_ring_gauge(
                pr,
                ring_cx,
                ring_cy,
                ring_r,
                2.6,
                p,
                luma::SUBTLE,
                luma::BRIGHT,
                255,
            );

            // Contextual action icon inside ring
            let icon_luma = luma::lerp_luma(luma::TEXT, luma::BRIGHT, p);
            pr.draw_icon(
                target.icon(),
                ring_cx,
                ring_cy,
                20.0,
                0.0,
                icon_luma,
                255,
            );

            // Minimal caption underneath
            pr.draw_text(
                label,
                VIEWPORT_CX,
                label_y,
                12,
                luma::BRIGHT,
                245,
                TextAlign::Center,
            );
        });
    }
}
