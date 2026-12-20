//! Ergonomic 2.5D vector, linear gradient, perspective-blit, and glyph text canvas
//! built on top of [`CommandBuffer`] and (with `feature = "hardware"`) [`GpuDevice`].

use crate::fpu::{fabsf, roundf, sqrtf};

use crate::cmdbuf::{A8GlyphQuad, CommandBuffer, StereoTrack, TessConfig};
#[cfg(feature = "hardware")]
use crate::cmdbuf::{ALL_TILES_MASK, compute_dirty_row_span};
#[cfg(feature = "legacy-bitmap-font")]
use crate::font::{FontAtlas, GpuFont, TextAlign};
use crate::matrix::Matrix3;
use crate::path::{PathBounds, PathBuf};
use crate::regs::{
    BlendMode, FillRule, FilterMode, GpuError, ImageMode, PatternPad, Quality, Rect, Rgba8,
    SourceDesc, SourceFormat, SurfaceDesc,
};
use crate::GPU_GRAD_SLOTS;

#[cfg(feature = "hardware")]
use crate::driver::GpuDevice;
#[cfg(feature = "hardware")]
use crate::pack::{DitherMode, pack_l8_to_gray4, pack_l8_to_gray4_tiled};
#[cfg(feature = "hardware")]
use crate::{GPU_L8_STRIDE, GPU_VIEWPORT_H, GPU_VIEWPORT_W};

/// Minimum command-buffer headroom reserved for `encode_finish()` (10 words + safety margin).
const FINISH_RESERVE_WORDS: usize = 16;

/// Performance and workload telemetry returned at the end of each GPU frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuFrameStats {
    pub draw_calls: u16,
    pub cmd_bytes: u32,
    pub build_us: u32,
    pub gpu_us: u32,
    pub pack_us: u32,
}

/// Pure, host-testable command-recording core for 2.5D vector drawing, linear gradients,
/// perspective blits, and `A8` atlas text.
pub struct Gpu25DRecorder<'a, const MAX_WORDS: usize> {
    cmd_buf: &'a mut CommandBuffer<MAX_WORDS>,
    grad_ramps: &'a mut [[u8; 256]; GPU_GRAD_SLOTS],
    grad_ramp_keys: Option<&'a mut [u32; GPU_GRAD_SLOTS]>,
    grad_bus_addrs: [u32; GPU_GRAD_SLOTS],
    grad_slot: usize,
    target: SurfaceDesc,
    tess_cfg: TessConfig,
    #[cfg(feature = "legacy-bitmap-font")]
    font_src: Option<SourceDesc>,
    dx: f32,
    dy: f32,
    clip: Option<Rect>,
    draw_calls: u16,
    stereo: Option<&'a mut StereoTrack>,
}

impl<'a, const MAX_WORDS: usize> Gpu25DRecorder<'a, MAX_WORDS> {
    /// Construct a recorder over caller-provided command buffer, gradient ramp slots, and descriptors.
    pub fn new(
        cmd_buf: &'a mut CommandBuffer<MAX_WORDS>,
        grad_ramps: &'a mut [[u8; 256]; GPU_GRAD_SLOTS],
        grad_bus_addrs: [u32; GPU_GRAD_SLOTS],
        target: SurfaceDesc,
        tess_cfg: TessConfig,
    ) -> Self {
        Self {
            cmd_buf,
            grad_ramps,
            grad_ramp_keys: None,
            grad_bus_addrs,
            grad_slot: 0,
            target,
            tess_cfg,
            #[cfg(feature = "legacy-bitmap-font")]
            font_src: None,
            dx: 0.0,
            dy: 0.0,
            clip: None,
            draw_calls: 0,
            stereo: None,
        }
    }

    /// Attach a legacy bitmap `A8` font atlas descriptor for [`Self::draw_text`] /
    /// [`Self::draw_text_transformed`].
    #[cfg(feature = "legacy-bitmap-font")]
    pub fn with_font_source(mut self, font_src: SourceDesc) -> Self {
        self.font_src = Some(font_src);
        self
    }

    /// Attach an optional [`StereoTrack`] for Left->Right command patching and 32-pixel dirty-tile tracking.
    pub fn with_stereo_track(mut self, track: &'a mut StereoTrack) -> Self {
        self.stereo = Some(track);
        self
    }

    /// Explicitly invalidate Left->Right stereo replay for the current frame (e.g. when a
    /// non-symmetric base horizontal offset is active).
    #[inline]
    pub fn invalidate_stereo(&mut self) {
        if let Some(track) = self.stereo.as_deref_mut() {
            track.invalidate();
        }
    }

