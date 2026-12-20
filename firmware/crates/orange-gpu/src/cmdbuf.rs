//! 64-bit aligned Vivante `GC265` (`GCNanoUltraV`) command buffer encoder.
//!
//! All register sequences, tessellation buffer calculations, and command opcodes are
//! verified against Stock `1.0.8.13` `vg_lite` on BEST1700 silicon.

use crate::fpu::{ceilf, floorf};
#[cfg(feature = "legacy-bitmap-font")]
use crate::fpu::{fabsf, roundf};

#[cfg(feature = "legacy-bitmap-font")]
use crate::font::GpuFont;
use crate::matrix::{ImageDeltas, Matrix3, compute_image_deltas};
use crate::path::{PathBounds, PathBuf, VLC_OP_END};
use crate::regs::{
    BlendMode, FillRule, FilterMode, GpuError, ImageMode, PathFormat, PatternPad, Quality, Rect,
    Rgba8, SourceDesc, SourceFormat, SurfaceDesc, TargetFormat, state,
};
use crate::{GPU_VIEWPORT_H, GPU_VIEWPORT_W};

/// Maximum stereo-shift word patches stored per Left-eye command buffer (`2048 × 8 B = 16 KiB`).
pub const MAX_STEREO_PATCHES: usize = 2048;
/// Maximum dirty-tile rectangles recorded per Left-eye frame (`768 × 8 B = 6 KiB`).
pub const MAX_TILE_OPS: usize = 768;

/// Single in-place word patch transforming a Left-eye GPU command buffer into the Right-eye
/// stereoscopic view without re-running CPU geometry, text layout, or gradient builds.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum StereoPatch {
    /// Shift the signed 16-bit `x` value in the low half of `words[word_idx]` by `delta_x`.
    PackedX { word_idx: u16, delta_x: i16 },
    /// Add `delta_f` to the IEEE-754 `f32` stored in `words[word_idx]`.
    FloatAdd { word_idx: u16, delta_f: f32 },
}

/// Compact dirty screen rectangle (`x0..x1`, `y0..y1`) with its Right-eye parallax shift `delta_x`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct TileOp {
    pub y0: u8,
    pub y1: u8,
    pub x0: u16,
    pub x1: u16,
    pub delta_x: i16,
}

/// Single cached `A8` glyph placement for batched hardware TrueType text rendering via
/// [`CommandBuffer::encode_a8_glyph_run_tracked`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct A8GlyphQuad {
    pub src_x: u16,
    pub src_y: u16,
    pub src_w: u16,
    pub src_h: u16,
    pub dst_x: f32,
    pub dst_y: f32,
}

/// Bitmask of all `34` horizontal 16-pixel tiles covering `0..540` pixels (`(1 << 34) - 1`).
pub const ALL_TILES_MASK: u64 = (1u64 << 34) - 1;

/// Compute the even-aligned vertical dirty row window `(y_start, rows)` covering every row
/// marked dirty in any of `cur`, `prev_left`, or `prev_right`.
///
/// Always returns even `y_start` and even `rows` (`2..=GPU_VIEWPORT_H`), guaranteeing that both
/// newly lit rows and newly cleared rows from the previous frame are refreshed on panel GRAM.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
pub fn compute_dirty_row_span(
    cur: &[u64; GPU_VIEWPORT_H],
    prev_left: &[u64; GPU_VIEWPORT_H],
    prev_right: &[u64; GPU_VIEWPORT_H],
) -> (u16, u16) {
    let mut y_min = GPU_VIEWPORT_H;
    let mut y_max = 0usize;
    for y in 0..GPU_VIEWPORT_H {
        if (cur[y] | prev_left[y] | prev_right[y]) != 0 {
            if y_min == GPU_VIEWPORT_H {
                y_min = y;
            }
            y_max = y;
        }
    }
    if y_min == GPU_VIEWPORT_H {
        return (0, 2);
    }
    let y0 = y_min & !1;
    let y1 = (y_max | 1).min(GPU_VIEWPORT_H - 1);
    (y0 as u16, (y1 - y0 + 1) as u16)
}

/// Mark 16-pixel horizontal tile bits `[x0..x1)` across rows `[y0..y1)` in `tiles`.
#[inline]
pub fn mark_tile_span(tiles: &mut [u64; GPU_VIEWPORT_H], y0: usize, y1: usize, x0: usize, x1: usize) {
    if y0 >= y1 || x0 >= x1 || y0 >= GPU_VIEWPORT_H || x0 >= GPU_VIEWPORT_W {
        return;
    }
    let y_end = y1.min(GPU_VIEWPORT_H);
    let t0 = x0 >> 4;
    let t1 = (x1.min(GPU_VIEWPORT_W) - 1) >> 4;
    let count = (t1 - t0) + 1;
    let mask = ((1u64 << count) - 1) << t0;
    for row in &mut tiles[y0..y_end] {
        *row |= mask;
    }
}

/// Per-frame stereo patch log and 16-pixel horizontal dirty-tile tracker (`~14 KiB` in DTCM).
pub struct StereoTrack {
    pub patches: [StereoPatch; MAX_STEREO_PATCHES],
    pub patch_len: usize,
    pub tile_ops: [TileOp; MAX_TILE_OPS],
    pub tile_op_len: usize,
    pub cur_tiles: [u64; GPU_VIEWPORT_H],
    pub valid: bool,
}

impl Default for StereoTrack {
    fn default() -> Self {
        Self::new()
    }
}

impl StereoTrack {
    pub const fn new() -> Self {
        Self {
            patches: [StereoPatch::PackedX {
                word_idx: 0,
                delta_x: 0,
            }; MAX_STEREO_PATCHES],
            patch_len: 0,
            tile_ops: [TileOp {
                y0: 0,
                y1: 0,
                x0: 0,
                x1: 0,
                delta_x: 0,
            }; MAX_TILE_OPS],
            tile_op_len: 0,
            cur_tiles: [0u64; GPU_VIEWPORT_H],
            valid: false,
        }
    }

    #[inline]
    pub fn reset(&mut self, enable_stereo_reuse: bool) {
        self.patch_len = 0;
        self.tile_op_len = 0;
        self.cur_tiles.fill(0);
        self.valid = enable_stereo_reuse;
    }

    #[inline]
    pub fn invalidate(&mut self) {
        self.valid = false;
    }

    #[inline]
    pub fn push_packed_x(&mut self, word_idx: usize, delta_x: i16) {
        if delta_x == 0 || !self.valid {
            return;
        }
        if self.patch_len < MAX_STEREO_PATCHES && word_idx <= u16::MAX as usize {
            self.patches[self.patch_len] = StereoPatch::PackedX {
                word_idx: word_idx as u16,
                delta_x,
            };
            self.patch_len += 1;
        } else {
            self.valid = false;
        }
    }

    #[inline]
    pub fn push_float_add(&mut self, word_idx: usize, delta_f: f32) {
        if delta_f == 0.0 || !self.valid {
            return;
        }
        if self.patch_len < MAX_STEREO_PATCHES && word_idx <= u16::MAX as usize {
            self.patches[self.patch_len] = StereoPatch::FloatAdd {
                word_idx: word_idx as u16,
                delta_f,
            };
            self.patch_len += 1;
        } else {
            self.valid = false;
        }
    }

    /// Record an unclamped or clipped dirty rectangle into `cur_tiles` and (if stereo reuse is
    /// active) precomputed clamped Right-eye bounds in `tile_ops`.
    #[inline]
    pub fn record_tile_rect(&mut self, rect: Rect, delta_x: i16) {
        if rect.w <= 0 || rect.h <= 0 {
            return;
        }
        let y0 = rect.y.clamp(0, GPU_VIEWPORT_H as i32) as usize;
        let y1 = rect.bottom().clamp(0, GPU_VIEWPORT_H as i32) as usize;
        if y1 <= y0 {
            return;
        }
        let lx0 = rect.x.clamp(0, GPU_VIEWPORT_W as i32) as usize;
        let lx1 = rect.right().clamp(0, GPU_VIEWPORT_W as i32) as usize;
        if lx1 > lx0 {
            mark_tile_span(&mut self.cur_tiles, y0, y1, lx0, lx1);
        }
        if self.valid {
            let rx0 = (rect.x + delta_x as i32).clamp(0, GPU_VIEWPORT_W as i32) as usize;
            let rx1 = (rect.right() + delta_x as i32).clamp(0, GPU_VIEWPORT_W as i32) as usize;
            if rx1 > rx0 {
                if self.tile_op_len < MAX_TILE_OPS {
                    self.tile_ops[self.tile_op_len] = TileOp {
                        y0: y0 as u8,
                        y1: y1 as u8,
                        x0: rx0 as u16,
                        x1: rx1 as u16,
                        delta_x: 0,
                    };
                    self.tile_op_len += 1;
                } else {
                    self.valid = false;
                }
            }
        }
    }

    /// Record exact separate Left-eye (`left`) and Right-eye (`right`) dirty rectangles.
    ///
    /// Preserves exact tile coverage for shapes/glyphs partially clipped against screen or scissor
    /// boundaries in either eye.
    #[inline]
    pub fn record_tile_rects(&mut self, left: Rect, right: Rect) {
        if left.w > 0 && left.h > 0 {
            let lx0 = left.x.clamp(0, GPU_VIEWPORT_W as i32) as usize;
            let lx1 = left.right().clamp(0, GPU_VIEWPORT_W as i32) as usize;
            let ly0 = left.y.clamp(0, GPU_VIEWPORT_H as i32) as usize;
            let ly1 = left.bottom().clamp(0, GPU_VIEWPORT_H as i32) as usize;
            if lx1 > lx0 && ly1 > ly0 {
                mark_tile_span(&mut self.cur_tiles, ly0, ly1, lx0, lx1);
            }
        }
        if self.valid && right.w > 0 && right.h > 0 {
            let rx0 = right.x.clamp(0, GPU_VIEWPORT_W as i32) as usize;
            let rx1 = right.right().clamp(0, GPU_VIEWPORT_W as i32) as usize;
            let ry0 = right.y.clamp(0, GPU_VIEWPORT_H as i32) as usize;
            let ry1 = right.bottom().clamp(0, GPU_VIEWPORT_H as i32) as usize;
            if rx1 > rx0 && ry1 > ry0 {
                if self.tile_op_len < MAX_TILE_OPS {
                    self.tile_ops[self.tile_op_len] = TileOp {
                        y0: ry0 as u8,
                        y1: ry1 as u8,
                        x0: rx0 as u16,
                        x1: rx1 as u16,
                        delta_x: 0,
                    };
                    self.tile_op_len += 1;
                } else {
                    self.valid = false;
                }
            }
        }
    }

