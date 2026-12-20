#![cfg_attr(not(test), no_std)]
//! Zero-heap `no_std` TrueType (`glyf`) + CJK Anti-Aliased `A8` Glyph Engine & LRU Atlas
//! for RayNeoOrange OS (Cortex-M55 + Vivante `GC265` GPU + PC desktop simulator).
//!
//! # Architecture
//! - [`source`]: Streaming [`FontData`] byte-source trait (works over `&[u8]` in PSRAM or
//!   paged SPI NAND LittleFS files) and stack-buffered [`CachedReader`].
//! - [`ttf`]: Lightweight [`TtfFont`] metadata (~84 bytes in RAM) supporting `cmap` Format 4
//!   (BMP) & Format 12 (UCS-4), 16/32-bit `loca`, `hmtx`, and Simple + Composite `glyf` outlines.
//! - [`raster`]: Exact analytical area-coverage `A8` scanline [`Rasterizer`] (`0x00..=0xFF`),
//!   handling `10..=48 px` CJK & Latin glyphs cleanly with zero heap allocation.
//! - [`atlas`]: 64-byte-aligned two-tier cell-bucket [`GlyphAtlas`] with 1-pixel transparent
//!   guard bands for `GC265` bilinear sampling, O(1) hash lookup, and Clock-LRU eviction.
//! - [`fallback`]: Built-in `6×10` and `8×16` ASCII fallback bitmaps when no TTF is mounted.
//! - [`layout`]: Zero-allocation UTF-8 [`measure_line`] and CJK-aware [`wrap_text`].

pub mod atlas;
pub mod fallback;
pub mod layout;
pub mod raster;
pub mod source;
pub mod ttf;

pub use atlas::{
    GlyphAtlas, GlyphEntry, LARGE_CELL_SIZE, LARGE_USABLE, SMALL_CELL_SIZE, SMALL_MAX_SIZE_PX,
    SMALL_USABLE,
};
pub use fallback::{FONT_6X10, FONT_8X16, fallback_advance_x, fallback_line_height};
pub use layout::{char_advance, is_cjk_breakable, line_height, measure_line, wrap_text};
pub use raster::{MAX_EDGES, MAX_GLYPH_DIM, RasterMetrics, RasterScratch, Rasterizer, rasterize_glyph};
pub use source::{CachedReader, FontData};
pub use ttf::{GlyphBBox, GlyphHeader, MAX_COMPOSITE_DEPTH, OutlineSink, TtfError, TtfFont};

#[cfg(test)]
mod tests;
