//! Hardware Vivante `GC265` (`orange-gpu`) implementation of [`orange_ui::RenderBackend`].
//!
//! Bridges `orange-ui` vector primitives, `orange-icons` normalized glyphs, `orange-font`
//! streaming TrueType `A8` atlases, and pre-baked `L8` radial dimming / edge fade overlays
//! directly onto [`orange_gpu::Gpu25DRecorder`] with zero heap allocation.

use orange_font::{FontData, GlyphAtlas, TtfFont, fallback_line_height};
use orange_gpu::fpu::{ceilf, fabsf, floorf, roundf};
use orange_gpu::{
    A8GlyphQuad, BlendMode, FillRule, FilterMode, GPU_CMD_WORDS, GPU_GRAD_SLOTS, Gpu25DRecorder,
    GpuError, ImageMode, Matrix3, PathBuf, PatternPad, Quality, Rect, SourceDesc, SourceFormat,
};
use orange_icons::{Icon, TransformSink};
use orange_ui::{RectF, RenderBackend, TextAlign, Tilt25D, VIEWPORT_H, VIEWPORT_W};

use crate::icon_sink::{GpuIconSink, ICON_PATH_WORDS};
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
    icon_scratch: Option<&'a mut PathBuf<ICON_PATH_WORDS>>,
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
            icon_scratch: None,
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

    /// Attach a reusable [`PathBuf`] scratch buffer (e.g. from `.bss` / `GraphicsBuffers`)
    /// so [`RenderBackend::draw_icon`] avoids allocating a `2.6 KiB` path buffer on the MSP stack.
    #[inline]
    pub fn with_icon_scratch(mut self, path: &'a mut PathBuf<ICON_PATH_WORDS>) -> Self {
        self.icon_scratch = Some(path);
        self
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
    /// **StereoTrack optimization**: snaps the binocular disparity component
    /// `eye_sign * depth_px * parallax_scale` to `0.5 px` increments (`1.0 px` total binocular
    /// disparity precision) so `-2.0 * stereo_dx` is always an exact integer, keeping
    /// `orange-gpu`'s zero-CPU Left->Right command buffer replay valid across all apps
    /// (including curved-horizon Hub and Settings layers) without ever dropping parallax!
    #[inline]
    fn sync_offset(&mut self) {
        let stereo_dx = roundf(self.eye_sign * self.depth_px * self.parallax_scale * 2.0) * 0.5;
        if fabsf(self.base_dx) > 1e-3 {
            self.rec.invalidate_stereo();
        }
        self.rec.set_offset(self.base_dx + stereo_dx, self.base_dy);
    }

    /// Compute the typographic baseline Y coordinate corresponding to vertical-center anchor `y`
    /// for glyphs rasterized at `raster_px` and scaled by `blit_scale`.
    ///
    /// Across `orange-ui`, `orange-shell`, and `orange-app-hub`, `draw_text` anchors `y` at the
    /// optical vertical center of the line box (matching `textBaseline = "middle"`).
    #[inline]
    fn baseline_y_scaled(&self, y: f32, raster_px: u8, blit_scale: f32) -> f32 {
        let sz = raster_px.max(1) as f32;
        if let Some(f) = self.font
            && self.font_data.is_some()
        {
            let scale = f.scale_for_px(sz * blit_scale);
            let ascent = (f.ascent as f32) * scale;
            let descent = (f.descent as f32) * scale;
            y + (ascent + descent) * 0.5
        } else {
            y + fallback_line_height(raster_px.max(1)) * 0.35 * blit_scale
        }
    }

    /// Flush a stack-buffered batch of 1 px-padded `A8` glyphs in a single hardware run,
    /// taking the 1:1 `draw_a8_glyph_run` fast path when `blit_scale == 1.0` and the batched
    /// uniformly scaled `draw_a8_glyph_run_scaled` path otherwise (12 words/glyph, zero
    /// `Matrix3::invert()`, full `StereoTrack` Left->Right replay).
    #[inline]
    fn flush_glyph_batch_scaled(
        &mut self,
        atlas_src: &SourceDesc,
        batch: &[A8GlyphQuad],
        blit_scale: f32,
        luma: u8,
        alpha: u8,
    ) {
        if batch.is_empty() {
            return;
        }
        let res = if fabsf(blit_scale - 1.0) <= 1e-4 {
            self.rec.draw_a8_glyph_run(atlas_src, batch, luma, alpha).map(|_| ())
        } else {
            self.rec
                .draw_a8_glyph_run_scaled(atlas_src, batch, blit_scale, luma, alpha)
                .map(|_| ())
        };
        self.absorb(res);
    }

    /// Blit a single 1 px-padded cached `A8` glyph (optionally scaled by `blit_scale`) constrained
    /// to stereo-co-moving target-space horizontal strip `[sx0, sx1)`, intersected with the
    /// backend's screen-fixed clip rectangle.
    ///
    /// Never mutates `self.rec.clip`, guaranteeing zero scissor corruption and full `StereoTrack`
    /// Left->Right replay compatibility!
    #[inline]
    #[allow(clippy::too_many_arguments)]
    fn blit_glyph_strip_scaled(
        &mut self,
        atlas_src: &SourceDesc,
        atlas_x: u16,
        atlas_y: u16,
        w: u8,
        h: u8,
        gx: f32,
        gy: f32,
        blit_scale: f32,
        sx0: i32,
        sx1: i32,
        luma: u8,
        alpha: u8,
    ) {
        if sx1 <= sx0 || w == 0 || h == 0 || atlas_x == 0 || atlas_y == 0 {
            return;
        }
        let src_rect = Rect::new(
            (atlas_x as i32) - 1,
            (atlas_y as i32) - 1,
            (w as i32) + 2,
            (h as i32) + 2,
        );
        let mat = Matrix3::from_rows([
            [blit_scale, 0.0, gx - blit_scale],
            [0.0, blit_scale, gy - blit_scale],
            [0.0, 0.0, 1.0],
        ]);
        let res = self.rec.blit_25d_padded(
            atlas_src,
            src_rect,
            &mat,
            luma,
            alpha,
            ImageMode::Multiply,
            FilterMode::BiLinear,
            PatternPad::Color,
            BlendMode::SrcOver,
            Some((sx0, sx1)),
        );
        self.absorb(res);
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
        let res = self.rec.stroke_arc_capped(
            cx, cy, r, start_rad, sweep_rad, stroke_w, true, luma, alpha,
        );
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
        let overflowed = if let Some(path) = self.icon_scratch.as_deref_mut() {
            draw_icon_into(self.rec, path, icon, cx, cy, size, rot, luma, alpha)
        } else {
            draw_icon_stack(self.rec, icon, cx, cy, size, rot, luma, alpha)
        };
        if overflowed {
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
        self.draw_text_scaled(text, x, y, size_px, 1.0, luma, alpha, align);
    }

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
        let (raster_px, blit_scale) = select_raster_bucket(base_size_px, scale);
        let start_x = match align {
            TextAlign::Left => x,
            TextAlign::Center => {
                let (w, _) = self.measure_text(text, raster_px);
                x - (w * blit_scale) * 0.5
            }
            TextAlign::Right => {
                let (w, _) = self.measure_text(text, raster_px);
                x - (w * blit_scale)
            }
        };
        let baseline_y = self.baseline_y_scaled(y, raster_px, blit_scale);
        let atlas_src = self.atlas_source_desc();
        let mut pen_x = start_x;
        let mut batch = [A8GlyphQuad {
            src_x: 0,
            src_y: 0,
            src_w: 0,
            src_h: 0,
            dst_x: 0.0,
            dst_y: 0.0,
        }; 32];
        let mut batch_len = 0usize;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == ' ' || ch == '\u{00A0}' || ch == '\u{3000}' {
                pen_x += self
                    .atlas
                    .char_advance_font(self.font_id, self.font, self.font_data, ch, raster_px)
                    * blit_scale;
                continue;
            }
            let entry = self.atlas.get_or_rasterize_font(
                self.font_id,
                self.font,
                self.font_data,
                ch,
                raster_px,
            );
            if entry.w > 0 && entry.h > 0 && entry.atlas_x > 0 && entry.atlas_y > 0 {
                let gx = pen_x + (entry.bearing_x as f32) * blit_scale;
                let gy = baseline_y - (entry.bearing_y as f32) * blit_scale;
                batch[batch_len] = A8GlyphQuad {
                    src_x: entry.atlas_x - 1,
                    src_y: entry.atlas_y - 1,
                    src_w: (entry.w as u16) + 2,
                    src_h: (entry.h as u16) + 2,
                    dst_x: gx - blit_scale,
                    dst_y: gy - blit_scale,
                };
                batch_len += 1;
                if batch_len == batch.len() {
                    self.flush_glyph_batch_scaled(
                        &atlas_src,
                        &batch[..batch_len],
                        blit_scale,
                        luma,
                        alpha,
                    );
                    batch_len = 0;
                }
            }
            pen_x += entry.advance_x * blit_scale;
        }
        if batch_len > 0 {
            self.flush_glyph_batch_scaled(
                &atlas_src,
                &batch[..batch_len],
                blit_scale,
                luma,
                alpha,
            );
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
        self.draw_text_sweep_scaled(
            text,
            x,
            y,
            size_px,
            1.0,
            progress_01,
            feather_px,
            bright_luma,
            dim_luma,
            alpha,
            align,
        );
    }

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
        let p = clamp01(progress_01);
        if bright_luma == dim_luma || p >= 1.0 {
            self.draw_text_scaled(text, x, y, base_size_px, scale, bright_luma, alpha, align);
            return;
        }
        if p <= 0.0 {
            self.draw_text_scaled(text, x, y, base_size_px, scale, dim_luma, alpha, align);
            return;
        }

        let (raster_px, blit_scale) = select_raster_bucket(base_size_px, scale);
        let (raw_line_w, _) = self.measure_text(text, raster_px);
        let line_w = raw_line_w * blit_scale;
        if line_w <= 0.0 {
            return;
        }

        let line_left = match align {
            TextAlign::Left => x,
            TextAlign::Center => x - line_w * 0.5,
            TextAlign::Right => x - line_w,
        };
        let feather = if feather_px.is_finite() && feather_px > 0.0 {
            feather_px
        } else {
            0.0
        };
        let half_f = feather * 0.5;
        let sweep_x = line_left + line_w * p;

        // Fast whole-line paths when the sweep edge lies completely outside the text bounds.
        if sweep_x - half_f >= line_left + line_w {
            self.draw_text_scaled(
                text,
                line_left,
                y,
                base_size_px,
                scale,
                bright_luma,
                alpha,
                TextAlign::Left,
            );
            return;
        }
        if sweep_x + half_f <= line_left {
            self.draw_text_scaled(
                text,
                line_left,
                y,
                base_size_px,
                scale,
                dim_luma,
                alpha,
                TextAlign::Left,
            );
            return;
        }

        let baseline_y = self.baseline_y_scaled(y, raster_px, blit_scale);
        let atlas_src = self.atlas_source_desc();
        let cur_dx = self.rec.offset().0;
        let feather_lo_target = sweep_x - half_f + cur_dx;
        let feather_hi_target = sweep_x + half_f + cur_dx;
        let mut pen_x = line_left;

        let mut run_batch = [A8GlyphQuad {
            src_x: 0,
            src_y: 0,
            src_w: 0,
            src_h: 0,
            dst_x: 0.0,
            dst_y: 0.0,
        }; 32];
        let mut run_len = 0usize;
        let mut run_luma = bright_luma;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == ' ' || ch == '\u{00A0}' || ch == '\u{3000}' {
                pen_x += self
                    .atlas
                    .char_advance_font(self.font_id, self.font, self.font_data, ch, raster_px)
                    * blit_scale;
                continue;
            }
            let entry = self.atlas.get_or_rasterize_font(
                self.font_id,
                self.font,
                self.font_data,
                ch,
                raster_px,
            );
            if entry.w > 0 && entry.h > 0 && entry.atlas_x > 0 && entry.atlas_y > 0 {
                let gx = pen_x + (entry.bearing_x as f32) * blit_scale;
                let gy = baseline_y - (entry.bearing_y as f32) * blit_scale;
                let gx0 = gx - blit_scale;
                let padded_w_scaled = ((entry.w as f32) + 2.0) * blit_scale;
                let gx1 = gx0 + padded_w_scaled;

                if gx1 <= sweep_x - half_f || gx0 >= sweep_x + half_f {
                    let glyph_luma = if gx1 <= sweep_x - half_f {
                        bright_luma
                    } else {
                        dim_luma
                    };
                    if run_len > 0 && (run_luma != glyph_luma || run_len == run_batch.len()) {
                        self.flush_glyph_batch_scaled(
                            &atlas_src,
                            &run_batch[..run_len],
                            blit_scale,
                            run_luma,
                            alpha,
                        );
                        run_len = 0;
                    }
                    run_luma = glyph_luma;
                    run_batch[run_len] = A8GlyphQuad {
                        src_x: entry.atlas_x - 1,
                        src_y: entry.atlas_y - 1,
                        src_w: (entry.w as u16) + 2,
                        src_h: (entry.h as u16) + 2,
                        dst_x: gx0,
                        dst_y: gy - blit_scale,
                    };
                    run_len += 1;
                } else {
                    if run_len > 0 {
                        self.flush_glyph_batch_scaled(
                            &atlas_src,
                            &run_batch[..run_len],
                            blit_scale,
                            run_luma,
                            alpha,
                        );
                        run_len = 0;
                    }

                    // Straddling glyph: partition its target-space horizontal span into exact
                    // contiguous disjoint integer strips `[ix_min, ix_max)` with zero 1px seam
                    // or double-drawn pixel, without mutating `self.rec.clip`!
                    let tx_padded = gx0 + cur_dx;
                    let ix_min = floorf(tx_padded) as i32;
                    let ix_max = ceilf(tx_padded + padded_w_scaled) as i32;

                    if feather <= 1.0 {
                        let split = (roundf(sweep_x + cur_dx) as i32).clamp(ix_min, ix_max);
                        if split > ix_min {
                            self.blit_glyph_strip_scaled(
                                &atlas_src,
                                entry.atlas_x,
                                entry.atlas_y,
                                entry.w,
                                entry.h,
                                gx,
                                gy,
                                blit_scale,
                                ix_min,
                                split,
                                bright_luma,
                                alpha,
                            );
                        }
                        if ix_max > split {
                            self.blit_glyph_strip_scaled(
                                &atlas_src,
                                entry.atlas_x,
                                entry.atlas_y,
                                entry.w,
                                entry.h,
                                gx,
                                gy,
                                blit_scale,
                                split,
                                ix_max,
                                dim_luma,
                                alpha,
                            );
                        }
                    } else {
                        let c_lo = (floorf(feather_lo_target) as i32).clamp(ix_min, ix_max);
                        let c_hi = (ceilf(feather_hi_target) as i32).clamp(c_lo, ix_max);

                        // 1. Pure bright left portion `[ix_min, c_lo)`
                        if c_lo > ix_min {
                            self.blit_glyph_strip_scaled(
                                &atlas_src,
                                entry.atlas_x,
                                entry.atlas_y,
                                entry.w,
                                entry.h,
                                gx,
                                gy,
                                blit_scale,
                                ix_min,
                                c_lo,
                                bright_luma,
                                alpha,
                            );
                        }

                        // 2. Smoothly feathered interior slices `[c_lo, c_hi)` (up to 6 disjoint strips)
                        let trans_w = c_hi - c_lo;
                        if trans_w > 0 {
                            let slices = trans_w.min(6);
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
                                self.blit_glyph_strip_scaled(
                                    &atlas_src,
                                    entry.atlas_x,
                                    entry.atlas_y,
                                    entry.w,
                                    entry.h,
                                    gx,
                                    gy,
                                    blit_scale,
                                    sx0,
                                    sx1,
                                    slice_luma,
                                    alpha,
                                );
                            }
                        }

                        // 3. Pure dim right portion `[c_hi, ix_max)`
                        if ix_max > c_hi {
                            self.blit_glyph_strip_scaled(
                                &atlas_src,
                                entry.atlas_x,
                                entry.atlas_y,
                                entry.w,
                                entry.h,
                                gx,
                                gy,
                                blit_scale,
                                c_hi,
                                ix_max,
                                dim_luma,
                                alpha,
                            );
                        }
                    }
                }
            }
            pen_x += entry.advance_x * blit_scale;
        }
        if run_len > 0 {
            self.flush_glyph_batch_scaled(
                &atlas_src,
                &run_batch[..run_len],
                blit_scale,
                run_luma,
                alpha,
            );
        }
    }

    #[inline]
    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        if size_px == 0 {
            return (0.0, 0.0);
        }
        self.atlas
            .measure_line_font(self.font_id, self.font, self.font_data, text, size_px)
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
        let res = self.rec.blit_25d_padded(
            &self.radial_mask_src,
            src_rect,
            &mat,
            255,
            eff_alpha_u8,
            img_mode,
            FilterMode::BiLinear,
            PatternPad::Clamp,
            BlendMode::Multiply,
            None,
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

        // Lock waveguide edge fades to the full physical viewport perimeter `(0..W, 0..H)` with
        // zero stereo offset and unconstrained clip so both eyes fade identically into the bezel
        // and `StereoTrack` stays valid (`delta_x = 0`) with zero `GPU_GRAD_SLOTS` consumed!
        let (saved_dx, saved_dy) = self.rec.offset();
        let saved_clip = self.rec.clip();
        self.rec.set_offset(0.0, 0.0);
        self.rec.set_clip(None);

        let src_rect = Rect::new(0, 0, sw, sh);
        let span = (sw - 3) as f32;

        // Place texel 1's center (`u = 1.5`, value `0`) at the outer viewport edge and texel 62's
        // center (`u = 62.5`, value `255`) at `edge_px` inward so `FilterMode::Linear` +
        // `PatternPad::Clamp` evaluates the exact smoothstep(d / edge_px) ramp with zero 0.5-texel
        // phase shift and zero outer alpha leakage.
        if left > 0.0 {
            let sx = left / span;
            let mat = Matrix3::from_rows([[sx, 0.0, -1.5 * sx], [0.0, h, 0.0], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d_padded(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                PatternPad::Clamp,
                BlendMode::Multiply,
                None,
            );
            self.absorb(res);
        }

        if right > 0.0 {
            let sx = -right / span;
            let mat = Matrix3::from_rows([[sx, 0.0, w - 1.5 * sx], [0.0, h, 0.0], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d_padded(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                PatternPad::Clamp,
                BlendMode::Multiply,
                None,
            );
            self.absorb(res);
        }

        if top > 0.0 {
            let sy = top / span;
            let mat = Matrix3::from_rows([[0.0, w, 0.0], [sy, 0.0, -1.5 * sy], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d_padded(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                PatternPad::Clamp,
                BlendMode::Multiply,
                None,
            );
            self.absorb(res);
        }

        if bottom > 0.0 {
            let sy = -bottom / span;
            let mat = Matrix3::from_rows([[0.0, w, 0.0], [sy, 0.0, h - 1.5 * sy], [0.0, 0.0, 1.0]]);
            let res = self.rec.blit_25d_padded(
                &self.edge_fade_src,
                src_rect,
                &mat,
                255,
                255,
                ImageMode::Normal,
                FilterMode::Linear,
                PatternPad::Clamp,
                BlendMode::Multiply,
                None,
            );
            self.absorb(res);
        }

        self.rec.set_clip(saved_clip);
        self.rec.set_offset(saved_dx, saved_dy);
    }
}

/// Canonical glyph rasterization buckets fitting cleanly inside `GlyphAtlas`'s
/// `24×24` (`12, 16, 20`) and `48×48` (`28, 48`) cell tiers.
const CANONICAL_RASTER_BUCKETS: [u8; 5] = [12, 16, 20, 28, 48];

/// Select `(raster_px, blit_scale)` so smooth scale animations (including `SpatialZoom`
/// `0.15 -> 1.0` and `SleepCollapse` `1.0 -> 0.05`) reuse cached glyphs without thrashing
/// `GlyphAtlas` or triggering cold NAND reads, while keeping resting `1.0×` text pixel-exact
/// and preventing blurry `> 1.6×` upscaling on extreme zooms.
#[inline]
pub(crate) fn select_raster_bucket(base_size_px: u8, scale: f32) -> (u8, f32) {
    let base = base_size_px.max(1);
    if fabsf(scale - 1.0) <= 0.005 && base <= 48 {
        return (base, 1.0);
    }
    if (0.05..=1.60).contains(&scale) && base <= 48 {
        return (base, scale);
    }
    let eff_px = (base as f32) * scale;
    let mut raster_px = CANONICAL_RASTER_BUCKETS[CANONICAL_RASTER_BUCKETS.len() - 1];
    for &bucket in &CANONICAL_RASTER_BUCKETS {
        if eff_px <= (bucket as f32) * 1.25 {
            raster_px = bucket;
            break;
        }
    }
    (raster_px, eff_px / (raster_px as f32))
}

/// Emit a single vector icon into `rec` using a caller-owned `path` scratch buffer.
#[inline]
#[allow(clippy::too_many_arguments)]
fn draw_icon_into<const CMD_WORDS: usize>(
    rec: &mut Gpu25DRecorder<'_, CMD_WORDS>,
    path: &mut PathBuf<ICON_PATH_WORDS>,
    icon: Icon,
    cx: f32,
    cy: f32,
    size: f32,
    rot: f32,
    luma: u8,
    alpha: u8,
) -> bool {
    let mut sink = GpuIconSink::with_scratch(rec, path, luma, alpha);
    let mut xf = TransformSink::rotated(&mut sink, cx, cy, size, rot);
    orange_icons::emit_icon(icon, &mut xf);
    sink.flush();
    sink.had_overflow()
}

/// Fallback icon emission when no external `.bss` scratch is attached: keeps the single
/// `2.6 KiB` [`PathBuf`] isolated in a non-inlined leaf frame with zero second by-value move.
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_icon_stack<const CMD_WORDS: usize>(
    rec: &mut Gpu25DRecorder<'_, CMD_WORDS>,
    icon: Icon,
    cx: f32,
    cy: f32,
    size: f32,
    rot: f32,
    luma: u8,
    alpha: u8,
) -> bool {
    let mut path = PathBuf::<ICON_PATH_WORDS>::new();
    draw_icon_into(rec, &mut path, icon, cx, cy, size, rot, luma, alpha)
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
