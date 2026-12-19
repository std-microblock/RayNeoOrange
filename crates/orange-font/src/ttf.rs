//! Streaming, zero-heap TrueType (`glyf`) SFNT parser.
//!
//! Parses the SFNT directory and core tables (`head`, `hhea`, `maxp`, `hmtx`,
//! `cmap`, `loca`, `glyf`) into a lightweight [`TtfFont`] (~84 bytes in RAM).
//! All subsequent glyph lookups, horizontal metrics, and outline decodings
//! stream directly through [`FontData`] via [`CachedReader`].

use crate::source::{CachedReader, FontData};

/// Maximum recursion depth when decoding nested TrueType composite glyphs.
pub const MAX_COMPOSITE_DEPTH: u8 = 8;

// Simple glyph point flag bits.
const FLAG_ON_CURVE: u8 = 0x01;
const FLAG_X_SHORT: u8 = 0x02;
const FLAG_Y_SHORT: u8 = 0x04;
const FLAG_REPEAT: u8 = 0x08;
const FLAG_X_SAME_OR_POS: u8 = 0x10;
const FLAG_Y_SAME_OR_POS: u8 = 0x20;

// Composite glyph component flag bits.
const COMP_ARG_1_AND_2_ARE_WORDS: u16 = 0x0001;
const COMP_ARGS_ARE_XY_VALUES: u16 = 0x0002;
const COMP_WE_HAVE_A_SCALE: u16 = 0x0008;
const COMP_MORE_COMPONENTS: u16 = 0x0020;
const COMP_WE_HAVE_AN_X_AND_Y_SCALE: u16 = 0x0040;
const COMP_WE_HAVE_A_TWO_BY_TWO: u16 = 0x0080;
const COMP_SCALED_COMPONENT_OFFSET: u16 = 0x0800;
const COMP_UNSCALED_COMPONENT_OFFSET: u16 = 0x1000;

/// Errors returned while parsing a TrueType SFNT header or required tables.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TtfError {
    /// SFNT signature is not TrueType (`0x00010000` or `'true'`).
    InvalidSfnt,
    /// A required TrueType table (`head`, `hhea`, `maxp`, `hmtx`, `cmap`, `loca`, `glyf`) is missing.
    MissingTable,
    /// A table header or field contains invalid or out-of-range values.
    InvalidTable,
    /// No supported Unicode `cmap` subtable (Format 4 or Format 12) was found.
    UnsupportedCmap,
    /// The input data ended unexpectedly.
    Truncated,
}

/// Byte slice range `(offset, length)` of an SFNT table inside the font file.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
struct TableRange {
    offset: u32,
    length: u32,
}

impl TableRange {
    #[inline]
    const fn is_present(self) -> bool {
        self.length > 0
    }
}

/// Font-unit bounding box of a glyph (`Y`-up TrueType coordinates).
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct GlyphBBox {
    pub x_min: i16,
    pub y_min: i16,
    pub x_max: i16,
    pub y_max: i16,
}

/// Decoded `glyf` table record header for a single glyph ID.
///
/// Allows callers (such as [`crate::GlyphAtlas`] and [`crate::rasterize_glyph`]) to resolve
/// `loca` and the 10-byte `glyf` header once and pass it straight into outline decoding,
/// avoiding redundant `loca`/`glyf` flash reads on streaming SPI NAND sources.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GlyphHeader {
    /// Contour count (`> 0` simple glyph, `< 0` composite glyph, `0` empty).
    pub num_contours: i16,
    /// Font-unit bounding box (`Y`-up).
    pub bbox: GlyphBBox,
    abs_start: usize,
    abs_end: usize,
}

/// Streaming outline receiver invoked by [`TtfFont::glyph_outline`].
///
/// Coordinates are delivered in TrueType font units (`Y`-up, origin on baseline).
pub trait OutlineSink {
    /// Start a new contour at `(x, y)`.
    fn move_to(&mut self, x: f32, y: f32);
    /// Straight line segment from current point to `(x, y)`.
    fn line_to(&mut self, x: f32, y: f32);
    /// Quadratic Bézier curve with off-curve control point `(cx, cy)` and endpoint `(x, y)`.
    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32);
    /// Close the current contour back to its start point.
    fn close(&mut self);
}

/// 2D affine transform in TrueType font units (`x' = a*x + c*y + tx`, `y' = b*x + d*y + ty`).
#[derive(Debug, Clone, Copy)]
struct Affine {
    a: f32,
    b: f32,
    c: f32,
    d: f32,
    tx: f32,
    ty: f32,
}

impl Affine {
    const IDENTITY: Self = Self {
        a: 1.0,
        b: 0.0,
        c: 0.0,
        d: 1.0,
        tx: 0.0,
        ty: 0.0,
    };

