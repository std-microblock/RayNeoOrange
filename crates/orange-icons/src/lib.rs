#![cfg_attr(not(test), no_std)]
//! Minimalist, de-cardified `24 × 24` normalized vector icon library for monochrome green
//! AR waveguide HUDs (`RayNeoOrange OS`).
//!
//! # Coordinate System
//! - Normalized centered grid spanning `-12.0..=12.0` on both axes (`ICON_GRID_SIZE = 24.0`),
//!   with `(0.0, 0.0)` at the optical center of each glyph.
//! - `+X` points right, `+Y` points down (standard screen / `orange-gpu` / Canvas2D convention).
//! - Angles in [`IconSink::stroke_arc`] are in radians: `0.0` is `+X` (3 o'clock),
//!   `+FRAC_PI_2` is `+Y` (6 o'clock), and positive `sweep_rad` sweeps clockwise in Y-down space.
//! - Stroke widths `w` are expressed in normalized `24 × 24` units (typically `1.5..=2.0`) and
//!   should be scaled by `target_size_px / 24.0` by the consuming backend (or via [`TransformSink`]).
//!
//! # Zero-Allocation Backend Integration
//! Implement [`IconSink`] for any vector renderer (hardware `orange-gpu::PathBuf`, PC simulator
//! canvas, SVG exporter, etc.) and call [`emit_icon`].

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use libm::{cosf, sinf};

mod apps;
mod media;
mod nav;
mod status;

#[cfg(test)]
mod tests;

/// Nominal icon coordinate grid width/height (`24.0 × 24.0`, spanning `-12.0..=12.0`).
pub const ICON_GRID_SIZE: f32 = 24.0;

/// Half-extent of the normalized icon coordinate space (`[-12.0, 12.0]`).
pub const ICON_HALF_EXTENT: f32 = 12.0;

/// Default thin optical stroke width in `24 × 24` normalized units for AR waveguide clarity.
pub const DEFAULT_STROKE_WIDTH: f32 = 1.8;

/// Standard cubic Bézier approximation factor for a 90° circular quarter-arc (`4*(sqrt(2)-1)/3`).
pub const KAPPA: f32 = 0.552_284_8;

/// Complete catalog of normalized vector HUD icons for RayNeoOrange OS.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Icon {
    // --- Navigation (10) ---
    NavCompass,
    NavStraight,
    NavTurnRight,
    NavTurnLeft,
    NavSlightRight,
    NavSlightLeft,
    NavUturn,
    NavArrive,
    PoiDiamond,
    EgoArrow,

    // --- Apps: 4-in-1 Spatial Hub (8) ---
    AppNav,
    AppReader,
    AppMusic,
    AppSettings,
    AppClock,
    AppTimer,
    AppTeleprompter,
    AppHome,

    // --- Media (6) ---
    Play,
    Pause,
    SkipPrev,
    SkipNext,
    MusicNote,
    Volume,

    // --- Status / Quick Panel (24) ---
    Bluetooth,
    BluetoothOff,
    Phone,
    Glasses,
    Battery,
    BatteryCharging,
    Brightness,
    FocusDepth,
    HeadUp,
    HeadDown,
    DoNotDisturb,
    SleepMoon,
    PowerOff,
    Handoff,
    Notification,
    WeChat,
    Message,
    Calendar,
    Check,
    Close,
    ChevronRight,
    BackArrow,
    Warning,
    Rollback,
}

