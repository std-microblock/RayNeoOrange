//! Hardware Vivante `GC265` (`orange-gpu`) implementation of [`orange_ui::RenderBackend`].
//!
//! Bridges `orange-ui` vector primitives, `orange-icons` normalized glyphs, `orange-font`
//! streaming TrueType `A8` atlases, and pre-baked `L8` radial dimming / edge fade overlays
//! directly onto [`orange_gpu::Gpu25DRecorder`] with zero heap allocation.

use libm::{ceilf, fabsf, floorf, roundf};
use orange_font::{FontData, GlyphAtlas, TtfFont, fallback_line_height, measure_line};
use orange_gpu::{
    BlendMode, FillRule, FilterMode, GPU_CMD_WORDS, GPU_GRAD_SLOTS, Gpu25DRecorder, GpuError,
    ImageMode, Matrix3, PathBuf, Quality, Rect, SourceDesc, SourceFormat,
};
use orange_icons::{Icon, TransformSink};
use orange_ui::{RectF, RenderBackend, TextAlign, Tilt25D, VIEWPORT_H, VIEWPORT_W};

use crate::icon_sink::GpuIconSink;
use crate::textures::RADIAL_MASK_INNER_FACTOR;

/// Maximum polygon vertices accepted in a single [`PathBuf`] by [`RenderBackend::fill_poly`]
/// (`84 × 3 + 2 = 254 <= 256` words, safely exceeding `StereoPainter::MAX_POLY_VERTS = 64`).
const FILL_POLY_PATH_WORDS: usize = 256;

/// Vivante `GC265` hardware [`RenderBackend`] adapter over [`Gpu25DRecorder`] and [`GlyphAtlas`].
///
/// Lifetime parameters:
/// - `'a`: borrow duration of this backend handle (and the optional font references)
/// - `'r`: underlying lifetime of the [`Gpu25DRecorder`]'s command buffer / ramp borrows
///   (kept distinct from `'a` so callers can inspect `rec.draw_calls()` or call
///   `rec.finish_commands()` immediately after dropping the backend, and use `Gc265Backend`
///   inside `Gpu25DCanvas::record(|rec| ...)` closures).
pub struct Gc265Backend<
    'a,
    'r,
    D: FontData + ?Sized = [u8],
    const W: usize = 512,
    const H: usize = 256,
    const SLOTS: usize = 256,
    const CMD_WORDS: usize = GPU_CMD_WORDS,
> {
    rec: &'a mut Gpu25DRecorder<'r, CMD_WORDS>,
    atlas: &'a mut GlyphAtlas<W, H, SLOTS>,
    atlas_bus_addr: u32,
    font: Option<&'a TtfFont>,
    font_data: Option<&'a D>,
    font_id: u8,
    radial_mask_src: SourceDesc,
    edge_fade_src: SourceDesc,
    eye_sign: f32,
    parallax_scale: f32,
    depth_px: f32,
    base_dx: f32,
    base_dy: f32,
    tilt: Tilt25D,
    clip: Option<Rect>,
    viewport_w: f32,
    viewport_h: f32,
    overflow_flag: bool,
}

impl<
    'a,
    'r,
    D: FontData + ?Sized,
    const W: usize,
    const H: usize,
    const SLOTS: usize,
    const CMD_WORDS: usize,
