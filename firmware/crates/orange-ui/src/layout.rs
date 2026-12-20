//! Lightweight zero-allocation declarative layout helpers and de-cardified optical UI primitives.
//!
//! Avoids heavy boxed cards in favor of crisp vector icons, optical hairlines, radial ring
//! gauges, and smooth luminance accents tailored for additive monochrome green AR waveguides.

use core::f32::consts::{FRAC_PI_2, TAU};

use orange_anim::{clamp, clamp01, lerp};
use orange_icons::Icon;

use crate::backend::{RectF, RenderBackend, StereoPainter, TextAlign, luma};

/// Nine-point alignment anchor inside a container [`RectF`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum StackAnchor {
    TopLeft,
    TopCenter,
    TopRight,
    CenterLeft,
    #[default]
    Center,
    CenterRight,
    BottomLeft,
    BottomCenter,
    BottomRight,
}

impl StackAnchor {
    /// Return the anchor point `(x, y)` on `container`.
    #[inline]
    pub const fn anchor_point(self, container: RectF) -> (f32, f32) {
        let x = match self {
            StackAnchor::TopLeft | StackAnchor::CenterLeft | StackAnchor::BottomLeft => container.x,
            StackAnchor::TopCenter | StackAnchor::Center | StackAnchor::BottomCenter => {
                container.x + container.w * 0.5
            }
            StackAnchor::TopRight | StackAnchor::CenterRight | StackAnchor::BottomRight => {
                container.x + container.w
            }
        };
        let y = match self {
            StackAnchor::TopLeft | StackAnchor::TopCenter | StackAnchor::TopRight => container.y,
            StackAnchor::CenterLeft | StackAnchor::Center | StackAnchor::CenterRight => {
                container.y + container.h * 0.5
            }
            StackAnchor::BottomLeft | StackAnchor::BottomCenter | StackAnchor::BottomRight => {
                container.y + container.h
            }
        };
        (x, y)
    }

    /// Place a child box of size `(w, h)` inside `container` aligned to this anchor.
    #[inline]
    pub const fn place(self, container: RectF, w: f32, h: f32) -> RectF {
        let x = match self {
            StackAnchor::TopLeft | StackAnchor::CenterLeft | StackAnchor::BottomLeft => container.x,
            StackAnchor::TopCenter | StackAnchor::Center | StackAnchor::BottomCenter => {
                container.x + (container.w - w) * 0.5
            }
            StackAnchor::TopRight | StackAnchor::CenterRight | StackAnchor::BottomRight => {
                container.x + container.w - w
            }
        };
        let y = match self {
            StackAnchor::TopLeft | StackAnchor::TopCenter | StackAnchor::TopRight => container.y,
            StackAnchor::CenterLeft | StackAnchor::Center | StackAnchor::CenterRight => {
                container.y + (container.h - h) * 0.5
            }
            StackAnchor::BottomLeft | StackAnchor::BottomCenter | StackAnchor::BottomRight => {
                container.y + container.h - h
            }
        };
        RectF::new(x, y, w, h)
    }
}

/// Zero-allocation geometric splitters and placement helpers on [`RectF`].
impl RectF {
    /// Carve a slice of `width` off the left edge, returning `(left_slice, remaining_right)`.
    #[inline]
    pub fn split_left(&self, width: f32, gap: f32) -> (RectF, RectF) {
        let w = clamp(width, 0.0, self.w);
        let g = clamp(gap, 0.0, self.w - w);
        let left = RectF::new(self.x, self.y, w, self.h);
        let rest = RectF::new(self.x + w + g, self.y, (self.w - w - g).max(0.0), self.h);
        (left, rest)
    }

    /// Carve a slice of `width` off the right edge, returning `(remaining_left, right_slice)`.
    #[inline]
    pub fn split_right(&self, width: f32, gap: f32) -> (RectF, RectF) {
        let w = clamp(width, 0.0, self.w);
        let g = clamp(gap, 0.0, self.w - w);
        let rest_w = (self.w - w - g).max(0.0);
        let left = RectF::new(self.x, self.y, rest_w, self.h);
        let right = RectF::new(self.x + self.w - w, self.y, w, self.h);
        (left, right)
    }