/// Every icon variant in [`Icon`], ordered by category.
pub const ALL_ICONS: &[Icon] = &[
    // Navigation
    Icon::NavCompass,
    Icon::NavStraight,
    Icon::NavTurnRight,
    Icon::NavTurnLeft,
    Icon::NavSlightRight,
    Icon::NavSlightLeft,
    Icon::NavUturn,
    Icon::NavArrive,
    Icon::PoiDiamond,
    Icon::EgoArrow,
    // Apps
    Icon::AppNav,
    Icon::AppReader,
    Icon::AppMusic,
    Icon::AppSettings,
    Icon::AppClock,
    Icon::AppTimer,
    Icon::AppTeleprompter,
    Icon::AppHome,
    // Media
    Icon::Play,
    Icon::Pause,
    Icon::SkipPrev,
    Icon::SkipNext,
    Icon::MusicNote,
    Icon::Volume,
    // Status / Quick Panel
    Icon::Bluetooth,
    Icon::BluetoothOff,
    Icon::Phone,
    Icon::Glasses,
    Icon::Battery,
    Icon::BatteryCharging,
    Icon::Brightness,
    Icon::FocusDepth,
    Icon::HeadUp,
    Icon::HeadDown,
    Icon::DoNotDisturb,
    Icon::SleepMoon,
    Icon::PowerOff,
    Icon::Handoff,
    Icon::Notification,
    Icon::WeChat,
    Icon::Message,
    Icon::Calendar,
    Icon::Check,
    Icon::Close,
    Icon::ChevronRight,
    Icon::BackArrow,
    Icon::Warning,
    Icon::Rollback,
];

impl Icon {
    /// Return the stable kebab/snake identifier string for this icon.
    #[inline]
    pub const fn name(self) -> &'static str {
        icon_name(self)
    }

    /// Emit this icon's normalized `[-12.0, 12.0]` vector geometry into `sink`.
    #[inline]
    pub fn emit(self, sink: &mut impl IconSink) {
        emit_icon(self, sink);
    }
}

/// Return a stable human-readable identifier for `icon`.
pub const fn icon_name(icon: Icon) -> &'static str {
    match icon {
        Icon::NavCompass => "nav_compass",
        Icon::NavStraight => "nav_straight",
        Icon::NavTurnRight => "nav_turn_right",
        Icon::NavTurnLeft => "nav_turn_left",
        Icon::NavSlightRight => "nav_slight_right",
        Icon::NavSlightLeft => "nav_slight_left",
        Icon::NavUturn => "nav_uturn",
        Icon::NavArrive => "nav_arrive",
        Icon::PoiDiamond => "poi_diamond",
        Icon::EgoArrow => "ego_arrow",
        Icon::AppNav => "app_nav",
        Icon::AppReader => "app_reader",
        Icon::AppMusic => "app_music",
        Icon::AppSettings => "app_settings",
        Icon::AppClock => "app_clock",
        Icon::AppTimer => "app_timer",
        Icon::AppTeleprompter => "app_teleprompter",
        Icon::AppHome => "app_home",
        Icon::Play => "play",
        Icon::Pause => "pause",
        Icon::SkipPrev => "skip_prev",
        Icon::SkipNext => "skip_next",
        Icon::MusicNote => "music_note",
        Icon::Volume => "volume",
        Icon::Bluetooth => "bluetooth",
        Icon::BluetoothOff => "bluetooth_off",
        Icon::Phone => "phone",
        Icon::Glasses => "glasses",
        Icon::Battery => "battery",
        Icon::BatteryCharging => "battery_charging",
        Icon::Brightness => "brightness",
        Icon::FocusDepth => "focus_depth",
        Icon::HeadUp => "head_up",
        Icon::HeadDown => "head_down",
        Icon::DoNotDisturb => "do_not_disturb",
        Icon::SleepMoon => "sleep_moon",
        Icon::PowerOff => "power_off",
        Icon::Handoff => "handoff",
        Icon::Notification => "notification",
        Icon::WeChat => "wechat",
        Icon::Message => "message",
        Icon::Calendar => "calendar",
        Icon::Check => "check",
        Icon::Close => "close",
        Icon::ChevronRight => "chevron_right",
        Icon::BackArrow => "back_arrow",
        Icon::Warning => "warning",
        Icon::Rollback => "rollback",
    }
}

/// Zero-allocation vector sink trait implemented by rendering backends
/// (such as `orange-gpu::PathBuf` on firmware or a 2D canvas on desktop simulators).
///
/// Only the 8 core path/stroke primitives (`move_to`, `line_to`, `quad_to`, `cubic_to`,
/// `close`, `stroke_line`, `stroke_circle`, `stroke_arc`) are required; higher-level
/// primitives (`stroke_polyline`, `stroke_quad`, `stroke_cubic`, `stroke_rounded_rect`,
/// `fill_circle`, `fill_poly`, `fill_rounded_rect`) have zero-allocation default
/// implementations and may be overridden for native backend acceleration.
pub trait IconSink {
    /// Begin a filled subpath sequence (paired with [`end_fill`](Self::end_fill)).
    fn begin_fill(&mut self) {}

