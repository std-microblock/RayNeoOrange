#![cfg_attr(not(test), no_std)]
//! Vivante `GC265` (`orange-gpu`) hardware implementation of [`orange_ui::RenderBackend`].
//!
//! Bridges `orange-ui` declarative 2.5D spatial rendering, `orange-icons` vector glyphs,
//! and `orange-font` streaming TrueType `A8` atlases directly onto [`orange_gpu::Gpu25DRecorder`],
//! with zero heap allocation and full `StereoTrack` zero-CPU Left->Right replay support.
//!
//! # Pre-Baked Overlay Textures (`.bss`-friendly, 64-byte DMA aligned)
//! - [`RadialMaskTex`] (`64 × 64` `L8`, `4,096 B`): smooth `0.20..=1.00` radial dimming halo
//!   for floating IMU cursors and charge rings (`FilterMode::BiLinear` + `BlendMode::Multiply`).
//! - [`EdgeFadeTex`] (`64 × 1` `L8`, `64 B`): 1D black-to-white smoothstep fade ramp for all
//!   4 waveguide viewport borders (`FilterMode::Linear` + `BlendMode::Multiply`, zero
//!   `GPU_GRAD_SLOTS` consumed).
//! - [`GpuMaskTextures`] (`4,160 B`): combined static bundle holding both textures.

pub mod backend;
pub mod icon_sink;
pub mod textures;

pub use backend::Gc265Backend;
pub use icon_sink::{GpuIconSink, ICON_PATH_WORDS};
pub use textures::{
    EDGE_FADE_HEIGHT, EDGE_FADE_WIDTH, EdgeFadeTex, GpuMaskTextures, RADIAL_MASK_BYTES,
    RADIAL_MASK_INNER_FACTOR, RADIAL_MASK_INNER_R, RADIAL_MASK_INNER_VAL, RADIAL_MASK_OUTER_R,
    RADIAL_MASK_SIZE, RadialMaskTex,
};

#[cfg(test)]
mod tests;