    /// Carve a slice of `height` off the top edge, returning `(top_slice, remaining_bottom)`.
    #[inline]
    pub fn split_top(&self, height: f32, gap: f32) -> (RectF, RectF) {
        let h = clamp(height, 0.0, self.h);
        let g = clamp(gap, 0.0, self.h - h);
        let top = RectF::new(self.x, self.y, self.w, h);
        let rest = RectF::new(self.x, self.y + h + g, self.w, (self.h - h - g).max(0.0));
        (top, rest)
    }

    /// Carve a slice of `height` off the bottom edge, returning `(remaining_top, bottom_slice)`.
    #[inline]
    pub fn split_bottom(&self, height: f32, gap: f32) -> (RectF, RectF) {
        let h = clamp(height, 0.0, self.h);
        let g = clamp(gap, 0.0, self.h - h);
        let rest_h = (self.h - h - g).max(0.0);
        let top = RectF::new(self.x, self.y, self.w, rest_h);
        let bottom = RectF::new(self.x, self.y + self.h - h, self.w, h);
        (top, bottom)
    }

    /// Split horizontally by `ratio` in `0.0..=1.0` with `gap` between panes.
    #[inline]
    pub fn split_h_ratio(&self, ratio: f32, gap: f32) -> (RectF, RectF) {
        let g = clamp(gap, 0.0, self.w);
        let avail = (self.w - g).max(0.0);
        let lw = avail * clamp01(ratio);
        let rw = (avail - lw).max(0.0);
        (
            RectF::new(self.x, self.y, lw, self.h),
            RectF::new(self.x + lw + g, self.y, rw, self.h),
        )
    }

    /// Split vertically by `ratio` in `0.0..=1.0` with `gap` between panes.
    #[inline]
    pub fn split_v_ratio(&self, ratio: f32, gap: f32) -> (RectF, RectF) {
        let g = clamp(gap, 0.0, self.h);
        let avail = (self.h - g).max(0.0);
        let th = avail * clamp01(ratio);
        let bh = (avail - th).max(0.0);
        (
            RectF::new(self.x, self.y, self.w, th),
            RectF::new(self.x, self.y + th + g, self.w, bh),
        )
    }

    /// Apply asymmetric edge padding `(left, top, right, bottom)`.
    #[inline]
    pub fn pad(&self, left: f32, top: f32, right: f32, bottom: f32) -> RectF {
        let w = (self.w - left - right).max(0.0);
        let h = (self.h - top - bottom).max(0.0);
        RectF::new(self.x + left, self.y + top, w, h)
    }

    /// Place a box of size `(w, h)` inside `self` aligned to `anchor`.
    #[inline]
    pub const fn place_aligned(&self, w: f32, h: f32, anchor: StackAnchor) -> RectF {
        anchor.place(*self, w, h)
    }
}

/// Immediate-mode horizontal row allocator inside a [`RectF`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct RowLayout {
    bounds: RectF,
    remaining: RectF,
    gap: f32,
}

impl RowLayout {
    /// Start a horizontal row layout inside `bounds` with spacing `gap` between items.
    #[inline]
    pub fn new(bounds: RectF, gap: f32) -> Self {
        let g = if gap.is_finite() && gap > 0.0 {
            gap
        } else {
            0.0
        };
        Self {
            bounds,
            remaining: bounds,
            gap: g,
        }
    }

    /// Allocate the next fixed-width slot from the left edge.
    #[inline]
    pub fn next(&mut self, width: f32) -> RectF {
        let (slot, rest) = self.remaining.split_left(width, self.gap);
        self.remaining = rest;
        slot
    }

    /// Allocate a fixed-width slot anchored to the right edge.
    #[inline]
    pub fn next_right(&mut self, width: f32) -> RectF {
        let (rest, slot) = self.remaining.split_right(width, self.gap);
        self.remaining = rest;
        slot
    }

    /// Allocate a slot occupying `frac` (`0.0..=1.0`) of the *original* row width.
    #[inline]
    pub fn next_fraction(&mut self, frac: f32) -> RectF {
        let w = self.bounds.w * clamp01(frac);
        self.next(w)
    }

    /// Advance the left cursor by `px` empty horizontal spacing.
    #[inline]
    pub fn space(&mut self, px: f32) {
        let (_, rest) = self.remaining.split_left(px, 0.0);
        self.remaining = rest;
    }

    /// Return the unallocated remaining rectangle.
    #[inline]
    pub const fn remaining(&self) -> RectF {
        self.remaining
    }