    /// Compute the integer horizontal flip delta `(-2 * dx)` for Left->Right stereo replay,
    /// invalidating stereo reuse if `(-2 * dx)` is non-integer.
    #[inline]
    fn stereo_pair_for<'b>(
        stereo: &'b mut Option<&mut StereoTrack>,
        dx: f32,
    ) -> Option<(&'b mut StereoTrack, i16)> {
        let flip_f = -2.0 * dx;
        let flip_r = roundf(flip_f);
        let is_int = fabsf(flip_f - flip_r) < 1e-3;
        match stereo.as_deref_mut() {
            Some(track) => {
                if !is_int {
                    track.invalidate();
                    Some((track, 0))
                } else {
                    Some((track, flip_r as i16))
                }
            }
            None => None,
        }
    }

    /// Reset command buffer, gradient slot cursor, draw count, clip, and set subpixel viewport offset `(dx, dy)`.
    pub fn begin_frame(&mut self, dx: f32, dy: f32) {
        self.cmd_buf.reset();
        self.grad_slot = 0;
        self.dx = dx;
        self.dy = dy;
        self.clip = None;
        self.draw_calls = 0;
    }

    /// Set the active subpixel `(dx, dy)` logical translation offset applied to subsequent draw calls.
    #[inline]
    pub fn set_offset(&mut self, dx: f32, dy: f32) {
        self.dx = dx;
        self.dy = dy;
    }

    /// Return the active subpixel `(dx, dy)` offset.
    #[inline]
    pub const fn offset(&self) -> (f32, f32) {
        (self.dx, self.dy)
    }

    /// Set or clear the optional target-space scissor rectangle.
    #[inline]
    pub fn set_clip(&mut self, clip: Option<Rect>) {
        self.clip = clip;
    }

    /// Return the current scissor rectangle.
    #[inline]
    pub const fn clip(&self) -> Option<Rect> {
        self.clip
    }

    /// Number of draw / clear calls recorded in the current batch.
    #[inline]
    pub const fn draw_calls(&self) -> u16 {
        self.draw_calls
    }

    /// Number of gradient ramp slots consumed in the current batch (`0..=4`).
    #[inline]
    pub const fn grad_slots_used(&self) -> usize {
        self.grad_slot
    }

    /// Remaining free command buffer words (excluding the finish trailer reserve).
    #[inline]
    pub fn remaining_words(&self) -> usize {
        self.cmd_buf
            .remaining_words()
            .saturating_sub(FINISH_RESERVE_WORDS)
    }

    /// Return `true` if the command buffer should be flushed before encoding a command needing
    /// `min_words`, or if all 4 linear gradient ramp slots have been consumed.
    #[inline]
    pub fn needs_flush(&self, min_words: usize) -> bool {
        self.remaining_words() < min_words
    }

    /// Read-only access to the underlying command buffer.
    #[inline]
    pub fn cmd_buf(&self) -> &CommandBuffer<MAX_WORDS> {
        self.cmd_buf
    }

    #[inline]
    fn offset_matrix(&self, matrix: &Matrix3) -> Matrix3 {
        if self.dx == 0.0 && self.dy == 0.0 {
            *matrix
        } else {
            Matrix3::translate(self.dx, self.dy).mul(matrix)
        }
    }

    #[inline]
    fn ensure_headroom(&self, extra_words: usize) -> Result<(), GpuError> {
        if self.remaining_words() < extra_words {
            Err(GpuError::CmdBufferOverflow)
        } else {
            Ok(())
        }
    }

    /// Clear the target surface (or active `clip` rect) to grayscale luminance `luma`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn clear(&mut self, luma: u8) -> Result<(), GpuError> {
        self.ensure_headroom(20)?;
        let target = self.target;
        let clip = self.clip;
        // `clear` operates in screen-fixed target/clip coordinates (unaffected by stereo `dx`).
        let stereo = if clip.is_some() || luma != 0 {
            self.stereo.as_deref_mut().map(|t| (t, 0i16))
        } else {
            None
        };
        self.cmd_buf.encode_clear_tracked(
            &target,
            Rgba8::from_gray_alpha(luma, 255),
            clip,
            stereo,
        )?;
        self.draw_calls = self.draw_calls.saturating_add(1);
        Ok(())
    }

    /// Fill an arbitrary `FP32` vector path transformed by `matrix` (plus active `(dx, dy)` offset).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_path<const N: usize>(
        &mut self,
        path: &PathBuf<N>,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        if path.is_overflowed() {
            return Err(GpuError::CmdBufferOverflow);
        }
        let Some(bounds) = path.bounds() else {
            return Ok(());
        };
        self.fill_path_words(
            path.as_words(),
            path.is_finished(),
            bounds,
            matrix,
            luma,
            alpha,
            fill_rule,
            quality,
            blend,
        )
    }

    /// Non-generic ITCM implementation of [`Self::fill_path`], eliminating per-`PathBuf<N>`
    /// code bloat across ITCM and Flash.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn fill_path_words(
        &mut self,
        path_words: &[u32],
        has_end: bool,
        bounds: PathBounds,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        let padded_path = (path_words.len() + if has_end { 0 } else { 1 } + 1) & !1;
        self.ensure_headroom(40 + padded_path)?;
        let eff_mat = self.offset_matrix(matrix);
        let color = Rgba8::from_gray_alpha(luma, alpha).to_abgr32_premul();
        let target = self.target;
        let tess_cfg = self.tess_cfg;
        let clip = self.clip;
        let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
        if self.cmd_buf.encode_draw_path_words_tracked(
            &target,
            &tess_cfg,
            path_words,
            has_end,
            bounds,
            &eff_mat,
            color,
            fill_rule,
            quality,
            blend,
            clip,
            stereo,
            true,
        )? {
            self.draw_calls = self.draw_calls.saturating_add(1);
        }
        Ok(())
    }

    /// Fill an `FP32` vector path with a hardware 256-step linear gradient from `p0` to `p1`
    /// (in path-local coordinates before `matrix` and `(dx, dy)`).
    ///
    /// Allocates one of the static `256 × 1` `L8` ramp slots per submission batch. Returns
    /// `Err(GpuError::CmdBufferOverflow)` if all ramp slots are used or command space is low
    /// (call `submit_and_continue_async()` on [`Gpu25DCanvas`] to flush mid-frame).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_path_linear_gradient<const N: usize>(
        &mut self,
        path: &PathBuf<N>,
        matrix: &Matrix3,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        if path.is_overflowed() {
            return Err(GpuError::CmdBufferOverflow);
        }
        let Some(bounds) = path.bounds() else {
            return Ok(());
        };
        self.fill_path_linear_gradient_words(
            path.as_words(),
            path.is_finished(),
            bounds,
            matrix,
            p0,
            p1,
            luma0,
            luma1,
            alpha0,
            alpha1,
            fill_rule,
            quality,
            blend,
        )
    }

    /// Non-generic ITCM implementation of [`Self::fill_path_linear_gradient`].
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    fn fill_path_linear_gradient_words(
        &mut self,
        path_words: &[u32],
        has_end: bool,
        bounds: PathBounds,
        matrix: &Matrix3,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        let eff_mat = self.offset_matrix(matrix);
        let (sx0, sy0) = eff_mat.transform_point(p0.0, p0.1);
        let (sx1, sy1) = eff_mat.transform_point(p1.0, p1.1);
        let vx = sx1 - sx0;
        let vy = sy1 - sy0;
        let len_sq = vx * vx + vy * vy;
        if len_sq < 1e-6 {
            return self.fill_path_words(
                path_words, has_end, bounds, matrix, luma0, alpha0, fill_rule, quality, blend,
            );
        }

        if self.grad_slot >= GPU_GRAD_SLOTS {
            return Err(GpuError::CmdBufferOverflow);
        }
        let padded_path = (path_words.len() + if has_end { 0 } else { 1 } + 1) & !1;
        self.ensure_headroom(68 + padded_path)?;

        let slot = self.grad_slot;
        let y0 = ((luma0 as u32) * (alpha0 as u32) + 127) / 255;
        let y1 = ((luma1 as u32) * (alpha1 as u32) + 127) / 255;
        let ramp_key = 0x0001_0000u32 | (y0 << 8) | y1;
        let cache_hit = match self.grad_ramp_keys.as_deref() {
            Some(keys) => keys[slot] == ramp_key,
            None => false,
        };
        if !cache_hit {
            let ramp = &mut self.grad_ramps[slot];
            for (i, byte) in ramp.iter_mut().enumerate() {
                let t = i as u32;
                let num = y0 * (255 - t) + y1 * t + 127;
                *byte = ((num + 1 + (num >> 8)) >> 8) as u8;
            }
            if let Some(keys) = self.grad_ramp_keys.as_deref_mut() {
                keys[slot] = ramp_key;
            }
        }

        let len = if vy == 0.0 {
            fabsf(vx)
        } else if vx == 0.0 {
            fabsf(vy)
        } else {
            sqrtf(len_sq)
        };
        let grad_mat = Matrix3::from_rows([
            [vx / 256.0, -vy / len, sx0],
            [vy / 256.0, vx / len, sy0],
            [0.0, 0.0, 1.0],
        ]);
        let ramp_src = SourceDesc {
            bus_addr: self.grad_bus_addrs[slot],
            width: 256,
            height: 1,
            stride: 256,
            format: SourceFormat::L8,
            premultiplied: true,
        };

        let target = self.target;
        let tess_cfg = self.tess_cfg;
        let clip = self.clip;
        let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
        if self.cmd_buf.encode_draw_linear_gradient_words_tracked(
            &target,
            &tess_cfg,
            path_words,
            has_end,
            bounds,
            &eff_mat,
            &ramp_src,
            &grad_mat,
            fill_rule,
            quality,
            blend,
            clip,
            stereo,
        )? {
            self.grad_slot += 1;
            self.draw_calls = self.draw_calls.saturating_add(1);
        }
        Ok(())
    }

    /// Fill an axis-aligned rectangle `(x, y, w, h)`.
    ///
    /// Uses the direct zero-tessellation hardware rectangle fill path when opaque (`alpha == 255`)
    /// and integer-aligned, falling back to 16x-AA vector path tessellation for fractional or
    /// translucent rectangles.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub fn fill_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        if alpha == 255 && w > 0.0 && h > 0.0 {
            let fx = self.dx + x;
            let fy = self.dy + y;
            let rx = roundf(fx);
            let ry = roundf(fy);
            let rw = roundf(w);
            let rh = roundf(h);
            if fabsf(fx - rx) < 1e-3
                && fabsf(fy - ry) < 1e-3
                && fabsf(w - rw) < 1e-3
                && fabsf(h - rh) < 1e-3
            {
                let raw = Rect::new(rx as i32, ry as i32, rw as i32, rh as i32);
                let Some(eff_bounds) = (match self.clip {
                    Some(c) => self.target.bounds().intersect(c),
                    None => Some(self.target.bounds()),
                }) else {
                    return Ok(());
                };
                if eff_bounds.intersect(raw).is_some() {
                    self.ensure_headroom(20)?;
                }
                let before_len = self.cmd_buf.len_words();
                let target = self.target;
                let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
                self.cmd_buf.encode_clear_clipped_tracked(
                    &target,
                    Rgba8::from_gray_alpha(luma, 255),
                    Some(raw),
                    eff_bounds,
                    stereo,
                )?;
                if self.cmd_buf.len_words() > before_len {
                    self.draw_calls = self.draw_calls.saturating_add(1);
                }
                return Ok(());
            }
        }
        let mut p = PathBuf::<32>::new();
        p.add_rect(x, y, w, h).finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Fill a 16x-AA rounded rectangle `(x, y, w, h, r)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<96>::new();
        p.add_rounded_rect(x, y, w, h, r).finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Stroke a 16x-AA hollow rounded rectangle border `(x, y, w, h, r, stroke_w)` in one pass.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<160>::new();
        p.add_rounded_rect_stroke(x, y, w, h, r, stroke_w).finish();
        if w > 64.0 && h > 24.0 && self.stereo.is_some() {
            let padded_path = (p.len_words() + 2) & !1;
            self.ensure_headroom(40 + padded_path)?;
            let eff_mat = self.offset_matrix(&Matrix3::identity());
            let color = Rgba8::from_gray_alpha(luma, alpha).to_abgr32_premul();
            let target = self.target;
            let tess_cfg = self.tess_cfg;
            let clip = self.clip;
            let eff_x = x + self.dx;
            let eff_y = y + self.dy;
            let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
            let drawn = self.cmd_buf.encode_draw_path_tracked(
                &target,
                &tess_cfg,
                &p,
                &eff_mat,
                color,
                FillRule::NonZero,
                Quality::High16x,
                BlendMode::SrcOver,
                clip,
                stereo,
                false,
            )?;
            if drawn {
                self.draw_calls = self.draw_calls.saturating_add(1);
                if luma != 0
                    && let Some((track, dx)) = Self::stereo_pair_for(&mut self.stereo, self.dx)
                {
                    track.record_hollow_rect(eff_x, eff_y, w, h, r, stroke_w, dx);
                }
            }
            return Ok(());
        }
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Fill a 16x-AA circle centered at `(cx, cy)` with radius `r`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub fn fill_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<64>::new();
        p.add_circle(cx, cy, r).finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Stroke a 16x-AA circle ring centered at `(cx, cy)` with radius `r` and width `stroke_w`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<128>::new();
        p.add_circle_stroke(cx, cy, r, stroke_w).finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Stroke a 16x-AA circular arc / gauge ring with flat end-caps.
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
    ) -> Result<(), GpuError> {
        self.stroke_arc_capped(cx, cy, r, start_rad, sweep_rad, stroke_w, false, luma, alpha)
    }

    /// Stroke a 16x-AA circular arc / gauge ring with optional semicircular rounded end-caps.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_arc_capped(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        round_caps: bool,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<192>::new();
        p.add_arc_stroke_capped(cx, cy, r, start_rad, sweep_rad, stroke_w, round_caps)
            .finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Stroke a 16x-AA line segment with optional rounded end-caps.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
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
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<96>::new();
        p.add_line_stroke(x0, y0, x1, y1, stroke_w, round_caps)
            .finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Stroke a 16x-AA open or closed polyline through `pts`.
    pub fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        if pts.len() < 2 || stroke_w <= 0.0 {
            return Ok(());
        }
        // Emit in small chunks when paths are long so a single PathBuf<256> never overflows.
        let mut p = PathBuf::<256>::new();
        for i in 0..(pts.len() - 1) {
            if p.len_words() + 48 > 256 {
                p.finish();
                self.fill_path(
                    &p,
                    &Matrix3::identity(),
                    luma,
                    alpha,
                    FillRule::NonZero,
                    Quality::High16x,
                    BlendMode::SrcOver,
                )?;
                p.clear();
            }
            p.add_line_stroke(pts[i].0, pts[i].1, pts[i + 1].0, pts[i + 1].1, stroke_w, true);
        }
        if closed && pts.len() >= 3 {
            if p.len_words() + 48 > 256 {
                p.finish();
                self.fill_path(
                    &p,
                    &Matrix3::identity(),
                    luma,
                    alpha,
                    FillRule::NonZero,
                    Quality::High16x,
                    BlendMode::SrcOver,
                )?;
                p.clear();
            }
            let last = pts[pts.len() - 1];
            p.add_line_stroke(last.0, last.1, pts[0].0, pts[0].1, stroke_w, true);
        }
        if !p.is_empty() {
            p.finish();
            self.fill_path(
                &p,
                &Matrix3::identity(),
                luma,
                alpha,
                FillRule::NonZero,
                Quality::High16x,
                BlendMode::SrcOver,
            )?;
        }
        Ok(())
    }

    /// Fill a 16x-AA triangle `(x0, y0), (x1, y1), (x2, y2)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_triangle(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let mut p = PathBuf::<32>::new();
        p.add_triangle(x0, y0, x1, y1, x2, y2).finish();
        self.fill_path(
            &p,
            &Matrix3::identity(),
            luma,
            alpha,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
    }

    /// Hardware 2D or 2.5D perspective-transformed image blit (`PatternPad::Color`).
    #[allow(clippy::too_many_arguments)]
    pub fn blit_25d(
        &mut self,
        src: &SourceDesc,
        src_rect: Rect,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
        image_mode: ImageMode,
        filter: FilterMode,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        self.blit_25d_padded(
            src,
            src_rect,
            matrix,
            luma,
            alpha,
            image_mode,
            filter,
            PatternPad::Color,
            blend,
            None,
        )
    }

    /// Hardware 2D or 2.5D perspective-transformed image blit with explicit [`PatternPad`] mode
    /// and optional stereo-co-moving horizontal strip `local_x_clip = Some((sx0, sx1))` in
    /// Left-eye target space (shifts alongside the blit under `StereoTrack` replay while
    /// preserving the recorder's screen-fixed `clip`).
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn blit_25d_padded(
        &mut self,
        src: &SourceDesc,
        src_rect: Rect,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
        image_mode: ImageMode,
        filter: FilterMode,
        pad: PatternPad,
        blend: BlendMode,
        local_x_clip: Option<(i32, i32)>,
    ) -> Result<(), GpuError> {
        self.ensure_headroom(46)?;
        let eff_mat = self.offset_matrix(matrix);
        let color = Rgba8::from_gray_alpha(luma, alpha).to_abgr32();
        let target = self.target;
        let clip = self.clip;
        let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
        if self.cmd_buf.encode_blit_strip_tracked(
            &target,
            src,
            src_rect,
            &eff_mat,
            color,
            image_mode,
            filter,
            pad,
            blend,
            clip,
            local_x_clip,
            stereo,
        )? {
            self.draw_calls = self.draw_calls.saturating_add(1);
        }
        Ok(())
    }

    /// High-speed batched `A8` TrueType glyph-run draw (`BiLinear` + `ImageMode::Multiply` +
    /// `BlendMode::SrcOver`), sharing invariant GPU state across all glyphs in the slice.
    pub fn draw_a8_glyph_run(
        &mut self,
        atlas_src: &SourceDesc,
        glyphs: &[A8GlyphQuad],
        luma: u8,
        alpha: u8,
    ) -> Result<u16, GpuError> {
        self.draw_a8_glyph_run_scaled(atlas_src, glyphs, 1.0, luma, alpha)
    }

    /// High-speed batched uniformly scaled `A8` TrueType glyph-run draw (`BiLinear` +
    /// `ImageMode::Multiply` + `BlendMode::SrcOver`), sharing invariant GPU state across all
    /// glyphs in the slice and preserving bit-exact `StereoTrack` Left->Right replay.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub fn draw_a8_glyph_run_scaled(
        &mut self,
        atlas_src: &SourceDesc,
        glyphs: &[A8GlyphQuad],
        scale: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<u16, GpuError> {
        if glyphs.is_empty() || !scale.is_finite() || scale <= 1e-4 {
            return Ok(0);
        }
        let color = Rgba8::from_gray_alpha(luma, alpha).to_abgr32();
        let target = self.target;
        let clip = self.clip;
        let dx_off = self.dx;
        let dy_off = self.dy;
        let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
        let emitted = self.cmd_buf.encode_a8_glyph_run_scaled_tracked(
            &target,
            atlas_src,
            glyphs,
            dx_off,
            dy_off,
            scale,
            color,
            BlendMode::SrcOver,
            clip,
            FINISH_RESERVE_WORDS,
            stereo,
        )?;
        self.draw_calls = self.draw_calls.saturating_add(emitted);
        Ok(emitted)
    }

    /// Draw subpixel-accurate ASCII text from the 1 px-padded `A8` glyph atlas at `(x, y)`.
    ///
    /// Uses hardware `FilterMode::BiLinear` over each glyph's transparent-padded cell:
    /// - At exact integer coordinates, samples 1:1 texel centers with zero blur;
    /// - At fractional subpixel coordinates (e.g. from smooth IMU stabilization or subpixel
    ///   stereo depth), smoothly filters across adjacent pixels into 8-bit `L8`.
    #[cfg(feature = "legacy-bitmap-font")]
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        font: GpuFont,
        text: &str,
        x: f32,
        y: f32,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) -> Result<(), GpuError> {
        let Some(font_src) = self.font_src else {
            return Ok(());
        };
        let (tw, _) = font.measure_text(text);
        let start_x = self.dx
            + match align {
                TextAlign::Left => x,
                TextAlign::Center => x - (tw as f32) * 0.5,
                TextAlign::Right => x - (tw as f32),
            };
        let start_y = self.dy + y;
        let color = Rgba8::from_gray_alpha(luma, alpha).to_abgr32();
        let non_space = text.chars().filter(|&c| c != ' ').count();
        if non_space == 0 {
            return Ok(());
        }
        self.ensure_headroom(36 + non_space * 12)?;
        let target = self.target;
        let clip = self.clip;
        let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
        let emitted = self.cmd_buf.encode_text_run_tracked(
            &target,
            &font_src,
            font,
            text,
            start_x,
            start_y,
            color,
            BlendMode::SrcOver,
            clip,
            stereo,
        )?;
        self.draw_calls = self.draw_calls.saturating_add(emitted);
        Ok(())
    }

    /// Draw true 2.5D scaled, rotated, or perspective-tilted ASCII text using bilinear
    /// hardware filtering over the 1 px-padded `A8` glyph atlas.
    #[cfg(feature = "legacy-bitmap-font")]
    pub fn draw_text_transformed(
        &mut self,
        font: GpuFont,
        text: &str,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        let Some(font_src) = self.font_src else {
            return Ok(());
        };
        let (cw, _) = font.char_metrics();
        let color = Rgba8::from_gray_alpha(luma, alpha).to_abgr32();
        let base_mat = self.offset_matrix(matrix);
        let target = self.target;
        let clip = self.clip;
        let mut cur_x = 0.0f32;

        for ch in text.chars() {
            if ch != ' ' {
                self.ensure_headroom(46)?;
                let src_rect = FontAtlas::glyph_padded_src_rect(font, ch);
                let glyph_mat = base_mat.mul(&Matrix3::translate(cur_x - 1.0, -1.0));
                let stereo = Self::stereo_pair_for(&mut self.stereo, self.dx);
                if self.cmd_buf.encode_blit_tracked(
                    &target,
                    &font_src,
                    src_rect,
                    &glyph_mat,
                    color,
                    ImageMode::Multiply,
                    FilterMode::BiLinear,
                    PatternPad::Color,
                    BlendMode::SrcOver,
                    clip,
                    stereo,
                )? {
                    self.draw_calls = self.draw_calls.saturating_add(1);
                }
            }
            cur_x += cw as f32;
        }
        Ok(())
    }

    /// Append the end-of-submission flush, stall (`0x07`), and `END` interrupt packet.
    pub fn finish_commands(&mut self) -> Result<(), GpuError> {
        self.cmd_buf.encode_finish()
    }
}

