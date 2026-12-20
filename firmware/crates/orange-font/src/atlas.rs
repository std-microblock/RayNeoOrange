//! 64-byte-aligned LRU `A8` glyph texture atlas with 1-pixel transparent guard bands.
//!
//! Designed for Vivante `GC265` (`SourceFormat::A8`, `FilterMode::BiLinear`) on
//! Cortex-M55 DTCM (`512×256` = 128 KiB) or PSRAM (`512×512` = 256 KiB), as well
//! as PC desktop simulation.
//!
//! Layout:
//! - Row `0` and column `0` are permanently `0x00` (outer transparent guard band).
//! - Top band: `48×48` large cells (`47×47` usable interior + 1 px right/bottom guard)
//!   for `23..=48 px` hero/clock glyphs or unusually large small-size glyphs.
//! - Bottom band: `24×24` small cells (`23×23` usable interior + 1 px right/bottom guard)
//!   for `<= 22 px` body/nav/lyric glyphs.
//! - Every cached glyph is surrounded on all 4 sides by at least 1 pixel of `0x00`,
//!   preventing bilinear texture bleed during subpixel or 2.5D tilted GPU blits.
//! - O(1) open-addressing hash lookup by `(ch, size_px, font_id)` with backward-shift
//!   deletion (zero tombstones) and per-bucket O(1) amortized Clock (Second-Chance) LRU.

use core::cell::Cell;

use libm::{ceilf, floorf};

use crate::fallback::{fallback_advance_x, rasterize_fallback};
use crate::layout::line_height;
use crate::raster::{RasterScratch, rasterize_glyph_with_header};
use crate::source::FontData;
use crate::ttf::{GlyphHeader, TtfFont};

/// Cell pitch in pixels for the small glyph bucket (`23×23` usable + 1 px guard band).
pub const SMALL_CELL_SIZE: usize = 24;
/// Usable glyph interior dimension inside a small cell (`SMALL_CELL_SIZE - 1`).
pub const SMALL_USABLE: usize = SMALL_CELL_SIZE - 1;
/// Maximum `size_px` routed by default to the small bucket.
pub const SMALL_MAX_SIZE_PX: u8 = 22;

/// Cell pitch in pixels for the large glyph bucket (`47×47` usable + 1 px guard band).
pub const LARGE_CELL_SIZE: usize = 48;
/// Usable glyph interior dimension inside a large cell (`LARGE_CELL_SIZE - 1`).
pub const LARGE_USABLE: usize = LARGE_CELL_SIZE - 1;

const SLOT_OCCUPIED: u8 = 0x01;
const SLOT_REFERENCED: u8 = 0x02;

/// Internal `font_id` reserved for built-in fallback rendering when no TTF is mounted.
const FALLBACK_FONT_ID: u8 = 7;

/// Direct-mapped size-independent horizontal advance cache entries (`512 × 8 B = 4 KiB`).
///
/// Caches `(font_id, char) -> (ttf_hit, advance_units)` so `measure_text` and whitespace layout
/// never re-read `cmap`/`hmtx` from SPI NAND on subsequent frames at any font size.
const ADV_CACHE_SLOTS: usize = 512;
const ADV_CACHE_MASK: usize = ADV_CACHE_SLOTS - 1;
const ADV_SLOT_VALID: u64 = 1 << 48;
const ADV_SLOT_TTF_HIT: u64 = 1 << 49;

/// Placement and typographic metrics for a single cached glyph inside [`GlyphAtlas`].
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct GlyphEntry {
    /// Left X coordinate of the glyph's tight bitmap inside the atlas (`>= 1` when `w > 0`).
    pub atlas_x: u16,
    /// Top Y coordinate of the glyph's tight bitmap inside the atlas (`>= 1` when `h > 0`).
    pub atlas_y: u16,
    /// Tight bitmap width in pixels (`0` for whitespace/empty glyphs).
    pub w: u8,
    /// Tight bitmap height in pixels (`0` for whitespace/empty glyphs).
    pub h: u8,
    /// Horizontal offset from pen X to bitmap left edge in pixels.
    pub bearing_x: i8,
    /// Vertical offset from baseline UP to bitmap top edge (`draw_y = baseline_y - bearing_y`).
    pub bearing_y: i8,
    /// Horizontal pen advance in pixels.
    pub advance_x: f32,
}