    /// Compute equal-width slot `index` out of `count` across the full row bounds.
    pub fn slot_equal(&self, index: usize, count: usize) -> RectF {
        if count == 0 || index >= count {
            return RectF::ZERO;
        }
        let total_gap = self.gap * ((count - 1) as f32);
        let slot_w = ((self.bounds.w - total_gap) / (count as f32)).max(0.0);
        let x = self.bounds.x + (index as f32) * (slot_w + self.gap);
        RectF::new(x, self.bounds.y, slot_w, self.bounds.h)
    }
}

/// Immediate-mode vertical column allocator inside a [`RectF`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ColLayout {
    bounds: RectF,
    remaining: RectF,
    gap: f32,
}

impl ColLayout {
    /// Start a vertical column layout inside `bounds` with spacing `gap` between items.
    #[inline]
    pub fn new(bounds: RectF, gap: f32) -> Self {
        let g = if gap.is_finite() && gap > 0.0 {
            gap
        } else {
            0.0
        };
        Self {
            bounds,
            remaining: bounds,
            gap: g,
        }
    }

    /// Allocate the next fixed-height slot from the top edge.
    #[inline]
    pub fn next(&mut self, height: f32) -> RectF {
        let (slot, rest) = self.remaining.split_top(height, self.gap);
        self.remaining = rest;
        slot
    }

    /// Allocate a fixed-height slot anchored to the bottom edge.
    #[inline]
    pub fn next_bottom(&mut self, height: f32) -> RectF {
        let (rest, slot) = self.remaining.split_bottom(height, self.gap);
        self.remaining = rest;
        slot
    }

    /// Allocate a slot occupying `frac` (`0.0..=1.0`) of the *original* column height.
    #[inline]
    pub fn next_fraction(&mut self, frac: f32) -> RectF {
        let h = self.bounds.h * clamp01(frac);
        self.next(h)
    }

    /// Advance the top cursor by `px` empty vertical spacing.
    #[inline]
    pub fn space(&mut self, px: f32) {
        let (_, rest) = self.remaining.split_top(px, 0.0);
        self.remaining = rest;
    }

    /// Return the unallocated remaining rectangle.
    #[inline]
    pub const fn remaining(&self) -> RectF {
        self.remaining
    }

    /// Compute equal-height slot `index` out of `count` across the full column bounds.
    pub fn slot_equal(&self, index: usize, count: usize) -> RectF {
        if count == 0 || index >= count {
            return RectF::ZERO;
        }
        let total_gap = self.gap * ((count - 1) as f32);
        let slot_h = ((self.bounds.h - total_gap) / (count as f32)).max(0.0);
        let y = self.bounds.y + (index as f32) * (slot_h + self.gap);
        RectF::new(self.bounds.x, y, self.bounds.w, slot_h)
    }
}

/// Uniform 2D zero-allocation grid layout over a [`RectF`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct GridLayout {
    bounds: RectF,
    cols: usize,
    rows: usize,
    gap_x: f32,
    gap_y: f32,
    cell_w: f32,
    cell_h: f32,
}

impl GridLayout {
    /// Construct a `cols × rows` grid inside `bounds` with spacing `(gap_x, gap_y)`.
    pub fn new(bounds: RectF, cols: usize, rows: usize, gap_x: f32, gap_y: f32) -> Self {
        let gx = if gap_x.is_finite() && gap_x > 0.0 {
            gap_x
        } else {
            0.0
        };
        let gy = if gap_y.is_finite() && gap_y > 0.0 {
            gap_y
        } else {
            0.0
        };
        let cell_w = if cols > 0 {
            ((bounds.w - gx * ((cols - 1) as f32)) / (cols as f32)).max(0.0)
        } else {
            0.0
        };
        let cell_h = if rows > 0 {
            ((bounds.h - gy * ((rows - 1) as f32)) / (rows as f32)).max(0.0)
        } else {
            0.0
        };
        Self {
            bounds,
            cols,
            rows,
            gap_x: gx,
            gap_y: gy,
            cell_w,
            cell_h,
        }
    }

    /// Number of columns.
    #[inline]
    pub const fn cols(&self) -> usize {
        self.cols
    }

    /// Number of rows.
    #[inline]
    pub const fn rows(&self) -> usize {
        self.rows
    }

    /// Uniform cell dimensions `(cell_w, cell_h)`.
    #[inline]
    pub const fn cell_size(&self) -> (f32, f32) {
        (self.cell_w, self.cell_h)
    }