/// High-level hardware-backed 2.5D GPU canvas owning a [`GpuDevice`].
///
/// Records vector paths, linear gradients, perspective blits, and `A8` text into the
/// static 32 KiB DTCM command buffer, submits asynchronously over NVIC 33 (with mid-frame
/// `submit_and_continue_async()` support), and packs the resulting `540 × 220` `L8` frame
/// directly into `Gray4Canvas` with optional 2×2 Bayer dithering.
#[cfg(feature = "hardware")]
pub struct Gpu25DCanvas {
    gpu: GpuDevice,
    dx: f32,
    dy: f32,
    clip: Option<Rect>,
    grad_slot: usize,
    draw_calls: u16,
    cmd_bytes_accum: u32,
    gpu_us_accum: u32,
    frame_start_us: u64,
    cmd_buf_flushed_midframe: bool,
    last_eye_reusable: bool,
    last_scan_y0: u16,
    last_scan_rows: u16,
}

#[cfg(feature = "hardware")]
impl Gpu25DCanvas {
    /// Wrap an initialized [`GpuDevice`].
    pub fn new(gpu: GpuDevice) -> Self {
        Self {
            gpu,
            dx: 0.0,
            dy: 0.0,
            clip: None,
            grad_slot: 0,
            draw_calls: 0,
            cmd_bytes_accum: 0,
            gpu_us_accum: 0,
            frame_start_us: 0,
            cmd_buf_flushed_midframe: false,
            last_eye_reusable: false,
            last_scan_y0: 0,
            last_scan_rows: GPU_VIEWPORT_H as u16,
        }
    }

