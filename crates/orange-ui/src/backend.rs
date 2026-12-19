//! Backend-agnostic 2.5D stereoscopic rendering abstraction & transform layer.
//!
//! Decouples RayNeoOrange OS views, widgets, and spatial choreography from the underlying
//! graphics backend (hardware `GC265` vector GPU on Cortex-M55 firmware, desktop host
//! simulator, or unit-test [`RenderBackend`] mocks).
//!
//! All coordinates are expressed in logical waveguide viewport space (`540.0 × 220.0`,
//! `+X` right, `+Y` down) with optical `Gray4`-aligned luminance (`0` = transparent air,
//! `255` = peak green waveguide luminance) and continuous binocular depth planes.

use orange_anim::{clamp, clamp01};
use orange_icons::Icon;

/// Logical waveguide viewport width in pixels (`540.0`).
pub const VIEWPORT_W: f32 = 540.0;

/// Logical waveguide viewport height in pixels (`220.0`).
pub const VIEWPORT_H: f32 = 220.0;

/// Optical horizontal center of the waveguide viewport (`270.0`).
pub const VIEWPORT_CX: f32 = VIEWPORT_W * 0.5;

/// Optical vertical center of the waveguide viewport (`110.0`).
pub const VIEWPORT_CY: f32 = VIEWPORT_H * 0.5;

/// Full waveguide viewport bounds rectangle `(0, 0, 540, 220)`.
pub const VIEWPORT_RECT: RectF = RectF::new(0.0, 0.0, VIEWPORT_W, VIEWPORT_H);

/// Maximum nested [`VisualProps`] and clip-stack depth in [`StereoPainter`].
pub const MAX_LAYER_DEPTH: usize = 16;

/// Maximum stack-allocated transformed polygon vertices in [`StereoPainter`].
const MAX_POLY_VERTS: usize = 64;

/// Standard de-cardified binocular optical depth planes (continuous subpixel disparity per eye).
///
/// Higher values float closer to the wearer in stereoscopic convergence; `0.0` sits on
/// the base optical focal plane.
pub mod depth {
    /// Background ambient chrome, hairlines, and status anchors.
    pub const CHROME: f32 = 0.5;
    /// Primary content surfaces and ambient indicators.
    pub const SURFACE: f32 = 2.0;
    /// Elevated focal content, active panels, and popovers.
    pub const ELEVATED: f32 = 4.0;
    /// Actively hovered or magnetically focused interactive widgets.
    pub const HOVER: f32 = 5.8;
    /// Topmost floating IMU radial cursor plane.
    pub const CURSOR: f32 = 7.0;
}

/// Standard `Gray4`-friendly optical luminance constants (`k * 17` for `k` in `0..=15`).
///
/// Aligning flat surfaces to native 4-bit waveguide steps prevents spatial halftone speckle
/// while letting 16× AA and subpixel alpha blends use all 256 intermediate levels.
pub mod luma {
    /// Optically transparent black (`Gray4::0`).
    pub const BG: u8 = 0;
    /// Whisper-faint atmospheric tint (`Gray4::2`).
    pub const FAINT: u8 = 34;
    /// Subtle structural hairline or inactive indicator (`Gray4::4`).
    pub const SUBTLE: u8 = 68;
    /// Secondary caption or resting icon (`Gray4::7`).
    pub const DIM: u8 = 119;
    /// Primary readable body text and icons (`Gray4::11`).
    pub const TEXT: u8 = 187;
    /// Peak focal highlight and active accent (`Gray4::15`).
    pub const BRIGHT: u8 = 255;

    /// Smoothly interpolate between two 8-bit luminance values using `t` in `0.0..=1.0`.
    #[inline]
    pub fn lerp_luma(a: u8, b: u8, t: f32) -> u8 {
        let v = orange_anim::lerp(a as f32, b as f32, orange_anim::clamp01(t));
        orange_anim::clamp(libm::roundf(v), 0.0, 255.0) as u8
    }

    /// Modulate an 8-bit alpha channel by a normalized `opacity` factor in `0.0..=1.0`.
    #[inline]
    pub fn scale_alpha(alpha: u8, opacity: f32) -> u8 {
        let op = orange_anim::clamp01(opacity);
        if alpha == 0 || op <= 0.0 {
            return 0;
        }
        if op >= 1.0 {
            return alpha;
        }
        orange_anim::clamp(libm::roundf((alpha as f32) * op), 0.0, 255.0) as u8
    }
}

/// Horizontal text alignment relative to the anchor `x` coordinate.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum TextAlign {
    /// Text starts at `x` and extends rightward.
    #[default]
    Left,
    /// Text is horizontally centered around `x`.
    Center,
    /// Text ends at `x` and extends leftward.
    Right,
}

