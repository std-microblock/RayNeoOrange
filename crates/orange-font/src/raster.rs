//! Zero-heap analytical area-coverage `A8` scanline rasterizer.
//!
//! Converts TrueType quadratic Bézier contours directly into smooth 8-bit
//! anti-aliased coverage bitmaps (`0x00` transparent .. `0xFF` opaque) using
//! exact per-pixel trapezoidal area integration and non-zero winding.
//!
//! Optimized for `10..=48 px` glyphs on Cortex-M55 (hard-float FPU) and 16-level
//! grayscale green AR waveguides, with zero heap allocation and no edge-count
//! truncation even on dense CJK characters.

use libm::{ceilf, fabsf, floorf, sqrtf};

use crate::source::FontData;
use crate::ttf::{GlyphHeader, OutlineSink, TtfFont};

/// Nominal edge budget reference for scanline rasterization profiling.
pub const MAX_EDGES: usize = 768;

/// Maximum rasterized glyph width or height in pixels (`56 × 56`, cleanly covers `10..=48 px`).
pub const MAX_GLYPH_DIM: usize = 56;

/// Stride of the internal coverage prefix-sum grid (`MAX_GLYPH_DIM + 1` for sentinel column).
const SCRATCH_STRIDE: usize = MAX_GLYPH_DIM + 1;

/// Total `f32` cells in [`RasterScratch`] (`57 × 56 = 3,192` floats = `12,768` bytes).
const SCRATCH_CELLS: usize = SCRATCH_STRIDE * MAX_GLYPH_DIM;

/// Maximum quadratic Bézier chord deviation in pixels before subdividing.
const QUAD_FLATNESS_PX: f32 = 0.125;

/// Reusable zero-heap scratch buffer for [`Rasterizer`].
///
/// Place inside a static [`crate::GlyphAtlas`] or caller-owned `.bss` struct to
/// keep task stack usage tiny (< 512 bytes) on embedded Cortex-M55 targets.
pub struct RasterScratch {
    acc: [f32; SCRATCH_CELLS],
}

impl Default for RasterScratch {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl RasterScratch {
    /// Create a zeroed [`RasterScratch`] (const-constructible for `.bss` statics).
    pub const fn new() -> Self {
        Self {
            acc: [0.0; SCRATCH_CELLS],
        }
    }
}

/// Metrics produced by [`rasterize_glyph`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RasterMetrics {
    /// Rasterized bitmap width in pixels (`0` for empty glyphs like space).
    pub width: u8,
    /// Rasterized bitmap height in pixels (`0` for empty glyphs like space).
    pub height: u8,
    /// Horizontal offset from pen X to bitmap left edge in pixels.
    pub bearing_x: i8,
    /// Vertical offset from baseline UP to bitmap top edge in pixels (`top_y = baseline_y - bearing_y`).
    pub bearing_y: i8,
    /// Horizontal pen advance in pixels.
    pub advance_x: f32,
}

/// Analytical area-coverage `A8` scanline rasterizer implementing [`OutlineSink`].
///
/// Coordinates received via [`OutlineSink`] are scaled from TrueType `Y`-up
/// font units into `Y`-down pixel coordinates:
/// - `rx = fx * scale + offset_x`
/// - `ry = offset_y - fy * scale`
pub struct Rasterizer<'a> {
    scratch: &'a mut RasterScratch,
    width: usize,
    height: usize,
    row_stride: usize,
    scale: f32,
    offset_x: f32,
    offset_y: f32,
    cur_x: f32,
    cur_y: f32,
    start_x: f32,
    start_y: f32,
    has_current: bool,
    edge_count: usize,
}

