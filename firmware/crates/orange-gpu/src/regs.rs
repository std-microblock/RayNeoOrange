//! Hardware register definitions, pixel formats, blending/filtering enums, and
//! surface descriptors for the BEST1700 Vivante `GC265` (`GCNanoUltraV`) GPU.

/// MMIO register byte offsets relative to `orange_pac::base::GPU` (`0x401F_0000`).
pub mod mmio {
    pub const CLOCK_CTRL: u32 = 0x00;
    pub const IDLE: u32 = 0x04;
    pub const AXI_STATUS: u32 = 0x0C;
    pub const INTR_ACK: u32 = 0x10;
    pub const INTR_ENBL: u32 = 0x14;
    pub const CHIP_ID: u32 = 0x20;
    pub const CHIP_REV: u32 = 0x24;
    pub const CHIP_CID: u32 = 0x30;
    pub const CMD_ADDR: u32 = 0x500;
    pub const CMD_CTRL: u32 = 0x504;
}

/// GC265 command-stream state register addresses (`0x0A00..0x0BFF`).
pub mod state {
    pub const CTRL: u32 = 0x0A00;
    pub const COLOR: u32 = 0x0A02;

    pub const DST_CFG: u32 = 0x0A10;
    pub const DST_ADDR: u32 = 0x0A11;
    pub const DST_STRIDE: u32 = 0x0A12;
    pub const DST_SIZE: u32 = 0x0A13;

    pub const IMG_BASE_U: u32 = 0x0A18;
    pub const IMG_BASE_V: u32 = 0x0A19;
    pub const IMG_BASE_W: u32 = 0x0A1A;
    pub const FLUSH: u32 = 0x0A1B;
    pub const IMG_DX_U: u32 = 0x0A1C;
    pub const IMG_DX_V: u32 = 0x0A1D;
    pub const IMG_DX_W: u32 = 0x0A1E;
    pub const IMG_DELTA_EN: u32 = 0x0A1F;
    pub const IMG_DY_U: u32 = 0x0A20;
    pub const IMG_DY_V: u32 = 0x0A21;
    pub const IMG_DY_W: u32 = 0x0A22;

    pub const SRC_CFG: u32 = 0x0A25;
    pub const SRC_BG: u32 = 0x0A27;
    pub const SRC_ADDR: u32 = 0x0A29;
    pub const SRC_STRIDE: u32 = 0x0A2B;
    pub const SRC_ORIGIN: u32 = 0x0A2D;
    pub const SRC_SIZE: u32 = 0x0A2F;

    pub const PATH_CFG: u32 = 0x0A34;
    pub const TESS_BASE1: u32 = 0x0A35;
    pub const TESS_ORIGIN: u32 = 0x0A39;
    pub const TESS_SIZE: u32 = 0x0A3A;
    pub const PATH_SCALE: u32 = 0x0A3B;
    pub const PATH_BIAS: u32 = 0x0A3C;
    pub const TESS_BLOCKS: u32 = 0x0A3D;

    pub const PATH_MAT0: u32 = 0x0A40;
    pub const PATH_MAT1: u32 = 0x0A41;
    pub const PATH_MAT2: u32 = 0x0A42;
    pub const PATH_MAT3: u32 = 0x0A43;
    pub const PATH_MAT4: u32 = 0x0A44;
    pub const PATH_MAT5: u32 = 0x0A45;

    pub const COLOR_KEY0: u32 = 0x0A90;
    pub const COLOR_KEY1: u32 = 0x0A91;
    pub const COLOR_KEY2: u32 = 0x0A92;
    pub const COLOR_KEY3: u32 = 0x0A93;
    pub const COLOR_KEY4: u32 = 0x0A94;
    pub const COLOR_KEY5: u32 = 0x0A95;
    pub const COLOR_KEY6: u32 = 0x0A96;
    pub const COLOR_KEY7: u32 = 0x0A97;

    pub const TESS_SIZE1: u32 = 0x0AC8;
    pub const TESS_BASE2: u32 = 0x0ACB;
    pub const TESS_SIZE2: u32 = 0x0ACC;
    pub const TESS_TX: u32 = 0x0ACD;
    pub const TESS_TY: u32 = 0x0ACE;
    pub const GLOBAL_ALPHA: u32 = 0x0AD1;
    pub const CLUT_BASE: u32 = 0x0B00;
}

pub use mmio::{
    AXI_STATUS, CHIP_CID, CHIP_ID, CHIP_REV, CLOCK_CTRL, CMD_ADDR, CMD_CTRL, IDLE, INTR_ACK,
    INTR_ENBL,
};