/// Floating-point axis-aligned rectangle in logical viewport coordinates.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct RectF {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl RectF {
    /// Empty zero-sized rectangle at the origin.
    pub const ZERO: Self = Self {
        x: 0.0,
        y: 0.0,
        w: 0.0,
        h: 0.0,
    };

    /// Construct a rectangle from top-left `(x, y)` and dimensions `(w, h)`.
    #[inline]
    pub const fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    /// Construct a rectangle centered at `(cx, cy)` with dimensions `(w, h)`.
    #[inline]
    pub const fn from_center(cx: f32, cy: f32, w: f32, h: f32) -> Self {
        Self {
            x: cx - w * 0.5,
            y: cy - h * 0.5,
            w,
            h,
        }
    }

    /// Construct a rectangle from corner coordinates `(x0, y0)` to `(x1, y1)`.
    #[inline]
    pub fn from_min_max(x0: f32, y0: f32, x1: f32, y1: f32) -> Self {
        let w = if x1 > x0 { x1 - x0 } else { 0.0 };
        let h = if y1 > y0 { y1 - y0 } else { 0.0 };
        Self { x: x0, y: y0, w, h }
    }

    /// Right edge (`x + w`).
    #[inline]
    pub const fn right(&self) -> f32 {
        self.x + self.w
    }

    /// Bottom edge (`y + h`).
    #[inline]
    pub const fn bottom(&self) -> f32 {
        self.y + self.h
    }

    /// Geometric center `(x + w / 2, y + h / 2)`.
    #[inline]
    pub const fn center(&self) -> (f32, f32) {
        (self.x + self.w * 0.5, self.y + self.h * 0.5)
    }

    /// Returns `true` when width or height is non-positive (or non-finite).
    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.x.is_finite()
            || !self.y.is_finite()
            || !self.w.is_finite()
            || !self.h.is_finite()
            || self.w <= 0.0
            || self.h <= 0.0
    }

    /// Returns `true` if point `(px, py)` lies inside or on the boundary of this rectangle.
    #[inline]
    pub fn contains(&self, px: f32, py: f32) -> bool {
        if self.is_empty() || !px.is_finite() || !py.is_finite() {
            return false;
        }
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }

    /// Return a new rectangle inset horizontally by `dx` and vertically by `dy` on each side.
    ///
    /// Width and height are clamped to `>= 0.0` (centered when over-inset).
    #[inline]
    pub fn inset(&self, dx: f32, dy: f32) -> Self {
        let new_w = self.w - 2.0 * dx;
        let new_h = self.h - 2.0 * dy;
        let (x, w) = if new_w > 0.0 {
            (self.x + dx, new_w)
        } else {
            (self.x + self.w * 0.5, 0.0)
        };
        let (y, h) = if new_h > 0.0 {
            (self.y + dy, new_h)
        } else {
            (self.y + self.h * 0.5, 0.0)
        };
        Self { x, y, w, h }
    }

    /// Return a rectangle inset uniformly by `d` on all four sides.
    #[inline]
    pub fn inset_uniform(&self, d: f32) -> Self {
        self.inset(d, d)
    }

    /// Return a rectangle expanded outward by `(dx, dy)` on each side.
    #[inline]
    pub fn expand(&self, dx: f32, dy: f32) -> Self {
        self.inset(-dx, -dy)
    }

    /// Return a rectangle translated by `(dx, dy)`.
    #[inline]
    pub const fn translate(&self, dx: f32, dy: f32) -> Self {
        Self {
            x: self.x + dx,
            y: self.y + dy,
            w: self.w,
            h: self.h,
        }
    }

    /// Return the overlapping intersection with `other`, or `None` if disjoint or empty.
    #[inline]
    pub fn intersect(&self, other: RectF) -> Option<RectF> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let x0 = if self.x > other.x { self.x } else { other.x };
        let y0 = if self.y > other.y { self.y } else { other.y };
        let x1 = if self.right() < other.right() {
            self.right()
        } else {
            other.right()
        };
        let y1 = if self.bottom() < other.bottom() {
            self.bottom()
        } else {
            other.bottom()
        };
        let w = x1 - x0;
        let h = y1 - y0;
        if w > 0.0 && h > 0.0 {
            Some(Self { x: x0, y: y0, w, h })
        } else {
            None
        }
    }

    /// Return the bounding union enclosing both `self` and `other`.
    #[inline]
    pub fn union(&self, other: RectF) -> RectF {
        if self.is_empty() {
            return other;
        }
        if other.is_empty() {
            return *self;
        }
        let x0 = if self.x < other.x { self.x } else { other.x };
        let y0 = if self.y < other.y { self.y } else { other.y };
        let x1 = if self.right() > other.right() {
            self.right()
        } else {
            other.right()
        };
        let y1 = if self.bottom() > other.bottom() {
            self.bottom()
        } else {
            other.bottom()
        };
        Self::from_min_max(x0, y0, x1, y1)
    }

    /// Euclidean distance from `(px, py)` to the nearest point on or inside this rectangle.
    ///
    /// Returns `0.0` when `(px, py)` is inside the rectangle.
    #[inline]
    pub fn distance_to_point(&self, px: f32, py: f32) -> f32 {
        let cx = clamp(px, self.x, self.right());
        let cy = clamp(py, self.y, self.bottom());
        libm::hypotf(px - cx, py - cy)
    }
}