    /// Return the rectangle for cell `(col, row)`, or [`RectF::ZERO`] if out of bounds.
    pub fn cell(&self, col: usize, row: usize) -> RectF {
        if col >= self.cols || row >= self.rows {
            return RectF::ZERO;
        }
        let x = self.bounds.x + (col as f32) * (self.cell_w + self.gap_x);
        let y = self.bounds.y + (row as f32) * (self.cell_h + self.gap_y);
        RectF::new(x, y, self.cell_w, self.cell_h)
    }

    /// Return the rectangle for row-major cell `index` (`col = index % cols, row = index / cols`).
    #[inline]
    pub fn cell_index(&self, index: usize) -> RectF {
        if self.cols == 0 {
            return RectF::ZERO;
        }
        self.cell(index % self.cols, index / self.cols)
    }

    /// Return the merged rectangle spanning `col_span × row_span` cells starting at `(col, row)`.
    pub fn cell_span(&self, col: usize, row: usize, col_span: usize, row_span: usize) -> RectF {
        if col >= self.cols || row >= self.rows || col_span == 0 || row_span == 0 {
            return RectF::ZERO;
        }
        let c_end = (col + col_span).min(self.cols) - 1;
        let r_end = (row + row_span).min(self.rows) - 1;
        let a = self.cell(col, row);
        let b = self.cell(c_end, r_end);
        a.union(b)
    }
}

/// Draw a minimal, de-cardified optical hairline divider between `(x0, y0)` and `(x1, y1)`.
#[inline]
pub fn draw_hairline_divider<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    luma_val: u8,
    alpha: u8,
) {
    painter.stroke_line(x0, y0, x1, y1, 1.0, false, luma_val, alpha);
}

/// Draw a minimalist optical hairline battery indicator at `(x, y)` with dimensions `w × h`.
///
/// Uses a clean hairline shell, tiny positive terminal nib, smooth fill bar proportional to
/// `pct` (`0..=100`), and an optional charging icon accent.
#[allow(clippy::too_many_arguments)]
pub fn draw_minimal_battery<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pct: u8,
    charging: bool,
    luma_val: u8,
    alpha: u8,
) {
    if w <= 4.0 || h <= 4.0 || alpha == 0 {
        return;
    }
    let nib_w = clamp(w * 0.10, 1.5, 3.0);
    let nib_gap = 1.0;
    let body_w = (w - nib_w - nib_gap).max(2.0);
    let body = RectF::new(x, y, body_w, h);
    let radius = clamp(h * 0.22, 1.2, 3.0);
    let stroke_w = 1.2;

    // Hairline battery outline
    painter.stroke_rect(body, radius, stroke_w, luma_val, alpha);

    // Positive terminal nib on right
    let nib_h = (h * 0.44).max(2.0);
    let nib = RectF::new(
        x + body_w + nib_gap,
        y + (h - nib_h) * 0.5,
        nib_w,
        nib_h,
    );
    painter.fill_rect(nib, nib_w * 0.4, luma_val, alpha);

    // Interior charge bar
    let frac = (pct.min(100) as f32) / 100.0;
    let inner = body.inset(2.0, 2.0);
    let fill_w = inner.w * frac;
    if fill_w > 0.5 && inner.h > 0.5 {
        let fill_luma = if pct <= 15 && !charging {
            luma::DIM
        } else {
            luma_val
        };
        let fill_rect = RectF::new(inner.x, inner.y, fill_w, inner.h);
        painter.fill_rect(fill_rect, (radius - 0.8).max(0.5), fill_luma, alpha);
    }

    // Optional charging lightning indicator centered over the battery shell
    if charging {
        let (cx, cy) = body.center();
        let icon_sz = clamp(h * 1.15, 8.0, 18.0);
        painter.draw_icon(Icon::BatteryCharging, cx, cy, icon_sz, 0.0, luma::BRIGHT, alpha);
    }
}

/// Draw a de-cardified horizontal progress hairline with a faint track, active glowing fill,
/// and subtle optical playhead tip dot.
#[allow(clippy::too_many_arguments)]
pub fn draw_progress_line<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    x: f32,
    y: f32,
    w: f32,
    progress_01: f32,
    thickness: f32,
    track_luma: u8,
    fill_luma: u8,
    alpha: u8,
) {
    if w <= 0.0 || thickness <= 0.0 || alpha == 0 {
        return;
    }
    let p = clamp01(progress_01);
    let track_w = (thickness * 0.65).max(1.0);
    let track_alpha = luma::scale_alpha(alpha, 0.65);

    painter.stroke_line(x, y, x + w, y, track_w, true, track_luma, track_alpha);

    let fill_end = x + w * p;
    if p > 0.002 {
        painter.stroke_line(x, y, fill_end, y, thickness, true, fill_luma, alpha);
        painter.fill_circle(fill_end, y, (thickness * 0.95).max(1.2), luma::BRIGHT, alpha);
    }
}