#[derive(Debug, Clone, Copy)]
struct CacheSlot {
    key: u32,
    entry: GlyphEntry,
    last_frame: u32,
    flags: u8,
}

impl CacheSlot {
    const EMPTY: Self = Self {
        key: 0,
        entry: GlyphEntry {
            atlas_x: 0,
            atlas_y: 0,
            w: 0,
            h: 0,
            bearing_x: 0,
            bearing_y: 0,
            advance_x: 0.0,
        },
        last_frame: 0,
        flags: 0,
    };
}

/// Compile-time geometry of the two-tier cell-bucket atlas layout.
#[derive(Debug, Clone, Copy)]
struct AtlasLayout {
    large_cols: usize,
    small_cols: usize,
    small_base_y: usize,
    small_cap: usize,
    large_cap: usize,
}

const fn min_usize(a: usize, b: usize) -> usize {
    if a < b { a } else { b }
}

impl AtlasLayout {
    const fn compute(w: usize, h: usize, slots: usize) -> Self {
        let avail_w = w.saturating_sub(1);
        let avail_h = h.saturating_sub(1);

        let large_cols = avail_w / LARGE_CELL_SIZE;
        let small_cols = avail_w / SMALL_CELL_SIZE;

        // Allocate ~1/3 of atlas height to 48×48 hero cells when tall enough to keep small rows too.
        let large_rows = if large_cols > 0 && avail_h >= LARGE_CELL_SIZE + SMALL_CELL_SIZE {
            let target = (avail_h / 3 + 16) / LARGE_CELL_SIZE;
            let max_large = (avail_h - SMALL_CELL_SIZE) / LARGE_CELL_SIZE;
            let r = if target == 0 { 1 } else { target };
            min_usize(r, max_large)
        } else if large_cols > 0 && small_cols == 0 && avail_h >= LARGE_CELL_SIZE {
            avail_h / LARGE_CELL_SIZE
        } else {
            0
        };

        let small_base_y = 1 + large_rows * LARGE_CELL_SIZE;
        let rem_h = h.saturating_sub(small_base_y);
        let small_rows = if small_cols > 0 {
            rem_h / SMALL_CELL_SIZE
        } else {
            0
        };

        let phys_small = small_rows * small_cols;
        let phys_large = large_rows * large_cols;
        let total_phys = phys_small + phys_large;

        let (small_cap, large_cap) = if total_phys <= slots {
            (phys_small, phys_large)
        } else if phys_large > 0 && phys_small > 0 && slots >= 2 {
            let mut lc = (slots * phys_large) / total_phys;
            if lc == 0 {
                lc = 1;
            }
            lc = min_usize(lc, phys_large);
            if lc >= slots {
                lc = slots - 1;
            }
            let sc = min_usize(slots - lc, phys_small);
            (sc, lc)
        } else if phys_small > 0 {
            (min_usize(slots, phys_small), 0)
        } else {
            (0, min_usize(slots, phys_large))
        };

        Self {
            large_cols,
            small_cols,
            small_base_y,
            small_cap,
            large_cap,
        }
    }
}

