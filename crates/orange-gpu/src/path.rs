//! Hardware `FP32` VLC vector path builder (`PathBuf`) for the GC265 vector engine.
//!
//! Emits 4-byte-aligned GC265 `FP32` VLC words using only the hardware-supported
//! opcodes `0x00..=0x09` (`END`, `CLOSE`, `MOVE`, `LINE`, `QUAD`, `CUBIC`) and tracks
//! exact conservative bounding boxes over all vertices and Bézier control points.

use core::f32::consts::{FRAC_PI_2, TAU};
use core::mem::MaybeUninit;

use libm::{cosf, sinf, tanf};

use crate::fpu::{ceilf, sqrtf};

/// Standard cubic Bézier approximation factor for a 90° circular quarter-arc (`4*(sqrt(2)-1)/3`).
pub const KAPPA: f32 = 0.552_284_8;

/// GC265 `FP32` VLC path opcodes (`0x00..=0x09`).
pub const VLC_OP_END: u32 = 0x00;
pub const VLC_OP_CLOSE: u32 = 0x01;
pub const VLC_OP_MOVE: u32 = 0x02;
pub const VLC_OP_LINE: u32 = 0x04;
pub const VLC_OP_QUAD: u32 = 0x06;
pub const VLC_OP_CUBIC: u32 = 0x08;

/// Conservative axis-aligned bounding box of a vector path in path-local coordinates.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct PathBounds {
    pub min_x: f32,
    pub min_y: f32,
    pub max_x: f32,
    pub max_y: f32,
}

/// Fixed-capacity `no_std` builder for GC265 `FP32` VLC vector path streams.
pub struct PathBuf<const MAX_WORDS: usize> {
    words: [MaybeUninit<u32>; MAX_WORDS],
    len: usize,
    has_bounds: bool,
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    finished: bool,
    overflowed: bool,
}

impl<const MAX_WORDS: usize> Default for PathBuf<MAX_WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const MAX_WORDS: usize> PathBuf<MAX_WORDS> {
    /// Construct an empty vector path builder.
    pub const fn new() -> Self {
        Self {
            words: [const { MaybeUninit::uninit() }; MAX_WORDS],
            len: 0,
            has_bounds: false,
            min_x: 0.0,
            min_y: 0.0,
            max_x: 0.0,
            max_y: 0.0,
            finished: false,
            overflowed: false,
        }
    }