/// 2.5D projective tilt angles (in radians) for spatial curved-screen and perspective layers.
#[derive(Debug, Clone, Copy, PartialEq, Default)]
pub struct Tilt25D {
    pub pitch_rad: f32,
    pub yaw_rad: f32,
    pub roll_rad: f32,
}

impl Tilt25D {
    /// Zero tilt (flat parallel to the optical waveguide plane).
    pub const ZERO: Self = Self {
        pitch_rad: 0.0,
        yaw_rad: 0.0,
        roll_rad: 0.0,
    };

    /// Construct a 2.5D tilt from `(pitch_rad, yaw_rad, roll_rad)`.
    #[inline]
    pub const fn new(pitch_rad: f32, yaw_rad: f32, roll_rad: f32) -> Self {
        Self {
            pitch_rad,
            yaw_rad,
            roll_rad,
        }
    }

    /// Combine two tilts additively.
    #[inline]
    pub const fn combine(&self, child: &Self) -> Self {
        Self {
            pitch_rad: self.pitch_rad + child.pitch_rad,
            yaw_rad: self.yaw_rad + child.yaw_rad,
            roll_rad: self.roll_rad + child.roll_rad,
        }
    }

    /// Returns `true` when all three tilt angles are zero (within `1e-5 rad`).
    #[inline]
    pub fn is_zero(&self) -> bool {
        libm::fabsf(self.pitch_rad) <= 1e-5
            && libm::fabsf(self.yaw_rad) <= 1e-5
            && libm::fabsf(self.roll_rad) <= 1e-5
    }
}

/// Composable per-layer visual transform properties pushed onto [`StereoPainter`].
///
/// Combining a parent and child via [`VisualProps::combine`] uses:
/// - **Additive** `depth`, `offset_x`, `offset_y`, and `tilt`
/// - **Multiplicative** `opacity` (clamped to `0.0..=1.0`) and `scale`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct VisualProps {
    /// Relative binocular parallax depth in pixels (`> 0` floats closer).
    pub depth: f32,
    /// Normalized layer opacity multiplier in `0.0..=1.0`.
    pub opacity: f32,
    /// Horizontal screen-space translation in pixels.
    pub offset_x: f32,
    /// Vertical screen-space translation in pixels.
    pub offset_y: f32,
    /// Uniform 2D scale factor (`1.0` = native size).
    pub scale: f32,
    /// 2.5D projective tilt angles in radians.
    pub tilt: Tilt25D,
}

impl Default for VisualProps {
    #[inline]
    fn default() -> Self {
        Self::IDENTITY
    }
}

impl VisualProps {
    /// Identity visual layer (zero depth offset, full opacity, zero translation, unit scale, zero tilt).
    pub const IDENTITY: Self = Self {
        depth: 0.0,
        opacity: 1.0,
        offset_x: 0.0,
        offset_y: 0.0,
        scale: 1.0,
        tilt: Tilt25D::ZERO,
    };

    /// Construct a layer that scales uniformly around pivot point `(cx, cy)`.
    #[inline]
    pub const fn scaled_around(cx: f32, cy: f32, scale: f32) -> Self {
        Self {
            depth: 0.0,
            opacity: 1.0,
            offset_x: cx * (1.0 - scale),
            offset_y: cy * (1.0 - scale),
            scale,
            tilt: Tilt25D::ZERO,
        }
    }

    /// Return a copy with updated `depth`.
    #[inline]
    pub const fn with_depth(mut self, depth: f32) -> Self {
        self.depth = depth;
        self
    }

    /// Return a copy with updated `opacity`.
    #[inline]
    pub const fn with_opacity(mut self, opacity: f32) -> Self {
        self.opacity = opacity;
        self
    }

    /// Return a copy with updated translation `(offset_x, offset_y)`.
    #[inline]
    pub const fn with_offset(mut self, offset_x: f32, offset_y: f32) -> Self {
        self.offset_x = offset_x;
        self.offset_y = offset_y;
        self
    }