/// 64-byte-aligned static `A8` glyph atlas with two-tier cell buckets and Clock-LRU eviction.
///
/// Recommended configurations:
/// - DTCM compact: `GlyphAtlas<512, 256, 256>` (`128 KiB` pixels, `126` small + `20` large cells)
/// - PSRAM spacious: `GlyphAtlas<512, 512, 512>` (`256 KiB` pixels, `315` small + `30` large cells)
///
/// The pixel buffer (`[[u8; W]; H]`, contiguous `W * H` bytes) is the first struct field under
/// `#[repr(C, align(64))]`, ensuring 64-byte DMA alignment for Vivante `GC265` and Cortex-M55
/// D-cache line maintenance on stable Rust with zero `unsafe`.
#[repr(C, align(64))]
pub struct GlyphAtlas<const W: usize, const H: usize, const SLOTS: usize> {
    pixels: [[u8; W]; H],
    slots: [CacheSlot; SLOTS],
    /// Open-addressing hash table: `0` = empty, `idx + 1` = slot index in `self.slots`.
    hash_table: [u16; SLOTS],
    /// Direct-mapped size-independent `(font_id, char) -> advance_units` cache (`4 KiB`).
    adv_cache: [Cell<u64>; ADV_CACHE_SLOTS],
    small_hand: usize,
    large_hand: usize,
    dirty_generation: u32,
    hits: u32,
    misses: u32,
    evictions: u32,
    /// Current deferred-frame generation (`0` = unpinned immediate-mode default until first
    /// [`Self::begin_frame`]; `>= 1` pins every slot touched in the active frame against eviction).
    frame_gen: u32,
    /// Per-frame cold glyph rasterization cap (`0` = unlimited).
    max_misses_per_frame: u16,
    /// Number of cold glyph rasterizations performed in the current frame.
    frame_misses: u16,
    /// `true` if any non-empty glyph in the current frame was deferred due to budget or pinning.
    frame_deferred: bool,
    scratch: RasterScratch,
}

impl<const W: usize, const H: usize, const SLOTS: usize> Default for GlyphAtlas<W, H, SLOTS> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const W: usize, const H: usize, const SLOTS: usize> GlyphAtlas<W, H, SLOTS> {
    const LAYOUT: AtlasLayout = AtlasLayout::compute(W, H, SLOTS);

    /// Create an empty, zeroed `GlyphAtlas` (const-constructible for `.bss` static placement).
    pub const fn new() -> Self {
        Self {
            pixels: [[0u8; W]; H],
            slots: [CacheSlot::EMPTY; SLOTS],
            hash_table: [0u16; SLOTS],
            adv_cache: [const { Cell::new(0u64) }; ADV_CACHE_SLOTS],
            small_hand: 0,
            large_hand: 0,
            dirty_generation: 0,
            hits: 0,
            misses: 0,
            evictions: 0,
            frame_gen: 0,
            max_misses_per_frame: 0,
            frame_misses: 0,
            frame_deferred: false,
            scratch: RasterScratch::new(),
        }
    }

    /// Raw `A8` pixel buffer (`0x00` transparent .. `0xFF` peak luminance), 64-byte aligned.
    #[inline]
    pub fn pixels(&self) -> &[u8] {
        self.pixels.as_flattened()
    }

    /// Atlas texture width in pixels.
    #[inline]
    pub const fn width(&self) -> usize {
        W
    }

    /// Atlas texture height in pixels.
    #[inline]
    pub const fn height(&self) -> usize {
        H
    }

    /// Atlas row stride in bytes (equal to [`Self::width`]).
    #[inline]
    pub const fn stride(&self) -> usize {
        W
    }

    /// Number of active `24×24` small glyph cells.
    #[inline]
    pub const fn small_capacity(&self) -> usize {
        Self::LAYOUT.small_cap
    }

    /// Number of active `48×48` large glyph cells.
    #[inline]
    pub const fn large_capacity(&self) -> usize {
        Self::LAYOUT.large_cap
    }

    /// Total number of active cached glyph cells (`small + large`).
    #[inline]
    pub const fn capacity(&self) -> usize {
        Self::LAYOUT.small_cap + Self::LAYOUT.large_cap
    }

    /// Monotonically increasing counter incremented whenever `pixels` is modified.
    ///
    /// GPU callers can compare this against their last uploaded generation to decide
    /// whether to clean Cortex-M55 D-cache lines or re-upload the atlas texture.
    #[inline]
    pub const fn dirty_generation(&self) -> u32 {
        self.dirty_generation
    }

    /// Total cache hits since creation or last [`Self::clear`].
    #[inline]
    pub const fn cache_hits(&self) -> u32 {
        self.hits
    }

    /// Total cache misses (rasterizations) since creation or last [`Self::clear`].
    #[inline]
    pub const fn cache_misses(&self) -> u32 {
        self.misses
    }

    /// Total LRU evictions performed since creation or last [`Self::clear`].
    #[inline]
    pub const fn evictions(&self) -> u32 {
        self.evictions
    }