impl<'a> Rasterizer<'a> {
    /// Initialize a new rasterizer targeting a `width × height` pixel grid
    /// (clamped to [`MAX_GLYPH_DIM`]).
    ///
    /// Only the active `height × (width + 1)` region of `scratch` is cleared.
    pub fn new(
        scratch: &'a mut RasterScratch,
        width: usize,
        height: usize,
        scale: f32,
        offset_x: f32,
        offset_y: f32,
    ) -> Self {
        let w = width.min(MAX_GLYPH_DIM);
        let h = height.min(MAX_GLYPH_DIM);
        let row_stride = w + 1;
        let active = h * row_stride;
        scratch.acc[..active].fill(0.0);

        Self {
            scratch,
            width: w,
            height: h,
            row_stride,
            scale,
            offset_x,
            offset_y,
            cur_x: 0.0,
            cur_y: 0.0,
            start_x: 0.0,
            start_y: 0.0,
            has_current: false,
            edge_count: 0,
        }
    }

    /// Number of flattened line segments accumulated so far.
    #[inline]
    pub const fn edge_count(&self) -> usize {
        self.edge_count
    }

    /// Rasterized bitmap width in pixels.
    #[inline]
    pub const fn width(&self) -> usize {
        self.width
    }

    /// Rasterized bitmap height in pixels.
    #[inline]
    pub const fn height(&self) -> usize {
        self.height
    }

    #[inline]
    fn to_px(&self, fx: f32, fy: f32) -> (f32, f32) {
        (fx * self.scale + self.offset_x, self.offset_y - fy * self.scale)
    }

    /// Accumulate exact analytical signed area coverage for a directed line
    /// segment `(x0, y0) -> (x1, y1)` in `Y`-down pixel space.
    pub fn draw_line_px(&mut self, x0: f32, y0: f32, x1: f32, y1: f32) {
        if self.width == 0 || self.height == 0 {
            return;
        }
        if !x0.is_finite() || !y0.is_finite() || !x1.is_finite() || !y1.is_finite() {
            return;
        }
        if y0 == y1 {
            return;
        }
        self.edge_count += 1;

        let (dir, mut p0x, mut p0y, mut p1x, mut p1y) = if y0 < y1 {
            (1.0f32, x0, y0, x1, y1)
        } else {
            (-1.0f32, x1, y1, x0, y0)
        };

        let h_f = self.height as f32;
        if p1y <= 0.0 || p0y >= h_f {
            return;
        }

        let dx = p1x - p0x;
        let dy = p1y - p0y;
        let dxdy = dx / dy;
        if !dxdy.is_finite() {
            return;
        }

        if p0y < 0.0 {
            p0x += -p0y * dxdy;
            p0y = 0.0;
        }
        if p1y > h_f {
            p1x -= (p1y - h_f) * dxdy;
            p1y = h_f;
        }
        let _ = p1x;
        if p0y >= p1y {
            return;
        }

        let y_start = (floorf(p0y) as i32).max(0);
        let y_end = (ceilf(p1y) as i32).min(self.height as i32);
        let w = self.width;
        let w_i32 = w as i32;
        let stride = self.row_stride;

        for row in y_start..y_end {
            let row_f = row as f32;
            let sy0 = if p0y > row_f { p0y } else { row_f };
            let sy1 = if p1y < row_f + 1.0 { p1y } else { row_f + 1.0 };
            let seg_dy = sy1 - sy0;
            if seg_dy <= 0.0 {
                continue;
            }

            let sx0 = p0x + (sy0 - p0y) * dxdy;
            let sx1 = p0x + (sy1 - p0y) * dxdy;
            let (xa, xb) = if sx0 <= sx1 { (sx0, sx1) } else { (sx1, sx0) };

            let row_off = (row as usize) * stride;
            let col_a = floorf(xa) as i32;
            let col_b = floorf(xb) as i32;

            if col_a >= w_i32 {
                continue;
            }
            if col_b < 0 {
                self.scratch.acc[row_off] += dir * seg_dy;
                continue;
            }

            if col_a == col_b {
                let sdy = dir * seg_dy;
                let xm = 0.5 * (xa + xb) - col_a as f32;
                let area = sdy * (1.0 - xm);
                let c = col_a as usize;
                self.scratch.acc[row_off + c] += area;
                self.scratch.acc[row_off + c + 1] += sdy - area;
            } else {
                let inv_span_x = 1.0 / (xb - xa);
                let mut cur_x = xa;
                let mut c = col_a;
                // Collapse all negative columns (< 0) into a single O(1) prefix-sum contribution.
                if c < 0 {
                    let frac0 = -cur_x * inv_span_x;
                    self.scratch.acc[row_off] += dir * seg_dy * frac0;
                    cur_x = 0.0;
                    c = 0;
                }
                let c_end = col_b.min(w_i32 - 1);
                while c <= c_end {
                    let next_x = if c == col_b { xb } else { (c + 1) as f32 };
                    let frac = (next_x - cur_x) * inv_span_x;
                    let sdy = dir * seg_dy * frac;
                    let xm = 0.5 * (cur_x + next_x) - c as f32;
                    let area = sdy * (1.0 - xm);
                    let cu = c as usize;
                    self.scratch.acc[row_off + cu] += area;
                    self.scratch.acc[row_off + cu + 1] += sdy - area;
                    cur_x = next_x;
                    c += 1;
                }
            }
        }
    }

