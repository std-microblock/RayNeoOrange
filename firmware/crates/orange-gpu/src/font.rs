//! GPU `A8` monochrome glyph atlas for crisp ASCII text rendering (`6×10`, `9×15 Bold`, `10×20`)
//! with support for arbitrary 2D scaling, rotation, and 2.5D perspective text projection.

use core::convert::Infallible;

use embedded_graphics::Drawable;
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::mono_font::ascii::{FONT_6X10, FONT_9X15_BOLD, FONT_10X20};
use embedded_graphics::text::{Baseline, Text};
use embedded_graphics_core::draw_target::DrawTarget;
use embedded_graphics_core::geometry::{OriginDimensions, Point, Size};
use embedded_graphics_core::pixelcolor::BinaryColor;
use embedded_graphics_core::Pixel;

use crate::regs::{Rect, SourceDesc, SourceFormat};

/// Stride & width of the packed `A8` glyph atlas in bytes/pixels (64-byte aligned).
pub const FONT_ATLAS_WIDTH: usize = 512;
/// Height of the packed `A8` glyph atlas in pixels (`23 + 33 + 64 = 120`, with 1 px zero guard band around every glyph).
pub const FONT_ATLAS_HEIGHT: usize = 120;
/// Total size of the packed `A8` glyph atlas in bytes (`512 × 120 = 61,440` B = 60 KiB).
pub const FONT_ATLAS_BYTES: usize = FONT_ATLAS_WIDTH * FONT_ATLAS_HEIGHT;

/// First printable ASCII codepoint stored in the atlas (`' '`).
const ASCII_FIRST: u8 = 0x20;
/// Last printable ASCII codepoint stored in the atlas (`'~'`).
const ASCII_LAST: u8 = 0x7E;
/// Total printable ASCII glyphs per font (`95`).
pub const ASCII_GLYPH_COUNT: usize = (ASCII_LAST - ASCII_FIRST + 1) as usize;

/// Built-in crisp HUD bitmap fonts packed into [`FontAtlas`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuFont {
    Small6x10,
    Medium9x15Bold,
    Large10x20,
}

/// Horizontal text alignment for [`crate::canvas::Gpu25DCanvas::draw_text`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TextAlign {
    #[default]
    Left,
    Center,
    Right,
}

impl GpuFont {
    /// Character cell dimensions `(width, height)` in pixels.
    #[inline]
    pub const fn char_metrics(self) -> (u16, u16) {
        match self {
            Self::Small6x10 => (6, 10),
            Self::Medium9x15Bold => (9, 15),
            Self::Large10x20 => (10, 20),
        }
    }

    #[inline]
    const fn cols_per_row(self) -> u16 {
        match self {
            Self::Small6x10 => 64,      // 1 + 64 * 7 = 449 <= 512, 2 rows = 23 px (y: 0..23)
            Self::Medium9x15Bold => 48, // 1 + 48 * 10 = 481 <= 512, 2 rows = 33 px (y: 23..56)
            Self::Large10x20 => 44,     // 1 + 44 * 11 = 485 <= 512, 3 rows = 64 px (y: 56..120)
        }
    }

    #[inline]
    const fn base_y(self) -> u16 {
        match self {
            Self::Small6x10 => 1,
            Self::Medium9x15Bold => 24,
            Self::Large10x20 => 57,
        }
    }

    /// Measure single-line ASCII text bounding box `(width, height)` in pixels.
    #[inline]
    pub fn measure_text(self, text: &str) -> (u16, u16) {
        let (cw, ch) = self.char_metrics();
        let count = text.chars().count().min(u16::MAX as usize) as u16;
        (count.saturating_mul(cw), ch)
    }

    /// Return the tight atlas sub-rectangle `(x, y, w, h)` for printable ASCII character `ch`.
    ///
    /// Every glyph is surrounded on all four sides by a 1-pixel transparent (`0x00`) guard band
    /// so hardware `FilterMode::BiLinear` subpixel text positioning never bleeds into neighbors.
    /// Non-ASCII characters fall back to `'?'`; control characters fall back to `' '`.
    #[inline]
    pub const fn glyph_rect(self, ch: char) -> (u16, u16, u16, u16) {
        let code = ch as u32;
        let idx = if code >= ASCII_FIRST as u32 && code <= ASCII_LAST as u32 {
            (code as u8 - ASCII_FIRST) as u16
        } else if code < ASCII_FIRST as u32 {
            0 // space
        } else {
            (b'?' - ASCII_FIRST) as u16
        };
        let (cw, ch_h) = self.char_metrics();
        let cols = self.cols_per_row();
        let col = idx % cols;
        let row = idx / cols;
        let gx = 1 + col * (cw + 1);
        let gy = self.base_y() + row * (ch_h + 1);
        (gx, gy, cw, ch_h)
    }
}