    /// Advance the frame generation for deferred GPU frame-pinning and reset per-frame miss
    /// budgeting and deferral state.
    ///
    /// Once invoked, every atlas cell hit or populated during this frame is pinned
    /// (`last_frame == frame_gen`) and cannot be evicted until the next [`Self::begin_frame`],
    /// guaranteeing that deferred GPU command buffers never sample overwritten glyph bitmaps.
    pub fn begin_frame(&mut self) {
        let next = self.frame_gen.wrapping_add(1);
        if next == 0 {
            for slot in &mut self.slots {
                slot.last_frame = 0;
            }
            self.frame_gen = 1;
        } else {
            self.frame_gen = next;
        }
        self.frame_misses = 0;
        self.frame_deferred = false;
    }

    /// Cap the maximum number of cold glyph rasterizations performed in a single frame
    /// (`0` = unlimited, the default for host tests and desktop simulation).
    #[inline]
    pub fn set_max_misses_per_frame(&mut self, max: u16) {
        self.max_misses_per_frame = max;
    }

    /// Returns `true` if any non-empty glyph lookup in the current frame was deferred due to
    /// either the per-frame cold-miss budget or all cells in its bucket being frame-pinned.
    #[inline]
    pub const fn has_deferred_misses(&self) -> bool {
        self.frame_deferred
    }

    /// Evict all cached glyphs, zero the pixel buffer, and bump `dirty_generation`.
    pub fn clear(&mut self) {
        self.pixels.as_flattened_mut().fill(0);
        self.slots.fill(CacheSlot::EMPTY);
        self.hash_table.fill(0);
        for slot in &self.adv_cache {
            slot.set(0);
        }
        self.small_hand = 0;
        self.large_hand = 0;
        self.hits = 0;
        self.misses = 0;
        self.evictions = 0;
        if self.frame_gen != 0 {
            self.frame_gen = 1;
        }
        self.frame_misses = 0;
        self.frame_deferred = false;
        self.dirty_generation = self.dirty_generation.wrapping_add(1);
    }

    /// Compute the horizontal advance of `ch` at `size_px`, consulting the size-independent
    /// `(font_id, ch) -> advance_units` cache before reading `cmap`/`hmtx` from `data`.
    #[inline]
    pub fn char_advance_font<D: FontData + ?Sized>(
        &self,
        font_id: u8,
        font: Option<&TtfFont>,
        data: Option<&D>,
        ch: char,
        size_px: u8,
    ) -> f32 {
        if ch == '\r' || ch == '\n' {
            return 0.0;
        }
        let size_px = size_px.max(1);
        let (Some(f), Some(d)) = (font, data) else {
            return fallback_advance_x(ch, size_px);
        };
        let eff_id = font_id % FALLBACK_FONT_ID;
        let adv_key = pack_adv_key(ch, eff_id);
        let idx = hash_u32(adv_key) & ADV_CACHE_MASK;
        let raw = self.adv_cache[idx].get();
        if (raw & ADV_SLOT_VALID) != 0 && (raw as u32) == adv_key {
            if (raw & ADV_SLOT_TTF_HIT) != 0 {
                let adv_units = ((raw >> 32) & 0xFFFF) as u16;
                return adv_units as f32 * f.scale_for_px(size_px as f32);
            }
            return fallback_advance_x(ch, size_px);
        }

        if let Some(gid) = f.glyph_id(d, ch) {
            let (adv_units, _) = f.hmetrics(d, gid);
            let packed = (adv_key as u64)
                | ((adv_units as u64) << 32)
                | ADV_SLOT_VALID
                | ADV_SLOT_TTF_HIT;
            self.adv_cache[idx].set(packed);
            adv_units as f32 * f.scale_for_px(size_px as f32)
        } else {
            let packed = (adv_key as u64) | ADV_SLOT_VALID;
            self.adv_cache[idx].set(packed);
            fallback_advance_x(ch, size_px)
        }
    }

    /// Measure a single line of UTF-8 text using the atlas's cached glyph advance table,
    /// returning `(width_px, line_height_px)` with zero repeated `cmap`/`hmtx` I/O on hits.
    #[inline]
    pub fn measure_line_font<D: FontData + ?Sized>(
        &self,
        font_id: u8,
        font: Option<&TtfFont>,
        data: Option<&D>,
        text: &str,
        size_px: u8,
    ) -> (f32, f32) {
        let mut width = 0.0f32;
        for ch in text.chars() {
            width += self.char_advance_font(font_id, font, data, ch, size_px);
        }
        (width, line_height(font, size_px))
    }

