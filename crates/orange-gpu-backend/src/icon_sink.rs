//! Zero-allocation [`orange_icons::IconSink`] adapter streaming vector icons directly
//! into Vivante `GC265` 16×-AA `FP32` VLC paths via [`orange_gpu::Gpu25DRecorder`].
//!
//! Because `orange-gpu`'s `PathBuf::add_line_stroke`, `add_arc_stroke`, `add_circle`,
//! `add_circle_stroke`, `add_rounded_rect`, `add_rounded_rect_stroke`, and all `orange-icons`
//! fills emit uniform clockwise (`+1` in Y-down) net contours, every stroke, arc, cap, and
//! fill within an icon batches into a single `FillRule::NonZero` hardware draw call —
//! eliminating opposite-winding cancellation and translucent joint double-blending.

use core::f32::consts::{FRAC_PI_2, TAU};

use orange_gpu::fpu::{ceilf, fabsf};
use orange_gpu::{
    BlendMode, FillRule, Gpu25DRecorder, GpuError, Matrix3, PathBuf, Quality,
};
use orange_icons::IconSink;

/// VLC path capacity for batched icon rendering (`640 × 4 B = 2,560 B`) — fits every icon
/// in `orange-icons` in a single `NonZero` draw call.
pub const ICON_PATH_WORDS: usize = 640;

/// [`orange_icons::IconSink`] adapter writing directly into a [`Gpu25DRecorder`] through a
/// caller-owned [`PathBuf`] scratch buffer (keeping `GpuIconSink` pointer-sized and
/// eliminating by-value `2.6 KiB` copies on the MSP stack).
pub struct GpuIconSink<'a, 'r, const CMD_WORDS: usize> {
    rec: &'a mut Gpu25DRecorder<'r, CMD_WORDS>,
    path: &'a mut PathBuf<ICON_PATH_WORDS>,
    luma: u8,
    alpha: u8,
    in_fill: bool,
    overflow: bool,
}

impl<'a, 'r, const CMD_WORDS: usize> GpuIconSink<'a, 'r, CMD_WORDS> {
    /// Construct a new icon sink targeting `rec` using the caller-owned `path` scratch buffer
    /// and monochrome `(luma, alpha)`.
    ///
    /// Resets `path` on entry so a single stack or `.bss` [`PathBuf`] can be reused across
    /// icons without moving `2.6 KiB` by value.
    #[inline]
    pub fn with_scratch(
        rec: &'a mut Gpu25DRecorder<'r, CMD_WORDS>,
        path: &'a mut PathBuf<ICON_PATH_WORDS>,
        luma: u8,
        alpha: u8,
    ) -> Self {
        path.clear();
        Self {
            rec,
            path,
            luma,
            alpha,
            in_fill: false,
            overflow: false,
        }
    }

    /// Construct a new icon sink targeting `rec` with the given `path` scratch buffer and
    /// monochrome `(luma, alpha)` (alias for [`Self::with_scratch`]).
    #[inline]
    pub fn new(
        rec: &'a mut Gpu25DRecorder<'r, CMD_WORDS>,
        path: &'a mut PathBuf<ICON_PATH_WORDS>,
        luma: u8,
        alpha: u8,
    ) -> Self {
        Self::with_scratch(rec, path, luma, alpha)
    }

    /// Returns `true` if any draw call emitted by this sink hit [`GpuError::CmdBufferOverflow`].
    #[inline]
    pub const fn had_overflow(&self) -> bool {
        self.overflow
    }

    /// Flush all queued icon vector contours into the underlying [`Gpu25DRecorder`].
    pub fn flush(&mut self) {
        if self.path.is_overflowed() {
            self.overflow = true;
            self.path.clear();
            return;
        }
        if !self.path.is_empty() {
            self.path.finish();
            if self.path.is_overflowed() {
                self.overflow = true;
            } else if let Err(err) = self.rec.fill_path(
                &*self.path,
                &Matrix3::identity(),
                self.luma,
                self.alpha,
                FillRule::NonZero,
                Quality::High16x,
                BlendMode::SrcOver,
            ) && err == GpuError::CmdBufferOverflow
            {
                self.overflow = true;
            }
            self.path.clear();
        }
    }