> Gc265Backend<'a, 'r, D, W, H, SLOTS, CMD_WORDS>
{
    /// Construct a new [`Gc265Backend`] targeting `rec` with the given `A8` [`GlyphAtlas`]
    /// and pre-baked `L8` [`SourceDesc`]s for radial dimming and waveguide edge fade.
    ///
    /// Preserves the recorder's initial `(dx, dy)` offset as the base translation and starts
    /// with no TTF mounted (falling back cleanly to built-in ASCII bitmaps until
    /// [`Self::with_font`] or [`Self::set_font`] is called).
    pub fn new(
        rec: &'a mut Gpu25DRecorder<'r, CMD_WORDS>,
        atlas: &'a mut GlyphAtlas<W, H, SLOTS>,
        atlas_bus_addr: u32,
        radial_mask_src: SourceDesc,
        edge_fade_src: SourceDesc,
    ) -> Self {
        let (base_dx, base_dy) = rec.offset();
        let clip = rec.clip();
        Self {
            rec,
            atlas,
            atlas_bus_addr,
            font: None,
            font_data: None,
            font_id: 0,
            radial_mask_src,
            edge_fade_src,
            eye_sign: 0.0,
            parallax_scale: 1.0,
            depth_px: 0.0,
            base_dx,
            base_dy,
            tilt: Tilt25D::ZERO,
            clip,
            viewport_w: VIEWPORT_W,
            viewport_h: VIEWPORT_H,
            overflow_flag: false,
        }
    }

    /// Attach a parsed TrueType font and its [`FontData`] backing source.
    #[inline]
    pub fn with_font(mut self, font: &'a TtfFont, data: &'a D) -> Self {
        self.font = Some(font);
        self.font_data = Some(data);
        self
    }

    /// Attach an optional TrueType font and [`FontData`] source.
    #[inline]
    pub fn with_optional_font(mut self, font: Option<&'a TtfFont>, data: Option<&'a D>) -> Self {
        self.font = font;
        self.font_data = data;
        self
    }

    /// Mount or unmount the active TrueType font at runtime.
    #[inline]
    pub fn set_font(&mut self, font: Option<&'a TtfFont>, data: Option<&'a D>) {
        self.font = font;
        self.font_data = data;
    }

    /// Select the [`GlyphAtlas`] multi-font cache namespace (`0..=6`, default `0`).
    #[inline]
    pub fn with_font_id(mut self, font_id: u8) -> Self {
        self.font_id = font_id;
        self
    }

    /// Update the active [`GlyphAtlas`] multi-font cache namespace (`0..=6`).
    #[inline]
    pub fn set_font_id(&mut self, font_id: u8) {
        self.font_id = font_id;
    }

    /// Override the logical viewport dimensions used for edge fades and sweep scissor clamping
    /// (defaults to `540.0 × 220.0`).
    #[inline]
    pub fn with_viewport(mut self, width: f32, height: f32) -> Self {
        if width.is_finite() && width > 0.0 {
            self.viewport_w = width;
        }
        if height.is_finite() && height > 0.0 {
            self.viewport_h = height;
        }
        self
    }

    /// Override the base `(dx, dy)` offset applied underneath stereoscopic depth disparity.
    #[inline]
    pub fn with_base_offset(mut self, dx: f32, dy: f32) -> Self {
        self.base_dx = sanitize_f32(dx);
        self.base_dy = sanitize_f32(dy);
        self.sync_offset();
        self
    }

    /// Returns `true` if any recorded draw encountered [`GpuError::CmdBufferOverflow`].
    #[inline]
    pub const fn had_overflow(&self) -> bool {
        self.overflow_flag
    }

    /// Reset the sticky command-buffer overflow flag (e.g. after flushing a mid-frame batch).
    #[inline]
    pub fn clear_overflow(&mut self) {
        self.overflow_flag = false;
    }

    /// Currently active stereoscopic eye sign (`+1.0` Left, `-1.0` Right, `0.0` Mono).
    #[inline]
    pub const fn eye_sign(&self) -> f32 {
        self.eye_sign
    }

    /// Currently active global binocular parallax scale multiplier.
    #[inline]
    pub const fn parallax_scale(&self) -> f32 {
        self.parallax_scale
    }

    /// Currently active binocular depth plane in pixels.
    #[inline]
    pub const fn depth_px(&self) -> f32 {
        self.depth_px
    }

    /// Currently active 2.5D projective tilt hint.
    #[inline]
    pub const fn tilt(&self) -> Tilt25D {
        self.tilt
    }

    /// Total GPU draw/clear calls recorded in the underlying [`Gpu25DRecorder`].
    #[inline]
    pub fn draw_calls(&self) -> u16 {
        self.rec.draw_calls()
    }

    /// Shared access to the underlying [`Gpu25DRecorder`].
    #[inline]
    pub fn recorder(&self) -> &Gpu25DRecorder<'r, CMD_WORDS> {
        self.rec
    }

    /// Mutable access to the underlying [`Gpu25DRecorder`].
    #[inline]
    pub fn recorder_mut(&mut self) -> &mut Gpu25DRecorder<'r, CMD_WORDS> {
        self.rec
    }

    /// Shared access to the [`GlyphAtlas`] (e.g. to inspect `dirty_generation()` before GPU submit).
    #[inline]
    pub fn atlas(&self) -> &GlyphAtlas<W, H, SLOTS> {
        self.atlas
    }

    /// Mutable access to the [`GlyphAtlas`].
    #[inline]
    pub fn atlas_mut(&mut self) -> &mut GlyphAtlas<W, H, SLOTS> {
        self.atlas
    }

    /// Build the `SourceDesc` referencing the `A8` [`GlyphAtlas`] at `self.atlas_bus_addr`.
    #[inline]
    fn atlas_source_desc(&self) -> SourceDesc {
        SourceDesc {
            bus_addr: self.atlas_bus_addr,
            width: W as u16,
            height: H as u16,
            stride: W as u32,
            format: SourceFormat::A8,
            premultiplied: false,
        }
    }

    /// Absorb any `CmdBufferOverflow` gracefully without panicking mid-frame.
    #[inline]
    fn absorb(&mut self, res: Result<(), GpuError>) {
        if let Err(err) = res
            && err == GpuError::CmdBufferOverflow
        {
            self.overflow_flag = true;
        }
    }

    /// Recompute and push the active stereo horizontal translation onto `self.rec`.
    ///
    /// **StereoTrack optimization**: when `self.tilt.is_zero()`, snaps the effective `dx` to
    /// `0.5 px` increments (`roundf(dx * 2.0) * 0.5`) so `-2.0 * dx` is an exact integer,
    /// keeping `orange-gpu`'s zero-CPU Left->Right command buffer replay valid!
    #[inline]
    fn sync_offset(&mut self) {
        let raw_dx = self.base_dx + self.eye_sign * self.depth_px * self.parallax_scale;
        let eff_dx = if self.tilt.is_zero() {
            roundf(raw_dx * 2.0) * 0.5
        } else {
            raw_dx
        };
        self.rec.set_offset(eff_dx, self.base_dy);
    }

    /// Compute the typographic baseline Y coordinate corresponding to vertical-center anchor `y`.
    ///
    /// Across `orange-ui`, `orange-shell`, and `orange-app-hub`, `draw_text` anchors `y` at the
    /// optical vertical center of the line box (matching `textBaseline = "middle"`).
    #[inline]
    fn baseline_y(&self, y: f32, size_px: u8) -> f32 {
        let sz = size_px.max(1) as f32;
        if let Some(f) = self.font
            && self.font_data.is_some()
        {
            let scale = f.scale_for_px(sz);
            let ascent = (f.ascent as f32) * scale;
            let descent = (f.descent as f32) * scale;
            y + (ascent + descent) * 0.5
        } else {
            y + fallback_line_height(size_px.max(1)) * 0.35
        }
    }

    /// Blit a single 1 px-padded cached `A8` glyph from `self.atlas` at tight top-left `(gx, gy)`.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn blit_glyph_padded(
        &mut self,
        atlas_src: &SourceDesc,
        atlas_x: u16,
        atlas_y: u16,
        w: u8,
        h: u8,
        gx: f32,
        gy: f32,
        luma: u8,
        alpha: u8,
    ) {
        if w == 0 || h == 0 || atlas_x == 0 || atlas_y == 0 {
            return;
        }
        let src_rect = Rect::new(
            (atlas_x as i32) - 1,
            (atlas_y as i32) - 1,
            (w as i32) + 2,
            (h as i32) + 2,
        );
        let mat = Matrix3::translate(gx - 1.0, gy - 1.0);
        let res = self.rec.blit_25d(
            atlas_src,
            src_rect,
            &mat,
            luma,
            alpha,
            ImageMode::Multiply,
            FilterMode::BiLinear,
            BlendMode::SrcOver,
        );
        self.absorb(res);
    }

    /// Blit a single glyph constrained to horizontal target-space strip `[sx0, sx1)`,
    /// intersected with the backend's active clip rectangle.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn blit_glyph_strip(
        &mut self,
        atlas_src: &SourceDesc,
        atlas_x: u16,
        atlas_y: u16,
        w: u8,
        h: u8,
        gx: f32,
        gy: f32,
        sx0: i32,
        sx1: i32,
        luma: u8,
        alpha: u8,
    ) {
        if sx1 <= sx0 {
            return;
        }
        let strip = Rect::new(sx0, 0, sx1 - sx0, ceilf(self.viewport_h) as i32);
        let eff_clip = match self.clip {
            Some(user_clip) => match user_clip.intersect(strip) {
                Some(inter) => inter,
                None => return,
            },
            None => strip,
        };
        self.rec.set_clip(Some(eff_clip));
        self.blit_glyph_padded(atlas_src, atlas_x, atlas_y, w, h, gx, gy, luma, alpha);
    }
}