    /// Look up `(ch, size_px)` in the atlas, or rasterize and cache it on demand.
    ///
    /// - If `font` and `data` are `Some`, uses TrueType outlines (falling back cleanly to
    ///   built-in `6×10` / `8×16` ASCII or a hollow replacement box for unmapped codepoints).
    /// - If `font` or `data` is `None`, renders using the built-in ASCII fallback bitmaps
    ///   under a separate cache tag so mounting a TTF later automatically upgrades glyphs.
    #[inline]
    pub fn get_or_rasterize<D: FontData + ?Sized>(
        &mut self,
        font: Option<&TtfFont>,
        data: Option<&D>,
        ch: char,
        size_px: u8,
    ) -> GlyphEntry {
        self.get_or_rasterize_font(0, font, data, ch, size_px)
    }

    /// Multi-font variant of [`Self::get_or_rasterize`] allowing up to 7 distinct TTF
    /// faces (`font_id` in `0..=6`) to share one [`GlyphAtlas`] without key collisions.
    pub fn get_or_rasterize_font<D: FontData + ?Sized>(
        &mut self,
        font_id: u8,
        font: Option<&TtfFont>,
        data: Option<&D>,
        ch: char,
        size_px: u8,
    ) -> GlyphEntry {
        let size_px = size_px.max(1);
        let effective_font_id = if font.is_some() && data.is_some() {
            font_id % FALLBACK_FONT_ID
        } else {
            FALLBACK_FONT_ID
        };
        let key = pack_key(ch, size_px, effective_font_id);

        if let Some(slot_idx) = self.hash_find(key) {
            self.slots[slot_idx].flags |= SLOT_REFERENCED;
            self.slots[slot_idx].last_frame = self.frame_gen;
            self.hits = self.hits.wrapping_add(1);
            return self.slots[slot_idx].entry;
        }

        // Fast-path whitespace / control chars without consuming cold-miss budget or reading `glyf`.
        if ch == ' ' || ch == '\u{00A0}' || ch == '\u{3000}' || (ch as u32) < 0x20 {
            let advance_x = self.char_advance_font(font_id, font, data, ch, size_px);
            return GlyphEntry {
                advance_x,
                ..Default::default()
            };
        }

        // Enforce per-frame cold-miss budget BEFORE reading `cmap`/`hmtx`/`glyf` or touching
        // atlas cells: use `adv_cache` if warm, otherwise an O(1) zero-I/O advance estimate so
        // deferred glyphs on a cold CJK page never trigger hundreds of SPI NAND reads on frame 1.
        if self.max_misses_per_frame > 0 && self.frame_misses >= self.max_misses_per_frame {
            self.frame_deferred = true;
            let advance_x = self.cached_or_estimated_advance(effective_font_id, font, ch, size_px);
            return GlyphEntry {
                advance_x,
                ..Default::default()
            };
        }

        // Check if this glyph is empty (zero-area outline) before consuming a cell,
        // resolving `hmtx`, `loca`, and the 10-byte `glyf` header only once per cache miss.
        let ttf_gid = match (font, data) {
            (Some(f), Some(d)) => f.glyph_id(d, ch),
            _ => None,
        };

        let mut resolved_ttf: Option<(GlyphHeader, f32, f32)> = None;
        let (use_large, empty_advance) = if let (Some(f), Some(d), Some(gid)) = (font, data, ttf_gid)
        {
            let scale = f.scale_for_px(size_px as f32);
            let (adv_units, _) = f.hmetrics(d, gid);
            let adv_key = pack_adv_key(ch, effective_font_id);
            self.adv_cache[hash_u32(adv_key) & ADV_CACHE_MASK].set(
                (adv_key as u64) | ((adv_units as u64) << 32) | ADV_SLOT_VALID | ADV_SLOT_TTF_HIT,
            );
            let advance_x = adv_units as f32 * scale;

            match f.glyph_header(d, gid) {
                None => (false, Some(advance_x)),
                Some(hdr)
                    if hdr.num_contours == 0
                        || hdr.bbox.x_min >= hdr.bbox.x_max
                        || hdr.bbox.y_min >= hdr.bbox.y_max =>
                {
                    (false, Some(advance_x))
                }
                Some(hdr) => {
                    let bbox = hdr.bbox;
                    let est_w = (ceilf(bbox.x_max as f32 * scale)
                        - floorf(bbox.x_min as f32 * scale))
                    .max(0.0) as usize;
                    let est_h = (ceilf(bbox.y_max as f32 * scale)
                        - floorf(bbox.y_min as f32 * scale))
                    .max(0.0) as usize;
                    if est_w == 0 || est_h == 0 {
                        (false, Some(advance_x))
                    } else {
                        resolved_ttf = Some((hdr, advance_x, scale));
                        let large = size_px > SMALL_MAX_SIZE_PX
                            || est_w > SMALL_USABLE
                            || est_h > SMALL_USABLE;
                        (large, None)
                    }
                }
            }
        } else {
            (size_px > SMALL_MAX_SIZE_PX, None)
        };

        if let Some(advance_x) = empty_advance {
            return GlyphEntry {
                atlas_x: 0,
                atlas_y: 0,
                w: 0,
                h: 0,
                bearing_x: 0,
                bearing_y: 0,
                advance_x,
            };
        }

        let Some((slot_idx, cell_x, cell_y, usable)) = self.allocate_cell(use_large) else {
            // Either degenerate 0-capacity atlas or every cell in this bucket is frame-pinned;
            // return accurate advance with empty bitmap so in-flight GPU commands stay uncorrupted.
            let advance_x = match resolved_ttf {
                Some((_, adv, _)) => adv,
                None => fallback_advance_x(ch, size_px),
            };
            return GlyphEntry {
                advance_x,
                ..Default::default()
            };
        };

        self.misses = self.misses.wrapping_add(1);

        // Zero the cell's usable interior (the 1 px guard ring around it is never touched).
        self.clear_cell(cell_x, cell_y, usable);

        let origin_off = cell_y * W + cell_x;
        let flat = self.pixels.as_flattened_mut();
        let metrics = if let (Some(f), Some(d), Some((hdr, advance_x, scale))) =
            (font, data, resolved_ttf)
        {
            rasterize_glyph_with_header(
                f,
                d,
                hdr,
                advance_x,
                scale,
                usable,
                usable,
                &mut self.scratch,
                &mut flat[origin_off..],
                W,
            )
        } else {
            rasterize_fallback(
                ch,
                size_px,
                usable,
                usable,
                &mut flat[origin_off..],
                W,
            )
        };

        let entry = GlyphEntry {
            atlas_x: cell_x as u16,
            atlas_y: cell_y as u16,
            w: metrics.width,
            h: metrics.height,
            bearing_x: metrics.bearing_x,
            bearing_y: metrics.bearing_y,
            advance_x: metrics.advance_x,
        };

        self.slots[slot_idx] = CacheSlot {
            key,
            entry,
            last_frame: self.frame_gen,
            flags: SLOT_OCCUPIED | SLOT_REFERENCED,
        };
        self.hash_insert(key, slot_idx);
        self.frame_misses = self.frame_misses.saturating_add(1);
        self.dirty_generation = self.dirty_generation.wrapping_add(1);

        entry
    }

