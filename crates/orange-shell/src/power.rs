//! Three-state OS power & display state machine (`PowerState`) and the restrained
//! split-slide `Glance` ambient status bar.
//!
//! # Power States
//! - [`PowerState::Off`]: Display powered off, GPU asleep, zero redraws once exit animations finish.
//! - [`PowerState::Glance`]: Auto-wake restrained top bar:
//!   - LEFT side (time + date) slides in from `-48 px` with [`EaseKind::EaseOutExpo`] + fade-in.
//!   - RIGHT side (unread app icons + phone/glasses battery) slides in from `+48 px` with
//!     [`EaseKind::EaseOutExpo`] + fade-in.
//!   - Optional ultra-faint live navigation or music footer line when active.
//!   - Auto-fades & nonlinearly slides out back to [`PowerState::Off`] after `4.5 s` idle.
//! - [`PowerState::Active`]: Foreground app running inside `AppRegistry`.

use core::fmt::Write;

use heapless::String;
use orange_anim::{EaseKind, Tween, clamp01, lerp};
use orange_app_sdk::SystemSnapshot;
use orange_icons::Icon;
use orange_protocol::notify::NotifyAppKind;
use orange_ui::{
    RenderBackend, StateHasher, StereoPainter, TextAlign, VIEWPORT_CX, VIEWPORT_H, VIEWPORT_W,
    VisualProps, depth, draw_minimal_battery, luma,
};

/// Three-state display & power lifecycle of RayNeoOrange OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum PowerState {
    /// Display powered off, GPU asleep, zero redraws (once any exit animation completes).
    #[default]
    Off,
    /// Restrained auto-wake ambient glance bar (`4.5 s` auto-sleep).
    Glance,
    /// Interactive foreground application running inside `AppRegistry`.
    Active,
}

/// Default Glance idle timeout before auto-sleeping to [`PowerState::Off`] (`4.5 s`).
pub const DEFAULT_GLANCE_TIMEOUT_S: f32 = 4.5;

/// Horizontal split-slide travel distance in logical waveguide pixels (`48.0 px`).
pub const GLANCE_SLIDE_OFFSET_PX: f32 = 48.0;

/// Glance entrance slide-in duration (`0.34 s`, `EaseOutExpo`).
pub const GLANCE_ENTER_DURATION_S: f32 = 0.34;

/// Glance normal sleep slide-out duration (`0.26 s`, `EaseInOutCubic`).
pub const GLANCE_EXIT_DURATION_S: f32 = 0.26;

/// Glance brisk shake-damped sleep slide-out duration (`0.20 s`, `EaseOutExpo`).
pub const GLANCE_SHAKE_EXIT_DURATION_S: f32 = 0.20;

/// Glance promote-to-Active handoff fade-out duration (`0.20 s`, `EaseOutCubic`).
pub const GLANCE_PROMOTE_EXIT_DURATION_S: f32 = 0.20;

/// Animation and idle-timeout controller for the split-slide [`PowerState::Glance`] overlay.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GlanceState {
    /// Normalized visibility & slide progress (`0.0` = off-screen hidden, `1.0` = fully visible).
    slide_tween: Tween,
    /// Elapsed idle seconds while in [`PowerState::Glance`].
    idle_elapsed_s: f32,
    /// Configured auto-sleep timeout in seconds (`4.5 s` default).
    timeout_s: f32,
    /// Whether the current exit animation is shake-damped (`ShakeSleep`).
    shake_exit: bool,
    /// Elapsed time during shake-damped exit for damped horizontal tremor.
    shake_elapsed_s: f32,
}

impl Default for GlanceState {
    fn default() -> Self {
        Self::new()
    }
}

impl GlanceState {
    /// Construct a hidden, settled [`GlanceState`].
    pub const fn new() -> Self {
        Self {
            slide_tween: Tween::completed(0.0),
            idle_elapsed_s: 0.0,
            timeout_s: DEFAULT_GLANCE_TIMEOUT_S,
            shake_exit: false,
            shake_elapsed_s: 0.0,
        }
    }

    /// Override the Glance idle auto-sleep timeout (in seconds).
    pub fn set_timeout_s(&mut self, timeout_s: f32) {
        if timeout_s.is_finite() && timeout_s > 0.1 {
            self.timeout_s = timeout_s;
        }
    }

    /// Configured auto-sleep timeout in seconds.
    #[inline]
    pub const fn timeout_s(&self) -> f32 {
        self.timeout_s
    }