/// Expected `CHIP_ID` (`0x20`) value for the BEST1700 `GC265` (`GCNanoUltraV`).
pub const CHIP_ID_GC265: u32 = 0x0265;
/// Expected idle bitmask in `IDLE` (`0x04`) when all GC265 sub-blocks are idle.
pub const IDLE_MASK: u32 = 0x0B05;
/// Error bitmask in `AXI_STATUS` (`0x0C`).
pub const AXI_ERROR_MASK: u32 = 0x0300;
/// `INTR_ACK` (`0x10`) bit 31: AXI bus error interrupt.
pub const IRQ_BUS_ERR: u32 = 1 << 31;
/// `INTR_ACK` (`0x10`) bit 30: command parser / illegal state error interrupt.
pub const IRQ_CMD_ERR: u32 = 1 << 30;
/// `INTR_ACK` (`0x10`) bit 0: command buffer completion (`END` event 0).
pub const IRQ_EVENT0: u32 = 1 << 0;

/// GPU hardware and command-encoding error variants.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuError {
    /// GPU clocks or Display/GPU PSC domain are not ready.
    ClockNotReady,
    /// `CHIP_ID` register did not return `0x0265`.
    UnexpectedChipId(u32),
    /// GPU did not report idle (`0x0B05`) within the bounded soft-reset timeout.
    ResetTimeout,
    /// Submitted command buffer did not trigger completion IRQ within the timeout.
    SubmitTimeout,
    /// GPU raised command error (`IRQ_CMD_ERR`, bit 30); payload holds raw `INTR_ACK` flags.
    CmdError(u32),
    /// GPU raised AXI bus error (`IRQ_BUS_ERR` or `AXI_STATUS & 0x0300`).
    BusError { irq: u32, axi: u32 },
    /// Command buffer or path builder capacity exceeded.
    CmdBufferOverflow,
    /// Static GPU workspace has already been acquired.
    AlreadyTaken,
}

/// Destination render-target pixel format (`DST_CFG = 0x0A10`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TargetFormat {
    /// 8-bit alpha-only surface (`0x00`).
    A8 = 0x00,
    /// Standard little-endian RGB565 (`B` in low bits, `0x01`).
    Bgr565 = 0x01,
    /// 32-bit BGRA8888 (`0x03`).
    Bgra8888 = 0x03,
    /// 8-bit linear luminance (`0x06`, primary RayNeo monochrome target).
    L8 = 0x06,
    /// RB-swapped RGB565 (`0x21`).
    Rgb565Swapped = 0x21,
    /// 32-bit RGBA8888 (`0x23`).
    Rgba8888 = 0x23,
}

impl TargetFormat {
    /// Bytes per pixel for this target format.
    #[inline]
    pub const fn bytes_per_pixel(self) -> u32 {
        match self {
            Self::A8 | Self::L8 => 1,
            Self::Bgr565 | Self::Rgb565Swapped => 2,
            Self::Bgra8888 | Self::Rgba8888 => 4,
        }
    }
}

/// Source texture / glyph / gradient-ramp pixel format (`SRC_CFG = 0x0A25`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SourceFormat {
    L8 = 0x00,
    A4 = 0x01,
    A8 = 0x02,
    Bgr565 = 0x05,
    Bgrx8888 = 0x06,
    Bgra8888 = 0x07,
    Index1 = 0x200,
    Index2 = 0x400,
    Index4 = 0x600,
    Index8 = 0x800,
}

impl SourceFormat {
    /// Return `true` if this source format carries an alpha channel (including indexed CLUTs).
    #[inline]
    pub const fn has_alpha(self) -> bool {
        matches!(
            self,
            Self::A4
                | Self::A8
                | Self::Bgra8888
                | Self::Index1
                | Self::Index2
                | Self::Index4
                | Self::Index8
        )
    }
}

/// Hardware Porter-Duff / compositing blend mode (`CTRL[11:8]`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BlendMode {
    None = 0,
    SrcOver = 1,
    DstOver = 2,
    SrcIn = 3,
    DstIn = 4,
    Multiply = 5,
    Screen = 6,
    Additive = 9,
    Subtract = 10,
}

/// Image unit color combination mode (`CTRL[14:12]`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImageMode {
    None = 0,
    Normal = 1,
    Multiply = 2,
    Stencil = 3,
    Recolor = 6,
}

/// Hardware texture sampling filter (`SRC_CFG[17:16]`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterMode {
    Point = 0,
    Linear = 1,
    BiLinear = 2,
    Gaussian = 3,
}

/// Out-of-bounds texture addressing mode (`SRC_CFG[13:12]`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PatternPad {
    Color = 0,
    Clamp = 1,
}

/// Vector path anti-aliasing quality (`PATH_CFG[1:0]`).
///
/// Note: raw encoding `2` (`UPPER`) is deliberately omitted because GC265 hardware rejects it.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Quality {
    Low1x = 0,
    Medium4x = 1,
    High16x = 3,
}

/// Vector path fill rule (`PATH_CFG[4]`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FillRule {
    NonZero = 0,
    EvenOdd = 1,
}