    /// Zero-I/O advance lookup for deferred glyphs: returns the exact cached advance from
    /// `adv_cache` if present, or an O(1) fullwidth/ASCII estimate without touching `FontData`.
    #[inline]
    fn cached_or_estimated_advance(
        &self,
        effective_font_id: u8,
        font: Option<&TtfFont>,
        ch: char,
        size_px: u8,
    ) -> f32 {
        if let Some(f) = font
            && effective_font_id < FALLBACK_FONT_ID
        {
            let adv_key = pack_adv_key(ch, effective_font_id);
            let idx = hash_u32(adv_key) & ADV_CACHE_MASK;
            let raw = self.adv_cache[idx].get();
            if (raw & ADV_SLOT_VALID) != 0 && (raw as u32) == adv_key {
                if (raw & ADV_SLOT_TTF_HIT) != 0 {
                    let adv_units = ((raw >> 32) & 0xFFFF) as u16;
                    return adv_units as f32 * f.scale_for_px(size_px as f32);
                }
                return fallback_advance_x(ch, size_px);
            }
        }
        let cp = ch as u32;
        if cp >= 0x2E80 {
            size_px as f32
        } else {
            fallback_advance_x(ch, size_px)
        }
    }

    /// Clear the `usable × usable` interior of a cell to `0x00`.
    fn clear_cell(&mut self, cell_x: usize, cell_y: usize, usable: usize) {
        for y in 0..usable {
            self.pixels[cell_y + y][cell_x..cell_x + usable].fill(0);
        }
    }