    /// Move the active fill subpath cursor to `(x, y)`.
    fn move_to(&mut self, x: f32, y: f32);

    /// Append a line segment to `(x, y)` in the active fill subpath.
    fn line_to(&mut self, x: f32, y: f32);

    /// Append a quadratic Bézier curve with control `(cx, cy)` to `(x, y)`.
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32);

    /// Append a cubic Bézier curve with controls `(c1x, c1y)`, `(c2x, c2y)` to `(x, y)`.
    fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32);

    /// Close the active fill subpath.
    fn close(&mut self);

    /// Finish and commit the filled subpath sequence started by [`begin_fill`](Self::begin_fill).
    fn end_fill(&mut self) {}

    /// Draw a round-capped stroked line from `(x0, y0)` to `(x1, y1)` with relative width `w`.
    fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32);

    /// Draw a stroked circle centered at `(cx, cy)` with centerline radius `r` and width `w`.
    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, w: f32);

    /// Draw a stroked circular arc centered at `(cx, cy)` with centerline radius `r`,
    /// start angle `start_rad` (`0` = `+X`, `+PI/2` = `+Y`), positive clockwise `sweep_rad`,
    /// and relative stroke width `w`.
    fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        w: f32,
    );

    /// Draw a stroked open or closed polyline through `pts` with relative width `w`.
    fn stroke_polyline(&mut self, pts: &[(f32, f32)], w: f32, closed: bool) {
        if pts.len() < 2 || w <= 0.0 {
            return;
        }
        for i in 0..(pts.len() - 1) {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[i + 1];
            self.stroke_line(x0, y0, x1, y1, w);
        }
        if closed && pts.len() >= 3 {
            let (x0, y0) = pts[pts.len() - 1];
            let (x1, y1) = pts[0];
            self.stroke_line(x0, y0, x1, y1, w);
        }
    }

    /// Draw a stroked quadratic Bézier curve from `(x0, y0)` through control `(cx, cy)` to `(x1, y1)`.
    /// Default implementation subdivides into 8 segments on the stack with zero allocation.
    #[allow(clippy::too_many_arguments)]
    fn stroke_quad(&mut self, x0: f32, y0: f32, cx: f32, cy: f32, x1: f32, y1: f32, w: f32) {
        if w <= 0.0 {
            return;
        }
        const STEPS: usize = 8;
        let mut pts = [(0.0f32, 0.0f32); STEPS + 1];
        for (i, slot) in pts.iter_mut().enumerate() {
            let t = (i as f32) / (STEPS as f32);
            let mt = 1.0 - t;
            let x = mt * mt * x0 + 2.0 * mt * t * cx + t * t * x1;
            let y = mt * mt * y0 + 2.0 * mt * t * cy + t * t * y1;
            *slot = (x, y);
        }
        self.stroke_polyline(&pts, w, false);
    }

    /// Draw a stroked cubic Bézier curve with relative width `w`.
    /// Default implementation subdivides into 10 segments on the stack with zero allocation.
    #[allow(clippy::too_many_arguments)]
    fn stroke_cubic(
        &mut self,
        x0: f32,
        y0: f32,
        c1x: f32,
        c1y: f32,
        c2x: f32,
        c2y: f32,
        x1: f32,
        y1: f32,
        w: f32,
    ) {
        if w <= 0.0 {
            return;
        }
        const STEPS: usize = 10;
        let mut pts = [(0.0f32, 0.0f32); STEPS + 1];
        for (i, slot) in pts.iter_mut().enumerate() {
            let t = (i as f32) / (STEPS as f32);
            let mt = 1.0 - t;
            let mt2 = mt * mt;
            let t2 = t * t;
            let x = mt2 * mt * x0 + 3.0 * mt2 * t * c1x + 3.0 * mt * t2 * c2x + t2 * t * x1;
            let y = mt2 * mt * y0 + 3.0 * mt2 * t * c1y + 3.0 * mt * t2 * c2y + t2 * t * y1;
            *slot = (x, y);
        }
        self.stroke_polyline(&pts, w, false);
    }

    /// Draw a stroked rounded rectangle whose centerline spans `(x, y)` to `(x + rw, y + rh)`
    /// with corner radius `r` and relative stroke width `w`.
    fn stroke_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32, w: f32) {
        if rw <= 0.0 || rh <= 0.0 || w <= 0.0 {
            return;
        }
        let max_r = 0.5 * if rw < rh { rw } else { rh };
        let r = r.clamp(0.0, max_r);
        if r <= 0.05 {
            let pts = [(x, y), (x + rw, y), (x + rw, y + rh), (x, y + rh)];
            self.stroke_polyline(&pts, w, true);
            return;
        }
        let x0 = x;
        let y0 = y;
        let x1 = x + rw;
        let y1 = y + rh;
        if x1 - r > x0 + r + 1e-3 {
            self.stroke_line(x0 + r, y0, x1 - r, y0, w);
            self.stroke_line(x1 - r, y1, x0 + r, y1, w);
        }
        if y1 - r > y0 + r + 1e-3 {
            self.stroke_line(x1, y0 + r, x1, y1 - r, w);
            self.stroke_line(x0, y1 - r, x0, y0 + r, w);
        }
        self.stroke_arc(x1 - r, y0 + r, r, -FRAC_PI_2, FRAC_PI_2, w);
        self.stroke_arc(x1 - r, y1 - r, r, 0.0, FRAC_PI_2, w);
        self.stroke_arc(x0 + r, y1 - r, r, FRAC_PI_2, FRAC_PI_2, w);
        self.stroke_arc(x0 + r, y0 + r, r, PI, FRAC_PI_2, w);
    }

    /// Draw a filled circle centered at `(cx, cy)` with radius `r`.
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32) {
        if r <= 0.0 {
            return;
        }
        let k = r * KAPPA;
        self.begin_fill();
        self.move_to(cx + r, cy);
        self.cubic_to(cx + r, cy + k, cx + k, cy + r, cx, cy + r);
        self.cubic_to(cx - k, cy + r, cx - r, cy + k, cx - r, cy);
        self.cubic_to(cx - r, cy - k, cx - k, cy - r, cx, cy - r);
        self.cubic_to(cx + k, cy - r, cx + r, cy - k, cx + r, cy);
        self.close();
        self.end_fill();
    }

    /// Draw a filled polygon through `pts` (clockwise in Y-down coordinates).
    fn fill_poly(&mut self, pts: &[(f32, f32)]) {
        if pts.len() < 3 {
            return;
        }
        self.begin_fill();
        self.move_to(pts[0].0, pts[0].1);
        for &(x, y) in &pts[1..] {
            self.line_to(x, y);
        }
        self.close();
        self.end_fill();
    }

    /// Draw a filled rounded rectangle spanning `(x, y)` to `(x + rw, y + rh)` with corner radius `r`.
    fn fill_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32) {
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let max_r = 0.5 * if rw < rh { rw } else { rh };
        let r = r.clamp(0.0, max_r);
        let x0 = x;
        let y0 = y;
        let x1 = x + rw;
        let y1 = y + rh;
        self.begin_fill();
        if r <= 0.05 {
            self.move_to(x0, y0);
            self.line_to(x1, y0);
            self.line_to(x1, y1);
            self.line_to(x0, y1);
        } else {
            let k = r * KAPPA;
            self.move_to(x0 + r, y0);
            self.line_to(x1 - r, y0);
            self.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
            self.line_to(x1, y1 - r);
            self.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
            self.line_to(x0 + r, y1);
            self.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
            self.line_to(x0, y0 + r);
            self.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
        }
        self.close();
        self.end_fill();
    }
}

