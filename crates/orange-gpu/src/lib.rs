#![cfg_attr(not(test), no_std)]
//! BEST1700 Vivante `GC265` (`GCNanoUltraV`) 2.5D Vector GPU Engine for RayNeoOrange OS.
//!
//! Provides:
//! - Exact `GC265` MMIO & state register definitions ([`regs`])
//! - 3×3 projective transform matrices, 2.5D perspective tilt/homography, and image deltas ([`matrix`])
//! - Hardware `FP32` VLC vector path builder ([`path`])
//! - 64-bit aligned command buffer encoder ([`cmdbuf`])
//! - Optional packed `512 × 120` `A8` ASCII glyph atlas (`font`, `legacy-bitmap-font` feature)
//! - High-speed `L8` -> `Gray4Canvas` packer with 2×2 Bayer dithering ([`pack`])
//! - Hardware DTCM workspace, NVIC 33 interrupt handler, async submit & Stock recovery ([`driver`], `hardware` feature)
//! - High-level 2.5D vector/gradient/blit/text canvas ([`canvas`])

pub mod canvas;
pub mod cmdbuf;
#[cfg(feature = "hardware")]
pub mod driver;
#[cfg(feature = "legacy-bitmap-font")]
pub mod font;
pub mod fpu;
pub mod matrix;
pub mod pack;
pub mod path;
pub mod regs;

/// Active GPU viewport width in pixels (`IV654DSF` panel width).
pub const GPU_VIEWPORT_W: usize = 540;
/// Active GPU viewport height in pixels (default 220-row active window).
pub const GPU_VIEWPORT_H: usize = 220;
/// 64-byte-aligned `L8` render target stride in bytes (`576 >= 540`).
pub const GPU_L8_STRIDE: usize = 576;
/// Total `L8` render target size in bytes (`576 × 220 = 126,720` B).
pub const GPU_L8_BYTES: usize = GPU_L8_STRIDE * GPU_VIEWPORT_H;
/// Hardware tessellation scratch buffer size in bytes for `540 × 220` (`28,672 + 1,024 = 29,696` B).
pub const GPU_TESS_BYTES: usize = 29_696;
/// Primary GPU command buffer capacity in 32-bit words (`12288` words = 48 KiB = 6144 QWORDs).
/// Comfortably accommodates worst-case triple-overlay transitions (3D Nav + Quick Panel + Charge
/// Ring + cross-fade) with >3,000 words of headroom.
pub const GPU_CMD_WORDS: usize = 12288;
/// Number of `256 × 1` `L8` linear gradient ramp slots available per command submission.
pub const GPU_GRAD_SLOTS: usize = 8;

pub use canvas::{Gpu25DRecorder, GpuFrameStats};
#[cfg(feature = "hardware")]
pub use canvas::Gpu25DCanvas;
pub use cmdbuf::{
    A8GlyphQuad, ALL_TILES_MASK, CommandBuffer, StereoPatch, StereoTrack, TessConfig, TileOp,
    compute_dirty_row_span, mark_tile_span,
};
#[cfg(feature = "hardware")]
pub use driver::{
    GPU_DEFAULT_FREQ_MHZ, GpuDevice, GpuInfo, GpuWorkspace, irq_count, last_irq_flags,
    orange_irq_gpu, take_gpu_workspace, to_gpu_bus_addr,
};
#[cfg(feature = "legacy-bitmap-font")]
pub use font::{FONT_ATLAS_BYTES, FONT_ATLAS_HEIGHT, FONT_ATLAS_WIDTH, FontAtlas, GpuFont, TextAlign};
pub use matrix::{ImageDeltas, Matrix3, compute_image_deltas};
pub use pack::{DitherMode, has_helium_mve, mvfr1_raw, pack_l8_to_gray4, pack_l8_to_gray4_tiled};
pub use path::{KAPPA, PathBounds, PathBuf};
pub use regs::{
    BlendMode, FillRule, FilterMode, GpuError, ImageMode, PathFormat, PatternPad, Quality, Rect,
    Rgba8, SourceDesc, SourceFormat, SurfaceDesc, TargetFormat,
};

#[cfg(test)]
mod tests;