    /// Initialize the hardware GC265 GPU and return a ready-to-draw [`Gpu25DCanvas`].
    pub fn init() -> Result<Self, GpuError> {
        Ok(Self::new(GpuDevice::init()?))
    }

    /// Shared reference to the underlying [`GpuDevice`].
    #[inline]
    pub fn gpu(&self) -> &GpuDevice {
        &self.gpu
    }

    /// Mutable reference to the underlying [`GpuDevice`].
    #[inline]
    pub fn gpu_mut(&mut self) -> &mut GpuDevice {
        &mut self.gpu
    }

    /// Probed GPU hardware info.
    #[inline]
    pub const fn info(&self) -> crate::driver::GpuInfo {
        self.gpu.info()
    }

    /// Wake the GPU from light sleep.
    #[inline]
    pub fn wakeup(&mut self) {
        self.gpu.wakeup();
    }

    /// Place the GPU into light clock-gated sleep between frames.
    #[inline]
    pub fn sleep(&mut self) {
        self.gpu.sleep();
    }

    /// Begin a new frame with subpixel logical translation offset `(dx, dy)` and cleared scissor clip.
    pub fn begin_frame(&mut self, dx: f32, dy: f32) {
        self.frame_start_us = orange_hal::time::now_us();
        self.gpu.wakeup();
        let ws = self.gpu.workspace_mut();
        ws.cmd_buf.reset();
        ws.stereo.reset(true);
        self.dx = dx;
        self.dy = dy;
        self.clip = None;
        self.grad_slot = 0;
        self.draw_calls = 0;
        self.cmd_bytes_accum = 0;
        self.gpu_us_accum = 0;
        self.cmd_buf_flushed_midframe = false;
        self.last_eye_reusable = false;
    }