    /// Record only the 4 thin border bands of a hollow rounded rectangle so its empty interior
    /// stays clean (`0` bit) in the 16-pixel tile packer mask.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[allow(clippy::too_many_arguments)]
    pub fn record_hollow_rect(
        &mut self,
        x: f32,
        y: f32,
        w: f32,
        h: f32,
        r: f32,
        stroke_w: f32,
        delta_x: i16,
    ) {
        let pad = (stroke_w * 0.5 + 2.0).max(2.0);
        let rx0 = floorf(x - pad) as i32;
        let ry0 = floorf(y - pad) as i32;
        let rx1 = ceilf(x + w + pad) as i32;
        let ry1 = ceilf(y + h + pad) as i32;
        let top_h = ceilf(r + pad * 2.0) as i32;
        let side_w = ceilf(stroke_w + 4.0) as i32;

        // Top & bottom bands (cover rounded corners cleanly)
        self.record_tile_rect(Rect::new(rx0, ry0, rx1 - rx0, top_h), delta_x);
        self.record_tile_rect(Rect::new(rx0, ry1 - top_h, rx1 - rx0, top_h), delta_x);
        // Left & right vertical strips between top and bottom bands
        let mid_y0 = ry0 + top_h;
        let mid_h = (ry1 - top_h) - mid_y0;
        if mid_h > 0 {
            self.record_tile_rect(Rect::new(rx0, mid_y0, side_w, mid_h), delta_x);
            self.record_tile_rect(Rect::new(rx1 - side_w, mid_y0, side_w, mid_h), delta_x);
        }
    }

    /// Apply all recorded Left-eye -> Right-eye word patches in-place into `cmd_buf` and
    /// rebuild `cur_tiles` shifted by each draw's `delta_x`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub fn apply_to_cmdbuf<const N: usize>(&mut self, cmd_buf: &mut CommandBuffer<N>) {
        let words = cmd_buf.as_words_mut();
        for p in &self.patches[..self.patch_len] {
            match *p {
                StereoPatch::PackedX { word_idx, delta_x } => {
                    let w = words[word_idx as usize];
                    let x = ((w & 0xFFFF) as i16).wrapping_add(delta_x) as u16;
                    words[word_idx as usize] = (w & 0xFFFF_0000) | (x as u32);
                }
                StereoPatch::FloatAdd { word_idx, delta_f } => {
                    let f = f32::from_bits(words[word_idx as usize]) + delta_f;
                    words[word_idx as usize] = f.to_bits();
                }
            }
        }
        self.cur_tiles.fill(0);
        for op in &self.tile_ops[..self.tile_op_len] {
            let (x0, x1) = if op.delta_x == 0 {
                (op.x0 as usize, op.x1 as usize)
            } else {
                (
                    (op.x0 as i32 + op.delta_x as i32).clamp(0, GPU_VIEWPORT_W as i32) as usize,
                    (op.x1 as i32 + op.delta_x as i32).clamp(0, GPU_VIEWPORT_W as i32) as usize,
                )
            };
            if x1 > x0 {
                mark_tile_span(&mut self.cur_tiles, op.y0 as usize, op.y1 as usize, x0, x1);
            }
        }
    }
}

/// Command packet opcodes (top nibble of 32-bit command header).
pub const CMD_END: u32 = 0x0000_0000;
pub const CMD_SEMAPHORE: u32 = 0x1000_0000;
pub const CMD_STALL: u32 = 0x2000_0000;
pub const CMD_STATE: u32 = 0x3000_0000;
pub const CMD_DATA: u32 = 0x4000_0000;
pub const CMD_CALL: u32 = 0x6000_0000;
pub const CMD_NOP: u32 = 0x8000_0000;

/// Hardware tessellation buffer layout parameters derived from render-target dimensions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TessConfig {
    pub width: u16,
    pub height: u16,
    pub ts_size_a: u32,
    pub ts_size_b: u32,
    pub total_bytes: u32,
    /// `CTRL[2:0]` tessellation mode: `3` (128-wide) when `((w+15)&!15) % 128 == 0`, else `2` (64-wide).
    pub tess_w_h: u32,
}

impl TessConfig {
    /// Compute the exact Stock `1.0.8.13` GC265 tessellation buffer partition for `(width, height)`.
    pub const fn for_dimensions(width: u16, height: u16) -> Self {
        let w_aligned = ((width as u32) + 15) & !15;
        let h_aligned = ((height as u32) + 15) & !15;
        let ts_size_b = h_aligned.div_ceil(14) << 6;
        let raw_total = (h_aligned << 7) + ts_size_b;
        let total_bytes = if raw_total < 0x2000 { 0x2000 } else { raw_total };
        let ts_size_a = total_bytes - ts_size_b;
        let tess_w_h = if (w_aligned & 0x7F) == 0 { 3 } else { 2 };
        Self {
            width,
            height,
            ts_size_a,
            ts_size_b,
            total_bytes,
            tess_w_h,
        }
    }
}

/// 64-byte-aligned fixed-capacity GC265 command buffer (`MAX_WORDS` 32-bit words).
///
/// Maintains strict 64-bit (2-word / 8-byte) QWORD alignment after every emitted packet.
#[repr(C, align(64))]
pub struct CommandBuffer<const MAX_WORDS: usize> {
    words: [u32; MAX_WORDS],
    len: usize,
}

impl<const MAX_WORDS: usize> Default for CommandBuffer<MAX_WORDS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const MAX_WORDS: usize> CommandBuffer<MAX_WORDS> {
    /// Create an empty command buffer.
    pub const fn new() -> Self {
        Self {
            words: [0u32; MAX_WORDS],
            len: 0,
        }
    }

    /// Reset write cursor to zero.
    #[inline]
    pub fn reset(&mut self) {
        self.len = 0;
    }

    /// Number of 32-bit words currently encoded.
    #[inline]
    pub fn len_words(&self) -> usize {
        self.len
    }

    /// Total encoded size in bytes.
    #[inline]
    pub fn len_bytes(&self) -> usize {
        self.len * 4
    }

    /// Number of 64-bit QWORD units (`(len_bytes + 7) >> 3`) written to `CMD_CTRL (0x504)`.
    #[inline]
    pub fn units(&self) -> u32 {
        ((self.len_bytes() + 7) >> 3) as u32
    }

    /// Remaining free 32-bit words in the command buffer.
    #[inline]
    pub fn remaining_words(&self) -> usize {
        MAX_WORDS.saturating_sub(self.len)
    }

    /// Slice of encoded 32-bit command words.
    #[inline]
    pub fn as_words(&self) -> &[u32] {
        &self.words[..self.len]
    }

    /// Mutable slice of encoded 32-bit command words (used for in-place stereo patching).
    #[inline]
    pub fn as_words_mut(&mut self) -> &mut [u32] {
        &mut self.words[..self.len]
    }

    /// Raw pointer to the 64-byte-aligned command buffer start.
    #[inline]
    pub fn as_ptr(&self) -> *const u32 {
        self.words.as_ptr()
    }

    /// Push a single state register write (`[0x3001_xxxx, val]`).
    #[inline]
    pub fn push_state(&mut self, reg: u32, val: u32) -> Result<(), GpuError> {
        if self.remaining_words() < 2 {
            return Err(GpuError::CmdBufferOverflow);
        }
        let i = self.len;
        self.words[i] = CMD_STATE | (1 << 16) | (reg & 0xFFFF);
        self.words[i + 1] = val;
        self.len = i + 2;
        Ok(())
    }

    /// Push `vals.len()` consecutive state registers starting at `base_reg`.
    ///
    /// Automatically appends a `0x8000_0000` (`NOP`) pad word when `vals.len()` is even so
    /// the packet always ends on an 8-byte (QWORD) boundary.
    pub fn push_states(&mut self, base_reg: u32, vals: &[u32]) -> Result<(), GpuError> {
        let n = vals.len();
        if n == 0 {
            return Ok(());
        }
        if n > 0x0FFF {
            return Err(GpuError::CmdBufferOverflow);
        }
        let total = (n + 2) & !1;
        if self.remaining_words() < total {
            return Err(GpuError::CmdBufferOverflow);
        }
        let i = self.len;
        self.words[i] = CMD_STATE | ((n as u32) << 16) | (base_reg & 0xFFFF);
        self.words[i + 1..i + 1 + n].copy_from_slice(vals);
        if (n & 1) == 0 {
            self.words[i + 1 + n] = CMD_NOP;
        }
        self.len = i + total;
        Ok(())
    }

    /// Push a hardware `SEMAPHORE` + `STALL` barrier pair for pipeline module `module` (e.g. `0x07`).
    #[inline]
    pub fn push_stall(&mut self, module: u32) -> Result<(), GpuError> {
        if self.remaining_words() < 4 {
            return Err(GpuError::CmdBufferOverflow);
        }
        let m = module & 0x1F;
        let i = self.len;
        self.words[i] = CMD_SEMAPHORE | m;
        self.words[i + 1] = 0;
        self.words[i + 2] = CMD_STALL | m;
        self.words[i + 3] = 0;
        self.len = i + 4;
        Ok(())
    }

    /// Push a 1-QWORD inline `DATA` rectangle trigger (`origin = (y<<16)|x`, `extent = (h<<16)|w`).
    #[inline]
    pub fn push_rect_data(&mut self, x: i32, y: i32, w: i32, h: i32) -> Result<(), GpuError> {
        if self.remaining_words() < 4 {
            return Err(GpuError::CmdBufferOverflow);
        }
        let origin = (((y as i16 as u16) as u32) << 16) | ((x as i16 as u16) as u32);
        let extent = (((h as u16) as u32) << 16) | ((w as u16) as u32);
        let i = self.len;
        self.words[i] = CMD_DATA | 1;
        self.words[i + 1] = 0;
        self.words[i + 2] = origin;
        self.words[i + 3] = extent;
        self.len = i + 4;
        Ok(())
    }