    /// Select a free or Clock-LRU evicted slot in the requested bucket.
    ///
    /// Never evicts a slot pinned to the current frame (`frame_gen != 0 && last_frame == frame_gen`).
    /// Returns `(slot_idx, atlas_x, atlas_y, usable_dim)`, or `None` if all slots are pinned.
    fn allocate_cell(&mut self, want_large: bool) -> Option<(usize, usize, usize, usize)> {
        let lay = Self::LAYOUT;
        let use_large = if want_large {
            lay.large_cap > 0
        } else {
            lay.small_cap == 0 && lay.large_cap > 0
        };

        if use_large {
            let cap = lay.large_cap;
            if cap == 0 {
                return None;
            }
            let base = lay.small_cap;
            let local_idx = self.clock_select(base, cap, true)?;
            let slot_idx = base + local_idx;
            let col = local_idx % lay.large_cols;
            let row = local_idx / lay.large_cols;
            let cell_x = 1 + col * LARGE_CELL_SIZE;
            let cell_y = 1 + row * LARGE_CELL_SIZE;
            Some((slot_idx, cell_x, cell_y, LARGE_USABLE))
        } else {
            let cap = lay.small_cap;
            if cap == 0 {
                return None;
            }
            let local_idx = self.clock_select(0, cap, false)?;
            let slot_idx = local_idx;
            let col = local_idx % lay.small_cols;
            let row = local_idx / lay.small_cols;
            let cell_x = 1 + col * SMALL_CELL_SIZE;
            let cell_y = lay.small_base_y + row * SMALL_CELL_SIZE;
            Some((slot_idx, cell_x, cell_y, SMALL_USABLE))
        }
    }

    /// O(1) amortized frame-pinned Clock (Second-Chance) LRU victim selector within
    /// `[base..base + cap)`.
    ///
    /// Returns `None` (setting `self.frame_deferred = true`) if every slot in the bucket is
    /// pinned to the active `frame_gen`, preventing intra-frame GPU texture corruption.
    fn clock_select(&mut self, base: usize, cap: usize, is_large: bool) -> Option<usize> {
        let mut hand = if is_large {
            self.large_hand
        } else {
            self.small_hand
        };
        if hand >= cap {
            hand = 0;
        }
        let pin_gen = self.frame_gen;

        // Up to 2 passes across unpinned slots: pass 0 takes empty/unreferenced victims and clears
        // `SLOT_REFERENCED` on unpinned slots; pass 1 picks the first unpinned victim.
        for pass in 0..2 {
            let mut saw_unpinned = false;
            for _ in 0..cap {
                let idx = base + hand;
                let flags = self.slots[idx].flags;
                if (flags & SLOT_OCCUPIED) == 0 {
                    let chosen = hand;
                    let next_hand = if hand + 1 == cap { 0 } else { hand + 1 };
                    if is_large {
                        self.large_hand = next_hand;
                    } else {
                        self.small_hand = next_hand;
                    }
                    return Some(chosen);
                }
                if pin_gen != 0 && self.slots[idx].last_frame == pin_gen {
                    hand = if hand + 1 == cap { 0 } else { hand + 1 };
                    continue;
                }
                saw_unpinned = true;
                if (flags & SLOT_REFERENCED) != 0 {
                    self.slots[idx].flags &= !SLOT_REFERENCED;
                    hand = if hand + 1 == cap { 0 } else { hand + 1 };
                } else {
                    // Evict this unpinned slot.
                    let chosen = hand;
                    let old_key = self.slots[idx].key;
                    self.hash_remove(old_key);
                    self.slots[idx].flags = 0;
                    self.slots[idx].last_frame = 0;
                    self.evictions = self.evictions.wrapping_add(1);
                    let next_hand = if hand + 1 == cap { 0 } else { hand + 1 };
                    if is_large {
                        self.large_hand = next_hand;
                    } else {
                        self.small_hand = next_hand;
                    }
                    return Some(chosen);
                }
            }
            if pass == 0 && !saw_unpinned {
                break;
            }
        }

        self.frame_deferred = true;
        None
    }