    /// Returns `true` if the most recently finished Left eye can be replayed directly for the
    /// Right eye via in-place stereo command-buffer patching (~0.1 ms build time).
    #[inline]
    pub const fn can_replay_right_eye(&self) -> bool {
        self.last_eye_reusable
    }

    /// Even-aligned vertical dirty row window `(y_start, rows)` computed across the current Left
    /// eye and both eyes' previous-frame dirty tile masks (`2..=GPU_VIEWPORT_H`).
    ///
    /// Safe to pass directly to `DisplayController::present_eye_rows_async` when
    /// [`Self::can_replay_right_eye`] is `true` (identical vertical bounds in both eyes);
    /// callers should fall back to `(0, GPU_VIEWPORT_H as u16)` on non-replayed frames.
    #[inline]
    pub const fn last_dirty_row_span(&self) -> (u16, u16) {
        (self.last_scan_y0, self.last_scan_rows)
    }

    /// Mark both eyes' tile history dirty (e.g. after CPU fallback or recovery) so the next
    /// frame performs a clean full pack.
    #[inline]
    pub fn invalidate_tile_history(&mut self) {
        self.last_eye_reusable = false;
        self.last_scan_y0 = 0;
        self.last_scan_rows = GPU_VIEWPORT_H as u16;
        self.gpu.workspace_mut().prev_eye_tiles = [[ALL_TILES_MASK; GPU_VIEWPORT_H]; 2];
    }