    #[inline]
    fn apply(self, x: f32, y: f32) -> (f32, f32) {
        (
            self.a * x + self.c * y + self.tx,
            self.b * x + self.d * y + self.ty,
        )
    }

    /// Compose `self(inner(p))`.
    #[inline]
    fn compose(self, inner: Self) -> Self {
        Self {
            a: self.a * inner.a + self.c * inner.b,
            b: self.b * inner.a + self.d * inner.b,
            c: self.a * inner.c + self.c * inner.d,
            d: self.b * inner.c + self.d * inner.d,
            tx: self.a * inner.tx + self.c * inner.ty + self.tx,
            ty: self.b * inner.tx + self.d * inner.ty + self.ty,
        }
    }
}

/// Compact parsed TrueType metadata (~84 bytes in RAM).
///
/// Holds only table offsets and global font metrics; actual glyph data is
/// streamed on demand through any [`FontData`] implementation.
#[derive(Debug, Clone, Copy)]
pub struct TtfFont {
    /// Font design units per em (`head.unitsPerEm`, typically `1000` or `2048`).
    pub units_per_em: u16,
    /// `loca` offset format: `0` = short 16-bit (`* 2`), `1` = long 32-bit.
    pub index_to_loc_format: i16,
    /// Typographic ascender in font units (`hhea.ascent`, positive).
    pub ascent: i16,
    /// Typographic descender in font units (`hhea.descent`, typically negative).
    pub descent: i16,
    /// Recommended extra line spacing in font units (`hhea.lineGap`).
    pub line_gap: i16,
    /// Number of full `(advanceWidth, lsb)` entries in `hmtx`.
    pub num_hmetrics: u16,
    /// Total number of glyphs in the font (`maxp.numGlyphs`).
    pub num_glyphs: u16,
    /// Global font bounding box from `head`.
    pub font_bbox: GlyphBBox,

    hmtx: TableRange,
    loca: TableRange,
    glyf: TableRange,
    cmap: TableRange,

    cmap4_offset: u32,
    cmap4_seg_count: u16,
    cmap12_offset: u32,
    cmap12_num_groups: u32,
}