    #[inline]
    fn hash_find(&self, key: u32) -> Option<usize> {
        if SLOTS == 0 {
            return None;
        }
        let mut pos = hash_u32(key) % SLOTS;
        for _ in 0..SLOTS {
            let raw = self.hash_table[pos];
            if raw == 0 {
                return None;
            }
            let slot_idx = (raw - 1) as usize;
            if self.slots[slot_idx].key == key && (self.slots[slot_idx].flags & SLOT_OCCUPIED) != 0
            {
                return Some(slot_idx);
            }
            pos += 1;
            if pos == SLOTS {
                pos = 0;
            }
        }
        None
    }

    #[inline]
    fn hash_insert(&mut self, key: u32, slot_idx: usize) {
        if SLOTS == 0 || slot_idx >= u16::MAX as usize {
            return;
        }
        let mut pos = hash_u32(key) % SLOTS;
        for _ in 0..SLOTS {
            if self.hash_table[pos] == 0 {
                self.hash_table[pos] = (slot_idx + 1) as u16;
                return;
            }
            pos += 1;
            if pos == SLOTS {
                pos = 0;
            }
        }
    }

    /// Open-addressing removal using cyclic backward-shift deletion (zero tombstones).
    fn hash_remove(&mut self, key: u32) {
        if SLOTS == 0 {
            return;
        }
        let mut pos = hash_u32(key) % SLOTS;
        for _ in 0..SLOTS {
            let raw = self.hash_table[pos];
            if raw == 0 {
                return;
            }
            let slot_idx = (raw - 1) as usize;
            if self.slots[slot_idx].key == key {
                let mut hole = pos;
                let mut cur = if pos + 1 == SLOTS { 0 } else { pos + 1 };
                while cur != pos {
                    let next_raw = self.hash_table[cur];
                    if next_raw == 0 {
                        break;
                    }
                    let next_slot = (next_raw - 1) as usize;
                    let home = hash_u32(self.slots[next_slot].key) % SLOTS;
                    let dist_hole = (hole + SLOTS - home) % SLOTS;
                    let dist_cur = (cur + SLOTS - home) % SLOTS;
                    if dist_hole < dist_cur {
                        self.hash_table[hole] = next_raw;
                        hole = cur;
                    }
                    cur = if cur + 1 == SLOTS { 0 } else { cur + 1 };
                }
                self.hash_table[hole] = 0;
                return;
            }
            pos += 1;
            if pos == SLOTS {
                pos = 0;
            }
        }
    }
}

/// Losslessly pack `(ch: 21 bits, size_px: 8 bits, font_id: 3 bits)` into a single `u32`.
#[inline]
const fn pack_key(ch: char, size_px: u8, font_id: u8) -> u32 {
    (((font_id & 0x07) as u32) << 29) | ((size_px as u32) << 21) | ((ch as u32) & 0x1F_FFFF)
}

/// Losslessly pack size-independent `(ch: 21 bits, font_id: 3 bits)` into a `u32`.
#[inline]
const fn pack_adv_key(ch: char, font_id: u8) -> u32 {
    (((font_id & 0x07) as u32) << 21) | ((ch as u32) & 0x1F_FFFF)
}

#[inline]
const fn hash_u32(mut x: u32) -> usize {
    x ^= x >> 16;
    x = x.wrapping_mul(0x7FEB_352D);
    x ^= x >> 15;
    x = x.wrapping_mul(0x846C_A68B);
    x ^= x >> 16;
    x as usize
}