    /// Update the active subpixel `(dx, dy)` translation offset mid-frame.
    #[inline]
    pub fn set_offset(&mut self, dx: f32, dy: f32) {
        self.dx = dx;
        self.dy = dy;
    }

    /// Set or clear the active target-space scissor clip rectangle.
    #[inline]
    pub fn set_clip(&mut self, clip: Option<Rect>) {
        self.clip = clip;
    }

    /// Remaining free command buffer words (excluding the finish trailer reserve).
    #[inline]
    pub fn remaining_cmd_words(&self) -> usize {
        self.gpu
            .workspace()
            .cmd_buf
            .remaining_words()
            .saturating_sub(FINISH_RESERVE_WORDS)
    }

    /// Return `true` if `submit_and_continue_async()` should be called before recording more draws.
    #[inline]
    pub fn needs_flush(&self, min_words: usize) -> bool {
        self.remaining_cmd_words() < min_words || self.grad_slot >= GPU_GRAD_SLOTS
    }

    /// Execute a synchronous batch of drawing calls directly against a [`Gpu25DRecorder`],
    /// eliminating per-call struct reconstruction and nested async Future state-machine overhead.
    #[inline]
    pub fn record<R>(
        &mut self,
        f: impl FnOnce(&mut Gpu25DRecorder<'_, { crate::GPU_CMD_WORDS }>) -> R,
    ) -> R {
        self.with_recorder(f)
    }

    /// Execute a closure against a temporary [`Gpu25DRecorder`] synchronized with this canvas's state.
    #[inline]
    fn with_recorder<R>(
        &mut self,
        f: impl FnOnce(&mut Gpu25DRecorder<'_, { crate::GPU_CMD_WORDS }>) -> R,
    ) -> R {
        let tess_cfg = self.gpu.tess_config();
        let ws = self.gpu.workspace_mut();
        let target = ws.target_surface();
        #[cfg(feature = "legacy-bitmap-font")]
        let font_src = Some(ws.font_source());
        let grad_bus_addrs = ws.grad_bus_addrs();
        let mut rec = Gpu25DRecorder {
            cmd_buf: &mut ws.cmd_buf,
            grad_ramps: &mut ws.grad_ramps,
            grad_ramp_keys: Some(&mut ws.grad_ramp_keys),
            grad_bus_addrs,
            grad_slot: self.grad_slot,
            target,
            tess_cfg,
            #[cfg(feature = "legacy-bitmap-font")]
            font_src,
            dx: self.dx,
            dy: self.dy,
            clip: self.clip,
            draw_calls: self.draw_calls,
            stereo: Some(&mut ws.stereo),
        };
        let out = f(&mut rec);
        self.grad_slot = rec.grad_slot;
        self.draw_calls = rec.draw_calls;
        out
    }

    /// Clear the `L8` render target (or current `clip`) to `luma`.
    pub fn clear(&mut self, luma: u8) -> Result<(), GpuError> {
        self.with_recorder(|r| r.clear(luma))
    }

    /// Fill an `FP32` vector path.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_path<const N: usize>(
        &mut self,
        path: &PathBuf<N>,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        self.with_recorder(|r| r.fill_path(path, matrix, luma, alpha, fill_rule, quality, blend))
    }

    /// Fill an `FP32` vector path with a hardware 256-step linear gradient.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_path_linear_gradient<const N: usize>(
        &mut self,
        path: &PathBuf<N>,
        matrix: &Matrix3,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        self.with_recorder(|r| {
            r.fill_path_linear_gradient(
                path, matrix, p0, p1, luma0, luma1, alpha0, alpha1, fill_rule, quality, blend,
            )
        })
    }