/// Zero-allocation affine adapter that scales, optionally rotates, and translates an icon's
/// normalized `[-12.0, 12.0]` primitives into target screen coordinates on the fly.
pub struct TransformSink<'a, S: IconSink> {
    inner: &'a mut S,
    cx: f32,
    cy: f32,
    scale: f32,
    angle_rad: f32,
    cos_a: f32,
    sin_a: f32,
    rotated: bool,
}

impl<'a, S: IconSink> TransformSink<'a, S> {
    /// Construct a translation + uniform-scale sink mapping `(0, 0)` to `(cx, cy)`.
    #[inline]
    pub fn new(inner: &'a mut S, cx: f32, cy: f32, scale: f32) -> Self {
        Self {
            inner,
            cx,
            cy,
            scale,
            angle_rad: 0.0,
            cos_a: 1.0,
            sin_a: 0.0,
            rotated: false,
        }
    }

    /// Construct a sink targeting an icon centered at `(cx, cy)` with pixel diameter `size_px`.
    #[inline]
    pub fn for_size(inner: &'a mut S, cx: f32, cy: f32, size_px: f32) -> Self {
        Self::new(inner, cx, cy, size_px / ICON_GRID_SIZE)
    }

    /// Construct a sink centered at `(cx, cy)` with pixel diameter `size_px` and clockwise
    /// rotation `angle_rad` (in Y-down screen coordinates).
    #[inline]
    pub fn rotated(inner: &'a mut S, cx: f32, cy: f32, size_px: f32, angle_rad: f32) -> Self {
        let scale = size_px / ICON_GRID_SIZE;
        let rotated = angle_rad != 0.0;
        let (cos_a, sin_a) = if rotated {
            (cosf(angle_rad), sinf(angle_rad))
        } else {
            (1.0, 0.0)
        };
        Self {
            inner,
            cx,
            cy,
            scale,
            angle_rad,
            cos_a,
            sin_a,
            rotated,
        }
    }