    /// Return a copy with updated uniform `scale`.
    #[inline]
    pub const fn with_scale(mut self, scale: f32) -> Self {
        self.scale = scale;
        self
    }

    /// Return a copy with updated 2.5D `tilt`.
    #[inline]
    pub const fn with_tilt(mut self, tilt: Tilt25D) -> Self {
        self.tilt = tilt;
        self
    }

    /// Compose `self` (parent layer) with `child` (inner layer):
    /// additive depth/offset/tilt, multiplicative opacity (clamped to `0..=1`) and scale.
    #[inline]
    pub fn combine(&self, child: &VisualProps) -> VisualProps {
        VisualProps {
            depth: self.depth + child.depth,
            opacity: clamp01(self.opacity * child.opacity),
            offset_x: self.offset_x + child.offset_x,
            offset_y: self.offset_y + child.offset_y,
            scale: self.scale * child.scale,
            tilt: self.tilt.combine(&child.tilt),
        }
    }
}

/// Backend-agnostic 2.5D stereoscopic vector drawing surface implemented by the hardware
/// `GC265` GPU backend, desktop simulator, or host test mocks.
pub trait RenderBackend {
    /// Clear the active eye buffer to a solid luminance (`0` = transparent waveguide air).
    fn clear(&mut self, luma: u8);

    /// Select the active stereoscopic eye (`+1.0` = Left, `-1.0` = Right, `0.0` = Mono)
    /// and global disparity scale multiplier.
    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32);

    /// Set the current binocular depth plane in pixels (`> 0` floats closer to the wearer).
    fn set_depth(&mut self, depth_px: f32);

    /// Set or clear the active axis-aligned scissor clip rectangle.
    fn set_clip(&mut self, clip: Option<RectF>);

    /// Optional 2.5D projective tilt hint for backends supporting perspective transforms.
    fn set_tilt(&mut self, _tilt: Tilt25D) {}

    /// Fill a rounded rectangle (`radius = 0.0` for sharp corners).
    fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8);

    /// Stroke a rounded rectangle outline.
    fn stroke_rect(&mut self, r: RectF, radius: f32, stroke_w: f32, luma: u8, alpha: u8);

    /// Fill a rounded rectangle with a two-stop linear luminance/alpha gradient from `p0` to `p1`.
    #[allow(clippy::too_many_arguments)]
    fn fill_linear_grad_rect(
        &mut self,
        r: RectF,
        radius: f32,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
    );

    /// Fill a circle centered at `(cx, cy)` with radius `r`.
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8);

    /// Stroke a circle centered at `(cx, cy)` with centerline radius `r` and width `stroke_w`.
    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32, luma: u8, alpha: u8);

    /// Stroke a circular arc centered at `(cx, cy)` starting at `start_rad` (`0` = `+X`,
    /// `+PI/2` = `+Y`) sweeping clockwise by `sweep_rad`.
    #[allow(clippy::too_many_arguments)]
    fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    );

    /// Stroke a line segment from `(x0, y0)` to `(x1, y1)`.
    #[allow(clippy::too_many_arguments)]
    fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        round_caps: bool,
        luma: u8,
        alpha: u8,
    );

    /// Fill a closed polygon through `pts`.
    fn fill_poly(&mut self, pts: &[(f32, f32)], luma: u8, alpha: u8);

    /// Stroke an open or closed polyline through `pts`.
    fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    );

    /// Render a normalized vector [`Icon`] centered at `(cx, cy)` with diameter `size`
    /// and clockwise rotation `rot_rad`.
    #[allow(clippy::too_many_arguments)]
    fn draw_icon(
        &mut self,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        rot_rad: f32,
        luma: u8,
        alpha: u8,
    );

    /// Render text anchored at `(x, y)` with nominal pixel height `size_px`.
    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    );

    /// Render text anchored at `(x, y)` with nominal `base_size_px` scaled continuously by `scale`.
    ///
    /// Default implementation quantizes `(base_size_px * scale).round()` and delegates to
    /// [`Self::draw_text`] so lightweight test mocks remain compatible without extra boilerplate.
    /// Hardware and software rasterizers override this to scale cached canonical-bucket `A8`
    /// glyphs via bilinear filtering for zero staircase jitter and zero `GlyphAtlas` thrashing.
    #[allow(clippy::too_many_arguments)]
    fn draw_text_scaled(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        base_size_px: u8,
        scale: f32,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        if alpha == 0 || text.is_empty() || base_size_px == 0 || !scale.is_finite() || scale <= 0.0
        {
            return;
        }
        let scaled_sz = clamp(libm::roundf((base_size_px as f32) * scale), 1.0, 255.0) as u8;
        self.draw_text(text, x, y, scaled_sz, luma, alpha, align);
    }

    /// Render text with a smooth horizontal brightness sweep (e.g., karaoke / QQ Music lyrics).
    ///
    /// Pixels left of `progress_01` across the text width illuminate at `bright_luma`,
    /// transitioning smoothly over `feather_px` to `dim_luma` on the right.
    #[allow(clippy::too_many_arguments)]
    fn draw_text_sweep(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    );

    /// Render text with a smooth horizontal brightness sweep at `base_size_px` scaled continuously
    /// by `scale` (`feather_px` is already in screen coordinates).
    ///
    /// Default implementation quantizes `(base_size_px * scale).round()` and delegates to
    /// [`Self::draw_text_sweep`].
    #[allow(clippy::too_many_arguments)]
    fn draw_text_sweep_scaled(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        base_size_px: u8,
        scale: f32,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        if alpha == 0 || text.is_empty() || base_size_px == 0 || !scale.is_finite() || scale <= 0.0
        {
            return;
        }
        let scaled_sz = clamp(libm::roundf((base_size_px as f32) * scale), 1.0, 255.0) as u8;
        self.draw_text_sweep(
            text,
            x,
            y,
            scaled_sz,
            progress_01,
            feather_px,
            bright_luma,
            dim_luma,
            alpha,
            align,
        );
    }

    /// Measure the `(width_px, height_px)` bounding box of `text` at `size_px`.
    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32);

    /// Apply a subpixel radial dimming mask centered at `(cx, cy)` with radius `outer_r`:
    /// pixels at distance `>= outer_r` stay unchanged (`1.0`), ramping smoothly down to
    /// `inner_factor` (e.g. `0.20`) at the center so floating HUD pointers stay razor-legible
    /// over bright background UI.
    fn apply_radial_dim(&mut self, cx: f32, cy: f32, outer_r: f32, inner_factor: f32, alpha: u8);

    /// Apply a soft black-to-air waveguide edge fade along the viewport borders.
    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32);
}