    /// Fill an axis-aligned rectangle `(x, y, w, h)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn fill_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|r| r.fill_rect(x, y, w, h, luma, alpha))
    }

    /// Fill a 16x-AA rounded rectangle `(x, y, w, h, r)`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn fill_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.fill_rounded_rect(x, y, w, h, r, luma, alpha))
    }

    /// Stroke a 16x-AA hollow rounded rectangle border `(x, y, w, h, r, stroke_w)`.
    #[allow(clippy::too_many_arguments)]
    pub fn stroke_rounded_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.stroke_rounded_rect(x, y, w, h, r, stroke_w, luma, alpha))
    }

    /// Fill a 16x-AA circle.
    pub fn fill_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.fill_circle(cx, cy, r, luma, alpha))
    }

    /// Stroke a 16x-AA circle ring.
    pub fn stroke_circle(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.stroke_circle(cx, cy, r, stroke_w, luma, alpha))
    }

    /// Stroke a 16x-AA circular arc / gauge ring.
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
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| {
            rec.stroke_arc(cx, cy, r, start_rad, sweep_rad, stroke_w, luma, alpha)
        })
    }

    /// Stroke a 16x-AA line segment with optional rounded end-caps.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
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
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.stroke_line(x0, y0, x1, y1, stroke_w, round_caps, luma, alpha))
    }

    /// Stroke a 16x-AA open or closed polyline.
    pub fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.stroke_polyline(pts, stroke_w, closed, luma, alpha))
    }

    /// Fill a 16x-AA triangle.
    #[allow(clippy::too_many_arguments)]
    pub fn fill_triangle(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        x2: f32,
        y2: f32,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.fill_triangle(x0, y0, x1, y1, x2, y2, luma, alpha))
    }

    /// Hardware 2D or 2.5D perspective-transformed image blit.
    #[allow(clippy::too_many_arguments)]
    pub fn blit_25d(
        &mut self,
        src: &SourceDesc,
        src_rect: Rect,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
        image_mode: ImageMode,
        filter: FilterMode,
        blend: BlendMode,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| {
            rec.blit_25d(src, src_rect, matrix, luma, alpha, image_mode, filter, blend)
        })
    }

    /// Draw crisp axis-aligned ASCII text from the legacy `A8` glyph atlas.
    #[cfg(feature = "legacy-bitmap-font")]
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn draw_text(
        &mut self,
        font: GpuFont,
        text: &str,
        x: f32,
        y: f32,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.draw_text(font, text, x, y, luma, alpha, align))
    }

    /// Draw true 2.5D scaled, rotated, or perspective-tilted ASCII text.
    #[cfg(feature = "legacy-bitmap-font")]
    pub fn draw_text_transformed(
        &mut self,
        font: GpuFont,
        text: &str,
        matrix: &Matrix3,
        luma: u8,
        alpha: u8,
    ) -> Result<(), GpuError> {
        self.with_recorder(|rec| rec.draw_text_transformed(font, text, matrix, luma, alpha))
    }

    /// Submit all commands queued so far to the GPU, wait for completion, and reset the
    /// command buffer & gradient ramp slots so complex pages can continue drawing mid-frame.
    pub async fn submit_and_continue_async(&mut self) -> Result<(), GpuError> {
        let ws = self.gpu.workspace_mut();
        if ws.cmd_buf.len_words() == 0 {
            return Ok(());
        }
        ws.stereo.invalidate();
        self.cmd_buf_flushed_midframe = true;
        ws.cmd_buf.encode_finish()?;
        let bytes = ws.cmd_buf.len_bytes() as u32;
        let res = self.gpu.submit_async().await;
        self.gpu.workspace_mut().cmd_buf.reset();
        self.grad_slot = 0;
        let gpu_us = res?;
        self.cmd_bytes_accum = self.cmd_bytes_accum.saturating_add(bytes);
        self.gpu_us_accum = self.gpu_us_accum.saturating_add(gpu_us);
        Ok(())
    }

    /// Submit pending GPU commands for `eye_idx` (`0 = Left`, `1 = Right`), retain the command
    /// buffer for zero-rebuild stereo Right-eye replay when single-batch, and pack `L8 -> Gray4`
    /// using the 32-pixel dirty-tile ITCM packer.
    pub async fn finish_eye_into_gray4_async(
        &mut self,
        eye_idx: usize,
        gray4_buf: &mut [u8],
        gray4_stride: usize,
        margin_left_bytes: usize,
        dither: DitherMode,
    ) -> Result<GpuFrameStats, GpuError> {
        {
            let ws = self.gpu.workspace_mut();
            if ws.cmd_buf.len_words() > 0 {
                ws.cmd_buf.encode_finish()?;
                let bytes = ws.cmd_buf.len_bytes() as u32;
                let gpu_us = self.gpu.submit_async().await?;
                self.cmd_bytes_accum = self.cmd_bytes_accum.saturating_add(bytes);
                self.gpu_us_accum = self.gpu_us_accum.saturating_add(gpu_us);
            }
        }

        let t_pack = orange_hal::time::now_us();
        let pre_pack_us = t_pack.wrapping_sub(self.frame_start_us) as u32;
        let build_us = pre_pack_us.saturating_sub(self.gpu_us_accum);

        let eye_slot = eye_idx & 1;
        let ws = self.gpu.workspace_mut();
        self.last_eye_reusable =
            eye_slot == 0 && !self.cmd_buf_flushed_midframe && ws.stereo.valid;

        if dither == DitherMode::Round {
            if eye_slot == 0 {
                let (y0, rows) = compute_dirty_row_span(
                    &ws.stereo.cur_tiles,
                    &ws.prev_eye_tiles[0],
                    &ws.prev_eye_tiles[1],
                );
                self.last_scan_y0 = y0;
                self.last_scan_rows = rows;
            }
            pack_l8_to_gray4_tiled(
                &ws.l8_fb,
                GPU_L8_STRIDE,
                gray4_buf,
                gray4_stride,
                margin_left_bytes,
                GPU_VIEWPORT_W,
                GPU_VIEWPORT_H,
                dither,
                &ws.stereo.cur_tiles,
                &mut ws.prev_eye_tiles[eye_slot],
            );
        } else {
            if eye_slot == 0 {
                self.last_scan_y0 = 0;
                self.last_scan_rows = GPU_VIEWPORT_H as u16;
            }
            pack_l8_to_gray4(
                &ws.l8_fb,
                GPU_L8_STRIDE,
                gray4_buf,
                gray4_stride,
                margin_left_bytes,
                GPU_VIEWPORT_W,
                GPU_VIEWPORT_H,
                dither,
            );
            ws.prev_eye_tiles[eye_slot].fill(ALL_TILES_MASK);
        }
        let pack_us = orange_hal::time::now_us().wrapping_sub(t_pack) as u32;

        Ok(GpuFrameStats {
            draw_calls: self.draw_calls,
            cmd_bytes: self.cmd_bytes_accum,
            build_us,
            gpu_us: self.gpu_us_accum,
            pack_us,
        })
    }

    /// Replay the retained Left-eye command buffer for the Right eye by patching only the
    /// `dx`-dependent words in-place (~0.1 ms), submitting to GC265, and packing `L8 -> Gray4`
    /// with the Right-eye 32-pixel dirty-tile ITCM packer.
    pub async fn replay_right_eye_into_gray4_async(
        &mut self,
        gray4_buf: &mut [u8],
        gray4_stride: usize,
        margin_left_bytes: usize,
        dither: DitherMode,
    ) -> Result<GpuFrameStats, GpuError> {
        let t0 = orange_hal::time::now_us();
        self.last_eye_reusable = false;
        self.gpu.wakeup();
        {
            let ws = self.gpu.workspace_mut();
            ws.stereo.apply_to_cmdbuf(&mut ws.cmd_buf);
        }
        let build_us = orange_hal::time::now_us().wrapping_sub(t0) as u32;
        let gpu_us = self.gpu.submit_async().await?;

        let t_pack = orange_hal::time::now_us();
        let ws = self.gpu.workspace_mut();
        if dither == DitherMode::Round {
            pack_l8_to_gray4_tiled(
                &ws.l8_fb,
                GPU_L8_STRIDE,
                gray4_buf,
                gray4_stride,
                margin_left_bytes,
                GPU_VIEWPORT_W,
                GPU_VIEWPORT_H,
                dither,
                &ws.stereo.cur_tiles,
                &mut ws.prev_eye_tiles[1],
            );
        } else {
            pack_l8_to_gray4(
                &ws.l8_fb,
                GPU_L8_STRIDE,
                gray4_buf,
                gray4_stride,
                margin_left_bytes,
                GPU_VIEWPORT_W,
                GPU_VIEWPORT_H,
                dither,
            );
            ws.prev_eye_tiles[1].fill(ALL_TILES_MASK);
        }
        let pack_us = orange_hal::time::now_us().wrapping_sub(t_pack) as u32;

        Ok(GpuFrameStats {
            draw_calls: self.draw_calls,
            cmd_bytes: self.cmd_bytes_accum,
            build_us,
            gpu_us,
            pack_us,
        })
    }

    /// Submit any pending GPU commands, await completion, and pack the `540 × 220` `L8`
    /// framebuffer into `gray4_buf` (`Gray4Canvas` layout) with `dither`.
    pub async fn finish_into_gray4_async(
        &mut self,
        gray4_buf: &mut [u8],
        gray4_stride: usize,
        margin_left_bytes: usize,
        dither: DitherMode,
    ) -> Result<GpuFrameStats, GpuError> {
        self.finish_eye_into_gray4_async(0, gray4_buf, gray4_stride, margin_left_bytes, dither)
            .await
    }

    /// Alias for [`Self::finish_into_gray4_async`].
    pub async fn flush_into_gray4(
        &mut self,
        gray4_buf: &mut [u8],
        gray4_stride: usize,
        margin_left_bytes: usize,
        dither: DitherMode,
    ) -> Result<GpuFrameStats, GpuError> {
        self.finish_into_gray4_async(gray4_buf, gray4_stride, margin_left_bytes, dither)
            .await
    }
}