impl TtfFont {
    /// Parse a TrueType SFNT table directory and required table headers from `data`.
    pub fn parse<D: FontData + ?Sized>(data: &D) -> Result<Self, TtfError> {
        let total_len = data.len();
        if total_len < 12 {
            return Err(TtfError::Truncated);
        }

        let mut r = CachedReader::<D, 256>::new(data);
        let sfnt = r.be_u32().ok_or(TtfError::Truncated)?;
        if sfnt != 0x0001_0000 && sfnt != 0x7472_7565 {
            return Err(TtfError::InvalidSfnt);
        }

        let num_tables = r.be_u16().ok_or(TtfError::Truncated)?;
        r.skip(6); // searchRange, entrySelector, rangeShift

        let mut head = TableRange::default();
        let mut hhea = TableRange::default();
        let mut maxp = TableRange::default();
        let mut hmtx = TableRange::default();
        let mut cmap = TableRange::default();
        let mut loca = TableRange::default();
        let mut glyf = TableRange::default();

        for _ in 0..num_tables {
            let tag = r.tag().ok_or(TtfError::Truncated)?;
            let _checksum = r.be_u32().ok_or(TtfError::Truncated)?;
            let offset = r.be_u32().ok_or(TtfError::Truncated)?;
            let length = r.be_u32().ok_or(TtfError::Truncated)?;

            let end = (offset as usize)
                .checked_add(length as usize)
                .ok_or(TtfError::InvalidTable)?;
            if end > total_len {
                return Err(TtfError::Truncated);
            }
            let range = TableRange { offset, length };

            match &tag {
                b"head" => head = range,
                b"hhea" => hhea = range,
                b"maxp" => maxp = range,
                b"hmtx" => hmtx = range,
                b"cmap" => cmap = range,
                b"loca" => loca = range,
                b"glyf" => glyf = range,
                _ => {}
            }
        }

        if !head.is_present()
            || !hhea.is_present()
            || !maxp.is_present()
            || !hmtx.is_present()
            || !cmap.is_present()
            || !loca.is_present()
            || !glyf.is_present()
        {
            return Err(TtfError::MissingTable);
        }

        // Parse `head` (minimum 54 bytes).
        if head.length < 54 {
            return Err(TtfError::InvalidTable);
        }
        let head_off = head.offset as usize;
        let units_per_em = r.be_u16_at(head_off + 18).ok_or(TtfError::Truncated)?;
        if units_per_em == 0 {
            return Err(TtfError::InvalidTable);
        }
        let x_min = r.be_i16_at(head_off + 36).ok_or(TtfError::Truncated)?;
        let y_min = r.be_i16_at(head_off + 38).ok_or(TtfError::Truncated)?;
        let x_max = r.be_i16_at(head_off + 40).ok_or(TtfError::Truncated)?;
        let y_max = r.be_i16_at(head_off + 42).ok_or(TtfError::Truncated)?;
        let index_to_loc_format = r.be_i16_at(head_off + 50).ok_or(TtfError::Truncated)?;
        if index_to_loc_format != 0 && index_to_loc_format != 1 {
            return Err(TtfError::InvalidTable);
        }

        // Parse `hhea` (minimum 36 bytes).
        if hhea.length < 36 {
            return Err(TtfError::InvalidTable);
        }
        let hhea_off = hhea.offset as usize;
        let ascent = r.be_i16_at(hhea_off + 4).ok_or(TtfError::Truncated)?;
        let descent = r.be_i16_at(hhea_off + 6).ok_or(TtfError::Truncated)?;
        let line_gap = r.be_i16_at(hhea_off + 8).ok_or(TtfError::Truncated)?;
        let num_hmetrics = r.be_u16_at(hhea_off + 34).ok_or(TtfError::Truncated)?;
        if num_hmetrics == 0 {
            return Err(TtfError::InvalidTable);
        }

        // Parse `maxp` (minimum 6 bytes).
        if maxp.length < 6 {
            return Err(TtfError::InvalidTable);
        }
        let num_glyphs = r
            .be_u16_at(maxp.offset as usize + 4)
            .ok_or(TtfError::Truncated)?;
        if num_glyphs == 0 {
            return Err(TtfError::InvalidTable);
        }

        // Validate `loca` and `hmtx` minimum sizes.
        let loca_entry_size = if index_to_loc_format == 0 { 2usize } else { 4usize };
        let min_loca = (num_glyphs as usize + 1) * loca_entry_size;
        if (loca.length as usize) < min_loca {
            return Err(TtfError::InvalidTable);
        }
        if (hmtx.length as usize) < (num_hmetrics as usize) * 4 {
            return Err(TtfError::InvalidTable);
        }

        // Parse `cmap` subtable directory, selecting best Format 4 and Format 12 subtables.
        if cmap.length < 4 {
            return Err(TtfError::InvalidTable);
        }
        let cmap_base = cmap.offset as usize;
        let cmap_end = cmap_base + cmap.length as usize;
        let cmap_subtables = r.be_u16_at(cmap_base + 2).ok_or(TtfError::Truncated)?;

        let mut cmap4_offset = 0u32;
        let mut cmap4_seg_count = 0u16;
        let mut cmap4_rank = 0u8;

        let mut cmap12_offset = 0u32;
        let mut cmap12_num_groups = 0u32;
        let mut cmap12_rank = 0u8;

        for i in 0..cmap_subtables as usize {
            let rec = cmap_base + 4 + i * 8;
            if rec + 8 > cmap_end {
                break;
            }
            let platform_id = r.be_u16_at(rec).ok_or(TtfError::Truncated)?;
            let encoding_id = r.be_u16_at(rec + 2).ok_or(TtfError::Truncated)?;
            let sub_rel = r.be_u32_at(rec + 4).ok_or(TtfError::Truncated)?;
            let Some(sub_abs) = cmap_base.checked_add(sub_rel as usize) else {
                continue;
            };
            if sub_abs + 4 > cmap_end {
                continue;
            }
            let Some(fmt) = r.be_u16_at(sub_abs) else {
                continue;
            };

            if fmt == 4 {
                // Prefer Windows Unicode BMP (3, 1), then Unicode BMP (0, 3), then other Unicode/Windows.
                let rank = match (platform_id, encoding_id) {
                    (3, 1) => 4,
                    (0, 3) => 3,
                    (0, _) => 2,
                    (3, 10) => 2,
                    _ => 0,
                };
                if rank > cmap4_rank && sub_abs + 14 <= cmap_end {
                    let seg_count_x2 = r.be_u16_at(sub_abs + 6).unwrap_or(0);
                    let seg_count = seg_count_x2 / 2;
                    let arrays_end = sub_abs
                        .checked_add(16)
                        .and_then(|v| v.checked_add((seg_count as usize) * 8));
                    if (seg_count_x2 & 1) == 0
                        && seg_count > 0
                        && arrays_end.is_some_and(|e| e <= cmap_end)
                    {
                        cmap4_offset = sub_abs as u32;
                        cmap4_seg_count = seg_count;
                        cmap4_rank = rank;
                    }
                }
            } else if fmt == 12 {
                // Prefer Windows Unicode full (3, 10), then Unicode full (0, 4), then other Unicode.
                let rank = match (platform_id, encoding_id) {
                    (3, 10) => 4,
                    (0, 4) => 3,
                    (0, _) => 2,
                    _ => 0,
                };
                if rank > cmap12_rank && sub_abs + 16 <= cmap_end {
                    let num_groups = r.be_u32_at(sub_abs + 12).unwrap_or(0);
                    let groups_end = (num_groups as usize)
                        .checked_mul(12)
                        .and_then(|gb| gb.checked_add(16))
                        .and_then(|total| sub_abs.checked_add(total));
                    if num_groups > 0 && groups_end.is_some_and(|e| e <= cmap_end) {
                        cmap12_offset = sub_abs as u32;
                        cmap12_num_groups = num_groups;
                        cmap12_rank = rank;
                    }
                }
            }
        }

        if cmap4_offset == 0 && cmap12_offset == 0 {
            return Err(TtfError::UnsupportedCmap);
        }

        Ok(Self {
            units_per_em,
            index_to_loc_format,
            ascent,
            descent,
            line_gap,
            num_hmetrics,
            num_glyphs,
            font_bbox: GlyphBBox {
                x_min,
                y_min,
                x_max,
                y_max,
            },
            hmtx,
            loca,
            glyf,
            cmap,
            cmap4_offset,
            cmap4_seg_count,
            cmap12_offset,
            cmap12_num_groups,
        })
    }