    /// Elapsed idle time in seconds while in [`PowerState::Glance`].
    #[inline]
    pub const fn idle_elapsed_s(&self) -> f32 {
        self.idle_elapsed_s
    }

    /// Remaining seconds before Glance auto-sleeps (`0.0` once expired).
    #[inline]
    pub fn remaining_idle_s(&self) -> f32 {
        let rem = self.timeout_s - self.idle_elapsed_s;
        if rem > 0.0 { rem } else { 0.0 }
    }

    /// Begin or restart the split-slide entrance (`-48 px` / `+48 px` -> `0 px` with `EaseOutExpo`)
    /// and reset the `4.5 s` idle timer.
    pub fn start_enter(&mut self) {
        let cur = self.progress();
        self.slide_tween
            .start(cur, 1.0, GLANCE_ENTER_DURATION_S, EaseKind::EaseOutExpo);
        self.idle_elapsed_s = 0.0;
        self.shake_exit = false;
        self.shake_elapsed_s = 0.0;
    }

    /// Restart the `4.5 s` idle countdown without resetting an already-visible bar.
    pub fn reset_idle_timer(&mut self) {
        self.idle_elapsed_s = 0.0;
        if self.slide_tween.to() < 0.5 {
            self.start_enter();
        }
    }

    /// Begin the nonlinear split-slide exit back to [`PowerState::Off`].
    ///
    /// When `shaken` is `true` (`ShakeSleep`), uses a brisker duration with subtle
    /// damped horizontal shake attenuation.
    pub fn start_exit_to_sleep(&mut self, shaken: bool) {
        let cur = self.progress();
        if cur <= 0.005 {
            self.hide_immediate();
            return;
        }
        let (dur, ease) = if shaken {
            (GLANCE_SHAKE_EXIT_DURATION_S, EaseKind::EaseOutExpo)
        } else {
            (GLANCE_EXIT_DURATION_S, EaseKind::EaseInOutCubic)
        };
        self.slide_tween.start(cur, 0.0, dur, ease);
        self.shake_exit = shaken;
        self.shake_elapsed_s = 0.0;
    }

    /// Begin a smooth slide-out when promoting [`PowerState::Glance`] into [`PowerState::Active`].
    pub fn start_exit_to_active(&mut self) {
        let cur = self.progress();
        if cur <= 0.005 {
            self.hide_immediate();
            return;
        }
        self.slide_tween
            .start(cur, 0.0, GLANCE_PROMOTE_EXIT_DURATION_S, EaseKind::EaseOutCubic);
        self.shake_exit = false;
        self.shake_elapsed_s = 0.0;
    }

    /// Immediately hide Glance with zero animation (used for hard temple-fold power cut).
    pub fn hide_immediate(&mut self) {
        self.slide_tween.snap(0.0);
        self.idle_elapsed_s = 0.0;
        self.shake_exit = false;
        self.shake_elapsed_s = 0.0;
    }