    /// Resolve accumulated analytical deltas into an `A8` bitmap (`0x00..=0xFF`)
    /// inside `out` with row stride `out_stride` bytes.
    pub fn finish(self, out: &mut [u8], out_stride: usize) {
        if self.width == 0 || self.height == 0 || out_stride < self.width {
            return;
        }
        let max_rows = (out.len() / out_stride).min(self.height);
        for y in 0..max_rows {
            let src_row = y * self.row_stride;
            let dst_row = y * out_stride;
            let mut sum = 0.0f32;
            for x in 0..self.width {
                sum += self.scratch.acc[src_row + x];
                let cov = fabsf(sum).min(1.0);
                out[dst_row + x] = (cov * 255.0 + 0.5) as u8;
            }
        }
    }
}

impl OutlineSink for Rasterizer<'_> {
    #[inline]
    fn move_to(&mut self, x: f32, y: f32) {
        let (px, py) = self.to_px(x, y);
        self.cur_x = px;
        self.cur_y = py;
        self.start_x = px;
        self.start_y = py;
        self.has_current = true;
    }

    #[inline]
    fn line_to(&mut self, x: f32, y: f32) {
        let (px, py) = self.to_px(x, y);
        if self.has_current {
            self.draw_line_px(self.cur_x, self.cur_y, px, py);
        } else {
            self.start_x = px;
            self.start_y = py;
            self.has_current = true;
        }
        self.cur_x = px;
        self.cur_y = py;
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (px1, py1) = self.to_px(cx, cy);
        let (px2, py2) = self.to_px(x, y);
        if !self.has_current {
            self.cur_x = px2;
            self.cur_y = py2;
            self.start_x = px2;
            self.start_y = py2;
            self.has_current = true;
            return;
        }

        let px0 = self.cur_x;
        let py0 = self.cur_y;
        let ddx = px0 - 2.0 * px1 + px2;
        let ddy = py0 - 2.0 * py1 + py2;
        let err = 0.25 * sqrtf(ddx * ddx + ddy * ddy);

        if err <= QUAD_FLATNESS_PX {
            self.draw_line_px(px0, py0, px2, py2);
        } else {
            let n = (ceilf(sqrtf(err / QUAD_FLATNESS_PX)) as usize).clamp(2, 32);
            let dt = 1.0 / n as f32;
            let bx = 2.0 * (px1 - px0);
            let by = 2.0 * (py1 - py0);
            let mut prev_x = px0;
            let mut prev_y = py0;
            for i in 1..=n {
                let (nx, ny) = if i == n {
                    (px2, py2)
                } else {
                    let t = i as f32 * dt;
                    ((ddx * t + bx) * t + px0, (ddy * t + by) * t + py0)
                };
                self.draw_line_px(prev_x, prev_y, nx, ny);
                prev_x = nx;
                prev_y = ny;
            }
        }

        self.cur_x = px2;
        self.cur_y = py2;
    }

    #[inline]
    fn close(&mut self) {
        if self.has_current {
            if fabsf(self.cur_x - self.start_x) > 1e-5 || fabsf(self.cur_y - self.start_y) > 1e-5 {
                self.draw_line_px(self.cur_x, self.cur_y, self.start_x, self.start_y);
            }
            self.cur_x = self.start_x;
            self.cur_y = self.start_y;
        }
    }
}