    /// Returns `true` if a `cmap` Format 4 (BMP) subtable was parsed.
    #[inline]
    pub const fn has_cmap_format4(&self) -> bool {
        self.cmap4_offset != 0
    }

    /// Returns `true` if a `cmap` Format 12 (UCS-4) subtable was parsed.
    #[inline]
    pub const fn has_cmap_format12(&self) -> bool {
        self.cmap12_offset != 0
    }

    /// Scale factor from TrueType font units to pixels for `size_px`.
    #[inline]
    pub fn scale_for_px(&self, size_px: f32) -> f32 {
        size_px / self.units_per_em as f32
    }

    /// Recommended line height `(ascent - descent + line_gap)` scaled to pixels.
    #[inline]
    pub fn line_height_px(&self, size_px: f32) -> f32 {
        let units = (self.ascent as i32 - self.descent as i32 + self.line_gap as i32) as f32;
        units * self.scale_for_px(size_px)
    }

    /// Ascender height above the baseline in pixels.
    #[inline]
    pub fn ascent_px(&self, size_px: f32) -> f32 {
        self.ascent as f32 * self.scale_for_px(size_px)
    }

    /// Look up the glyph ID for Unicode scalar `ch` using binary search on `cmap` Format 12 / Format 4.
    ///
    /// Returns `None` if `ch` is not mapped (or maps to `.notdef` glyph 0).
    pub fn glyph_id<D: FontData + ?Sized>(&self, data: &D, ch: char) -> Option<u16> {
        let cp = ch as u32;
        if self.cmap12_offset != 0
            && let Some(gid) = self.glyph_id_format12(data, cp)
        {
            return Some(gid);
        }
        if self.cmap4_offset != 0 && cp <= 0xFFFF {
            return self.glyph_id_format4(data, cp as u16);
        }
        None
    }

    /// Explicit `cmap` Format 4 (BMP) binary-search lookup.
    pub fn glyph_id_format4<D: FontData + ?Sized>(&self, data: &D, cp: u16) -> Option<u16> {
        if self.cmap4_offset == 0 || self.cmap4_seg_count == 0 {
            return None;
        }
        let base = self.cmap4_offset as usize;
        let seg_count = self.cmap4_seg_count as usize;
        let cmap_end = (self.cmap.offset + self.cmap.length) as usize;

        let end_codes_off = base + 14;
        let start_codes_off = end_codes_off + 2 * seg_count + 2; // +2 for reservedPad
        let id_delta_off = start_codes_off + 2 * seg_count;
        let id_range_off = id_delta_off + 2 * seg_count;

        let mut r = CachedReader::<D, 64>::new(data);

        // Binary search `endCode[0..seg_count]` for first index with `endCode[i] >= cp`.
        let mut lo = 0usize;
        let mut hi = seg_count;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let end_code = r.be_u16_at(end_codes_off + mid * 2)?;
            if end_code < cp {
                lo = mid + 1;
            } else {
                hi = mid;
            }
        }
        if lo >= seg_count {
            return None;
        }

        let start_code = r.be_u16_at(start_codes_off + lo * 2)?;
        if cp < start_code {
            return None;
        }

        let id_delta = r.be_i16_at(id_delta_off + lo * 2)?;
        let ro_entry_off = id_range_off + lo * 2;
        let range_offset = r.be_u16_at(ro_entry_off)?;