/// Stateful, zero-allocation layered painter wrapping any [`RenderBackend`].
///
/// Maintains a fixed-depth [`VisualProps`] stack (`push_layer` / `pop_layer` / `with_layer`)
/// and clip stack, automatically applying `(offset, scale)` coordinate transforms, multiplying
/// `alpha` by accumulated layer opacity, and forwarding binocular `depth` and `tilt` changes
/// to the backend.
pub struct StereoPainter<'a, B: RenderBackend> {
    backend: &'a mut B,
    stack: [VisualProps; MAX_LAYER_DEPTH],
    top: usize,
    overflow_depth: usize,
    clip_stack: [Option<RectF>; MAX_LAYER_DEPTH],
    clip_top: usize,
    clip_overflow: usize,
    synced_depth: f32,
    synced_tilt: Tilt25D,
}

impl<'a, B: RenderBackend> StereoPainter<'a, B> {
    /// Create a new [`StereoPainter`] wrapping `backend` at the identity root layer.
    pub fn new(backend: &'a mut B) -> Self {
        Self {
            backend,
            stack: [VisualProps::IDENTITY; MAX_LAYER_DEPTH],
            top: 0,
            overflow_depth: 0,
            clip_stack: [None; MAX_LAYER_DEPTH],
            clip_top: 0,
            clip_overflow: 0,
            synced_depth: f32::NAN,
            synced_tilt: Tilt25D::ZERO,
        }
    }

    /// Borrow the underlying [`RenderBackend`].
    #[inline]
    pub fn backend(&self) -> &B {
        self.backend
    }

    /// Mutably borrow the underlying [`RenderBackend`].
    #[inline]
    pub fn backend_mut(&mut self) -> &mut B {
        self.backend
    }

    /// Return the currently active composed [`VisualProps`].
    #[inline]
    pub fn current(&self) -> VisualProps {
        self.stack[self.top]
    }

    /// Return the current nesting depth (`0` at the root identity layer).
    #[inline]
    pub fn layer_depth(&self) -> usize {
        self.top + self.overflow_depth
    }

    /// Return the currently active screen-space scissor clip, if any.
    #[inline]
    pub fn current_clip(&self) -> Option<RectF> {
        self.clip_stack[self.clip_top]
    }

    /// Push a new [`VisualProps`] layer composed onto the current layer.
    pub fn push_layer(&mut self, props: VisualProps) {
        if self.top + 1 < MAX_LAYER_DEPTH {
            let combined = self.stack[self.top].combine(&props);
            self.top += 1;
            self.stack[self.top] = combined;
            self.sync_backend_state();
        } else {
            self.overflow_depth += 1;
        }
    }