/// Draw a minimalist radial ring gauge starting at 12 o'clock (`-PI / 2`) and sweeping clockwise.
#[allow(clippy::too_many_arguments)]
pub fn draw_ring_gauge<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cx: f32,
    cy: f32,
    radius: f32,
    stroke_w: f32,
    progress_01: f32,
    track_luma: u8,
    fill_luma: u8,
    alpha: u8,
) {
    if radius <= 0.0 || stroke_w <= 0.0 || alpha == 0 {
        return;
    }
    let p = clamp01(progress_01);
    let track_alpha = luma::scale_alpha(alpha, 0.45);
    painter.stroke_circle(cx, cy, radius, (stroke_w * 0.75).max(1.0), track_luma, track_alpha);

    if p > 0.002 {
        let sweep = TAU * p;
        painter.stroke_arc(cx, cy, radius, -FRAC_PI_2, sweep, stroke_w, fill_luma, alpha);

        // Luminous leading tip dot when partially filled
        if p < 0.995 {
            let end_angle = -FRAC_PI_2 + sweep;
            let tx = cx + radius * libm::cosf(end_angle);
            let ty = cy + radius * libm::sinf(end_angle);
            painter.fill_circle(tx, ty, (stroke_w * 0.7).max(1.2), luma::BRIGHT, alpha);
        }
    }
}

/// Draw a de-cardified optical status indicator with optional crisp icon, clean typography,
/// and an active bottom glow hairline (no heavy bordered card box!).
#[allow(clippy::too_many_arguments)]
pub fn draw_status_pill_minimal<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    r: RectF,
    icon: Option<Icon>,
    label: &str,
    size_px: u8,
    active_01: f32,
    alpha: u8,
) {
    if r.is_empty() || alpha == 0 {
        return;
    }
    let a01 = clamp01(active_01);
    let fg_luma = luma::lerp_luma(luma::TEXT, luma::BRIGHT, a01);
    let icon_luma = luma::lerp_luma(luma::DIM, luma::BRIGHT, a01);
    let (cx, cy) = r.center();

    // Subtle atmospheric wash only when active (no hard rectangular frame)
    if a01 > 0.04 {
        let glow_alpha = luma::scale_alpha(alpha, a01 * 0.32);
        painter.fill_linear_grad_rect(
            r,
            r.h * 0.35,
            (r.x, r.y),
            (r.x, r.bottom()),
            luma::FAINT,
            luma::SUBTLE,
            0,
            glow_alpha,
        );
    }

    match (icon, !label.is_empty()) {
        (Some(ic), true) => {
            let icon_sz = clamp((size_px as f32) * 1.15, 10.0, r.h * 0.78);
            let gap = 5.0;
            let (tw, _) = painter.measure_text(label, size_px);
            let total_w = icon_sz + gap + tw;
            let start_x = cx - total_w * 0.5;
            painter.draw_icon(ic, start_x + icon_sz * 0.5, cy, icon_sz, 0.0, icon_luma, alpha);
            painter.draw_text(
                label,
                start_x + icon_sz + gap,
                cy,
                size_px,
                fg_luma,
                alpha,
                TextAlign::Left,
            );
        }
        (Some(ic), false) => {
            let icon_sz = clamp((size_px as f32) * 1.25, 10.0, r.h * 0.80);
            painter.draw_icon(ic, cx, cy, icon_sz, 0.0, icon_luma, alpha);
        }
        (None, true) => {
            painter.draw_text(label, cx, cy, size_px, fg_luma, alpha, TextAlign::Center);
        }
        (None, false) => {}
    }

    // Active optical hairline underline expanding from center
    if a01 > 0.04 {
        let line_w = lerp(r.w * 0.25, r.w * 0.78, a01);
        let y_line = r.bottom() - 1.5;
        let line_alpha = luma::scale_alpha(alpha, a01);
        painter.stroke_line(
            cx - line_w * 0.5,
            y_line,
            cx + line_w * 0.5,
            y_line,
            1.4,
            true,
            luma::BRIGHT,
            line_alpha,
        );
    }
}