        let gid = if range_offset == 0 {
            cp.wrapping_add(id_delta as u16)
        } else {
            let glyph_off = ro_entry_off
                .checked_add(range_offset as usize)?
                .checked_add(((cp - start_code) as usize) * 2)?;
            if glyph_off + 2 > cmap_end {
                return None;
            }
            let raw = r.be_u16_at(glyph_off)?;
            if raw == 0 {
                return None;
            }
            raw.wrapping_add(id_delta as u16)
        };

        if gid == 0 || gid >= self.num_glyphs {
            None
        } else {
            Some(gid)
        }
    }

    /// Explicit `cmap` Format 12 (segmented UCS-4) binary-search lookup.
    pub fn glyph_id_format12<D: FontData + ?Sized>(&self, data: &D, cp: u32) -> Option<u16> {
        if self.cmap12_offset == 0 || self.cmap12_num_groups == 0 {
            return None;
        }
        let groups_off = self.cmap12_offset as usize + 16;
        let mut r = CachedReader::<D, 96>::new(data);

        let mut lo = 0u32;
        let mut hi = self.cmap12_num_groups;
        while lo < hi {
            let mid = lo + (hi - lo) / 2;
            let off = groups_off + (mid as usize) * 12;
            let start = r.be_u32_at(off)?;
            let end = r.be_u32_at(off + 4)?;
            if cp < start {
                hi = mid;
            } else if cp > end {
                lo = mid + 1;
            } else {
                let start_gid = r.be_u32_at(off + 8)?;
                let gid = start_gid.checked_add(cp - start)?;
                if gid == 0 || gid >= self.num_glyphs as u32 {
                    return None;
                }
                return Some(gid as u16);
            }
        }
        None
    }

    /// Read horizontal metrics `(advance_width, left_side_bearing)` in font units from `hmtx`.
    pub fn hmetrics<D: FontData + ?Sized>(&self, data: &D, gid: u16) -> (u16, i16) {
        let mut r = CachedReader::<D, 32>::new(data);
        let hmtx_base = self.hmtx.offset as usize;
        let hmtx_end = hmtx_base + self.hmtx.length as usize;
        let nhm = self.num_hmetrics as usize;
        let g = (gid as usize).min(self.num_glyphs.saturating_sub(1) as usize);

        if g < nhm {
            let off = hmtx_base + g * 4;
            let aw = r.be_u16_at(off).unwrap_or(self.units_per_em);
            let lsb = r.be_i16_at(off + 2).unwrap_or(0);
            (aw, lsb)
        } else {
            let last_off = hmtx_base + (nhm - 1) * 4;
            let aw = r.be_u16_at(last_off).unwrap_or(self.units_per_em);
            let lsb_off = hmtx_base + nhm * 4 + (g - nhm) * 2;
            let lsb = if lsb_off + 2 <= hmtx_end {
                r.be_i16_at(lsb_off).unwrap_or(0)
            } else {
                0
            };
            (aw, lsb)
        }
    }

    /// Resolve glyph byte range `(start, end)` relative to the start of the `glyf` table.
    ///
    /// Returns `None` for empty glyphs (e.g. space) or out-of-range glyph IDs.
    fn glyph_range<D: FontData + ?Sized>(&self, data: &D, gid: u16) -> Option<(usize, usize)> {
        if gid >= self.num_glyphs {
            return None;
        }
        let mut r = CachedReader::<D, 32>::new(data);
        let loca_base = self.loca.offset as usize;
        let (start, end) = if self.index_to_loc_format == 0 {
            let off = loca_base + (gid as usize) * 2;
            let a = (r.be_u16_at(off)? as usize) * 2;
            let b = (r.be_u16_at(off + 2)? as usize) * 2;
            (a, b)
        } else {
            let off = loca_base + (gid as usize) * 4;
            let a = r.be_u32_at(off)? as usize;
            let b = r.be_u32_at(off + 4)? as usize;
            (a, b)
        };
        if start >= end || end > self.glyf.length as usize {
            return None;
        }
        Some((start, end))
    }

    /// Resolve `loca` and read the 10-byte `glyf` header (`num_contours` + `bbox`) in one pass.
    ///
    /// Returns `None` for empty glyphs (e.g. space, `\u{3000}`) or out-of-range glyph IDs.
    pub fn glyph_header<D: FontData + ?Sized>(&self, data: &D, gid: u16) -> Option<GlyphHeader> {
        let (rel_start, rel_end) = self.glyph_range(data, gid)?;
        if rel_end - rel_start < 10 {
            return None;
        }
        let abs_start = self.glyf.offset as usize + rel_start;
        let abs_end = self.glyf.offset as usize + rel_end;
        let mut r = CachedReader::<D, 32>::new(data);
        let num_contours = r.be_i16_at(abs_start)?;
        let x_min = r.be_i16_at(abs_start + 2)?;
        let y_min = r.be_i16_at(abs_start + 4)?;
        let x_max = r.be_i16_at(abs_start + 6)?;
        let y_max = r.be_i16_at(abs_start + 8)?;
        Some(GlyphHeader {
            num_contours,
            bbox: GlyphBBox {
                x_min,
                y_min,
                x_max,
                y_max,
            },
            abs_start,
            abs_end,
        })
    }

    /// Read the font-unit bounding box of glyph `gid` from its `glyf` header.
    ///
    /// Returns `None` if the glyph has no outline (e.g. whitespace).
    pub fn glyph_bbox<D: FontData + ?Sized>(&self, data: &D, gid: u16) -> Option<GlyphBBox> {
        self.glyph_header(data, gid).map(|h| h.bbox)
    }

    /// Stream the quadratic Bézier contours of glyph `gid` into `sink`.
    ///
    /// Decodes both Simple glyphs (`numberOfContours >= 0`, including implied
    /// on-curve midpoints between consecutive off-curve control points) and
    /// Composite glyphs (`numberOfContours < 0`, up to [`MAX_COMPOSITE_DEPTH`]).
    ///
    /// Returns `true` if at least one outline segment was decoded, or `false`
    /// for empty glyphs (such as space `' '`).
    pub fn glyph_outline<D: FontData + ?Sized>(
        &self,
        data: &D,
        gid: u16,
        sink: &mut impl OutlineSink,
    ) -> bool {
        self.decode_glyph(data, gid, Affine::IDENTITY, 0, sink)
    }

    /// Stream the quadratic Bézier contours of a pre-resolved [`GlyphHeader`] into `sink`,
    /// skipping redundant `loca` and `glyf`-header lookups.
    pub fn glyph_outline_from_header<D: FontData + ?Sized>(
        &self,
        data: &D,
        header: GlyphHeader,
        sink: &mut impl OutlineSink,
    ) -> bool {
        self.decode_glyph_header(data, header, Affine::IDENTITY, 0, sink)
    }

    fn decode_glyph<D: FontData + ?Sized>(
        &self,
        data: &D,
        gid: u16,
        xf: Affine,
        depth: u8,
        sink: &mut impl OutlineSink,
    ) -> bool {
        let Some(header) = self.glyph_header(data, gid) else {
            return false;
        };
        self.decode_glyph_header(data, header, xf, depth, sink)
    }

    fn decode_glyph_header<D: FontData + ?Sized>(
        &self,
        data: &D,
        header: GlyphHeader,
        xf: Affine,
        depth: u8,
        sink: &mut impl OutlineSink,
    ) -> bool {
        if header.num_contours > 0 {
            self.decode_simple_glyph(
                data,
                header.abs_start,
                header.abs_end,
                header.num_contours as usize,
                xf,
                sink,
            )
        } else if header.num_contours < 0 {
            if depth >= MAX_COMPOSITE_DEPTH {
                return false;
            }
            self.decode_composite_glyph(data, header.abs_start, header.abs_end, xf, depth, sink)
        } else {
            false
        }
    }

    fn decode_simple_glyph<D: FontData + ?Sized>(
        &self,
        data: &D,
        abs_start: usize,
        abs_end: usize,
        num_contours: usize,
        xf: Affine,
        sink: &mut impl OutlineSink,
    ) -> bool {
        let end_pts_off = abs_start + 10;
        let Some(inst_len_off) = num_contours
            .checked_mul(2)
            .and_then(|n| end_pts_off.checked_add(n))
        else {
            return false;
        };
        if inst_len_off + 2 > abs_end {
            return false;
        }

        let mut scan = CachedReader::<D, 64>::new(data);
        let Some(last_end) = scan.be_u16_at(inst_len_off - 2) else {
            return false;
        };
        let num_points = last_end as usize + 1;
        let Some(inst_len) = scan.be_u16_at(inst_len_off) else {
            return false;
        };
        let Some(flags_off) = (inst_len_off + 2).checked_add(inst_len as usize) else {
            return false;
        };
        if flags_off > abs_end {
            return false;
        }

        // Pass 1: scan RLE flags stream to locate and bounds-check xCoordinates and yCoordinates.
        scan.seek(flags_off);
        let mut pts_seen = 0usize;
        let mut x_bytes = 0usize;
        let mut y_bytes = 0usize;
        while pts_seen < num_points {
            if scan.pos() >= abs_end {
                return false;
            }
            let Some(flag) = scan.read_u8() else {
                return false;
            };
            let mut count = 1usize;
            if (flag & FLAG_REPEAT) != 0 {
                if scan.pos() >= abs_end {
                    return false;
                }
                let Some(rep) = scan.read_u8() else {
                    return false;
                };
                count += rep as usize;
            }
            let count = count.min(num_points - pts_seen);
            let x_w = if (flag & FLAG_X_SHORT) != 0 {
                1usize
            } else if (flag & FLAG_X_SAME_OR_POS) != 0 {
                0usize
            } else {
                2usize
            };
            let y_w = if (flag & FLAG_Y_SHORT) != 0 {
                1usize
            } else if (flag & FLAG_Y_SAME_OR_POS) != 0 {
                0usize
            } else {
                2usize
            };
            x_bytes = x_bytes.saturating_add(x_w * count);
            y_bytes = y_bytes.saturating_add(y_w * count);
            pts_seen += count;
        }

        let x_off = scan.pos();
        let Some(y_off) = x_off.checked_add(x_bytes) else {
            return false;
        };
        let Some(coords_end) = y_off.checked_add(y_bytes) else {
            return false;
        };
        if coords_end > abs_end {
            return false;
        }

        // Pass 2: stream contours and coordinates in one forward pass (zero heap, tiny stack).
        let mut end_r = CachedReader::<D, 32>::new_at(data, end_pts_off);
        let mut flag_r = CachedReader::<D, 64>::new_at(data, flags_off);
        let mut x_r = CachedReader::<D, 64>::new_at(data, x_off);
        let mut y_r = CachedReader::<D, 64>::new_at(data, y_off);

        let mut cur_x: i32 = 0;
        let mut cur_y: i32 = 0;
        let mut cur_flag: u8 = 0;
        let mut flag_rem: usize = 0;
        let mut pt_idx: usize = 0;
        let mut emitted = false;

        for _ in 0..num_contours {
            let Some(end_pt) = end_r.be_u16() else {
                break;
            };
            let end_pt = end_pt as usize;
            if end_pt < pt_idx || end_pt >= num_points {
                break;
            }

            let mut start: Option<(f32, f32)> = None;
            let mut first_off: Option<(f32, f32)> = None;
            let mut prev_off: Option<(f32, f32)> = None;
            let mut first_pt_in_contour = true;

            while pt_idx <= end_pt {
                if flag_rem == 0 {
                    let Some(f) = flag_r.read_u8() else {
                        return emitted;
                    };
                    cur_flag = f;
                    flag_rem = if (f & FLAG_REPEAT) != 0 {
                        let Some(rep) = flag_r.read_u8() else {
                            return emitted;
                        };
                        1 + rep as usize
                    } else {
                        1
                    };
                }
                flag_rem -= 1;

                // Decode delta X.
                let dx: i32 = if (cur_flag & FLAG_X_SHORT) != 0 {
                    let Some(b) = x_r.read_u8() else {
                        return emitted;
                    };
                    if (cur_flag & FLAG_X_SAME_OR_POS) != 0 {
                        b as i32
                    } else {
                        -(b as i32)
                    }
                } else if (cur_flag & FLAG_X_SAME_OR_POS) != 0 {
                    0
                } else {
                    let Some(v) = x_r.be_i16() else {
                        return emitted;
                    };
                    v as i32
                };

                // Decode delta Y.
                let dy: i32 = if (cur_flag & FLAG_Y_SHORT) != 0 {
                    let Some(b) = y_r.read_u8() else {
                        return emitted;
                    };
                    if (cur_flag & FLAG_Y_SAME_OR_POS) != 0 {
                        b as i32
                    } else {
                        -(b as i32)
                    }
                } else if (cur_flag & FLAG_Y_SAME_OR_POS) != 0 {
                    0
                } else {
                    let Some(v) = y_r.be_i16() else {
                        return emitted;
                    };
                    v as i32
                };

                cur_x += dx;
                cur_y += dy;
                let on_curve = (cur_flag & FLAG_ON_CURVE) != 0;
                let pt = xf.apply(cur_x as f32, cur_y as f32);

                if first_pt_in_contour {
                    first_pt_in_contour = false;
                    if on_curve {
                        start = Some(pt);
                        sink.move_to(pt.0, pt.1);
                    } else {
                        first_off = Some(pt);
                    }
                } else if start.is_none() {
                    // First point was off-curve; this is the second point of the contour.
                    if on_curve {
                        start = Some(pt);
                        sink.move_to(pt.0, pt.1);
                    } else if let Some(fo) = first_off {
                        let mid = midpoint(fo, pt);
                        start = Some(mid);
                        sink.move_to(mid.0, mid.1);
                        prev_off = Some(pt);
                    }
                } else if on_curve {
                    if let Some(c) = prev_off.take() {
                        sink.quad_to(c.0, c.1, pt.0, pt.1);
                    } else {
                        sink.line_to(pt.0, pt.1);
                    }
                } else if let Some(c) = prev_off {
                    let mid = midpoint(c, pt);
                    sink.quad_to(c.0, c.1, mid.0, mid.1);
                    prev_off = Some(pt);
                } else {
                    prev_off = Some(pt);
                }

                pt_idx += 1;
            }

            if let Some(st) = start {
                match (prev_off, first_off) {
                    (Some(c), Some(fo)) => {
                        let mid = midpoint(c, fo);
                        sink.quad_to(c.0, c.1, mid.0, mid.1);
                        sink.quad_to(fo.0, fo.1, st.0, st.1);
                    }
                    (Some(c), None) => {
                        sink.quad_to(c.0, c.1, st.0, st.1);
                    }
                    (None, Some(fo)) => {
                        sink.quad_to(fo.0, fo.1, st.0, st.1);
                    }
                    (None, None) => {
                        sink.line_to(st.0, st.1);
                    }
                }
                sink.close();
                emitted = true;
            }
        }

        emitted
    }

    fn decode_composite_glyph<D: FontData + ?Sized>(
        &self,
        data: &D,
        abs_start: usize,
        abs_end: usize,
        xf: Affine,
        depth: u8,
        sink: &mut impl OutlineSink,
    ) -> bool {
        let mut r = CachedReader::<D, 64>::new_at(data, abs_start + 10);
        let mut emitted = false;

        loop {
            if r.pos() + 4 > abs_end {
                break;
            }
            let Some(flags) = r.be_u16() else {
                break;
            };
            let Some(comp_gid) = r.be_u16() else {
                break;
            };

            let (dx, dy) = if (flags & COMP_ARG_1_AND_2_ARE_WORDS) != 0 {
                if (flags & COMP_ARGS_ARE_XY_VALUES) != 0 {
                    let Some(x) = r.be_i16() else { break };
                    let Some(y) = r.be_i16() else { break };
                    (x as f32, y as f32)
                } else {
                    // Point-matching offsets (rare): consume two u16 indices.
                    if r.be_u16().is_none() || r.be_u16().is_none() {
                        break;
                    }
                    (0.0, 0.0)
                }
            } else if (flags & COMP_ARGS_ARE_XY_VALUES) != 0 {
                let Some(x) = r.read_i8() else { break };
                let Some(y) = r.read_i8() else { break };
                (x as f32, y as f32)
            } else {
                if r.read_u8().is_none() || r.read_u8().is_none() {
                    break;
                }
                (0.0, 0.0)
            };

            let mut a = 1.0f32;
            let mut b = 0.0f32;
            let mut c = 0.0f32;
            let mut d = 1.0f32;

            if (flags & COMP_WE_HAVE_A_SCALE) != 0 {
                let Some(s) = r.be_i16() else { break };
                let sf = f2dot14(s);
                a = sf;
                d = sf;
            } else if (flags & COMP_WE_HAVE_AN_X_AND_Y_SCALE) != 0 {
                let Some(sx) = r.be_i16() else { break };
                let Some(sy) = r.be_i16() else { break };
                a = f2dot14(sx);
                d = f2dot14(sy);
            } else if (flags & COMP_WE_HAVE_A_TWO_BY_TWO) != 0 {
                let Some(xscale) = r.be_i16() else { break };
                let Some(scale01) = r.be_i16() else { break };
                let Some(scale10) = r.be_i16() else { break };
                let Some(yscale) = r.be_i16() else { break };
                a = f2dot14(xscale);
                b = f2dot14(scale01);
                c = f2dot14(scale10);
                d = f2dot14(yscale);
            }

            let scaled_offset = (flags & COMP_SCALED_COMPONENT_OFFSET) != 0
                && (flags & COMP_UNSCALED_COMPONENT_OFFSET) == 0;
            let (tx, ty) = if scaled_offset {
                (a * dx + c * dy, b * dx + d * dy)
            } else {
                (dx, dy)
            };

            let local = Affine { a, b, c, d, tx, ty };
            let composed = xf.compose(local);

            if self.decode_glyph(data, comp_gid, composed, depth + 1, sink) {
                emitted = true;
            }

            if (flags & COMP_MORE_COMPONENTS) == 0 {
                break;
            }
        }

        emitted
    }
}

#[inline]
fn midpoint(a: (f32, f32), b: (f32, f32)) -> (f32, f32) {
    (0.5 * (a.0 + b.0), 0.5 * (a.1 + b.1))
}

#[inline]
fn f2dot14(raw: i16) -> f32 {
    raw as f32 * (1.0 / 16384.0)
}