    /// Reset the path builder for reuse without reallocating.
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
        self.has_bounds = false;
        self.min_x = 0.0;
        self.min_y = 0.0;
        self.max_x = 0.0;
        self.max_y = 0.0;
        self.finished = false;
        self.overflowed = false;
    }

    /// Number of 32-bit VLC words currently written.
    #[inline]
    pub fn len_words(&self) -> usize {
        self.len
    }

    /// Byte length of the encoded VLC stream.
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.len * 4
    }

    /// Return `true` if no geometry words have been emitted.
    #[inline]
    pub fn is_empty(&self) -> bool {
        !self.has_bounds || self.len == 0
    }

    /// Return `true` if `finish()` has appended `VLC_OP_END`.
    #[inline]
    pub fn is_finished(&self) -> bool {
        self.finished
    }

    /// Return `true` if any push exceeded `MAX_WORDS`.
    #[inline]
    pub fn is_overflowed(&self) -> bool {
        self.overflowed
    }

    /// Slice of encoded 32-bit VLC words.
    #[inline]
    pub fn as_words(&self) -> &[u32] {
        // SAFETY: `push_words` initializes every element in `0..self.len`.
        unsafe { core::slice::from_raw_parts(self.words.as_ptr().cast::<u32>(), self.len) }
    }

    /// Conservative bounding box `(min_x, min_y, max_x, max_y)` across all emitted coordinates,
    /// or `None` if no points were emitted.
    #[inline]
    pub fn bounds(&self) -> Option<PathBounds> {
        if self.has_bounds {
            Some(PathBounds {
                min_x: self.min_x,
                min_y: self.min_y,
                max_x: self.max_x,
                max_y: self.max_y,
            })
        } else {
            None
        }
    }

    #[inline]
    fn include_point(&mut self, x: f32, y: f32) {
        if !self.has_bounds {
            self.min_x = x;
            self.max_x = x;
            self.min_y = y;
            self.max_y = y;
            self.has_bounds = true;
        } else {
            if x < self.min_x {
                self.min_x = x;
            }
            if x > self.max_x {
                self.max_x = x;
            }
            if y < self.min_y {
                self.min_y = y;
            }
            if y > self.max_y {
                self.max_y = y;
            }
        }
    }

    #[inline]
    fn include_box(&mut self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) {
        if !self.has_bounds {
            self.min_x = min_x;
            self.max_x = max_x;
            self.min_y = min_y;
            self.max_y = max_y;
            self.has_bounds = true;
        } else {
            if min_x < self.min_x {
                self.min_x = min_x;
            }
            if max_x > self.max_x {
                self.max_x = max_x;
            }
            if min_y < self.min_y {
                self.min_y = min_y;
            }
            if max_y > self.max_y {
                self.max_y = max_y;
            }
        }
    }

    #[inline]
    fn push_words(&mut self, slice: &[u32]) {
        if self.overflowed {
            return;
        }
        // Reserve 1 trailing word for VLC_OP_END unless we are writing VLC_OP_END itself.
        let need = slice.len();
        if self.len + need > MAX_WORDS {
            self.overflowed = true;
            return;
        }
        // SAFETY: `self.len + need <= MAX_WORDS` and `u32` is `Copy`.
        unsafe {
            core::ptr::copy_nonoverlapping(
                slice.as_ptr(),
                self.words.as_mut_ptr().add(self.len).cast::<u32>(),
                need,
            );
        }
        self.len += need;
    }

    #[inline]
    fn ensure_open(&mut self) {
        if self.finished && self.len > 0 {
            // SAFETY: `self.len - 1 < self.len` was initialized by `push_words`.
            let last = unsafe { self.words[self.len - 1].assume_init() };
            if last == VLC_OP_END {
                self.len -= 1;
                self.finished = false;
            }
        }
    }

    /// Emit `VLC_OP_MOVE (0x02)` to `(x, y)`.
    #[inline]
    pub fn move_to(&mut self, x: f32, y: f32) -> &mut Self {
        self.ensure_open();
        self.include_point(x, y);
        self.push_words(&[VLC_OP_MOVE, x.to_bits(), y.to_bits()]);
        self
    }

    /// Emit `VLC_OP_LINE (0x04)` to `(x, y)`.
    #[inline]
    pub fn line_to(&mut self, x: f32, y: f32) -> &mut Self {
        self.ensure_open();
        self.include_point(x, y);
        self.push_words(&[VLC_OP_LINE, x.to_bits(), y.to_bits()]);
        self
    }

    /// Emit `VLC_OP_QUAD (0x06)` with control point `(cx, cy)` and endpoint `(x, y)`.
    #[inline]
    pub fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) -> &mut Self {
        self.ensure_open();
        self.include_point(cx, cy);
        self.include_point(x, y);
        self.push_words(&[
            VLC_OP_QUAD,
            cx.to_bits(),
            cy.to_bits(),
            x.to_bits(),
            y.to_bits(),
        ]);
        self
    }

    /// Emit `VLC_OP_CUBIC (0x08)` with control points `(c1x, c1y)`, `(c2x, c2y)` and endpoint `(x, y)`.
    #[inline]
    pub fn cubic_to(
        &mut self,
        c1x: f32,
        c1y: f32,
        c2x: f32,
        c2y: f32,
        x: f32,
        y: f32,
    ) -> &mut Self {
        self.ensure_open();
        self.include_point(c1x, c1y);
        self.include_point(c2x, c2y);
        self.include_point(x, y);
        self.push_words(&[
            VLC_OP_CUBIC,
            c1x.to_bits(),
            c1y.to_bits(),
            c2x.to_bits(),
            c2y.to_bits(),
            x.to_bits(),
            y.to_bits(),
        ]);
        self
    }

    /// Emit `VLC_OP_CLOSE (0x01)` to close the current subpath.
    #[inline]
    pub fn close(&mut self) -> &mut Self {
        self.ensure_open();
        self.push_words(&[VLC_OP_CLOSE]);
        self
    }

    /// Append `VLC_OP_END (0x00)` to terminate the path stream (idempotent).
    #[inline]
    pub fn finish(&mut self) -> &mut Self {
        if !self.finished {
            self.push_words(&[VLC_OP_END]);
            if !self.overflowed {
                self.finished = true;
            }
        }
        self
    }

    /// Add a clockwise axis-aligned rectangle `(x, y, w, h)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_rect(&mut self, x: f32, y: f32, w: f32, h: f32) -> &mut Self {
        if w <= 0.0 || h <= 0.0 {
            return self;
        }
        let x1 = x + w;
        let y1 = y + h;
        self.ensure_open();
        self.include_box(x, y, x1, y1);
        let xb = x.to_bits();
        let yb = y.to_bits();
        let x1b = x1.to_bits();
        let y1b = y1.to_bits();
        self.push_words(&[
            VLC_OP_MOVE, xb, yb,
            VLC_OP_LINE, x1b, yb,
            VLC_OP_LINE, x1b, y1b,
            VLC_OP_LINE, xb, y1b,
            VLC_OP_CLOSE,
        ]);
        self
    }

    /// Add a counter-clockwise axis-aligned rectangle `(x, y, w, h)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_rect_ccw(&mut self, x: f32, y: f32, w: f32, h: f32) -> &mut Self {
        if w <= 0.0 || h <= 0.0 {
            return self;
        }
        let x1 = x + w;
        let y1 = y + h;
        self.ensure_open();
        self.include_box(x, y, x1, y1);
        let xb = x.to_bits();
        let yb = y.to_bits();
        let x1b = x1.to_bits();
        let y1b = y1.to_bits();
        self.push_words(&[
            VLC_OP_MOVE, xb, yb,
            VLC_OP_LINE, xb, y1b,
            VLC_OP_LINE, x1b, y1b,
            VLC_OP_LINE, x1b, yb,
            VLC_OP_CLOSE,
        ]);
        self
    }

    /// Add a clockwise rounded rectangle using exact cubic Bézier corners (`KAPPA = 0.55228475`).
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_rounded_rect(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) -> &mut Self {
        if w <= 0.0 || h <= 0.0 {
            return self;
        }
        let max_r = 0.5 * w.min(h);
        let r = r.clamp(0.0, max_r);
        if r <= 0.01 {
            return self.add_rect(x, y, w, h);
        }
        let k = r * KAPPA;
        let x0 = x;
        let y0 = y;
        let x1 = x + w;
        let y1 = y + h;
        let xr0 = (x0 + r).to_bits();
        let xr1 = (x1 - r).to_bits();
        let yr0 = (y0 + r).to_bits();
        let yr1 = (y1 - r).to_bits();
        let x0b = x0.to_bits();
        let y0b = y0.to_bits();
        let x1b = x1.to_bits();
        let y1b = y1.to_bits();
        let xk0 = (x0 + r - k).to_bits();
        let xk1 = (x1 - r + k).to_bits();
        let yk0 = (y0 + r - k).to_bits();
        let yk1 = (y1 - r + k).to_bits();

        self.ensure_open();
        self.include_box(x0, y0, x1, y1);
        self.push_words(&[
            VLC_OP_MOVE, xr0, y0b,
            VLC_OP_LINE, xr1, y0b,
            VLC_OP_CUBIC, xk1, y0b, x1b, yk0, x1b, yr0,
            VLC_OP_LINE, x1b, yr1,
            VLC_OP_CUBIC, x1b, yk1, xk1, y1b, xr1, y1b,
            VLC_OP_LINE, xr0, y1b,
            VLC_OP_CUBIC, xk0, y1b, x0b, yk1, x0b, yr1,
            VLC_OP_LINE, x0b, yr0,
            VLC_OP_CUBIC, x0b, yk0, xk0, y0b, xr0, y0b,
            VLC_OP_CLOSE,
        ]);
        self
    }

    /// Add a counter-clockwise rounded rectangle contour (for hollow borders/cutouts).
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_rounded_rect_ccw(&mut self, x: f32, y: f32, w: f32, h: f32, r: f32) -> &mut Self {
        if w <= 0.0 || h <= 0.0 {
            return self;
        }
        let max_r = 0.5 * w.min(h);
        let r = r.clamp(0.0, max_r);
        if r <= 0.01 {
            return self.add_rect_ccw(x, y, w, h);
        }
        let k = r * KAPPA;
        let x0 = x;
        let y0 = y;
        let x1 = x + w;
        let y1 = y + h;
        let xr0 = (x0 + r).to_bits();
        let xr1 = (x1 - r).to_bits();
        let yr0 = (y0 + r).to_bits();
        let yr1 = (y1 - r).to_bits();
        let x0b = x0.to_bits();
        let y0b = y0.to_bits();
        let x1b = x1.to_bits();
        let y1b = y1.to_bits();
        let xk0 = (x0 + r - k).to_bits();
        let xk1 = (x1 - r + k).to_bits();
        let yk0 = (y0 + r - k).to_bits();
        let yk1 = (y1 - r + k).to_bits();

        self.ensure_open();
        self.include_box(x0, y0, x1, y1);
        self.push_words(&[
            VLC_OP_MOVE, xr0, y0b,
            VLC_OP_CUBIC, xk0, y0b, x0b, yk0, x0b, yr0,
            VLC_OP_LINE, x0b, yr1,
            VLC_OP_CUBIC, x0b, yk1, xk0, y1b, xr0, y1b,
            VLC_OP_LINE, xr1, y1b,
            VLC_OP_CUBIC, xk1, y1b, x1b, yk1, x1b, yr1,
            VLC_OP_LINE, x1b, yr0,
            VLC_OP_CUBIC, x1b, yk0, xk1, y0b, xr1, y0b,
            VLC_OP_LINE, xr0, y0b,
            VLC_OP_CLOSE,
        ]);
        self
    }

    /// Add a hollow rounded rectangle border (outer CW + inner CCW inset by `stroke_w`) so it
    /// renders as a razor-sharp 16x-AA outline in one hardware fill pass under `NonZero` or `EvenOdd`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_rounded_rect_stroke(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke_w: f32,
    ) -> &mut Self {
        if w <= 0.0 || h <= 0.0 || stroke_w <= 0.0 {
            return self;
        }
        self.add_rounded_rect(x, y, w, h, r);
        let iw = w - 2.0 * stroke_w;
        let ih = h - 2.0 * stroke_w;
        if iw > 0.01 && ih > 0.01 {
            let ir = (r - stroke_w).max(0.0);
            self.add_rounded_rect_ccw(x + stroke_w, y + stroke_w, iw, ih, ir);
        }
        self
    }

    /// Add a clockwise 4-segment cubic Bézier circle centered at `(cx, cy)` with radius `r`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_circle(&mut self, cx: f32, cy: f32, r: f32) -> &mut Self {
        if r <= 0.0 {
            return self;
        }
        let k = r * KAPPA;
        let cxp = (cx + r).to_bits();
        let cxm = (cx - r).to_bits();
        let cyp = (cy + r).to_bits();
        let cym = (cy - r).to_bits();
        let cxb = cx.to_bits();
        let cyb = cy.to_bits();
        let ckp = (cx + k).to_bits();
        let ckm = (cx - k).to_bits();
        let ykp = (cy + k).to_bits();
        let ykm = (cy - k).to_bits();
        self.ensure_open();
        self.include_box(cx - r, cy - r, cx + r, cy + r);
        self.push_words(&[
            VLC_OP_MOVE, cxp, cyb,
            VLC_OP_CUBIC, cxp, ykp, ckp, cyp, cxb, cyp,
            VLC_OP_CUBIC, ckm, cyp, cxm, ykp, cxm, cyb,
            VLC_OP_CUBIC, cxm, ykm, ckm, cym, cxb, cym,
            VLC_OP_CUBIC, ckp, cym, cxp, ykm, cxp, cyb,
            VLC_OP_CLOSE,
        ]);
        self
    }

    /// Add a counter-clockwise 4-segment cubic Bézier circle centered at `(cx, cy)` with radius `r`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_circle_ccw(&mut self, cx: f32, cy: f32, r: f32) -> &mut Self {
        if r <= 0.0 {
            return self;
        }
        let k = r * KAPPA;
        let cxp = (cx + r).to_bits();
        let cxm = (cx - r).to_bits();
        let cyp = (cy + r).to_bits();
        let cym = (cy - r).to_bits();
        let cxb = cx.to_bits();
        let cyb = cy.to_bits();
        let ckp = (cx + k).to_bits();
        let ckm = (cx - k).to_bits();
        let ykp = (cy + k).to_bits();
        let ykm = (cy - k).to_bits();
        self.ensure_open();
        self.include_box(cx - r, cy - r, cx + r, cy + r);
        self.push_words(&[
            VLC_OP_MOVE, cxp, cyb,
            VLC_OP_CUBIC, cxp, ykm, ckp, cym, cxb, cym,
            VLC_OP_CUBIC, ckm, cym, cxm, ykm, cxm, cyb,
            VLC_OP_CUBIC, cxm, ykp, ckm, cyp, cxb, cyp,
            VLC_OP_CUBIC, ckp, cyp, cxp, ykp, cxp, cyb,
            VLC_OP_CLOSE,
        ]);
        self
    }

    /// Add a stroked circle ring centered on radius `r` with thickness `stroke_w`
    /// (outer CW `r + stroke_w/2`, inner CCW `r - stroke_w/2`).
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_circle_stroke(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32) -> &mut Self {
        if stroke_w <= 0.0 {
            return self;
        }
        let half = stroke_w * 0.5;
        let r_out = r + half;
        if r_out <= 0.0 {
            return self;
        }
        self.add_circle(cx, cy, r_out);
        let r_in = r - half;
        if r_in > 0.01 {
            self.add_circle_ccw(cx, cy, r_in);
        }
        self
    }

    /// Add a smooth stroked circular arc / gauge ring centered at `(cx, cy)` with centerline
    /// radius `r`, starting angle `start_rad`, angular sweep `sweep_rad`, and thickness `stroke_w`
    /// (flat/butt end-caps).
    #[inline]
    pub fn add_arc_stroke(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
    ) -> &mut Self {
        self.add_arc_stroke_capped(cx, cy, r, start_rad, sweep_rad, stroke_w, false)
    }

    /// Add a smooth stroked circular arc / gauge ring with optional watertight semicircular
    /// rounded end-caps (single non-self-intersecting CW `+1` contour under `FillRule::NonZero`).
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[allow(clippy::too_many_arguments)]
    pub fn add_arc_stroke_capped(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        round_caps: bool,
    ) -> &mut Self {
        if stroke_w <= 0.0 || sweep_rad.abs() < 1e-4 {
            return self;
        }
        if sweep_rad.abs() >= TAU - 1e-4 {
            return self.add_circle_stroke(cx, cy, r, stroke_w);
        }

        // Normalize negative sweeps so the emitted contour always has CW (+1) net winding
        // under `FillRule::NonZero` in Y-down screen coordinates.
        let (start_rad, sweep_rad) = if sweep_rad < 0.0 {
            (start_rad + sweep_rad, -sweep_rad)
        } else {
            (start_rad, sweep_rad)
        };

        let half = stroke_w * 0.5;
        let r_out = r + half;
        if r_out <= 0.0 {
            return self;
        }
        let r_in = (r - half).max(0.0);

        let segs = (ceilf(sweep_rad.abs() / FRAC_PI_2) as usize).clamp(1, 8);
        let step = sweep_rad / (segs as f32);
        let alpha = (4.0 / 3.0) * tanf(step * 0.25);

        // Start on outer arc at start_rad
        let a0 = start_rad;
        let (s0, c0) = (sinf(a0), cosf(a0));
        let p_out0 = (cx + r_out * c0, cy + r_out * s0);
        self.move_to(p_out0.0, p_out0.1);

        // Trace outer arc forward: start_rad -> start_rad + sweep_rad
        let mut a = a0;
        let mut ca = c0;
        let mut sa = s0;
        for _ in 0..segs {
            let next_a = a + step;
            let (sb, cb) = (sinf(next_a), cosf(next_a));
            let c1x = cx + r_out * (ca - alpha * sa);
            let c1y = cy + r_out * (sa + alpha * ca);
            let c2x = cx + r_out * (cb + alpha * sb);
            let c2y = cy + r_out * (sb - alpha * cb);
            let ex = cx + r_out * cb;
            let ey = cy + r_out * sb;
            self.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
            a = next_a;
            ca = cb;
            sa = sb;
        }

        // Connect to inner arc end (or center if r_in == 0)
        if r_in <= 0.01 {
            self.line_to(cx, cy).close()
        } else {
            let p_in_end = (cx + r_in * ca, cy + r_in * sa);
            if round_caps {
                // C1-smooth CW semicircular cap around end centerline `(cx + r*ca, cy + r*sa)`.
                let p_out_end = (cx + r_out * ca, cy + r_out * sa);
                let rx = ca * half;
                let ry = sa * half;
                let tx = -sa * half;
                let ty = ca * half;
                let tip = (cx + r * ca + tx, cy + r * sa + ty);
                let k = KAPPA;
                self.cubic_to(
                    p_out_end.0 + tx * k,
                    p_out_end.1 + ty * k,
                    tip.0 + rx * k,
                    tip.1 + ry * k,
                    tip.0,
                    tip.1,
                )
                .cubic_to(
                    tip.0 - rx * k,
                    tip.1 - ry * k,
                    p_in_end.0 + tx * k,
                    p_in_end.1 + ty * k,
                    p_in_end.0,
                    p_in_end.1,
                );
            } else {
                self.line_to(p_in_end.0, p_in_end.1);
            }

            let rev_step = -step;
            let rev_alpha = -alpha;
            for _ in 0..segs {
                let next_a = a + rev_step;
                let (sb, cb) = (sinf(next_a), cosf(next_a));
                let c1x = cx + r_in * (ca - rev_alpha * sa);
                let c1y = cy + r_in * (sa + rev_alpha * ca);
                let c2x = cx + r_in * (cb + rev_alpha * sb);
                let c2y = cy + r_in * (sb - rev_alpha * cb);
                let ex = cx + r_in * cb;
                let ey = cy + r_in * sb;
                self.cubic_to(c1x, c1y, c2x, c2y, ex, ey);
                a = next_a;
                ca = cb;
                sa = sb;
            }

            if round_caps {
                // C1-smooth CW semicircular cap around start centerline `(cx + r*c0, cy + r*s0)`.
                let p_in0 = (cx + r_in * c0, cy + r_in * s0);
                let rx0 = c0 * half;
                let ry0 = s0 * half;
                let tx0 = -s0 * half;
                let ty0 = c0 * half;
                let tip0 = (cx + r * c0 - tx0, cy + r * s0 - ty0);
                let k = KAPPA;
                self.cubic_to(
                    p_in0.0 - tx0 * k,
                    p_in0.1 - ty0 * k,
                    tip0.0 - rx0 * k,
                    tip0.1 - ry0 * k,
                    tip0.0,
                    tip0.1,
                )
                .cubic_to(
                    tip0.0 + rx0 * k,
                    tip0.1 + ry0 * k,
                    p_out0.0 - tx0 * k,
                    p_out0.1 - ty0 * k,
                    p_out0.0,
                    p_out0.1,
                );
            }
            self.close()
        }
    }

    /// Add an anti-aliased stroked line segment from `(x0, y0)` to `(x1, y1)` with width `stroke_w`
    /// and optional semicircular rounded end-caps.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_line_stroke(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        round_caps: bool,
    ) -> &mut Self {
        if stroke_w <= 0.0 {
            return self;
        }
        let half = stroke_w * 0.5;
        let dx = x1 - x0;
        let dy = y1 - y0;
        let len_sq = dx * dx + dy * dy;
        if len_sq < 1e-6 {
            if round_caps {
                return self.add_circle(x0, y0, half);
            }
            return self;
        }
        let inv_len = 1.0 / sqrtf(len_sq);
        let tx = dx * inv_len;
        let ty = dy * inv_len;
        // Left-hand normal in Y-down screen coordinates so the capsule contour winds
        // clockwise (+1), matching `add_rect`, `add_circle`, `add_arc_stroke`, and icon fills
        // under `FillRule::NonZero` (zero opposite-winding cancellation when batched together).
        let nx = ty * half;
        let ny = -tx * half;

        let p0_l = (x0 + nx, y0 + ny);
        let p1_l = (x1 + nx, y1 + ny);
        let p1_r = (x1 - nx, y1 - ny);
        let p0_r = (x0 - nx, y0 - ny);

        if !round_caps {
            self.move_to(p0_l.0, p0_l.1)
                .line_to(p1_l.0, p1_l.1)
                .line_to(p1_r.0, p1_r.1)
                .line_to(p0_r.0, p0_r.1)
                .close()
        } else {
            let fx = tx * half;
            let fy = ty * half;
            let k = KAPPA;

            // Semicircle tip at p1 = (x1 + fx, y1 + fy) and p0 = (x0 - fx, y0 - fy)
            let tip1 = (x1 + fx, y1 + fy);
            let tip0 = (x0 - fx, y0 - fy);

            self.move_to(p0_l.0, p0_l.1)
                .line_to(p1_l.0, p1_l.1)
                // Round cap around p1: p1_l -> tip1 -> p1_r
                .cubic_to(
                    p1_l.0 + fx * k,
                    p1_l.1 + fy * k,
                    tip1.0 + nx * k,
                    tip1.1 + ny * k,
                    tip1.0,
                    tip1.1,
                )
                .cubic_to(
                    tip1.0 - nx * k,
                    tip1.1 - ny * k,
                    p1_r.0 + fx * k,
                    p1_r.1 + fy * k,
                    p1_r.0,
                    p1_r.1,
                )
                .line_to(p0_r.0, p0_r.1)
                // Round cap around p0: p0_r -> tip0 -> p0_l
                .cubic_to(
                    p0_r.0 - fx * k,
                    p0_r.1 - fy * k,
                    tip0.0 - nx * k,
                    tip0.1 - ny * k,
                    tip0.0,
                    tip0.1,
                )
                .cubic_to(
                    tip0.0 + nx * k,
                    tip0.1 + ny * k,
                    p0_l.0 - fx * k,
                    p0_l.1 - fy * k,
                    p0_l.0,
                    p0_l.1,
                )
                .close()
        }
    }

    /// Add an anti-aliased stroked polyline (open or closed) through `pts` with width `stroke_w`.
    ///
    /// Uses rounded segment capsules so sharp joints never suffer miter spikes or corner gaps
    /// under `FillRule::NonZero`.
    pub fn add_polyline_stroke(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
    ) -> &mut Self {
        if pts.len() < 2 || stroke_w <= 0.0 {
            return self;
        }
        for i in 0..(pts.len() - 1) {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[i + 1];
            self.add_line_stroke(x0, y0, x1, y1, stroke_w, true);
        }
        if closed && pts.len() >= 3 {
            let (x0, y0) = pts[pts.len() - 1];
            let (x1, y1) = pts[0];
            self.add_line_stroke(x0, y0, x1, y1, stroke_w, true);
        }
        self
    }

    /// Add a filled triangle through `(x0, y0)`, `(x1, y1)`, `(x2, y2)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_triangle(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
    ) -> &mut Self {
        self.move_to(x0, y0)
            .line_to(x1, y1)
            .line_to(x2, y2)
            .close()
    }

    /// Add a 6-vertex beveled geometric HUD clock segment inside `(x, y, w, h)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn add_beveled_segment(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        horizontal: bool,
    ) -> &mut Self {
        if w <= 0.0 || h <= 0.0 {
            return self;
        }
        if horizontal {
            let b = (h * 0.5).min(w * 0.45);
            let ym = y + h * 0.5;
            self.move_to(x, ym)
                .line_to(x + b, y)
                .line_to(x + w - b, y)
                .line_to(x + w, ym)
                .line_to(x + w - b, y + h)
                .line_to(x + b, y + h)
                .close()
        } else {
            let b = (w * 0.5).min(h * 0.45);
            let xm = x + w * 0.5;
            self.move_to(xm, y)
                .line_to(x + w, y + b)
                .line_to(x + w, y + h - b)
                .line_to(xm, y + h)
                .line_to(x, y + h - b)
                .line_to(x, y + b)
                .close()
        }
    }
}