/// Vector path coordinate data format (`PATH_CFG[21:20]`).
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PathFormat {
    S8 = 0,
    S16 = 1,
    S32 = 2,
    Fp32 = 3,
}

/// 8-bit per channel RGBA color helper with GC265 `ABGR32`, premultiplied `ABGR32`,
/// and `L8` clear-word conversions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Rgba8 {
    pub r: u8,
    pub g: u8,
    pub b: u8,
    pub a: u8,
}

impl Rgba8 {
    #[inline]
    pub const fn new(r: u8, g: u8, b: u8, a: u8) -> Self {
        Self { r, g, b, a }
    }

    /// Construct a grayscale color with explicit 8-bit luminance and alpha.
    #[inline]
    pub const fn from_gray_alpha(luma: u8, alpha: u8) -> Self {
        Self {
            r: luma,
            g: luma,
            b: luma,
            a: alpha,
        }
    }

    /// Construct an opaque grayscale color from a 4-bit luminance (`0..=15` -> `luma4 * 17`).
    #[inline]
    pub const fn from_gray4(luma4: u8) -> Self {
        let y = (luma4 & 0x0F) * 17;
        Self::from_gray_alpha(y, 255)
    }

    /// Construct a grayscale color from a 4-bit luminance (`0..=15`) and 8-bit alpha.
    #[inline]
    pub const fn from_gray4_alpha(luma4: u8, alpha: u8) -> Self {
        let y = (luma4 & 0x0F) * 17;
        Self::from_gray_alpha(y, alpha)
    }

    /// Pack straight (non-premultiplied) color as GC265 `ABGR32` (`0xAABBGGRR`).
    #[inline]
    pub const fn to_abgr32(self) -> u32 {
        ((self.a as u32) << 24)
            | ((self.b as u32) << 16)
            | ((self.g as u32) << 8)
            | (self.r as u32)
    }

    /// Pack alpha-premultiplied color as GC265 `ABGR32` (`0xAABBGGRR`), required by
    /// `vg_lite_draw` vector path fills when compositing with `BlendMode::SrcOver`.
    #[inline]
    pub const fn to_abgr32_premul(self) -> u32 {
        let a = self.a as u32;
        let r = ((self.r as u32) * a + 127) / 255;
        let g = ((self.g as u32) * a + 127) / 255;
        let b = ((self.b as u32) * a + 127) / 255;
        (a << 24) | (b << 16) | (g << 8) | r
    }

    /// Pack color as the GC265 `L8` clear word `Y | (Y << 24)`.
    #[inline]
    pub const fn to_l8_clear_word(self) -> u32 {
        let y = if self.r == self.g && self.g == self.b {
            self.r as u32
        } else {
            ((self.r as u32) * 77 + (self.g as u32) * 150 + (self.b as u32) * 29) >> 8
        };
        y | (y << 24)
    }
}

/// Render target surface descriptor (bus-addressed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SurfaceDesc {
    pub bus_addr: u32,
    pub width: u16,
    pub height: u16,
    pub stride: u32,
    pub format: TargetFormat,
}

impl SurfaceDesc {
    /// Full bounding rectangle `(0, 0, width, height)` of this surface.
    #[inline]
    pub const fn bounds(&self) -> Rect {
        Rect {
            x: 0,
            y: 0,
            w: self.width as i32,
            h: self.height as i32,
        }
    }
}

/// Source image / glyph atlas / gradient ramp descriptor (bus-addressed).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SourceDesc {
    pub bus_addr: u32,
    pub width: u16,
    pub height: u16,
    pub stride: u32,
    pub format: SourceFormat,
    pub premultiplied: bool,
}

/// Integer axis-aligned screen rectangle (`x, y` origin; `w, h` dimensions).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct Rect {
    pub x: i32,
    pub y: i32,
    pub w: i32,
    pub h: i32,
}

impl Rect {
    #[inline]
    pub const fn new(x: i32, y: i32, w: i32, h: i32) -> Self {
        Self { x, y, w, h }
    }

    #[inline]
    pub const fn right(self) -> i32 {
        self.x.saturating_add(self.w)
    }

    #[inline]
    pub const fn bottom(self) -> i32 {
        self.y.saturating_add(self.h)
    }

    #[inline]
    pub const fn is_empty(self) -> bool {
        self.w <= 0 || self.h <= 0
    }

    /// Return the intersection of two rectangles, or `None` if disjoint/empty.
    #[inline]
    pub fn intersect(self, other: Self) -> Option<Self> {
        if self.is_empty() || other.is_empty() {
            return None;
        }
        let x0 = self.x.max(other.x);
        let y0 = self.y.max(other.y);
        let x1 = self.right().min(other.right());
        let y1 = self.bottom().min(other.bottom());
        if x1 > x0 && y1 > y0 {
            Some(Self {
                x: x0,
                y: y0,
                w: x1 - x0,
                h: y1 - y0,
            })
        } else {
            None
        }
    }
}