    /// Advance Glance animations and (when `in_glance` is `true`) the idle timeout timer.
    ///
    /// Returns `true` on the tick when the idle timer expires and requests transitioning
    /// into [`PowerState::Off`].
    pub fn tick(&mut self, dt_s: f32, in_glance: bool) -> bool {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return false;
        }
        self.slide_tween.step(dt_s);
        if self.shake_exit {
            self.shake_elapsed_s += dt_s;
            if self.slide_tween.is_done() {
                self.shake_exit = false;
            }
        }
        if in_glance {
            self.idle_elapsed_s += dt_s;
            if self.idle_elapsed_s >= self.timeout_s {
                self.start_exit_to_sleep(false);
                return true;
            }
        }
        false
    }

    /// Current normalized visibility & slide progress in `[0.0, 1.0]`.
    #[inline]
    pub fn progress(&self) -> f32 {
        clamp01(self.slide_tween.value())
    }

    /// Horizontal offset in pixels for the LEFT time+date group (`-48.0 px -> 0.0 px`).
    #[inline]
    pub fn left_offset_x(&self) -> f32 {
        lerp(-GLANCE_SLIDE_OFFSET_PX, 0.0, self.progress()) + self.shake_offset_x()
    }

    /// Horizontal offset in pixels for the RIGHT unread+battery group (`+48.0 px -> 0.0 px`).
    #[inline]
    pub fn right_offset_x(&self) -> f32 {
        lerp(GLANCE_SLIDE_OFFSET_PX, 0.0, self.progress()) + self.shake_offset_x()
    }

    /// Normalized opacity in `[0.0, 1.0]`.
    #[inline]
    pub fn opacity(&self) -> f32 {
        self.progress()
    }

    /// Returns `true` while any Glance pixels remain visible (active OR sliding out).
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.progress() > 0.005 || !self.slide_tween.is_done()
    }

    /// Returns `true` while the split-slide entrance or exit tween is actively moving.
    #[inline]
    pub fn is_animating(&self) -> bool {
        !self.slide_tween.is_done()
    }

    /// Contribute Glance visual state to [`StateHasher`] for power-saving dirty tracking.
    pub fn state_hash(&self, h: &mut StateHasher) {
        h.write_bool(self.is_visible());
        h.write_f32_quantized(self.progress(), 0.004);
        h.write_bool(self.shake_exit);
    }

    #[inline]
    fn shake_offset_x(&self) -> f32 {
        if !self.shake_exit || self.slide_tween.is_done() {
            return 0.0;
        }
        let t = clamp01(self.shake_elapsed_s / GLANCE_SHAKE_EXIT_DURATION_S);
        libm::sinf(t * 26.0) * (1.0 - t) * 6.0
    }

    /// Render the restrained split-slide Glance top bar and optional faint live footer.
    ///
    /// `dim_multiplier` (`0.0..=1.0`) softly attenuates the top bar when a top-layer
    /// notification toast overlaps it.
    pub fn render<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        dim_multiplier: f32,
    ) {
        let p = self.progress();
        if p <= 0.005 {
            return;
        }
        let base_opacity = clamp01(p * clamp01(dim_multiplier));
        if base_opacity <= 0.005 {
            return;
        }

        let left_dx = self.left_offset_x();
        let right_dx = self.right_offset_x();

        // ------------------------------------------------------------------
        // LEFT side: Time (HH:MM) + Date (MM/DD 周X), sliding in from -48px
        // ------------------------------------------------------------------
        let left_props = VisualProps::IDENTITY
            .with_depth(depth::SURFACE)
            .with_offset(left_dx, 0.0)
            .with_opacity(base_opacity);

        painter.with_layer(left_props, |p_left| {
            let mut time_buf: String<8> = String::new();
            let _ = write!(time_buf, "{:02}:{:02}", sys.hour, sys.minute);
            p_left.draw_text(
                time_buf.as_str(),
                18.0,
                22.0,
                22,
                luma::BRIGHT,
                255,
                TextAlign::Left,
            );

            let mut date_buf: String<20> = String::new();
            let wd = sys.weekday_zh();
            if wd.is_empty() {
                let _ = write!(date_buf, "{:02}/{:02}", sys.month, sys.day);
            } else {
                let _ = write!(date_buf, "{:02}/{:02} {}", sys.month, sys.day, wd);
            }
            p_left.draw_text(
                date_buf.as_str(),
                88.0,
                24.0,
                12,
                luma::DIM,
                235,
                TextAlign::Left,
            );
        });

        // ------------------------------------------------------------------
        // RIGHT side: Unread icons + Phone battery + Glasses battery (+48px)
        // ------------------------------------------------------------------
        let right_props = VisualProps::IDENTITY
            .with_depth(depth::SURFACE)
            .with_offset(right_dx, 0.0)
            .with_opacity(base_opacity);

        painter.with_layer(right_props, |p_right| {
            let mut cursor_x = VIEWPORT_W - 18.0;
            let bar_cy = 22.0;

            // 1. Glasses battery (minimum of left/right earpieces for honest worst-case)
            let glasses_pct = sys.battery_left_pct.min(sys.battery_right_pct);
            let mut g_pct_buf: String<6> = String::new();
            let _ = write!(g_pct_buf, "{}%", glasses_pct);
            p_right.draw_text(
                g_pct_buf.as_str(),
                cursor_x,
                bar_cy,
                11,
                luma::TEXT,
                240,
                TextAlign::Right,
            );
            cursor_x -= 32.0;

            draw_minimal_battery(
                p_right,
                cursor_x - 20.0,
                bar_cy - 5.0,
                20.0,
                10.0,
                glasses_pct,
                false,
                luma::TEXT,
                235,
            );
            cursor_x -= 28.0;

            p_right.draw_icon(Icon::Glasses, cursor_x - 6.0, bar_cy, 13.0, 0.0, luma::DIM, 225);
            cursor_x -= 20.0;

            // 2. Phone battery (when connected or known)
            if sys.ble_connected || sys.phone_battery_pct > 0 {
                let mut p_pct_buf: String<6> = String::new();
                let _ = write!(p_pct_buf, "{}%", sys.phone_battery_pct);
                p_right.draw_text(
                    p_pct_buf.as_str(),
                    cursor_x,
                    bar_cy,
                    11,
                    luma::DIM,
                    220,
                    TextAlign::Right,
                );
                cursor_x -= 30.0;

                draw_minimal_battery(
                    p_right,
                    cursor_x - 18.0,
                    bar_cy - 4.5,
                    18.0,
                    9.0,
                    sys.phone_battery_pct,
                    sys.phone_charging,
                    luma::DIM,
                    220,
                );
                cursor_x -= 24.0;

                p_right.draw_icon(Icon::Phone, cursor_x - 5.0, bar_cy, 12.0, 0.0, luma::DIM, 215);
                cursor_x -= 18.0;
            }

            // 3. Bluetooth status glyph (subtle)
            let bt_icon = if sys.ble_connected {
                Icon::Bluetooth
            } else {
                Icon::BluetoothOff
            };
            let bt_luma = if sys.ble_connected {
                luma::DIM
            } else {
                luma::SUBTLE
            };
            p_right.draw_icon(bt_icon, cursor_x - 5.0, bar_cy, 12.0, 0.0, bt_luma, 210);
            cursor_x -= 18.0;

            // 4. Unread notification app icons (up to 4 unique recent kinds)
            let unread_slots = (sys.unread_count as usize).min(sys.unread_apps.len());
            if unread_slots > 0 {
                // Tiny separator hairline dot
                p_right.fill_circle(cursor_x, bar_cy, 1.2, luma::SUBTLE, 200);
                cursor_x -= 12.0;

                let mut seen_mask: u8 = 0;
                for i in 0..unread_slots {
                    let kind = sys.unread_apps[i];
                    let bit = 1u8 << (kind.to_u8() & 7);
                    if (seen_mask & bit) != 0 {
                        continue;
                    }
                    seen_mask |= bit;
                    let icon = notify_kind_icon(kind);
                    p_right.draw_icon(icon, cursor_x - 6.0, bar_cy, 13.0, 0.0, luma::BRIGHT, 240);
                    cursor_x -= 18.0;
                }
            }
        });

        // ------------------------------------------------------------------
        // Optional ultra-faint live navigation / music footer line
        // ------------------------------------------------------------------
        let footer = if !sys.live_nav_hint.is_empty() {
            Some((Icon::NavCompass, sys.live_nav_hint.as_str()))
        } else if !sys.live_music_hint.is_empty() {
            Some((Icon::MusicNote, sys.live_music_hint.as_str()))
        } else {
            None
        };

        if let Some((icon, text)) = footer {
            let footer_dy = lerp(12.0, 0.0, p);
            let footer_props = VisualProps::IDENTITY
                .with_depth(depth::CHROME)
                .with_offset(self.shake_offset_x(), footer_dy)
                .with_opacity(p * 0.72);

            painter.with_layer(footer_props, |pf| {
                let y = VIEWPORT_H - 18.0;
                let (tw, _) = pf.measure_text(text, 11);
                let icon_sz = 12.0;
                let gap = 6.0;
                let total_w = icon_sz + gap + tw;
                let start_x = VIEWPORT_CX - total_w * 0.5;
                pf.draw_icon(
                    icon,
                    start_x + icon_sz * 0.5,
                    y,
                    icon_sz,
                    0.0,
                    luma::DIM,
                    210,
                );
                pf.draw_text(
                    text,
                    start_x + icon_sz + gap,
                    y,
                    11,
                    luma::DIM,
                    210,
                    TextAlign::Left,
                );
            });
        }
    }
}

/// Map a protocol [`NotifyAppKind`] to its minimalist vector [`Icon`].
#[inline]
pub const fn notify_kind_icon(kind: NotifyAppKind) -> Icon {
    match kind {
        NotifyAppKind::WeChat => Icon::WeChat,
        NotifyAppKind::Lark | NotifyAppKind::Sms => Icon::Message,
        NotifyAppKind::Calendar => Icon::Calendar,
        NotifyAppKind::PhoneCall => Icon::Phone,
        NotifyAppKind::Navigation => Icon::NavCompass,
        NotifyAppKind::Music => Icon::MusicNote,
        NotifyAppKind::Generic => Icon::Notification,
    }
}