    #[inline]
    fn xform(&self, x: f32, y: f32) -> (f32, f32) {
        if self.rotated {
            let rx = (x * self.cos_a - y * self.sin_a) * self.scale;
            let ry = (x * self.sin_a + y * self.cos_a) * self.scale;
            (self.cx + rx, self.cy + ry)
        } else {
            (self.cx + x * self.scale, self.cy + y * self.scale)
        }
    }
}

impl<S: IconSink> IconSink for TransformSink<'_, S> {
    #[inline]
    fn begin_fill(&mut self) {
        self.inner.begin_fill();
    }

    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        let (tx, ty) = self.xform(x, y);
        self.inner.move_to(tx, ty);
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        let (tx, ty) = self.xform(x, y);
        self.inner.line_to(tx, ty);
    }

    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (tcx, tcy) = self.xform(cx, cy);
        let (tx, ty) = self.xform(x, y);
        self.inner.quad_to(tcx, tcy, tx, ty);
    }

    #[inline]
    fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let (tc1x, tc1y) = self.xform(c1x, c1y);
        let (tc2x, tc2y) = self.xform(c2x, c2y);
        let (tx, ty) = self.xform(x, y);
        self.inner.cubic_to(tc1x, tc1y, tc2x, tc2y, tx, ty);
    }

    #[inline]
    fn close(&mut self) {
        self.inner.close();
    }

    #[inline]
    fn end_fill(&mut self) {
        self.inner.end_fill();
    }

    #[inline]
    fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        let (tx0, ty0) = self.xform(x0, y0);
        let (tx1, ty1) = self.xform(x1, y1);
        self.inner.stroke_line(tx0, ty0, tx1, ty1, w * self.scale);
    }

    #[inline]
    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, w: f32) {
        let (tcx, tcy) = self.xform(cx, cy);
        self.inner
            .stroke_circle(tcx, tcy, r * self.scale, w * self.scale);
    }

    #[inline]
    fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        w: f32,
    ) {
        let (tcx, tcy) = self.xform(cx, cy);
        self.inner.stroke_arc(
            tcx,
            tcy,
            r * self.scale,
            start_rad + self.angle_rad,
            sweep_rad,
            w * self.scale,
        );
    }

    #[inline]
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32) {
        let (tcx, tcy) = self.xform(cx, cy);
        self.inner.fill_circle(tcx, tcy, r * self.scale);
    }

    fn stroke_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32, w: f32) {
        if !self.rotated {
            let (tx, ty) = self.xform(x, y);
            self.inner.stroke_rounded_rect(
                tx,
                ty,
                rw * self.scale,
                rh * self.scale,
                r * self.scale,
                w * self.scale,
            );
        } else {
            // Decompose into rotated straight edges + corner arcs through `self`.
            let max_r = 0.5 * if rw < rh { rw } else { rh };
            let r = r.clamp(0.0, max_r);
            if r <= 0.05 {
                let pts = [(x, y), (x + rw, y), (x + rw, y + rh), (x, y + rh)];
                self.stroke_polyline(&pts, w, true);
                return;
            }
            let x0 = x;
            let y0 = y;
            let x1 = x + rw;
            let y1 = y + rh;
            if x1 - r > x0 + r + 1e-3 {
                self.stroke_line(x0 + r, y0, x1 - r, y0, w);
                self.stroke_line(x1 - r, y1, x0 + r, y1, w);
            }
            if y1 - r > y0 + r + 1e-3 {
                self.stroke_line(x1, y0 + r, x1, y1 - r, w);
                self.stroke_line(x0, y1 - r, x0, y0 + r, w);
            }
            self.stroke_arc(x1 - r, y0 + r, r, -FRAC_PI_2, FRAC_PI_2, w);
            self.stroke_arc(x1 - r, y1 - r, r, 0.0, FRAC_PI_2, w);
            self.stroke_arc(x0 + r, y1 - r, r, FRAC_PI_2, FRAC_PI_2, w);
            self.stroke_arc(x0 + r, y0 + r, r, PI, FRAC_PI_2, w);
        }
    }

    fn fill_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32) {
        if !self.rotated {
            let (tx, ty) = self.xform(x, y);
            self.inner.fill_rounded_rect(
                tx,
                ty,
                rw * self.scale,
                rh * self.scale,
                r * self.scale,
            );
        } else {
            let max_r = 0.5 * if rw < rh { rw } else { rh };
            let r = r.clamp(0.0, max_r);
            let x0 = x;
            let y0 = y;
            let x1 = x + rw;
            let y1 = y + rh;
            self.begin_fill();
            if r <= 0.05 {
                self.move_to(x0, y0);
                self.line_to(x1, y0);
                self.line_to(x1, y1);
                self.line_to(x0, y1);
            } else {
                let k = r * KAPPA;
                self.move_to(x0 + r, y0);
                self.line_to(x1 - r, y0);
                self.cubic_to(x1 - r + k, y0, x1, y0 + r - k, x1, y0 + r);
                self.line_to(x1, y1 - r);
                self.cubic_to(x1, y1 - r + k, x1 - r + k, y1, x1 - r, y1);
                self.line_to(x0 + r, y1);
                self.cubic_to(x0 + r - k, y1, x0, y1 - r + k, x0, y1 - r);
                self.line_to(x0, y0 + r);
                self.cubic_to(x0, y0 + r - k, x0 + r - k, y0, x0 + r, y0);
            }
            self.close();
            self.end_fill();
        }
    }
}