/// 64-byte-aligned static `A8` glyph atlas (`512 × 90` = 45 KiB).
#[repr(C, align(64))]
pub struct FontAtlas {
    pixels: [u8; FONT_ATLAS_BYTES],
}

impl Default for FontAtlas {
    fn default() -> Self {
        Self::new()
    }
}

impl FontAtlas {
    /// Create a zeroed `FontAtlas` (suitable for `static` `.bss` placement).
    pub const fn new() -> Self {
        Self {
            pixels: [0u8; FONT_ATLAS_BYTES],
        }
    }

    /// Return the character cell `(width, height)` for `font`.
    #[inline]
    pub const fn char_metrics(font: GpuFont) -> (u16, u16) {
        font.char_metrics()
    }

    /// Return the `(x, y, w, h)` atlas sub-rectangle for `ch` in `font`.
    #[inline]
    pub const fn glyph_rect(font: GpuFont, ch: char) -> (u16, u16, u16, u16) {
        font.glyph_rect(ch)
    }

    /// Return the tight atlas sub-rectangle as a [`Rect`].
    #[inline]
    pub const fn glyph_src_rect(font: GpuFont, ch: char) -> Rect {
        let (x, y, w, h) = font.glyph_rect(ch);
        Rect::new(x as i32, y as i32, w as i32, h as i32)
    }

    /// Return the 1-pixel transparent-padded atlas sub-rectangle `(x - 1, y - 1, w + 2, h + 2)`
    /// for artifact-free hardware `FilterMode::BiLinear` subpixel text positioning.
    #[inline]
    pub const fn glyph_padded_src_rect(font: GpuFont, ch: char) -> Rect {
        let (x, y, w, h) = font.glyph_rect(ch);
        Rect::new((x as i32) - 1, (y as i32) - 1, (w as i32) + 2, (h as i32) + 2)
    }

    /// Populate all 3 built-in ASCII fonts (`FONT_6X10`, `FONT_9X15_BOLD`, `FONT_10X20`)
    /// into the `A8` atlas (`0x00` = transparent, `0xFF` = opaque).
    pub fn populate(&mut self) {
        self.pixels.fill(0);
        let mut target = AtlasTarget {
            buf: &mut self.pixels,
        };
        let fonts = [
            (GpuFont::Small6x10, &FONT_6X10),
            (GpuFont::Medium9x15Bold, &FONT_9X15_BOLD),
            (GpuFont::Large10x20, &FONT_10X20),
        ];
        for (gpu_font, mono_font) in fonts {
            let style = MonoTextStyle::new(mono_font, BinaryColor::On);
            let mut ascii_byte = [0u8; 1];
            for code in ASCII_FIRST..=ASCII_LAST {
                ascii_byte[0] = code;
                let s = core::str::from_utf8(&ascii_byte).unwrap_or(" ");
                let (gx, gy, _, _) = gpu_font.glyph_rect(code as char);
                let _ = Text::with_baseline(s, Point::new(gx as i32, gy as i32), style, Baseline::Top)
                    .draw(&mut target);
            }
        }
    }

    /// Build a GC265 [`SourceDesc`] referencing this `A8` atlas at GPU bus address `bus_addr`.
    #[inline]
    pub const fn source_desc(&self, bus_addr: u32) -> SourceDesc {
        SourceDesc {
            bus_addr,
            width: FONT_ATLAS_WIDTH as u16,
            height: FONT_ATLAS_HEIGHT as u16,
            stride: FONT_ATLAS_WIDTH as u32,
            format: SourceFormat::A8,
            premultiplied: false,
        }
    }

    /// Read-only access to the raw `A8` pixel array (for inspection/tests).
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.pixels
    }

    /// Raw pointer to the 64-byte-aligned atlas pixel data.
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.pixels.as_ptr()
    }
}

struct AtlasTarget<'a> {
    buf: &'a mut [u8; FONT_ATLAS_BYTES],
}

impl OriginDimensions for AtlasTarget<'_> {
    fn size(&self) -> Size {
        Size::new(FONT_ATLAS_WIDTH as u32, FONT_ATLAS_HEIGHT as u32)
    }
}

impl DrawTarget for AtlasTarget<'_> {
    type Color = BinaryColor;
    type Error = Infallible;

    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(Point { x, y }, color) in pixels {
            if x >= 0
                && (x as usize) < FONT_ATLAS_WIDTH
                && y >= 0
                && (y as usize) < FONT_ATLAS_HEIGHT
            {
                let idx = (y as usize) * FONT_ATLAS_WIDTH + (x as usize);
                self.buf[idx] = match color {
                    BinaryColor::On => 0xFF,
                    BinaryColor::Off => 0x00,
                };
            }
        }
        Ok(())
    }
}
