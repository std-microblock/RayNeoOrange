#![no_std]
//! Dual-eye `IV654DSF` display, `MAX77713` supply, `LCDC`/`QSPI` driver, and binocular disparity.
//!
//! Hardware compliance verified against `BesDisplay.cs` (`0x401C_0000` LCDC, `0x4000_9000`
//! `DISPLAY_SPI`, `0x4008_9000` `BesPanelPins`) and `best1700-ap.repl`.

pub mod canvas;
pub mod driver;

pub use canvas::{
    CANVAS_BUFFER_BYTES, Gray4Canvas, MAX_HW_SHIFT_BYTES, StereoCanvas, StereoFramebuffer,
    ViewportCanvas, take_stereo_buffers,
};
pub use driver::{DisplayController, DisplayError, DisplayInfo, orange_irq_display};

/// Physical panel width per eye in pixels (`IV654DSF`).
pub const PANEL_WIDTH: usize = 540;
/// Physical panel height per eye in pixels (`IV654DSF`).
pub const PANEL_HEIGHT: usize = 280;

/// Active logical viewport width per eye in pixels.
pub const VIEWPORT_WIDTH: usize = 540;
/// Active logical viewport height per eye in pixels (default row window `60..=279`).
pub const VIEWPORT_HEIGHT: usize = 220;

/// Default top row of the active 220-row window (`60..=279`).
pub const DEFAULT_FIRST_ROW: u16 = 60;
/// Default bottom row (inclusive) of the active 220-row window.
pub const DEFAULT_LAST_ROW: u16 = 279;
/// Maximum valid starting row for a 220-row viewport (`280 - 220 = 60`).
pub const MAX_FIRST_ROW: u16 = (PANEL_HEIGHT - VIEWPORT_HEIGHT) as u16;

/// Visible packed bytes per row (`540 / 2 = 270`, 2 pixels per byte in 4-bit grayscale).
pub const VISIBLE_BYTES_PER_ROW: usize = VIEWPORT_WIDTH / 2;
/// Left horizontal margin in bytes (`16` bytes = `32` pixels) for parallax & IMU X-shift.
pub const MARGIN_LEFT_BYTES: usize = 16;
/// Right horizontal margin in bytes (`18` bytes = `36` pixels; pads row stride to 16-byte aligned `304`).
pub const MARGIN_RIGHT_BYTES: usize = 18;
/// Left margin in pixels.
pub const MARGIN_LEFT_PX: usize = MARGIN_LEFT_BYTES * 2;
/// 16-byte aligned row stride in bytes (`270 + 16 + 18 = 304`) so every scanline supports aligned `ldmia`/`strd` packing and burst LCDC DMA.
pub const STRIDE: usize = VISIBLE_BYTES_PER_ROW + MARGIN_LEFT_BYTES + MARGIN_RIGHT_BYTES;

/// Expected silicon ID from `IV654DSF` register `0x34`.
pub const PANEL_SILICON_ID: u8 = 0x87;
/// Default panel brightness register (`0x3E`) value.
pub const DEFAULT_BRIGHTNESS: u8 = 200;

/// Left or right optical eye identifier.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Eye {
    Left,
    Right,
}

/// Binocular convergence / virtual focal-plane preset.
///
/// Positive disparity shifts the left eye image right (`+d`) and the right eye image left (`-d`)
/// (nasal convergence), bringing the apparent virtual display closer to the wearer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DistancePreset {
    /// Virtual plane ~1.5 m (`+10` px per eye).
    Near,
    /// Virtual plane ~2.5 m (`+4` px per eye, comfortable HUD default).
    #[default]
    Medium,
    /// Virtual plane ~5.0 m / optical infinity (`0` px disparity; enables single-pass mono scanout).
    Far,
    /// Custom per-eye disparity in pixels, clamped to `-16..=16`.
    Custom(i8),
}

impl DistancePreset {
    /// Per-eye horizontal convergence shift in pixels (`-16..=16`).
    #[inline]
    pub const fn disparity_px(self) -> i8 {
        match self {
            DistancePreset::Near => 10,
            DistancePreset::Medium => 4,
            DistancePreset::Far => 0,
            DistancePreset::Custom(px) => {
                if px < -16 {
                    -16
                } else if px > 16 {
                    16
                } else {
                    px
                }
            }
        }
    }

    /// Horizontal shift applied to the left eye in pixels (`+disparity_px`).
    #[inline]
    pub const fn left_shift_px(self) -> i16 {
        self.disparity_px() as i16
    }

    /// Horizontal shift applied to the right eye in pixels (`-disparity_px`).
    #[inline]
    pub const fn right_shift_px(self) -> i16 {
        -(self.disparity_px() as i16)
    }

    /// Cycle between standard presets (`Near -> Medium -> Far -> Near`).
    #[inline]
    pub const fn next(self) -> Self {
        match self {
            DistancePreset::Near => DistancePreset::Medium,
            DistancePreset::Medium => DistancePreset::Far,
            DistancePreset::Far => DistancePreset::Near,
            DistancePreset::Custom(_) => DistancePreset::Medium,
        }
    }

    /// Human-readable preset label for HUD banners.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            DistancePreset::Near => "NEAR 1.5m",
            DistancePreset::Medium => "MED 2.5m",
            DistancePreset::Far => "FAR 5.0m",
            DistancePreset::Custom(_) => "CUSTOM",
        }
    }

    /// Compact distance string for top status bar.
    #[inline]
    pub const fn short_label(self) -> &'static str {
        match self {
            DistancePreset::Near => "1.5m",
            DistancePreset::Medium => "2.5m",
            DistancePreset::Far => "5.0m",
            DistancePreset::Custom(_) => "CUST",
        }
    }
}