impl<
    D: FontData + ?Sized,
    const W: usize,
    const H: usize,
    const SLOTS: usize,
    const CMD_WORDS: usize,
> RenderBackend for Gc265Backend<'_, '_, D, W, H, SLOTS, CMD_WORDS>
{
    #[inline]
    fn clear(&mut self, luma: u8) {
        let res = self.rec.clear(luma);
        self.absorb(res);
    }

    #[inline]
    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.eye_sign = sanitize_f32(eye_sign);
        self.parallax_scale = sanitize_f32(parallax_scale);
        self.sync_offset();
    }

    #[inline]
    fn set_depth(&mut self, depth_px: f32) {
        self.depth_px = sanitize_f32(depth_px);
        self.sync_offset();
    }

    #[inline]
    fn set_clip(&mut self, clip: Option<RectF>) {
        let converted = clip.map(rectf_to_gpu_rect);
        self.clip = converted;
        self.rec.set_clip(converted);
    }

    #[inline]
    fn set_tilt(&mut self, tilt: Tilt25D) {
        self.tilt = tilt;
        self.sync_offset();
    }

    fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8) {
        if alpha == 0 || r.is_empty() {
            return;
        }
        let res = if !radius.is_finite() || radius <= 0.01 {
            self.rec.fill_rect(r.x, r.y, r.w, r.h, luma, alpha)
        } else {
            self.rec
                .fill_rounded_rect(r.x, r.y, r.w, r.h, radius, luma, alpha)
        };
        self.absorb(res);
    }

    fn stroke_rect(&mut self, r: RectF, radius: f32, stroke_w: f32, luma: u8, alpha: u8) {
        if alpha == 0 || r.is_empty() || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let rad = if radius.is_finite() && radius > 0.0 {
            radius
        } else {
            0.0
        };
        let res = self
            .rec
            .stroke_rounded_rect(r.x, r.y, r.w, r.h, rad, stroke_w, luma, alpha);
        self.absorb(res);
    }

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
    ) {
        if (alpha0 == 0 && alpha1 == 0) || r.is_empty() {
            return;
        }
        let rad = if radius.is_finite() && radius > 0.0 {
            radius
        } else {
            0.0
        };
        let mut path = PathBuf::<96>::new();
        path.add_rounded_rect(r.x, r.y, r.w, r.h, rad).finish();

        let vx = p1.0 - p0.0;
        let vy = p1.1 - p0.1;
        let degenerate = !vx.is_finite() || !vy.is_finite() || (vx * vx + vy * vy) < 1e-6;

        // Gracefully fall back to a solid midpoint fill if all hardware ramp slots are used
        // or the gradient axis is degenerate, without setting the command-buffer overflow flag.
        if degenerate || self.rec.grad_slots_used() >= GPU_GRAD_SLOTS {
            let mid_luma = ((luma0 as u16 + luma1 as u16 + 1) >> 1) as u8;
            let mid_alpha = ((alpha0 as u16 + alpha1 as u16 + 1) >> 1) as u8;
            if mid_alpha == 0 {
                return;
            }
            let res = self.rec.fill_path(
                &path,
                &Matrix3::identity(),
                mid_luma,
                mid_alpha,
                FillRule::NonZero,
                Quality::High16x,
                BlendMode::SrcOver,
            );
            self.absorb(res);
            return;
        }

        // Hardware gradient ramps are `SourceFormat::L8` (opaque alpha = 1.0): use `SrcOver`
        // for opaque gradients and `Screen` for translucent atmospheric washes so `alpha == 0`
        // leaves the underlying waveguide pixels untouched instead of punching black holes.
        let blend = if alpha0 == 255 && alpha1 == 255 {
            BlendMode::SrcOver
        } else {
            BlendMode::Screen
        };

        let res = self.rec.fill_path_linear_gradient(
            &path,
            &Matrix3::identity(),
            p0,
            p1,
            luma0,
            luma1,
            alpha0,
            alpha1,
            FillRule::NonZero,
            Quality::High16x,
            blend,
        );
        self.absorb(res);
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        if alpha == 0 || !r.is_finite() || r <= 0.0 {
            return;
        }
        let res = self.rec.fill_circle(cx, cy, r, luma, alpha);
        self.absorb(res);
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32, luma: u8, alpha: u8) {
        if alpha == 0
            || !r.is_finite()
            || r <= 0.0
            || !stroke_w.is_finite()
            || stroke_w <= 0.0
        {
            return;
        }
        let res = self.rec.stroke_circle(cx, cy, r, stroke_w, luma, alpha);
        self.absorb(res);
    }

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
    ) {
        if alpha == 0
            || !r.is_finite()
            || r <= 0.0
            || !stroke_w.is_finite()
            || stroke_w <= 0.0
            || !sweep_rad.is_finite()
            || fabsf(sweep_rad) < 1e-4
        {
            return;
        }
        let res = self
            .rec
            .stroke_arc(cx, cy, r, start_rad, sweep_rad, stroke_w, luma, alpha);
        self.absorb(res);
    }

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
    ) {
        if alpha == 0 || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let res = self
            .rec
            .stroke_line(x0, y0, x1, y1, stroke_w, round_caps, luma, alpha);
        self.absorb(res);
    }

    fn fill_poly(&mut self, pts: &[(f32, f32)], luma: u8, alpha: u8) {
        if alpha == 0 || pts.len() < 3 {
            return;
        }
        let mut path = PathBuf::<FILL_POLY_PATH_WORDS>::new();
        path.move_to(pts[0].0, pts[0].1);
        for &(px, py) in &pts[1..] {
            // Reserve 5 words (current LINE(3) + CLOSE(1) + END(1)) so path never overflows.
            if path.len_words() + 5 > FILL_POLY_PATH_WORDS {
                break;
            }
            path.line_to(px, py);
        }
        path.close().finish();
        let res = self.rec.fill_path(
            &path,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        );
        self.absorb(res);
    }

    fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) {
        if alpha == 0 || pts.len() < 2 || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let res = self.rec.stroke_polyline(pts, stroke_w, closed, luma, alpha);
        self.absorb(res);
    }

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
    ) {
        if alpha == 0 || !size.is_finite() || size <= 0.0 {
            return;
        }
        let rot = sanitize_f32(rot_rad);
        let mut sink = GpuIconSink::new(self.rec, luma, alpha);
        let mut xf = TransformSink::rotated(&mut sink, cx, cy, size, rot);
        orange_icons::emit_icon(icon, &mut xf);
        sink.flush();
        if sink.had_overflow() {
            self.overflow_flag = true;
        }
    }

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
    ) {
        if alpha == 0 || text.is_empty() || size_px == 0 {
            return;
        }
        let start_x = match align {
            TextAlign::Left => x,
            TextAlign::Center => {
                let (w, _) = self.measure_text(text, size_px);
                x - w * 0.5
            }
            TextAlign::Right => {
                let (w, _) = self.measure_text(text, size_px);
                x - w
            }
        };
        let baseline_y = self.baseline_y(y, size_px);
        let atlas_src = self.atlas_source_desc();
        let mut pen_x = start_x;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let entry =
                self.atlas
                    .get_or_rasterize_font(self.font_id, self.font, self.font_data, ch, size_px);
            if entry.w > 0 && entry.h > 0 {
                let gx = pen_x + (entry.bearing_x as f32);
                let gy = baseline_y - (entry.bearing_y as f32);
                self.blit_glyph_padded(
                    &atlas_src,
                    entry.atlas_x,
                    entry.atlas_y,
                    entry.w,
                    entry.h,
                    gx,
                    gy,
                    luma,
                    alpha,
                );
            }
            pen_x += entry.advance_x;
        }
    }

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
    ) {
        if alpha == 0 || text.is_empty() || size_px == 0 {
            return;
        }
        if bright_luma == dim_luma {
            self.draw_text(text, x, y, size_px, bright_luma, alpha, align);
            return;
        }

        let (line_w, _) = self.measure_text(text, size_px);
        if line_w <= 0.0 {
            return;
        }

        let line_left = match align {
            TextAlign::Left => x,
            TextAlign::Center => x - line_w * 0.5,
            TextAlign::Right => x - line_w,
        };
        let p = clamp01(progress_01);
        let feather = if feather_px.is_finite() && feather_px > 0.0 {
            feather_px
        } else {
            0.0
        };
        let half_f = feather * 0.5;
        let sweep_x = line_left + line_w * p;

        // Fast whole-line paths when the sweep edge lies completely outside the text bounds.
        if sweep_x - half_f >= line_left + line_w {
            self.draw_text(text, line_left, y, size_px, bright_luma, alpha, TextAlign::Left);
            return;
        }
        if sweep_x + half_f <= line_left {
            self.draw_text(text, line_left, y, size_px, dim_luma, alpha, TextAlign::Left);
            return;
        }

        let baseline_y = self.baseline_y(y, size_px);
        let atlas_src = self.atlas_source_desc();
        let cur_dx = self.rec.offset().0;
        let feather_lo_target = sweep_x - half_f + cur_dx;
        let feather_hi_target = sweep_x + half_f + cur_dx;
        let mut pen_x = line_left;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            let entry =
                self.atlas
                    .get_or_rasterize_font(self.font_id, self.font, self.font_data, ch, size_px);
            if entry.w > 0 && entry.h > 0 && entry.atlas_x > 0 && entry.atlas_y > 0 {
                let gx = pen_x + (entry.bearing_x as f32);
                let gy = baseline_y - (entry.bearing_y as f32);
                let gx0 = gx;
                let gx1 = gx + (entry.w as f32);

                if gx1 <= sweep_x - half_f {
                    self.blit_glyph_padded(
                        &atlas_src,
                        entry.atlas_x,
                        entry.atlas_y,
                        entry.w,
                        entry.h,
                        gx,
                        gy,
                        bright_luma,
                        alpha,
                    );
                } else if gx0 >= sweep_x + half_f {
                    self.blit_glyph_padded(
                        &atlas_src,
                        entry.atlas_x,
                        entry.atlas_y,
                        entry.w,
                        entry.h,
                        gx,
                        gy,
                        dim_luma,
                        alpha,
                    );
                } else {
                    // Straddling glyph: partition its target-space horizontal span into exact
                    // disjoint integer scissor strips so interior character strokes transition
                    // smoothly from `bright_luma` to `dim_luma` with zero overlap or gap!
                    let ix_min = floorf(gx - 1.0 + cur_dx) as i32;
                    let ix_max = ceilf(gx + (entry.w as f32) + 1.0 + cur_dx) as i32;
                    let c_lo = (floorf(feather_lo_target) as i32).clamp(ix_min, ix_max);
                    let c_hi = (ceilf(feather_hi_target) as i32).clamp(c_lo, ix_max);

                    // 1. Pure bright left portion `[ix_min, c_lo)`
                    if c_lo > ix_min {
                        self.blit_glyph_strip(
                            &atlas_src,
                            entry.atlas_x,
                            entry.atlas_y,
                            entry.w,
                            entry.h,
                            gx,
                            gy,
                            ix_min,
                            c_lo,
                            bright_luma,
                            alpha,
                        );
                    }

                    // 2. Smoothly feathered interior slices `[c_lo, c_hi)`
                    let trans_w = c_hi - c_lo;
                    if trans_w > 0 {
                        if feather <= 1.0 {
                            let split = (roundf(sweep_x + cur_dx) as i32).clamp(c_lo, c_hi);
                            if split > c_lo {
                                self.blit_glyph_strip(
                                    &atlas_src,
                                    entry.atlas_x,
                                    entry.atlas_y,
                                    entry.w,
                                    entry.h,
                                    gx,
                                    gy,
                                    c_lo,
                                    split,
                                    bright_luma,
                                    alpha,
                                );
                            }
                            if c_hi > split {
                                self.blit_glyph_strip(
                                    &atlas_src,
                                    entry.atlas_x,
                                    entry.atlas_y,
                                    entry.w,
                                    entry.h,
                                    gx,
                                    gy,
                                    split,
                                    c_hi,
                                    dim_luma,
                                    alpha,
                                );
                            }
                        } else {
                            let slices = if trans_w <= 2 {
                                trans_w
                            } else if trans_w <= 6 {
                                3
                            } else {
                                4
                            };
                            let inv_feather = 1.0 / feather;
                            for k in 0..slices {
                                let sx0 = c_lo + (trans_w * k) / slices;
                                let sx1 = c_lo + (trans_w * (k + 1)) / slices;
                                if sx1 <= sx0 {
                                    continue;
                                }
                                let mid_logical = ((sx0 + sx1) as f32) * 0.5 - cur_dx;
                                let t = clamp01((mid_logical - (sweep_x - half_f)) * inv_feather);
                                let smooth = t * t * (3.0 - 2.0 * t);
                                let slice_luma = lerp_u8(bright_luma, dim_luma, smooth);
                                self.blit_glyph_strip(
                                    &atlas_src,
                                    entry.atlas_x,
                                    entry.atlas_y,
                                    entry.w,
                                    entry.h,
                                    gx,
                                    gy,
                                    sx0,
                                    sx1,
                                    slice_luma,
                                    alpha,
                                );
                            }
                        }
                    }

                    // 3. Pure dim right portion `[c_hi, ix_max)`
                    if ix_max > c_hi {
                        self.blit_glyph_strip(
                            &atlas_src,
                            entry.atlas_x,
                            entry.atlas_y,
                            entry.w,
                            entry.h,
                            gx,
                            gy,
                            c_hi,
                            ix_max,
                            dim_luma,
                            alpha,
                        );
                    }

                    // Restore active scissor clip immediately after the straddling glyph.
                    self.rec.set_clip(self.clip);
                }
            }
            pen_x += entry.advance_x;
        }
    }

    #[inline]
    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        if size_px == 0 {
            return (0.0, 0.0);
        }
        measure_line(self.font, self.font_data, text, size_px)
    }

    fn apply_radial_dim(&mut self, cx: f32, cy: f32, outer_r: f32, inner_factor: f32, alpha: u8) {
        if alpha == 0
            || !cx.is_finite()
            || !cy.is_finite()
            || !outer_r.is_finite()
            || outer_r <= 0.0
            || self.radial_mask_src.width == 0
            || self.radial_mask_src.height == 0
        {
            return;
        }
        let inner = clamp01(inner_factor);
        if inner >= 0.999 {
            return;
        }

        // Modulate pre-baked `[0.20..=1.00]` radial texture via `ImageMode::Multiply` alpha so
        // both arbitrary `inner_factor` values and fade-in/out layer opacity blend seamlessly:
        // `out = dr * lerp(1.0, mask_luma, eff_a)`.
        let base_drop = 1.0 - RADIAL_MASK_INNER_FACTOR;
        let eff_a = clamp01(((alpha as f32) / 255.0) * (1.0 - inner) / base_drop);
        let eff_alpha_u8 = roundf(eff_a * 255.0).clamp(0.0, 255.0) as u8;
        if eff_alpha_u8 == 0 {
            return;
        }

        let sw = self.radial_mask_src.width as f32;
        let sh = self.radial_mask_src.height as f32;
        let diam = outer_r * 2.0;
        let sx = diam / sw;
        let sy = diam / sh;
        let mat = Matrix3::from_rows([[sx, 0.0, cx - outer_r], [0.0, sy, cy - outer_r], [0.0, 0.0, 1.0]]);
        let src_rect = Rect::new(
            0,
            0,
            self.radial_mask_src.width as i32,
            self.radial_mask_src.height as i32,
        );
        let img_mode = if eff_alpha_u8 == 255 {
            ImageMode::Normal
        } else {
            ImageMode::Multiply
        };
        let res = self.rec.blit_25d(
            &self.radial_mask_src,
            src_rect,
            &mat,
            255,
            eff_alpha_u8,
            img_mode,
            FilterMode::BiLinear,
            BlendMode::Multiply,
        );
        self.absorb(res);
    }

    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        let w = self.viewport_w;
        let h = self.viewport_h;
        let left = sanitize_edge(left, w);
        let right = sanitize_edge(right, w);
        let top = sanitize_edge(top, h);
        let bottom = sanitize_edge(bottom, h);
        if left <= 0.0 && right <= 0.0 && top <= 0.0 && bottom <= 0.0 {
            return;
        }
        let sw = self.edge_fade_src.width as i32;
        let sh = self.edge_fade_src.height as i32;
        if sw < 4 || sh == 0 {
            return;
        }

        // Lock waveguide edge fades to the physical viewport perimeter `(0..W, 0..H)` with
        // zero stereo offset so both eyes fade identically into the bezel and `StereoTrack`
        // stays valid (`delta_x = 0`) with zero `GPU_GRAD_SLOTS` consumed!
        let (saved_dx, saved_dy) = self.rec.offset();
        self.rec.set_offset(0.0, 0.0);

        let src_rect = Rect::new(0, 0, sw, sh);
        let span = (sw - 3) as f32;

        if left > 0.0 {
            let sx = left / span;
            let mat = Matrix3::from_rows([[sx, 0.0, -sx], [0.0, h, 0.0], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                BlendMode::Multiply,
            );
            self.absorb(res);
        }

        if right > 0.0 {
            let sx = -right / span;
            let mat = Matrix3::from_rows([[sx, 0.0, w - sx], [0.0, h, 0.0], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                BlendMode::Multiply,
            );
            self.absorb(res);
        }

        if top > 0.0 {
            let sy = top / span;
            let mat = Matrix3::from_rows([[0.0, w, 0.0], [sy, 0.0, -sy], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                BlendMode::Multiply,
            );
            self.absorb(res);
        }

        if bottom > 0.0 {
            let sy = -bottom / span;
            let mat = Matrix3::from_rows([[0.0, w, 0.0], [sy, 0.0, h - sy], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                BlendMode::Multiply,
            );
            self.absorb(res);
        }

        self.rec.set_offset(saved_dx, saved_dy);
    }
}

#[inline]
fn sanitize_f32(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn sanitize_edge(v: f32, limit: f32) -> f32 {
    if v.is_finite() && v > 0.0 {
        if v > limit { limit } else { v }
    } else {
        0.0
    }
}

#[inline]
fn clamp01(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else if v >= 1.0 {
        1.0
    } else {
        v
    }
}

#[inline]
fn lerp_u8(a: u8, b: u8, t: f32) -> u8 {
    let v = (a as f32) + ((b as f32) - (a as f32)) * clamp01(t);
    roundf(v).clamp(0.0, 255.0) as u8
}

#[inline]
fn rectf_to_gpu_rect(r: RectF) -> Rect {
    if r.is_empty() {
        return Rect::new(0, 0, 0, 0);
    }
    let x0 = floorf(r.x) as i32;
    let y0 = floorf(r.y) as i32;
    let x1 = ceilf(r.right()) as i32;
    let y1 = ceilf(r.bottom()) as i32;
    Rect::new(x0, y0, (x1 - x0).max(0), (y1 - y0).max(0))
}