    /// Push a 1-QWORD inline `DATA` payload for fast linear clear (`op = 4`, `byte_count = stride * height`).
    #[inline]
    pub fn push_fast_clear_data(&mut self, byte_count: u32) -> Result<(), GpuError> {
        if self.remaining_words() < 4 {
            return Err(GpuError::CmdBufferOverflow);
        }
        let i = self.len;
        self.words[i] = CMD_DATA | 1;
        self.words[i + 1] = 0;
        self.words[i + 2] = byte_count;
        self.words[i + 3] = 0;
        self.len = i + 4;
        Ok(())
    }

    /// Push an inline `DATA` vector path stream, zero-padding to an 8-byte (QWORD) boundary.
    pub fn push_path_data(&mut self, words: &[u32]) -> Result<(), GpuError> {
        if words.is_empty() {
            return Ok(());
        }
        let padded_words = (words.len() + 1) & !1;
        let qwords = (padded_words / 2) as u32;
        if qwords > 0x0FFF_FFFF || self.remaining_words() < 2 + padded_words {
            return Err(GpuError::CmdBufferOverflow);
        }
        let i = self.len;
        self.words[i] = CMD_DATA | qwords;
        self.words[i + 1] = 0;
        self.words[i + 2..i + 2 + words.len()].copy_from_slice(words);
        if (words.len() & 1) != 0 {
            self.words[i + 2 + words.len()] = VLC_OP_END;
        }
        self.len = i + 2 + padded_words;
        Ok(())
    }

    /// Push inline path data guaranteeing a trailing `VLC_OP_END (0)` terminator.
    fn push_path_data_terminated(&mut self, words: &[u32], has_end: bool) -> Result<(), GpuError> {
        let extra = if has_end { 0 } else { 1 };
        let logical_words = words.len() + extra;
        let padded_words = (logical_words + 1) & !1;
        let qwords = (padded_words / 2) as u32;
        if qwords > 0x0FFF_FFFF || self.remaining_words() < 2 + padded_words {
            return Err(GpuError::CmdBufferOverflow);
        }
        let i = self.len;
        self.words[i] = CMD_DATA | qwords;
        self.words[i + 1] = 0;
        self.words[i + 2..i + 2 + words.len()].copy_from_slice(words);
        for k in words.len()..padded_words {
            self.words[i + 2 + k] = VLC_OP_END;
        }
        self.len = i + 2 + padded_words;
        Ok(())
    }

    /// Push an `END` command (`[0x0000_0000, 0x0000_0000]`), raising `IRQ_EVENT0` on completion.
    #[inline]
    pub fn push_end(&mut self) -> Result<(), GpuError> {
        if self.remaining_words() < 2 {
            return Err(GpuError::CmdBufferOverflow);
        }
        let i = self.len;
        self.words[i] = CMD_END;
        self.words[i + 1] = 0;
        self.len = i + 2;
        Ok(())
    }

    /// Encode one-time GC265 tessellation buffer & color-key initialization states.
    pub fn encode_init_tessellation(
        &mut self,
        tess_bus_addr: u32,
        cfg: &TessConfig,
    ) -> Result<(), GpuError> {
        // 4 single states (8 words) + 8 color keys (10 words) = 18 words
        if self.remaining_words() < 18 {
            return Err(GpuError::CmdBufferOverflow);
        }
        self.push_state(state::TESS_BASE1, tess_bus_addr)?;
        self.push_state(state::TESS_SIZE1, cfg.ts_size_a)?;
        self.push_state(state::TESS_BASE2, tess_bus_addr.wrapping_add(cfg.ts_size_a))?;
        self.push_state(state::TESS_SIZE2, cfg.ts_size_b)?;
        self.push_states(state::COLOR_KEY0, &[0u32; 8])?;
        Ok(())
    }

    /// Encode render target registers `DST_CFG..DST_SIZE` (`0x0A10..0x0A13`).
    pub fn encode_set_target(
        &mut self,
        target: &SurfaceDesc,
        clip: Option<Rect>,
    ) -> Result<(), GpuError> {
        let (eff_w, eff_h) = match clip {
            Some(c) => (
                c.right().clamp(0, target.width as i32) as u32,
                c.bottom().clamp(0, target.height as i32) as u32,
            ),
            None => (target.width as u32, target.height as u32),
        };
        let dst_size = (eff_h << 16) | eff_w;
        self.push_states(
            state::DST_CFG,
            &[target.format as u32, target.bus_addr, target.stride, dst_size],
        )
    }

    /// Encode a full-surface fast linear clear (`op = 4`) or partial rectangle clear (`op = 1`).
    pub fn encode_clear(
        &mut self,
        target: &SurfaceDesc,
        color: Rgba8,
        rect: Option<Rect>,
    ) -> Result<(), GpuError> {
        self.encode_clear_tracked(target, color, rect, None)
    }

    /// Encode a clear or partial solid-rect fill with optional stereo-patch and tile tracking.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub fn encode_clear_tracked(
        &mut self,
        target: &SurfaceDesc,
        color: Rgba8,
        rect: Option<Rect>,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<(), GpuError> {
        self.encode_clear_clipped_tracked(target, color, rect, target.bounds(), stereo)
    }

    /// Encode a clear or partial solid-rect fill clipped against screen-fixed `eff_bounds`,
    /// preserving bit-exact `StereoTrack` replay even when `raw_rect` crosses `eff_bounds`.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    pub(crate) fn encode_clear_clipped_tracked(
        &mut self,
        target: &SurfaceDesc,
        color: Rgba8,
        raw_rect: Option<Rect>,
        eff_bounds: Rect,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<(), GpuError> {
        let full = target.bounds();
        let clear_rect = match raw_rect {
            Some(r) => match eff_bounds.intersect(r) {
                Some(inter) => inter,
                None => {
                    if let Some((track, dx)) = stereo
                        && dx != 0
                        && r.y < eff_bounds.bottom()
                        && r.bottom() > eff_bounds.y
                    {
                        let nx0 = r.x + dx as i32;
                        let nx1 = r.right() + dx as i32;
                        if nx0 < eff_bounds.right() && nx1 > eff_bounds.x {
                            track.invalidate();
                        }
                    }
                    return Ok(());
                }
            },
            None => match full.intersect(eff_bounds) {
                Some(inter) => inter,
                None => return Ok(()),
            },
        };
        // Max words: set_target(6) + PATH_CFG(2) + COLOR(2) + TESS_ORIGIN(2) + CTRL(2) + DATA(4) + FLUSH(2) = 20
        if self.remaining_words() < 20 {
            return Err(GpuError::CmdBufferOverflow);
        }

        let color_word = if target.format == TargetFormat::L8 {
            color.to_l8_clear_word()
        } else {
            color.to_abgr32()
        };
        let marks_tiles = target.format != TargetFormat::L8 || color.r != 0;

        self.encode_set_target(target, None)?;
        self.push_state(state::PATH_CFG, 0)?;
        self.push_state(state::COLOR, color_word)?;
        self.push_state(state::TESS_ORIGIN, 0)?;

        if clear_rect == full {
            self.push_state(state::CTRL, 4)?;
            self.push_fast_clear_data(target.stride.saturating_mul(target.height as u32))?;
            if let Some((track, dx)) = stereo {
                if dx != 0
                    && let Some(r) = raw_rect
                {
                    let raw_r = Rect::new(r.x + dx as i32, r.y, r.w, r.h);
                    if eff_bounds.intersect(raw_r) != Some(full) {
                        track.invalidate();
                    }
                }
                if marks_tiles {
                    track.record_tile_rects(full, full);
                }
            }
        } else {
            self.push_state(state::CTRL, 1)?;
            let rect_origin_word = self.len + 2;
            let rect_extent_word = self.len + 3;
            self.push_rect_data(clear_rect.x, clear_rect.y, clear_rect.w, clear_rect.h)?;
            if let Some((track, dx)) = stereo {
                if dx != 0 {
                    let src_r = raw_rect.unwrap_or(clear_rect);
                    let raw_r = Rect::new(src_r.x + dx as i32, src_r.y, src_r.w, src_r.h);
                    match eff_bounds.intersect(raw_r) {
                        Some(cr) if cr != full => {
                            track.push_packed_x(rect_origin_word, (cr.x - clear_rect.x) as i16);
                            track.push_packed_x(rect_extent_word, (cr.w - clear_rect.w) as i16);
                            if marks_tiles {
                                track.record_tile_rects(clear_rect, cr);
                            }
                        }
                        _ => {
                            track.invalidate();
                            if marks_tiles {
                                track.record_tile_rect(clear_rect, 0);
                            }
                        }
                    }
                } else if marks_tiles {
                    track.record_tile_rects(clear_rect, clear_rect);
                }
            }
        }
        self.push_state(state::FLUSH, 0x11)?;
        Ok(())
    }

    /// Push image-unit deltas (`0x0A18..0x0A22`) and odd-bank source registers (`0x0A25..0x0A2F`).
    #[allow(clippy::too_many_arguments)]
    fn encode_image_source_state(
        &mut self,
        target: &SurfaceDesc,
        src: &SourceDesc,
        src_rect: Rect,
        deltas: &ImageDeltas,
        filter: FilterMode,
        pad: PatternPad,
    ) -> Result<(), GpuError> {
        self.push_states(
            state::IMG_BASE_U,
            &[
                deltas.u0.to_bits(),
                deltas.v0.to_bits(),
                deltas.w0.to_bits(),
            ],
        )?;
        self.push_states(
            state::IMG_DX_U,
            &[
                deltas.ux.to_bits(),
                deltas.vx.to_bits(),
                deltas.wx.to_bits(),
            ],
        )?;
        self.push_state(state::IMG_DELTA_EN, 1)?;
        self.push_states(
            state::IMG_DY_U,
            &[
                deltas.uy.to_bits(),
                deltas.vy.to_bits(),
                deltas.wy.to_bits(),
            ],
        )?;

        let rgb2l8 = if target.format == TargetFormat::L8
            && !matches!(
                src.format,
                SourceFormat::L8 | SourceFormat::A8 | SourceFormat::A4
            ) {
            1u32 << 31
        } else {
            0
        };
        let src_premul = if !src.premultiplied && src.format.has_alpha() {
            1u32 << 24
        } else {
            0
        };
        let src_cfg = (src.format as u32)
            | 0x0000_0100
            | ((pad as u32) << 12)
            | ((filter as u32) << 16)
            | src_premul
            | rgb2l8;

        let src_origin = (((src_rect.y as u16) as u32) << 16) | ((src_rect.x as u16) as u32);
        let src_size = (((src_rect.h as u16) as u32) << 16) | ((src_rect.w as u16) as u32);

        self.push_state(state::SRC_CFG, src_cfg)?;
        self.push_state(state::SRC_BG, 0)?;
        self.push_state(state::SRC_ADDR, src.bus_addr)?;
        self.push_state(state::SRC_STRIDE, src.stride)?;
        self.push_state(state::SRC_ORIGIN, src_origin)?;
        self.push_state(state::SRC_SIZE, src_size)?;
        Ok(())
    }