/// Rasterize glyph `gid` from `font`/`data` at `size_px` directly into `out`
/// (row stride `out_stride` bytes), clamping bitmap dimensions to `max_w × max_h`
/// and [`MAX_GLYPH_DIM`].
#[allow(clippy::too_many_arguments)]
pub fn rasterize_glyph<D: FontData + ?Sized>(
    font: &TtfFont,
    data: &D,
    gid: u16,
    size_px: f32,
    max_w: usize,
    max_h: usize,
    scratch: &mut RasterScratch,
    out: &mut [u8],
    out_stride: usize,
) -> RasterMetrics {
    let scale = font.scale_for_px(size_px);
    let (adv_units, _lsb) = font.hmetrics(data, gid);
    let advance_x = adv_units as f32 * scale;

    let Some(header) = font.glyph_header(data, gid) else {
        return RasterMetrics {
            width: 0,
            height: 0,
            bearing_x: 0,
            bearing_y: 0,
            advance_x,
        };
    };

    rasterize_glyph_with_header(
        font,
        data,
        header,
        advance_x,
        scale,
        max_w,
        max_h,
        scratch,
        out,
        out_stride,
    )
}

/// Rasterize a pre-resolved [`GlyphHeader`] without re-reading `hmtx`, `loca`, or the `glyf` header.
#[allow(clippy::too_many_arguments)]
pub(crate) fn rasterize_glyph_with_header<D: FontData + ?Sized>(
    font: &TtfFont,
    data: &D,
    header: GlyphHeader,
    advance_x: f32,
    scale: f32,
    max_w: usize,
    max_h: usize,
    scratch: &mut RasterScratch,
    out: &mut [u8],
    out_stride: usize,
) -> RasterMetrics {
    let bbox = header.bbox;
    if header.num_contours == 0 || bbox.x_min >= bbox.x_max || bbox.y_min >= bbox.y_max {
        return RasterMetrics {
            width: 0,
            height: 0,
            bearing_x: 0,
            bearing_y: 0,
            advance_x,
        };
    }

    let x0 = floorf(bbox.x_min as f32 * scale) as i32;
    let x1 = ceilf(bbox.x_max as f32 * scale) as i32;
    let y_top = ceilf(bbox.y_max as f32 * scale) as i32;
    let y_bot = floorf(bbox.y_min as f32 * scale) as i32;

    let w = (x1 - x0).max(0) as usize;
    let h = (y_top - y_bot).max(0) as usize;
    let w = w.min(max_w).min(MAX_GLYPH_DIM).min(out_stride);
    let h = h.min(max_h).min(MAX_GLYPH_DIM);

    if w == 0 || h == 0 || out.len() < h * out_stride {
        return RasterMetrics {
            width: 0,
            height: 0,
            bearing_x: 0,
            bearing_y: 0,
            advance_x,
        };
    }

    let mut rast = Rasterizer::new(scratch, w, h, scale, -(x0 as f32), y_top as f32);
    let has_outline = font.glyph_outline_from_header(data, header, &mut rast);
    if !has_outline {
        return RasterMetrics {
            width: 0,
            height: 0,
            bearing_x: 0,
            bearing_y: 0,
            advance_x,
        };
    }
    rast.finish(out, out_stride);

    RasterMetrics {
        width: w as u8,
        height: h as u8,
        bearing_x: x0.clamp(i8::MIN as i32, i8::MAX as i32) as i8,
        bearing_y: y_top.clamp(i8::MIN as i32, i8::MAX as i32) as i8,
        advance_x,
    }
}