    #[inline]
    fn ensure_capacity(&mut self, need_words: usize) {
        if self.path.len_words() + need_words + 2 > ICON_PATH_WORDS {
            self.flush();
        }
    }
}

impl<const CMD_WORDS: usize> IconSink for GpuIconSink<'_, '_, CMD_WORDS> {
    #[inline]
    fn begin_fill(&mut self) {
        self.ensure_capacity(128);
        self.in_fill = true;
    }

    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        if !self.in_fill {
            self.ensure_capacity(64);
        }
        self.path.move_to(x, y);
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        self.path.line_to(x, y);
    }

    #[inline]
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        self.path.quad_to(cx, cy, x, y);
    }

    #[inline]
    fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        self.path.cubic_to(c1x, c1y, c2x, c2y, x, y);
    }

    #[inline]
    fn close(&mut self) {
        self.path.close();
    }

    #[inline]
    fn end_fill(&mut self) {
        self.in_fill = false;
        if self.path.len_words() > ICON_PATH_WORDS - 128 {
            self.flush();
        }
    }

    #[inline]
    fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        if w <= 0.0 || !w.is_finite() {
            return;
        }
        // `add_line_stroke` with round caps emits a CW (+1) capsule using at most 38 words.
        self.ensure_capacity(44);
        self.path.add_line_stroke(x0, y0, x1, y1, w, true);
    }

    #[inline]
    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, w: f32) {
        if r <= 0.0 || w <= 0.0 || !r.is_finite() || !w.is_finite() {
            return;
        }
        // `add_circle_stroke` uses at most 64 words (outer CW + inner CCW -> +1 net winding).
        self.ensure_capacity(72);
        self.path.add_circle_stroke(cx, cy, r, w);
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
        if r <= 0.0 || w <= 0.0 || fabsf(sweep_rad) < 1e-4 || !r.is_finite() || !w.is_finite() {
            return;
        }
        // Normalize sweep positive so `add_arc_stroke_capped` always emits CW (+1) net winding.
        let (start, sweep) = if sweep_rad < 0.0 {
            (start_rad + sweep_rad, -sweep_rad)
        } else {
            (start_rad, sweep_rad)
        };
        let need_words = if sweep >= TAU - 1e-4 {
            72
        } else {
            let segs = (ceilf(sweep / FRAC_PI_2) as usize).clamp(1, 8);
            // move(3) + 2*segs*cubic(14*segs) + 4 cap cubics(28) + close(1) + margin
            36 + 14 * segs
        };
        self.ensure_capacity(need_words);
        self.path
            .add_arc_stroke_capped(cx, cy, r, start, sweep, w, true);
    }

    #[inline]
    fn stroke_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32, w: f32) {
        if rw <= 0.0 || rh <= 0.0 || w <= 0.0 || !w.is_finite() {
            return;
        }
        // `IconSink::stroke_rounded_rect` specifies centerline `(x, y, rw, rh)` and radius `r`;
        // convert to outer box for `PathBuf::add_rounded_rect_stroke`.
        let half = w * 0.5;
        let max_r = 0.5 * if rw < rh { rw } else { rh };
        let cr = r.clamp(0.0, max_r);
        self.ensure_capacity(96);
        self.path.add_rounded_rect_stroke(
            x - half,
            y - half,
            rw + w,
            rh + w,
            cr + half,
            w,
        );
    }

    #[inline]
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32) {
        if r <= 0.0 || !r.is_finite() {
            return;
        }
        self.ensure_capacity(36);
        self.path.add_circle(cx, cy, r);
    }

    #[inline]
    fn fill_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32) {
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        self.ensure_capacity(52);
        self.path.add_rounded_rect(x, y, rw, rh, r);
    }
}