    /// Pop the topmost [`VisualProps`] layer, restoring the parent transform and depth.
    pub fn pop_layer(&mut self) {
        if self.overflow_depth > 0 {
            self.overflow_depth -= 1;
        } else if self.top > 0 {
            self.top -= 1;
            self.sync_backend_state();
        }
    }

    /// Execute `f` inside a scoped [`VisualProps`] layer, guaranteeing balanced push/pop.
    #[inline]
    pub fn with_layer<R>(&mut self, props: VisualProps, f: impl FnOnce(&mut Self) -> R) -> R {
        self.push_layer(props);
        let out = f(self);
        self.pop_layer();
        out
    }

    /// Convenience scoped layer adjusting only binocular `depth` (additive).
    #[inline]
    pub fn with_depth<R>(&mut self, depth_delta: f32, f: impl FnOnce(&mut Self) -> R) -> R {
        self.with_layer(VisualProps::IDENTITY.with_depth(depth_delta), f)
    }

    /// Convenience scoped layer setting an *absolute* binocular `depth` plane regardless of parent depth.
    #[inline]
    pub fn with_abs_depth<R>(&mut self, abs_depth: f32, f: impl FnOnce(&mut Self) -> R) -> R {
        let delta = abs_depth - self.current().depth;
        self.with_layer(VisualProps::IDENTITY.with_depth(delta), f)
    }

    /// Convenience scoped layer multiplying `opacity`.
    #[inline]
    pub fn with_opacity<R>(&mut self, opacity: f32, f: impl FnOnce(&mut Self) -> R) -> R {
        self.with_layer(VisualProps::IDENTITY.with_opacity(opacity), f)
    }

    /// Convenience scoped layer adding translation `(dx, dy)`.
    #[inline]
    pub fn with_offset<R>(&mut self, dx: f32, dy: f32, f: impl FnOnce(&mut Self) -> R) -> R {
        self.with_layer(VisualProps::IDENTITY.with_offset(dx, dy), f)
    }

    /// Push a local-space clip rectangle, transformed by the active layer and intersected with
    /// any enclosing parent clip rectangle.
    pub fn push_clip(&mut self, local_rect: RectF) {
        if self.clip_top + 1 < MAX_LAYER_DEPTH {
            let screen_rect = self.transform_rect(local_rect);
            let next_clip = match self.clip_stack[self.clip_top] {
                Some(parent) => parent.intersect(screen_rect).unwrap_or(RectF::ZERO),
                None => screen_rect,
            };
            self.clip_top += 1;
            self.clip_stack[self.clip_top] = Some(next_clip);
            self.backend.set_clip(Some(next_clip));
        } else {
            self.clip_overflow += 1;
        }
    }

    /// Pop the topmost scissor clip rectangle and restore the parent clip.
    pub fn pop_clip(&mut self) {
        if self.clip_overflow > 0 {
            self.clip_overflow -= 1;
        } else if self.clip_top > 0 {
            self.clip_top -= 1;
            self.backend.set_clip(self.clip_stack[self.clip_top]);
        }
    }

    /// Execute `f` inside a scoped scissor clip region.
    #[inline]
    pub fn with_clip<R>(&mut self, local_rect: RectF, f: impl FnOnce(&mut Self) -> R) -> R {
        self.push_clip(local_rect);
        let out = f(self);
        self.pop_clip();
        out
    }

    /// Transform a local point `(x, y)` through the active layer's `(scale, offset)`.
    #[inline]
    pub fn transform_point(&self, x: f32, y: f32) -> (f32, f32) {
        let cur = self.current();
        (x * cur.scale + cur.offset_x, y * cur.scale + cur.offset_y)
    }

    /// Transform a local [`RectF`] through the active layer's `(scale, offset)`.
    #[inline]
    pub fn transform_rect(&self, r: RectF) -> RectF {
        let cur = self.current();
        let s = if cur.scale > 0.0 { cur.scale } else { 0.0 };
        RectF {
            x: r.x * cur.scale + cur.offset_x,
            y: r.y * cur.scale + cur.offset_y,
            w: r.w * s,
            h: r.h * s,
        }
    }

    /// Compute the effective 8-bit alpha after multiplying by the active layer's `opacity`.
    #[inline]
    pub fn effective_alpha(&self, alpha: u8) -> u8 {
        luma::scale_alpha(alpha, self.current().opacity)
    }

    #[inline]
    fn sync_backend_state(&mut self) {
        let cur = self.current();
        if self.synced_depth.is_nan() || libm::fabsf(self.synced_depth - cur.depth) > 1e-6 {
            self.backend.set_depth(cur.depth);
            self.synced_depth = cur.depth;
        }
        if cur.tilt != self.synced_tilt {
            self.backend.set_tilt(cur.tilt);
            self.synced_tilt = cur.tilt;
        }
    }