    /// Encode a hardware anti-aliased solid-color `FP32` vector path fill.
    ///
    /// Returns `Ok(false)` if the path is empty or completely outside `target`/`clip`,
    /// `Ok(true)` if commands were emitted, or `Err(GpuError::CmdBufferOverflow)` without
    /// modifying the buffer if space is insufficient.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_draw_path<const N: usize>(
        &mut self,
        target: &SurfaceDesc,
        tess_cfg: &TessConfig,
        path: &PathBuf<N>,
        matrix: &Matrix3,
        color_abgr: u32,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
        clip: Option<Rect>,
    ) -> Result<bool, GpuError> {
        self.encode_draw_path_tracked(
            target, tess_cfg, path, matrix, color_abgr, fill_rule, quality, blend, clip, None, true,
        )
    }

    /// Encode a vector path fill with optional stereo-shift patch and dirty-tile tracking.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_draw_path_tracked<const N: usize>(
        &mut self,
        target: &SurfaceDesc,
        tess_cfg: &TessConfig,
        path: &PathBuf<N>,
        matrix: &Matrix3,
        color_abgr: u32,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
        clip: Option<Rect>,
        stereo: Option<(&mut StereoTrack, i16)>,
        record_bbox_tiles: bool,
    ) -> Result<bool, GpuError> {
        if path.is_overflowed() {
            return Err(GpuError::CmdBufferOverflow);
        }
        let Some(bounds) = path.bounds() else {
            return Ok(false);
        };
        self.encode_draw_path_words_tracked(
            target,
            tess_cfg,
            path.as_words(),
            path.is_finished(),
            bounds,
            matrix,
            color_abgr,
            fill_rule,
            quality,
            blend,
            clip,
            stereo,
            record_bbox_tiles,
        )
    }

    /// Non-generic ITCM implementation of [`Self::encode_draw_path_tracked`], avoiding
    /// per-`PathBuf<N>` code duplication across ITCM and Flash.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_draw_path_words_tracked(
        &mut self,
        target: &SurfaceDesc,
        tess_cfg: &TessConfig,
        path_words: &[u32],
        has_end: bool,
        bounds: PathBounds,
        matrix: &Matrix3,
        color_abgr: u32,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
        clip: Option<Rect>,
        stereo: Option<(&mut StereoTrack, i16)>,
        record_bbox_tiles: bool,
    ) -> Result<bool, GpuError> {
        let Some(eff_bounds) = effective_clip_bounds(target.bounds(), clip) else {
            return Ok(false);
        };
        let Some(raw) = transform_bbox_raw(
            bounds.min_x,
            bounds.min_y,
            bounds.max_x,
            bounds.max_y,
            matrix,
        ) else {
            return Ok(false);
        };
        let Some(bbox) = eff_bounds.intersect(raw) else {
            if let Some((track, dx)) = stereo
                && dx != 0
                && raw.y < eff_bounds.bottom()
                && raw.bottom() > eff_bounds.y
            {
                let nx0 = raw.x + dx as i32;
                let nx1 = raw.right() + dx as i32;
                if nx0 < eff_bounds.right() && nx1 > eff_bounds.x {
                    track.invalidate();
                }
            }
            return Ok(false);
        };

        let padded_path = (path_words.len() + if has_end { 0 } else { 1 } + 1) & !1;
        // Exact words: set_target(6) + CTRL(2) + COLOR(2) + PATH_CFG(2) + SCALE(2) + BIAS(2)
        // + PATH_MAT0..5(8) + TESS_TX..TY(4) + FLUSH(2) + TESS_BLOCKS(2) + TESS_ORIGIN(2)
        // + TESS_SIZE(2) + DATA hdr(2) + padded_path + PATH_CFG=0(2) = 40 + padded_path
        let needed = 40 + padded_path;
        if self.remaining_words() < needed {
            return Err(GpuError::CmdBufferOverflow);
        }

        let ctrl = tess_cfg.tess_w_h | ((blend as u32) << 8);
        let path_cfg = (quality as u32)
            | ((fill_rule as u32) << 4)
            | ((PathFormat::Fp32 as u32) << 20)
            | (1u32 << 24)
            | (if tess_cfg.tess_w_h == 2 { 1u32 << 25 } else { 0 });

        let (eff_w, eff_h) = match clip {
            Some(c) => (
                c.right().clamp(0, target.width as i32) as u32,
                c.bottom().clamp(0, target.height as i32) as u32,
            ),
            None => (target.width as u32, target.height as u32),
        };
        let dst_size = (eff_h << 16) | eff_w;
        let m = &matrix.m;

        // Direct single-check write of all 36 header words + path payload + 2 trailer words.
        let i = self.len;
        let path_mat2_word = i + 19;
        let tess_tx_word = i + 25;
        let tess_origin_word = i + 33;
        let tess_size_word = i + 35;

        let extra = if has_end { 0 } else { 1 };
        let qwords = (padded_path / 2) as u32;
        if qwords > 0x0FFF_FFFF {
            return Err(GpuError::CmdBufferOverflow);
        }

        let w = &mut self.words;
        w[i] = CMD_STATE | (4 << 16) | state::DST_CFG;
        w[i + 1] = target.format as u32;
        w[i + 2] = target.bus_addr;
        w[i + 3] = target.stride;
        w[i + 4] = dst_size;
        w[i + 5] = CMD_NOP;
        w[i + 6] = CMD_STATE | (1 << 16) | state::CTRL;
        w[i + 7] = ctrl;
        w[i + 8] = CMD_STATE | (1 << 16) | state::COLOR;
        w[i + 9] = color_abgr;
        w[i + 10] = CMD_STATE | (1 << 16) | state::PATH_CFG;
        w[i + 11] = path_cfg;
        w[i + 12] = CMD_STATE | (1 << 16) | state::PATH_SCALE;
        w[i + 13] = 1.0f32.to_bits();
        w[i + 14] = CMD_STATE | (1 << 16) | state::PATH_BIAS;
        w[i + 15] = 0.0f32.to_bits();
        w[i + 16] = CMD_STATE | (6 << 16) | state::PATH_MAT0;
        w[i + 17] = m[0][0].to_bits();
        w[i + 18] = m[0][1].to_bits();
        w[i + 19] = m[0][2].to_bits();
        w[i + 20] = m[1][0].to_bits();
        w[i + 21] = m[1][1].to_bits();
        w[i + 22] = m[1][2].to_bits();
        w[i + 23] = CMD_NOP;
        w[i + 24] = CMD_STATE | (2 << 16) | state::TESS_TX;
        w[i + 25] = m[0][2].to_bits();
        w[i + 26] = m[1][2].to_bits();
        w[i + 27] = CMD_NOP;
        w[i + 28] = CMD_STATE | (1 << 16) | state::FLUSH;
        w[i + 29] = 0x0001_1000;
        w[i + 30] = CMD_STATE | (1 << 16) | state::TESS_BLOCKS;
        w[i + 31] = tess_cfg.ts_size_a >> 6;
        w[i + 32] = CMD_STATE | (1 << 16) | state::TESS_ORIGIN;
        w[i + 33] = (((bbox.y as u16) as u32) << 16) | ((bbox.x as u16) as u32);
        w[i + 34] = CMD_STATE | (1 << 16) | state::TESS_SIZE;
        w[i + 35] = (((bbox.h as u16) as u32) << 16) | ((bbox.w as u16) as u32);
        w[i + 36] = CMD_DATA | qwords;
        w[i + 37] = 0;
        w[i + 38..i + 38 + path_words.len()].copy_from_slice(path_words);
        for k in path_words.len()..padded_path {
            w[i + 38 + k] = VLC_OP_END;
        }
        let end_i = i + 38 + padded_path;
        w[end_i] = CMD_STATE | (1 << 16) | state::PATH_CFG;
        w[end_i + 1] = 0;
        debug_assert!(extra + path_words.len() <= padded_path);
        self.len = end_i + 2;

        // On L8 targets, dark scrims (`luma == 0`) and multiplicative masks never illuminate black
        // (`0x00`) pixels, so skipping dirty-tile bits keeps untouched black tiles out of the packer.
        let l8_noop_on_black = match blend {
            BlendMode::Multiply | BlendMode::DstIn => true,
            BlendMode::SrcOver | BlendMode::None | BlendMode::Screen | BlendMode::Additive => {
                (color_abgr & 0xFF) == 0
            }
            _ => false,
        };
        let marks_tiles = record_bbox_tiles && (target.format != TargetFormat::L8 || !l8_noop_on_black);

        if let Some((track, dx)) = stereo {
            if dx != 0 {
                let raw_r = Rect::new(raw.x + dx as i32, raw.y, raw.w, raw.h);
                if let Some(br) = eff_bounds.intersect(raw_r) {
                    let df = dx as f32;
                    track.push_float_add(path_mat2_word, df);
                    track.push_float_add(tess_tx_word, df);
                    track.push_packed_x(tess_origin_word, (br.x - bbox.x) as i16);
                    track.push_packed_x(tess_size_word, (br.w - bbox.w) as i16);
                    if marks_tiles {
                        track.record_tile_rects(bbox, br);
                    }
                } else {
                    track.invalidate();
                    if marks_tiles {
                        track.record_tile_rect(bbox, 0);
                    }
                }
            } else if marks_tiles {
                track.record_tile_rects(bbox, bbox);
            }
        }

        Ok(true)
    }

    /// Encode a hardware linear-gradient vector path fill using a `256 × 1` `L8` (or color) ramp.
    ///
    /// Uses `CTRL` `PAINT_TYPE = 1` (`1 << 24`), `IMAGE_MODE = NORMAL` (`1 << 12`),
    /// `FilterMode::Linear`, and `PatternPad::Clamp`.
    #[allow(clippy::too_many_arguments)]
    pub fn encode_draw_linear_gradient<const N: usize>(
        &mut self,
        target: &SurfaceDesc,
        tess_cfg: &TessConfig,
        path: &PathBuf<N>,
        path_matrix: &Matrix3,
        ramp_src: &SourceDesc,
        grad_matrix: &Matrix3,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
        clip: Option<Rect>,
    ) -> Result<bool, GpuError> {
        self.encode_draw_linear_gradient_tracked(
            target,
            tess_cfg,
            path,
            path_matrix,
            ramp_src,
            grad_matrix,
            fill_rule,
            quality,
            blend,
            clip,
            None,
        )
    }

    /// Encode a linear-gradient vector path fill with optional stereo-shift and tile tracking.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_draw_linear_gradient_tracked<const N: usize>(
        &mut self,
        target: &SurfaceDesc,
        tess_cfg: &TessConfig,
        path: &PathBuf<N>,
        path_matrix: &Matrix3,
        ramp_src: &SourceDesc,
        grad_matrix: &Matrix3,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
        clip: Option<Rect>,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<bool, GpuError> {
        if path.is_overflowed() {
            return Err(GpuError::CmdBufferOverflow);
        }
        let Some(bounds) = path.bounds() else {
            return Ok(false);
        };
        self.encode_draw_linear_gradient_words_tracked(
            target,
            tess_cfg,
            path.as_words(),
            path.is_finished(),
            bounds,
            path_matrix,
            ramp_src,
            grad_matrix,
            fill_rule,
            quality,
            blend,
            clip,
            stereo,
        )
    }

    /// Non-generic ITCM implementation of [`Self::encode_draw_linear_gradient_tracked`].
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub(crate) fn encode_draw_linear_gradient_words_tracked(
        &mut self,
        target: &SurfaceDesc,
        tess_cfg: &TessConfig,
        path_words: &[u32],
        has_end: bool,
        bounds: PathBounds,
        path_matrix: &Matrix3,
        ramp_src: &SourceDesc,
        grad_matrix: &Matrix3,
        fill_rule: FillRule,
        quality: Quality,
        blend: BlendMode,
        clip: Option<Rect>,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<bool, GpuError> {
        let Some(eff_bounds) = effective_clip_bounds(target.bounds(), clip) else {
            return Ok(false);
        };
        let Some(raw) = transform_bbox_raw(
            bounds.min_x,
            bounds.min_y,
            bounds.max_x,
            bounds.max_y,
            path_matrix,
        ) else {
            return Ok(false);
        };
        let Some(bbox) = eff_bounds.intersect(raw) else {
            if let Some((track, dx)) = stereo
                && dx != 0
                && raw.y < eff_bounds.bottom()
                && raw.bottom() > eff_bounds.y
            {
                let nx0 = raw.x + dx as i32;
                let nx1 = raw.right() + dx as i32;
                if nx0 < eff_bounds.right() && nx1 > eff_bounds.x {
                    track.invalidate();
                }
            }
            return Ok(false);
        };
        let Some(deltas) = compute_image_deltas(
            FilterMode::Linear,
            grad_matrix,
            ramp_src.width as f32,
            ramp_src.height as f32,
        ) else {
            return Ok(false);
        };

        let padded_path = (path_words.len() + if has_end { 0 } else { 1 } + 1) & !1;
        // Exact words: base draw(40) + GLOBAL_ALPHA(2) + image_source(4+4+2+4 + 12 = 26) = 68 + padded_path
        let needed = 68 + padded_path;
        if self.remaining_words() < needed {
            return Err(GpuError::CmdBufferOverflow);
        }

        let ctrl = tess_cfg.tess_w_h
            | ((blend as u32) << 8)
            | ((ImageMode::Normal as u32) << 12)
            | (1u32 << 24);
        let path_cfg = (quality as u32)
            | ((fill_rule as u32) << 4)
            | ((PathFormat::Fp32 as u32) << 20)
            | (1u32 << 24)
            | (if tess_cfg.tess_w_h == 2 { 1u32 << 25 } else { 0 });

        let ramp_rect = Rect::new(0, 0, ramp_src.width as i32, ramp_src.height as i32);
        let m = &path_matrix.m;

        self.encode_set_target(target, clip)?;
        self.push_state(state::GLOBAL_ALPHA, 0)?;
        self.push_state(state::CTRL, ctrl)?;
        self.push_state(state::COLOR, 0xFFFF_FFFF)?;
        let img_base_u_word = self.len + 1;
        let img_base_v_word = self.len + 2;
        self.encode_image_source_state(
            target,
            ramp_src,
            ramp_rect,
            &deltas,
            FilterMode::Linear,
            PatternPad::Clamp,
        )?;
        self.push_state(state::PATH_CFG, path_cfg)?;
        self.push_state(state::PATH_SCALE, 1.0f32.to_bits())?;
        self.push_state(state::PATH_BIAS, 0.0f32.to_bits())?;
        let path_mat2_word = self.len + 3;
        self.push_states(
            state::PATH_MAT0,
            &[
                m[0][0].to_bits(),
                m[0][1].to_bits(),
                m[0][2].to_bits(),
                m[1][0].to_bits(),
                m[1][1].to_bits(),
                m[1][2].to_bits(),
            ],
        )?;
        let tess_tx_word = self.len + 1;
        self.push_states(state::TESS_TX, &[m[0][2].to_bits(), m[1][2].to_bits()])?;
        self.push_state(state::FLUSH, 0x0001_1000)?;
        self.push_state(state::TESS_BLOCKS, tess_cfg.ts_size_a >> 6)?;
        let tess_origin_word = self.len + 1;
        self.push_state(
            state::TESS_ORIGIN,
            (((bbox.y as u16) as u32) << 16) | ((bbox.x as u16) as u32),
        )?;
        let tess_size_word = self.len + 1;
        self.push_state(
            state::TESS_SIZE,
            (((bbox.h as u16) as u32) << 16) | ((bbox.w as u16) as u32),
        )?;
        self.push_path_data_terminated(path_words, has_end)?;
        self.push_state(state::PATH_CFG, 0)?;

        let marks_tiles = target.format != TargetFormat::L8
            || !matches!(blend, BlendMode::Multiply | BlendMode::DstIn);

        if let Some((track, dx)) = stereo {
            if dx != 0 {
                let raw_r = Rect::new(raw.x + dx as i32, raw.y, raw.w, raw.h);
                if let Some(br) = eff_bounds.intersect(raw_r) {
                    let df = dx as f32;
                    track.push_float_add(img_base_u_word, -df * deltas.ux);
                    if deltas.vx != 0.0 {
                        track.push_float_add(img_base_v_word, -df * deltas.vx);
                    }
                    track.push_float_add(path_mat2_word, df);
                    track.push_float_add(tess_tx_word, df);
                    track.push_packed_x(tess_origin_word, (br.x - bbox.x) as i16);
                    track.push_packed_x(tess_size_word, (br.w - bbox.w) as i16);
                    if marks_tiles {
                        track.record_tile_rects(bbox, br);
                    }
                } else {
                    track.invalidate();
                    if marks_tiles {
                        track.record_tile_rect(bbox, 0);
                    }
                }
            } else if marks_tiles {
                track.record_tile_rects(bbox, bbox);
            }
        }

        Ok(true)
    }

    /// Encode a 2D or 2.5D perspective-transformed hardware blit / glyph draw.
    ///
    /// `matrix` maps local source sub-rect coordinates `(0..src_rect.w, 0..src_rect.h)` to
    /// destination surface coordinates. Supports arbitrary 3×3 projective homographies!
    #[allow(clippy::too_many_arguments)]
    pub fn encode_blit(
        &mut self,
        target: &SurfaceDesc,
        src: &SourceDesc,
        src_rect: Rect,
        matrix: &Matrix3,
        color_abgr: u32,
        image_mode: ImageMode,
        filter: FilterMode,
        pad: PatternPad,
        blend: BlendMode,
        clip: Option<Rect>,
    ) -> Result<bool, GpuError> {
        self.encode_blit_tracked(
            target, src, src_rect, matrix, color_abgr, image_mode, filter, pad, blend, clip, None,
        )
    }

    /// Encode a 2D / 2.5D blit with optional stereo-shift patch and dirty-tile tracking.
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_blit_tracked(
        &mut self,
        target: &SurfaceDesc,
        src: &SourceDesc,
        src_rect: Rect,
        matrix: &Matrix3,
        color_abgr: u32,
        image_mode: ImageMode,
        filter: FilterMode,
        pad: PatternPad,
        blend: BlendMode,
        clip: Option<Rect>,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<bool, GpuError> {
        self.encode_blit_strip_tracked(
            target, src, src_rect, matrix, color_abgr, image_mode, filter, pad, blend, clip, None,
            stereo,
        )
    }

    /// Encode a 2D / 2.5D blit optionally constrained to a stereo-co-moving horizontal strip
    /// `local_x_clip = Some((sx0, sx1))` in Left-eye target space (e.g. for sub-character
    /// horizontal brightness sweeps), intersected with the screen-fixed `clip` rectangle.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_blit_strip_tracked(
        &mut self,
        target: &SurfaceDesc,
        src: &SourceDesc,
        src_rect: Rect,
        matrix: &Matrix3,
        color_abgr: u32,
        image_mode: ImageMode,
        filter: FilterMode,
        pad: PatternPad,
        blend: BlendMode,
        clip: Option<Rect>,
        local_x_clip: Option<(i32, i32)>,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<bool, GpuError> {
        if src_rect.is_empty()
            || src_rect.x < 0
            || src_rect.y < 0
            || src_rect.right() > src.width as i32
            || src_rect.bottom() > src.height as i32
        {
            return Ok(false);
        }

        let Some(eff_bounds) = effective_clip_bounds(target.bounds(), clip) else {
            return Ok(false);
        };

        let sw = src_rect.w as f32;
        let sh = src_rect.h as f32;
        let Some(raw) = transform_bbox_raw(0.0, 0.0, sw, sh, matrix) else {
            return Ok(false);
        };

        // Apply stereo-co-moving horizontal strip (shifts by `dx` alongside the blit).
        let (unclipped_x0, unclipped_x1) = match local_x_clip {
            Some((sx0, sx1)) => (raw.x.max(sx0), raw.right().min(sx1)),
            None => (raw.x, raw.right()),
        };
        if unclipped_x1 <= unclipped_x0 {
            return Ok(false);
        }

        let dst_y0 = raw.y.max(eff_bounds.y);
        let dst_y1 = raw.bottom().min(eff_bounds.bottom());
        if dst_y1 <= dst_y0 {
            return Ok(false);
        }

        let dst_x0 = unclipped_x0.max(eff_bounds.x);
        let dst_x1 = unclipped_x1.min(eff_bounds.right());
        if dst_x1 <= dst_x0 {
            if let Some((track, dx)) = stereo
                && dx != 0
            {
                let nx0 = unclipped_x0 + dx as i32;
                let nx1 = unclipped_x1 + dx as i32;
                if nx0 < eff_bounds.right() && nx1 > eff_bounds.x {
                    track.invalidate();
                }
            }
            return Ok(false);
        }

        let dst_bbox = Rect::new(dst_x0, dst_y0, dst_x1 - dst_x0, dst_y1 - dst_y0);
        let Some(deltas) = compute_image_deltas(filter, matrix, sw, sh) else {
            return Ok(false);
        };

        // Exact words: set_target(6) + GLOBAL_ALPHA(2) + CTRL(2) + COLOR(2)
        // + image_source(26) + PATH_CFG(2) + rect_data(4) + FLUSH(2) = 46
        if self.remaining_words() < 46 {
            return Err(GpuError::CmdBufferOverflow);
        }

        let ctrl = 1 | ((blend as u32) << 8) | ((image_mode as u32) << 12);

        self.encode_set_target(target, clip)?;
        self.push_state(state::GLOBAL_ALPHA, 0)?;
        self.push_state(state::CTRL, ctrl)?;
        self.push_state(state::COLOR, color_abgr)?;
        let img_base_u_word = self.len + 1;
        let img_base_v_word = self.len + 2;
        let img_base_w_word = self.len + 3;
        self.encode_image_source_state(target, src, src_rect, &deltas, filter, pad)?;
        self.push_state(state::PATH_CFG, 0)?;
        let rect_origin_word = self.len + 2;
        let rect_extent_word = self.len + 3;
        self.push_rect_data(dst_bbox.x, dst_bbox.y, dst_bbox.w, dst_bbox.h)?;
        self.push_state(state::FLUSH, 0x11)?;

        // On L8 targets, Multiply/DstIn masks (e.g. `apply_edge_fade`, `apply_radial_dim`)
        // satisfy `0 * mask == 0`, so they never turn untouched black tiles non-zero.
        let marks_tiles = target.format != TargetFormat::L8
            || !matches!(blend, BlendMode::Multiply | BlendMode::DstIn);

        if let Some((track, dx)) = stereo {
            if dx != 0 {
                let nx0 = unclipped_x0 + dx as i32;
                let nx1 = unclipped_x1 + dx as i32;
                let r_x0 = nx0.max(eff_bounds.x);
                let r_x1 = nx1.min(eff_bounds.right());
                if r_x1 > r_x0 {
                    let df = dx as f32;
                    track.push_float_add(img_base_u_word, -df * deltas.ux);
                    if deltas.vx != 0.0 {
                        track.push_float_add(img_base_v_word, -df * deltas.vx);
                    }
                    if deltas.wx != 0.0 {
                        track.push_float_add(img_base_w_word, -df * deltas.wx);
                    }
                    track.push_packed_x(rect_origin_word, (r_x0 - dst_x0) as i16);
                    track.push_packed_x(
                        rect_extent_word,
                        ((r_x1 - r_x0) - (dst_x1 - dst_x0)) as i16,
                    );
                    if marks_tiles {
                        track.record_tile_rects(
                            dst_bbox,
                            Rect::new(r_x0, dst_y0, r_x1 - r_x0, dst_y1 - dst_y0),
                        );
                    }
                } else {
                    track.invalidate();
                    if marks_tiles {
                        track.record_tile_rect(dst_bbox, 0);
                    }
                }
            } else if marks_tiles {
                track.record_tile_rects(dst_bbox, dst_bbox);
            }
        }

        Ok(true)
    }

    /// High-speed batched `A8` TrueType glyph-run encoder (`BiLinear` + `ImageMode::Multiply`).
    ///
    /// Emits invariant target/blend/color/source state ONCE (`22` words), updates
    /// `IMG_DX_U` / `IMG_DY_U` / `SRC_SIZE` only when glyph dimensions change (`+12` words),
    /// and emits only `12` words (`IMG_BASE_U/V/W`, `SRC_ORIGIN`, `RECT_DATA`, `FLUSH`) per
    /// same-sized glyph (3.8× smaller than per-glyph `encode_blit_tracked`, merging the whole
    /// string into a single [`StereoTrack`] tile rect).
    #[inline]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_a8_glyph_run_tracked(
        &mut self,
        target: &SurfaceDesc,
        atlas_src: &SourceDesc,
        glyphs: &[A8GlyphQuad],
        dx_off: f32,
        dy_off: f32,
        color_abgr: u32,
        blend: BlendMode,
        clip: Option<Rect>,
        reserve_words: usize,
        stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<u16, GpuError> {
        self.encode_a8_glyph_run_scaled_tracked(
            target,
            atlas_src,
            glyphs,
            dx_off,
            dy_off,
            1.0,
            color_abgr,
            blend,
            clip,
            reserve_words,
            stereo,
        )
    }

    /// High-speed batched uniformly scaled `A8` TrueType glyph-run encoder (`BiLinear` +
    /// `ImageMode::Multiply`) with bit-exact [`StereoTrack`] horizontal patching.
    ///
    /// Maps each glyph's 1 px-padded source rect `(0..src_w, 0..src_h)` onto destination
    /// `(dst_x + dx_off .. dst_x + dx_off + src_w * scale, dst_y + dy_off .. dst_y + dy_off + src_h * scale)`
    /// using exact GC265 `BiLinear` deltas (`ux = 1 / (scale * src_w)`,
    /// `u0 = (0.5 * (1/scale - 1) - tx / scale) / src_w`) without per-glyph `Matrix3::invert()`,
    /// keeping the compact `12` words/glyph encoding and single merged [`StereoTrack`] tile rect.
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_a8_glyph_run_scaled_tracked(
        &mut self,
        target: &SurfaceDesc,
        atlas_src: &SourceDesc,
        glyphs: &[A8GlyphQuad],
        dx_off: f32,
        dy_off: f32,
        scale: f32,
        color_abgr: u32,
        blend: BlendMode,
        clip: Option<Rect>,
        reserve_words: usize,
        mut stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<u16, GpuError> {
        if glyphs.is_empty() || !scale.is_finite() || scale <= 1e-4 {
            return Ok(0);
        }
        let Some(eff_bounds) = effective_clip_bounds(target.bounds(), clip) else {
            return Ok(0);
        };

        let inv_scale = 1.0f32 / scale;
        // Exact GC265 BiLinear center-bias: 0.5 * (inv_scale - 1.0) == 0.0 bit-exact at scale == 1.0.
        let bias = 0.5f32 * inv_scale - 0.5f32;

        let src_premul = if !atlas_src.premultiplied && atlas_src.format.has_alpha() {
            1u32 << 24
        } else {
            0
        };
        let src_cfg = (atlas_src.format as u32)
            | 0x0000_0100
            | ((PatternPad::Color as u32) << 12)
            | ((FilterMode::BiLinear as u32) << 16)
            | src_premul;
        let ctrl = 1 | ((blend as u32) << 8) | ((ImageMode::Multiply as u32) << 12);
        let zero_bits = 0.0f32.to_bits();
        let one_bits = 1.0f32.to_bits();

        let mut header_emitted = false;
        let mut prev_sw: u16 = 0;
        let mut prev_sh: u16 = 0;
        let mut prev_inv_sw: f32 = 0.0;
        let mut prev_inv_sh: f32 = 0.0;
        let mut prev_ux: f32 = 0.0;
        let mut emitted: u16 = 0;
        let mut run_x0 = i32::MAX;
        let mut run_y0 = i32::MAX;
        let mut run_x1 = i32::MIN;
        let mut run_y1 = i32::MIN;
        let mut run_rx0 = i32::MAX;
        let mut run_rx1 = i32::MIN;
        // Track unflushed horizontal bounds in BOTH eyes so non-overlapping glyphs share a single
        // GPU pipeline run and only emit `FLUSH 0x11` when a padded quad actually overlaps a
        // previously unflushed glyph (plus one trailing `FLUSH 0x11` at run end).
        let mut flush_l_x0 = i32::MAX;
        let mut flush_l_x1 = i32::MIN;
        let mut flush_r_x0 = i32::MAX;
        let mut flush_r_x1 = i32::MIN;
        let l8_noop_on_black = match blend {
            BlendMode::Multiply | BlendMode::DstIn => true,
            BlendMode::SrcOver | BlendMode::Screen | BlendMode::Additive => {
                (color_abgr & 0xFF) == 0
            }
            _ => false,
        };
        let marks_tiles = target.format != TargetFormat::L8 || !l8_noop_on_black;

        for g in glyphs {
            if g.src_w == 0
                || g.src_h == 0
                || (g.src_x as u32) + (g.src_w as u32) > atlas_src.width as u32
                || (g.src_y as u32) + (g.src_h as u32) > atlas_src.height as u32
            {
                continue;
            }
            let tx = g.dst_x + dx_off;
            let ty = g.dst_y + dy_off;
            let raw_y0 = floorf(ty) as i32;
            let raw_y1 = ceilf(ty + (g.src_h as f32) * scale) as i32;
            let clip_y0 = raw_y0.max(eff_bounds.y);
            let clip_y1 = raw_y1.min(eff_bounds.bottom());
            if clip_y1 <= clip_y0 {
                continue;
            }

            let raw_x0 = floorf(tx) as i32;
            let raw_x1 = ceilf(tx + (g.src_w as f32) * scale) as i32;
            let clip_x0 = raw_x0.max(eff_bounds.x);
            let clip_x1 = raw_x1.min(eff_bounds.right());
            if clip_x1 <= clip_x0 {
                if let Some((ref mut track, dx)) = stereo
                    && dx != 0
                {
                    let nx0 = raw_x0 + dx as i32;
                    let nx1 = raw_x1 + dx as i32;
                    if nx0 < eff_bounds.right() && nx1 > eff_bounds.x {
                        track.invalidate();
                    }
                }
                continue;
            }

            // Precompute Right-eye clipped X span (if stereo replay is active) so overlap flushing
            // guarantees zero PE read-after-write hazards in BOTH eyes.
            let (r_clip_x0, r_clip_x1, stereo_dx) = match stereo {
                Some((_, dx)) if dx != 0 => {
                    let nx0 = raw_x0 + dx as i32;
                    let nx1 = raw_x1 + dx as i32;
                    (nx0.max(eff_bounds.x), nx1.min(eff_bounds.right()), dx)
                }
                _ => (clip_x0, clip_x1, 0),
            };
            let overlaps_l = flush_l_x1 > flush_l_x0 && clip_x0 < flush_l_x1 && clip_x1 > flush_l_x0;
            let overlaps_r = stereo_dx != 0
                && r_clip_x1 > r_clip_x0
                && flush_r_x1 > flush_r_x0
                && r_clip_x0 < flush_r_x1
                && r_clip_x1 > flush_r_x0;
            let needs_pre_flush = overlaps_l || overlaps_r;

            let size_changed = g.src_w != prev_sw || g.src_h != prev_sh;
            // Reserve +2 words for the trailing `FLUSH 0x11` emitted at the end of the run.
            let need = (if !header_emitted { 22 } else { 0 })
                + (if needs_pre_flush { 2 } else { 0 })
                + (if size_changed { 12 } else { 0 })
                + 10
                + 2
                + reserve_words;
            if self.remaining_words() < need {
                if emitted > 0 {
                    let _ = self.push_state(state::FLUSH, 0x11);
                }
                if let Some((track, _)) = stereo {
                    track.invalidate();
                    if emitted > 0 && marks_tiles && run_x1 > run_x0 && run_y1 > run_y0 {
                        track.record_tile_rect(
                            Rect::new(run_x0, run_y0, run_x1 - run_x0, run_y1 - run_y0),
                            0,
                        );
                    }
                }
                return Err(GpuError::CmdBufferOverflow);
            }

            if !header_emitted {
                self.encode_set_target(target, clip)?;
                self.push_state(state::GLOBAL_ALPHA, 0)?;
                self.push_state(state::CTRL, ctrl)?;
                self.push_state(state::COLOR, color_abgr)?;
                self.push_state(state::SRC_CFG, src_cfg)?;
                self.push_state(state::SRC_BG, 0)?;
                self.push_state(state::SRC_ADDR, atlas_src.bus_addr)?;
                self.push_state(state::SRC_STRIDE, atlas_src.stride)?;
                self.push_state(state::PATH_CFG, 0)?;
                header_emitted = true;
            }

            if needs_pre_flush {
                let fi = self.len;
                self.words[fi] = CMD_STATE | (1 << 16) | state::FLUSH;
                self.words[fi + 1] = 0x11;
                self.len = fi + 2;
                flush_l_x0 = i32::MAX;
                flush_l_x1 = i32::MIN;
                flush_r_x0 = i32::MAX;
                flush_r_x1 = i32::MIN;
            }

            if size_changed {
                if g.src_w != prev_sw {
                    prev_sw = g.src_w;
                    prev_inv_sw = 1.0f32 / (g.src_w as f32);
                    prev_ux = inv_scale * prev_inv_sw;
                }
                if g.src_h != prev_sh {
                    prev_sh = g.src_h;
                    prev_inv_sh = 1.0f32 / (g.src_h as f32);
                }
                let vy = inv_scale * prev_inv_sh;
                let si = self.len;
                let w = &mut self.words;
                w[si] = CMD_STATE | (3 << 16) | state::IMG_DX_U;
                w[si + 1] = prev_ux.to_bits();
                w[si + 2] = zero_bits;
                w[si + 3] = zero_bits;
                w[si + 4] = CMD_STATE | (1 << 16) | state::IMG_DELTA_EN;
                w[si + 5] = 1;
                w[si + 6] = CMD_STATE | (3 << 16) | state::IMG_DY_U;
                w[si + 7] = zero_bits;
                w[si + 8] = vy.to_bits();
                w[si + 9] = zero_bits;
                w[si + 10] = CMD_STATE | (1 << 16) | state::SRC_SIZE;
                w[si + 11] = ((g.src_h as u32) << 16) | (g.src_w as u32);
                self.len = si + 12;
            }

            let u0 = (bias - tx * inv_scale) * prev_inv_sw;
            let v0 = (bias - ty * inv_scale) * prev_inv_sh;
            let gi = self.len;
            let u0_word = gi + 1;
            let rect_word = gi + 8;
            let origin = (((clip_y0 as i16 as u16) as u32) << 16) | ((clip_x0 as i16 as u16) as u32);
            let extent = ((((clip_y1 - clip_y0) as u16) as u32) << 16)
                | (((clip_x1 - clip_x0) as u16) as u32);
            let w = &mut self.words;
            w[gi] = CMD_STATE | (3 << 16) | state::IMG_BASE_U;
            w[gi + 1] = u0.to_bits();
            w[gi + 2] = v0.to_bits();
            w[gi + 3] = one_bits;
            w[gi + 4] = CMD_STATE | (1 << 16) | state::SRC_ORIGIN;
            w[gi + 5] = ((g.src_y as u32) << 16) | (g.src_x as u32);
            w[gi + 6] = CMD_DATA | 1;
            w[gi + 7] = 0;
            w[gi + 8] = origin;
            w[gi + 9] = extent;
            self.len = gi + 10;

            if clip_x0 < flush_l_x0 {
                flush_l_x0 = clip_x0;
            }
            if clip_x1 > flush_l_x1 {
                flush_l_x1 = clip_x1;
            }

            if let Some((ref mut track, dx)) = stereo {
                if dx != 0 {
                    if r_clip_x1 > r_clip_x0 {
                        track.push_float_add(u0_word, -(dx as f32) * prev_ux);
                        track.push_packed_x(rect_word, (r_clip_x0 - clip_x0) as i16);
                        track.push_packed_x(
                            rect_word + 1,
                            ((r_clip_x1 - r_clip_x0) - (clip_x1 - clip_x0)) as i16,
                        );
                        if r_clip_x0 < run_rx0 {
                            run_rx0 = r_clip_x0;
                        }
                        if r_clip_x1 > run_rx1 {
                            run_rx1 = r_clip_x1;
                        }
                        if r_clip_x0 < flush_r_x0 {
                            flush_r_x0 = r_clip_x0;
                        }
                        if r_clip_x1 > flush_r_x1 {
                            flush_r_x1 = r_clip_x1;
                        }
                    } else {
                        track.invalidate();
                    }
                } else {
                    if clip_x0 < run_rx0 {
                        run_rx0 = clip_x0;
                    }
                    if clip_x1 > run_rx1 {
                        run_rx1 = clip_x1;
                    }
                }
            }

            if clip_x0 < run_x0 {
                run_x0 = clip_x0;
            }
            if clip_y0 < run_y0 {
                run_y0 = clip_y0;
            }
            if clip_x1 > run_x1 {
                run_x1 = clip_x1;
            }
            if clip_y1 > run_y1 {
                run_y1 = clip_y1;
            }
            emitted = emitted.saturating_add(1);
        }

        if emitted > 0 {
            let fi = self.len;
            self.words[fi] = CMD_STATE | (1 << 16) | state::FLUSH;
            self.words[fi + 1] = 0x11;
            self.len = fi + 2;
        }

        if emitted > 0
            && marks_tiles
            && let Some((track, _)) = stereo
            && run_x1 > run_x0
            && run_y1 > run_y0
        {
            let left_run = Rect::new(run_x0, run_y0, run_x1 - run_x0, run_y1 - run_y0);
            let right_run = if run_rx1 > run_rx0 {
                Rect::new(run_rx0, run_y0, run_rx1 - run_rx0, run_y1 - run_y0)
            } else {
                Rect::default()
            };
            track.record_tile_rects(left_run, right_run);
        }

        Ok(emitted)
    }

    /// High-speed batched axis-aligned ASCII text string encoder.
    ///
    /// Emits the invariant target/source/delta/blend GPU state header ONCE per string (`34` words)
    /// and only the changing per-glyph registers (`IMG_BASE_U/V/W`, `SRC_ORIGIN`, `RECT_DATA`)
    /// per character (`10` words for integer-aligned `Point`, `12` words with per-glyph `FLUSH`
    /// for fractional subpixel `BiLinear`), completely bypassing `Matrix3::invert()` and
    /// 4-corner projective transforms.
    ///
    /// Returns the number of visible glyphs emitted into the command buffer.
    #[cfg(feature = "legacy-bitmap-font")]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_text_run(
        &mut self,
        target: &SurfaceDesc,
        font_src: &SourceDesc,
        font: GpuFont,
        text: &str,
        start_x: f32,
        y: f32,
        color_abgr: u32,
        blend: BlendMode,
        clip: Option<Rect>,
    ) -> Result<u16, GpuError> {
        self.encode_text_run_tracked(
            target, font_src, font, text, start_x, y, color_abgr, blend, clip, None,
        )
    }

    /// High-speed batched axis-aligned ASCII text string encoder with optional stereo & tile tracking.
    #[cfg(feature = "legacy-bitmap-font")]
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    #[inline(never)]
    #[allow(clippy::too_many_arguments)]
    pub fn encode_text_run_tracked(
        &mut self,
        target: &SurfaceDesc,
        font_src: &SourceDesc,
        font: GpuFont,
        text: &str,
        start_x: f32,
        y: f32,
        color_abgr: u32,
        blend: BlendMode,
        clip: Option<Rect>,
        mut stereo: Option<(&mut StereoTrack, i16)>,
    ) -> Result<u16, GpuError> {
        let Some(eff_bounds) = effective_clip_bounds(target.bounds(), clip) else {
            return Ok(0);
        };

        let non_space = text.chars().filter(|&c| c != ' ').count();
        if non_space == 0 {
            return Ok(0);
        }

        let (cw, ch_h) = font.char_metrics();
        let rx = roundf(start_x);
        let ry = roundf(y);
        let int_aligned = fabsf(start_x - rx) < 1e-3 && fabsf(y - ry) < 1e-3;

        let (sw_i, sh_i, filter, tx_base, ty_base, pad_off, per_glyph) = if int_aligned {
            (cw as i32, ch_h as i32, FilterMode::Point, rx, ry, 0i32, 10usize)
        } else {
            (
                (cw + 2) as i32,
                (ch_h + 2) as i32,
                FilterMode::BiLinear,
                start_x - 1.0,
                y - 1.0,
                -1i32,
                12usize,
            )
        };

        // Early vertical reject for the entire string.
        let raw_y0 = if int_aligned {
            ty_base as i32
        } else {
            floorf(ty_base) as i32
        };
        let raw_y1 = if int_aligned {
            raw_y0 + sh_i
        } else {
            ceilf(ty_base + sh_i as f32) as i32
        };
        let clip_y0 = raw_y0.max(eff_bounds.y);
        let clip_y1 = raw_y1.min(eff_bounds.bottom());
        let clip_h = clip_y1 - clip_y0;
        if clip_h <= 0 {
            return Ok(0);
        }

        // Atomic capacity check: header(34) + non_space * per_glyph + trailing flush(2).
        let max_needed = 36 + non_space * per_glyph;
        if self.remaining_words() < max_needed {
            return Err(GpuError::CmdBufferOverflow);
        }

        let inv_sw = 1.0f32 / (sw_i as f32);
        let inv_sh = 1.0f32 / (sh_i as f32);
        let v0 = if int_aligned {
            (0.5 - ty_base) * inv_sh
        } else {
            -ty_base * inv_sh
        };
        let v0_bits = v0.to_bits();
        let one_bits = 1.0f32.to_bits();
        let zero_bits = 0.0f32.to_bits();
        let ux_bits = inv_sw.to_bits();
        let vy_bits = inv_sh.to_bits();

        let src_premul = if !font_src.premultiplied && font_src.format.has_alpha() {
            1u32 << 24
        } else {
            0
        };
        let src_cfg = (font_src.format as u32)
            | 0x0000_0100
            | ((PatternPad::Color as u32) << 12)
            | ((filter as u32) << 16)
            | src_premul;
        let src_size = (((sh_i as u16) as u32) << 16) | ((sw_i as u16) as u32);
        let ctrl = 1 | ((blend as u32) << 8) | ((ImageMode::Multiply as u32) << 12);

        let tx_base_i = tx_base as i32;
        let cw_i = cw as i32;
        let cw_f = cw as f32;
        let sw_f = sw_i as f32;

        let mut header_emitted = false;
        let mut emitted: u16 = 0;
        let mut run_x0 = i32::MAX;
        let mut run_x1 = i32::MIN;
        let mut run_rx0 = i32::MAX;
        let mut run_rx1 = i32::MIN;

        for (char_idx, ch) in text.chars().enumerate() {
            if ch == ' ' {
                continue;
            }
            let idx_i = char_idx as i32;
            let tx = tx_base + (idx_i as f32) * cw_f;
            let raw_x0 = if int_aligned {
                tx_base_i + idx_i * cw_i
            } else {
                floorf(tx) as i32
            };
            let raw_x1 = if int_aligned {
                raw_x0 + sw_i
            } else {
                ceilf(tx + sw_f) as i32
            };
            let clip_x0 = raw_x0.max(eff_bounds.x);
            let clip_x1 = raw_x1.min(eff_bounds.right());
            let clip_w = clip_x1 - clip_x0;
            if clip_w <= 0 {
                if let Some((ref mut track, dx)) = stereo
                    && dx != 0
                {
                    let nx0 = raw_x0 + dx as i32;
                    let nx1 = raw_x1 + dx as i32;
                    if nx0 < eff_bounds.right() && nx1 > eff_bounds.x {
                        track.invalidate();
                    }
                }
                continue;
            }
            if clip_x0 < run_x0 {
                run_x0 = clip_x0;
            }
            if clip_x1 > run_x1 {
                run_x1 = clip_x1;
            }

            if !header_emitted {
                self.encode_set_target(target, clip)?;
                self.push_state(state::GLOBAL_ALPHA, 0)?;
                self.push_state(state::CTRL, ctrl)?;
                self.push_state(state::COLOR, color_abgr)?;
                self.push_states(state::IMG_DX_U, &[ux_bits, zero_bits, zero_bits])?;
                self.push_state(state::IMG_DELTA_EN, 1)?;
                self.push_states(state::IMG_DY_U, &[zero_bits, vy_bits, zero_bits])?;
                self.push_state(state::SRC_CFG, src_cfg)?;
                self.push_state(state::SRC_BG, 0)?;
                self.push_state(state::SRC_ADDR, font_src.bus_addr)?;
                self.push_state(state::SRC_STRIDE, font_src.stride)?;
                self.push_state(state::SRC_SIZE, src_size)?;
                self.push_state(state::PATH_CFG, 0)?;
                header_emitted = true;
            }

            let (ax, ay, _, _) = font.glyph_rect(ch);
            let sx = (ax as i32 + pad_off) as u16;
            let sy = (ay as i32 + pad_off) as u16;
            let src_origin = ((sy as u32) << 16) | (sx as u32);
            let u0 = if int_aligned {
                (0.5 - tx) * inv_sw
            } else {
                -tx * inv_sw
            };

            let u0_word = self.len + 1;
            self.push_states(state::IMG_BASE_U, &[u0.to_bits(), v0_bits, one_bits])?;
            self.push_state(state::SRC_ORIGIN, src_origin)?;
            let rect_word = self.len + 2;
            self.push_rect_data(clip_x0, clip_y0, clip_w, clip_h)?;
            if !int_aligned {
                self.push_state(state::FLUSH, 0x11)?;
            }

            if let Some((ref mut track, dx)) = stereo {
                if dx != 0 {
                    let nx0 = raw_x0 + dx as i32;
                    let nx1 = raw_x1 + dx as i32;
                    let r_clip_x0 = nx0.max(eff_bounds.x);
                    let r_clip_x1 = nx1.min(eff_bounds.right());
                    if r_clip_x1 > r_clip_x0 {
                        track.push_float_add(u0_word, -(dx as f32) * inv_sw);
                        track.push_packed_x(rect_word, (r_clip_x0 - clip_x0) as i16);
                        track.push_packed_x(
                            rect_word + 1,
                            ((r_clip_x1 - r_clip_x0) - clip_w) as i16,
                        );
                        if r_clip_x0 < run_rx0 {
                            run_rx0 = r_clip_x0;
                        }
                        if r_clip_x1 > run_rx1 {
                            run_rx1 = r_clip_x1;
                        }
                    } else {
                        track.invalidate();
                    }
                } else {
                    if clip_x0 < run_rx0 {
                        run_rx0 = clip_x0;
                    }
                    if clip_x1 > run_rx1 {
                        run_rx1 = clip_x1;
                    }
                }
            }
            emitted = emitted.saturating_add(1);
        }

        if header_emitted {
            if int_aligned {
                self.push_state(state::FLUSH, 0x11)?;
            }
            if let Some((track, _)) = stereo
                && run_x1 > run_x0
            {
                let left_run = Rect::new(run_x0, clip_y0, run_x1 - run_x0, clip_h);
                let right_run = if run_rx1 > run_rx0 {
                    Rect::new(run_rx0, clip_y0, run_rx1 - run_rx0, clip_h)
                } else {
                    Rect::default()
                };
                track.record_tile_rects(left_run, right_run);
            }
        }

        Ok(emitted)
    }

    /// Encode the end-of-submission flush, pipeline stall (`0x07`), and `END` interrupt packet.
    pub fn encode_finish(&mut self) -> Result<(), GpuError> {
        // CTRL(2) + FLUSH(2) + STALL(4) + END(2) = 10 words
        if self.remaining_words() < 10 {
            return Err(GpuError::CmdBufferOverflow);
        }
        self.push_state(state::CTRL, 1)?;
        self.push_state(state::FLUSH, 0x11)?;
        self.push_stall(0x07)?;
        self.push_end()?;
        Ok(())
    }

    /// Encode the exact Stock 4-QWORD recovery flush command buffer
    /// (`[0x3001_0A1B, 0x11, 0x1000_0007, 0, 0x2000_0007, 0, 0, 0]`).
    pub fn encode_recovery_flush(&mut self) -> Result<(), GpuError> {
        self.reset();
        if self.remaining_words() < 8 {
            return Err(GpuError::CmdBufferOverflow);
        }
        self.push_state(state::FLUSH, 0x11)?;
        self.push_stall(0x07)?;
        self.push_end()?;
        Ok(())
    }
}

/// Effective screen-fixed clip rectangle (`target_bounds ∩ clip`).
#[inline]
fn effective_clip_bounds(target_bounds: Rect, clip: Option<Rect>) -> Option<Rect> {
    match clip {
        Some(c) => target_bounds.intersect(c),
        None => Some(target_bounds),
    }
}

/// Transform the 4 corners of `(min_x..max_x, min_y..max_y)` by `matrix`, reject behind-camera
/// projective points (`w <= 1e-4`), and return the unclipped integer bounding box in target space.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
fn transform_bbox_raw(
    min_x: f32,
    min_y: f32,
    max_x: f32,
    max_y: f32,
    matrix: &Matrix3,
) -> Option<Rect> {
    let m = &matrix.m;
    let (bx_min, by_min, bx_max, by_max) = if m[0][0] == 1.0
        && m[0][1] == 0.0
        && m[1][0] == 0.0
        && m[1][1] == 1.0
        && m[2][0] == 0.0
        && m[2][1] == 0.0
        && m[2][2] == 1.0
    {
        // Fast pure-translation path (99% of HUD paths: 4 adds instead of 4-corner projection)
        let tx = m[0][2];
        let ty = m[1][2];
        (min_x + tx, min_y + ty, max_x + tx, max_y + ty)
    } else {
        let corners = [
            (min_x, min_y),
            (max_x, min_y),
            (max_x, max_y),
            (min_x, max_y),
        ];
        let mut bx_min = f32::INFINITY;
        let mut by_min = f32::INFINITY;
        let mut bx_max = f32::NEG_INFINITY;
        let mut by_max = f32::NEG_INFINITY;

        for &(cx, cy) in &corners {
            let w = m[2][0] * cx + m[2][1] * cy + m[2][2];
            if w <= 1e-4 || !w.is_finite() {
                return None;
            }
            let (tx, ty) = matrix.transform_point(cx, cy);
            if !tx.is_finite() || !ty.is_finite() {
                return None;
            }
            if tx < bx_min {
                bx_min = tx;
            }
            if tx > bx_max {
                bx_max = tx;
            }
            if ty < by_min {
                by_min = ty;
            }
            if ty > by_max {
                by_max = ty;
            }
        }
        (bx_min, by_min, bx_max, by_max)
    };

    let x0 = floorf(bx_min) as i32;
    let y0 = floorf(by_min) as i32;
    let x1 = ceilf(bx_max) as i32;
    let y1 = ceilf(by_max) as i32;
    if x1 <= x0 || y1 <= y0 {
        return None;
    }

    Some(Rect::new(x0, y0, x1 - x0, y1 - y0))
}