/// Emit the normalized `[-12.0, 12.0]` vector geometry for `icon` into `sink`.
pub fn emit_icon(icon: Icon, sink: &mut impl IconSink) {
    match icon {
        Icon::NavCompass
        | Icon::NavStraight
        | Icon::NavTurnRight
        | Icon::NavTurnLeft
        | Icon::NavSlightRight
        | Icon::NavSlightLeft
        | Icon::NavUturn
        | Icon::NavArrive
        | Icon::PoiDiamond
        | Icon::EgoArrow => nav::emit_nav(icon, sink),

        Icon::AppNav
        | Icon::AppReader
        | Icon::AppMusic
        | Icon::AppSettings
        | Icon::AppClock
        | Icon::AppTimer
        | Icon::AppTeleprompter
        | Icon::AppHome => apps::emit_app(icon, sink),

        Icon::Play
        | Icon::Pause
        | Icon::SkipPrev
        | Icon::SkipNext
        | Icon::MusicNote
        | Icon::Volume => media::emit_media(icon, sink),

        _ => status::emit_status(icon, sink),
    }
}

/// Return positive clockwise angular sweep in `(0, TAU]` from `start` to `end` (Y-down radians).
#[inline]
pub(crate) fn cw_sweep(start: f32, end: f32) -> f32 {
    let mut s = (end - start) % TAU;
    if s <= 0.0 {
        s += TAU;
    }
    s
}