    #[inline]
    fn is_clip_empty(&self) -> bool {
        matches!(self.clip_stack[self.clip_top], Some(c) if c.is_empty())
    }

    /// Clear the active eye buffer to `luma`.
    #[inline]
    pub fn clear(&mut self, luma: u8) {
        self.backend.clear(luma);
    }

    /// Select the active stereoscopic eye (`+1.0` Left, `-1.0` Right, `0.0` Mono) and parallax scale.
    #[inline]
    pub fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.backend.set_eye(eye_sign, parallax_scale);
    }

    /// Fill a rounded rectangle transformed by the active layer.
    pub fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8) {
        let a = self.effective_alpha(alpha);
        if a == 0 || r.is_empty() || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let tr = self.transform_rect(r);
        self.backend.fill_rect(tr, radius * cur.scale, luma, a);
    }

    /// Stroke a rounded rectangle outline transformed by the active layer.
    pub fn stroke_rect(&mut self, r: RectF, radius: f32, stroke_w: f32, luma: u8, alpha: u8) {
        let a = self.effective_alpha(alpha);
        if a == 0 || r.is_empty() || stroke_w <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let tr = self.transform_rect(r);
        self.backend
            .stroke_rect(tr, radius * cur.scale, stroke_w * cur.scale, luma, a);
    }

    /// Fill a rounded rectangle with a linear gradient transformed by the active layer.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_linear_grad_rect(
        &mut self,
        r: RectF,
        radius: f32,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
    ) {
        let a0 = self.effective_alpha(alpha0);
        let a1 = self.effective_alpha(alpha1);
        if (a0 == 0 && a1 == 0) || r.is_empty() || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let tr = self.transform_rect(r);
        let tp0 = self.transform_point(p0.0, p0.1);
        let tp1 = self.transform_point(p1.0, p1.1);
        self.backend
            .fill_linear_grad_rect(tr, radius * cur.scale, tp0, tp1, luma0, luma1, a0, a1);
    }

    /// Fill a circle transformed by the active layer.
    pub fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        let a = self.effective_alpha(alpha);
        if a == 0 || r <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let (tcx, tcy) = self.transform_point(cx, cy);
        self.backend.fill_circle(tcx, tcy, r * cur.scale, luma, a);
    }

    /// Stroke a circle transformed by the active layer.
    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) {
        let a = self.effective_alpha(alpha);
        if a == 0 || r <= 0.0 || stroke_w <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let (tcx, tcy) = self.transform_point(cx, cy);
        self.backend
            .stroke_circle(tcx, tcy, r * cur.scale, stroke_w * cur.scale, luma, a);
    }

    /// Stroke a circular arc transformed by the active layer.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) {
        let a = self.effective_alpha(alpha);
        if a == 0 || r <= 0.0 || stroke_w <= 0.0 || sweep_rad == 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let (tcx, tcy) = self.transform_point(cx, cy);
        self.backend.stroke_arc(
            tcx,
            tcy,
            r * cur.scale,
            start_rad,
            sweep_rad,
            stroke_w * cur.scale,
            luma,
            a,
        );
    }

    /// Stroke a line segment transformed by the active layer.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        round_caps: bool,
        luma: u8,
        alpha: u8,
    ) {
        let a = self.effective_alpha(alpha);
        if a == 0 || stroke_w <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let (tx0, ty0) = self.transform_point(x0, y0);
        let (tx1, ty1) = self.transform_point(x1, y1);
        self.backend.stroke_line(
            tx0,
            ty0,
            tx1,
            ty1,
            stroke_w * cur.scale,
            round_caps,
            luma,
            a,
        );
    }

    /// Fill a polygon transformed by the active layer (zero allocation).
    pub fn fill_poly(&mut self, pts: &[(f32, f32)], luma: u8, alpha: u8) {
        let a = self.effective_alpha(alpha);
        if a == 0 || pts.len() < 3 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        if cur.offset_x == 0.0 && cur.offset_y == 0.0 && cur.scale == 1.0 {
            self.backend.fill_poly(pts, luma, a);
            return;
        }
        let n = if pts.len() > MAX_POLY_VERTS {
            MAX_POLY_VERTS
        } else {
            pts.len()
        };
        let mut buf = [(0.0f32, 0.0f32); MAX_POLY_VERTS];
        for i in 0..n {
            buf[i] = self.transform_point(pts[i].0, pts[i].1);
        }
        self.backend.fill_poly(&buf[..n], luma, a);
    }

    /// Stroke an open or closed polyline transformed by the active layer (zero allocation).
    pub fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) {
        let a = self.effective_alpha(alpha);
        if a == 0 || pts.len() < 2 || stroke_w <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let sw = stroke_w * cur.scale;
        if cur.offset_x == 0.0 && cur.offset_y == 0.0 && cur.scale == 1.0 {
            self.backend.stroke_polyline(pts, sw, closed, luma, a);
            return;
        }
        if pts.len() <= MAX_POLY_VERTS {
            let mut buf = [(0.0f32, 0.0f32); MAX_POLY_VERTS];
            for (i, &(px, py)) in pts.iter().enumerate() {
                buf[i] = self.transform_point(px, py);
            }
            self.backend
                .stroke_polyline(&buf[..pts.len()], sw, closed, luma, a);
            return;
        }
        // Chunk long polylines on the stack with 1-vertex overlap so arbitrarily long paths
        // remain 100% zero-allocation.
        let mut start = 0usize;
        while start + 1 < pts.len() {
            let end = (start + MAX_POLY_VERTS).min(pts.len());
            let mut buf = [(0.0f32, 0.0f32); MAX_POLY_VERTS];
            let count = end - start;
            for i in 0..count {
                let (px, py) = pts[start + i];
                buf[i] = self.transform_point(px, py);
            }
            self.backend
                .stroke_polyline(&buf[..count], sw, false, luma, a);
            if end == pts.len() {
                break;
            }
            start = end - 1;
        }
        if closed && pts.len() >= 3 {
            let first = self.transform_point(pts[0].0, pts[0].1);
            let last = self.transform_point(pts[pts.len() - 1].0, pts[pts.len() - 1].1);
            self.backend
                .stroke_line(last.0, last.1, first.0, first.1, sw, true, luma, a);
        }
    }

    /// Render a vector [`Icon`] transformed by the active layer.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_icon(
        &mut self,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        rot_rad: f32,
        luma: u8,
        alpha: u8,
    ) {
        let a = self.effective_alpha(alpha);
        if a == 0 || size <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let (tcx, tcy) = self.transform_point(cx, cy);
        self.backend.draw_icon(
            icon,
            tcx,
            tcy,
            size * cur.scale,
            rot_rad + cur.tilt.roll_rad,
            luma,
            a,
        );
    }

    /// Render text transformed by the active layer.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        let a = self.effective_alpha(alpha);
        let cur = self.current();
        if a == 0
            || text.is_empty()
            || size_px == 0
            || !cur.scale.is_finite()
            || cur.scale <= 0.0
            || self.is_clip_empty()
        {
            return;
        }
        self.sync_backend_state();
        let (tx, ty) = self.transform_point(x, y);
        self.backend
            .draw_text_scaled(text, tx, ty, size_px, cur.scale, luma, a, align);
    }

    /// Render text with a smooth horizontal brightness sweep transformed by the active layer.
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text_sweep(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        let a = self.effective_alpha(alpha);
        let cur = self.current();
        if a == 0
            || text.is_empty()
            || size_px == 0
            || !cur.scale.is_finite()
            || cur.scale <= 0.0
            || self.is_clip_empty()
        {
            return;
        }
        self.sync_backend_state();
        let (tx, ty) = self.transform_point(x, y);
        self.backend.draw_text_sweep_scaled(
            text,
            tx,
            ty,
            size_px,
            cur.scale,
            clamp01(progress_01),
            feather_px * cur.scale,
            bright_luma,
            dim_luma,
            a,
            align,
        );
    }

    /// Measure `text` dimensions at `size_px` using the underlying backend's font metrics.
    #[inline]
    pub fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        self.backend.measure_text(text, size_px)
    }

    /// Apply a subpixel radial dimming mask transformed by the active layer.
    pub fn apply_radial_dim(
        &mut self,
        cx: f32,
        cy: f32,
        outer_r: f32,
        inner_factor: f32,
        alpha: u8,
    ) {
        let a = self.effective_alpha(alpha);
        if a == 0 || outer_r <= 0.0 || self.is_clip_empty() {
            return;
        }
        self.sync_backend_state();
        let cur = self.current();
        let (tcx, tcy) = self.transform_point(cx, cy);
        self.backend.apply_radial_dim(
            tcx,
            tcy,
            outer_r * cur.scale,
            clamp01(inner_factor),
            a,
        );
    }

    /// Apply a soft black-to-air waveguide edge fade along the viewport borders.
    #[inline]
    pub fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        self.sync_backend_state();
        self.backend.apply_edge_fade(left, right, top, bottom);
    }

    /// Convenience helper to interpolate luminance by `t` in `0.0..=1.0`.
    #[inline]
    pub fn lerp_luma(a: u8, b: u8, t: f32) -> u8 {
        luma::lerp_luma(a, b, t)
    }
}
