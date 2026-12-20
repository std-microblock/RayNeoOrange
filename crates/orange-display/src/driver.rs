//! Hardware driver for dual `IV654DSF` micro-LED panels, `MAX77713` pixel supply,
//! `DISPLAY_SPI` (`0x4000_9000`), and `LCDC` (`0x401C_0000`, NVIC 27).
//!
//! Implements the full BEST1700 / RayNeo iO real-silicon bring-up, rail sequencing,
//! mandatory current-limit (`0x3D = 0x31`) and voltage (`0x10 = 0x25` / 1850 mV)
//! safety gates, and clean shutdown order while keeping 100% compatibility with
//! `BesDisplay.cs` in Renode.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicU32, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use orange_hal::gpio;
use orange_hal::i2c::{BesI2c, I2cBus};
use orange_hal::silicon::{self, BoardVersion, PinPull};
use orange_hal::time;
use orange_pac::{base, i2c_addr, irq, mem, modify32, nvic_enable, pins, read8, read32, write32};

use crate::{
    DEFAULT_BRIGHTNESS, DEFAULT_FIRST_ROW, DEFAULT_LAST_ROW, DistancePreset, Eye, Gray4Canvas,
    MAX_FIRST_ROW, MARGIN_LEFT_BYTES, PANEL_HEIGHT, PANEL_SILICON_ID, STRIDE, StereoFramebuffer,
    VIEWPORT_HEIGHT, VIEWPORT_WIDTH,
};

// ============================================================================
// Register Offsets & Constants (Real Silicon + BesDisplay.cs Verified)
// ============================================================================

// Board version 0 dual-QSPI pins
const PIN_CS_RIGHT_V0: u8 = 0x58;
const PIN_QSPI_LEFT_CLK: u8 = 0x31;
const PIN_QSPI_RIGHT_V0_CLK: u8 = 0x59;

// DISPLAY_SPI (0x4000_9000 -> BesDisplay offset 0x1000..0x1FFF)
const SPI_DR: u32 = 0x08;
const SPI_SR: u32 = 0x0C;
const SPI_ICR: u32 = 0x20;
const SPI_TXCR: u32 = 0x30;
const SPI_SR_TFE: u32 = 1 << 0; // TX FIFO empty
const SPI_SR_TNF: u32 = 1 << 1; // TX FIFO not full
const SPI_SR_RNE: u32 = 1 << 2; // RX FIFO not empty
const SPI_SR_BSY: u32 = 1 << 4; // Controller busy

// IV654DSF QSPI/SPI opcodes & registers (display.md §2)
const PANEL_CMD_ROW_WINDOW: u8 = 0x02;
const PANEL_CMD_WRITE: u8 = 0x18;
const PANEL_CMD_READ: u8 = 0x19;
const PANEL_REG_FORMAT: u8 = 0x0B; // low nibble = 4 (4-bit 16-gray normal display)
const PANEL_REG_RIGHT_MIRROR: u8 = 0x17; // 0x02 on right eye only
const PANEL_REG_ROW_OFFSET: u8 = 0x18; // row_offset / 2 (0..=8)
const PANEL_REG_SILICON_ID: u8 = 0x34; // read-only 0x87
const PANEL_REG_COL_OFFSET: u8 = 0x35; // (col_offset << 2) & 0xF0 (0x00..=0x40)
const PANEL_REG_LEFT_MIRROR: u8 = 0x36; // 0x01 on left eye only
const PANEL_REG_PIXEL_CURRENT: u8 = 0x3D; // MUST be 0x31 (restrict pixel current)
const PANEL_REG_BRIGHTNESS: u8 = 0x3E; // pixel current / brightness (0..=255)
const PANEL_CURRENT_LIMIT_SAFE: u8 = 0x31;

// MAX77713 pixel supply registers (display.md §4)
const MAX77713_REG_ENABLE: u8 = 0x0C;
const MAX77713_REG_VOLTAGE: u8 = 0x10;
const MAX77713_REG_LIMITS: u8 = 0x11;
const MAX77713_REG_CLOCK: u8 = 0x12;
const MAX77713_VOLTAGE_1850MV: u8 = 0x25; // 50 mV/step -> 1850 mV maximum allowed

// LCDC (0x401C_0000 -> BesDisplay offset 0x0000..0x0FFF)
const LCDC_SIZE_REG_058: u32 = 0x058;
const LCDC_GRA_SRC: u32 = 0x0C0; // Graphic layer frame source (Bus alias 0x21xxxxxx)
const LCDC_GRA_PITCH: u32 = 0x0E0; // Graphic layer row stride (302 bytes)
const LCDC_GRA_SIZE: u32 = 0x0EC; // Graphic layer active size ((rows << 16) | 90)
const LCDC_GRA_ZOOM: u32 = 0x0F0; // Graphic layer zoom size ((rows << 16) | 90)
const LCDC_SIZE_REG_118: u32 = 0x118;
const LCDC_IRQ_ENA: u32 = 0x1C0;
const LCDC_IRQ_STATUS: u32 = 0x1C4; // Write-0-to-Clear (W0C)
const LCDC_TRIGGER: u32 = 0x224;
const LCDC_QSPI_TRIG: u32 = 0x280;
const LCDC_QSPI_CMD: u32 = 0x284;
const LCDC_QSPI_DATA0: u32 = 0x288;
const LCDC_QSPI_DATA1: u32 = 0x28C;
const LCDC_QSPI_PORT_SEL: u32 = 0x2A8;

const LCDC_IRQ_QSPI_CMD_DONE: u32 = 1 << 18;
const LCDC_IRQ_FRAME_A: u32 = 0x0010_0000;
const LCDC_IRQ_FRAME_B: u32 = 0xCC00_4C00;
const LCDC_IRQ_FRAME_CLEAR: u32 = 0xCC70_4C00;
const LCDC_IRQ_ERRORS: u32 = 0x2201_A200;
const LCDC_IRQ_ENABLE_MASK: u32 = LCDC_IRQ_ERRORS | LCDC_IRQ_FRAME_A;

/// Width in LCDC RGB888 units (`540 / 6 = 90 = 0x5A`).
const LCDC_WIDTH_UNITS: u32 = (VIEWPORT_WIDTH / 6) as u32;
/// Factory data sector magic (`0x30FF_2000 + 0x1FFC`).
const FACTORY_MAGIC: u32 = 0x0135_011B;
/// Maximum time allowed for a single LCDC scanout pass (real transfer ~4 ms).
const SCANOUT_TIMEOUT_MS: u64 = 200;

/// DTCM `.bss` static all-zero buffer for the full-panel (`280 x 302`) initial clear frame.
/// Placed in `.bss` via `UnsafeCell` so LCDC DMA always reads valid AP SRAM (`0x211xxxxx`).
#[repr(C, align(32))]
struct BlackClearBuffer(UnsafeCell<[u8; PANEL_HEIGHT * STRIDE]>);

// SAFETY: The buffer is immutable all-zero memory after `.bss` zero-initialization.
unsafe impl Sync for BlackClearBuffer {}

static BLACK_CLEAR_BUF: BlackClearBuffer =
    BlackClearBuffer(UnsafeCell::new([0u8; PANEL_HEIGHT * STRIDE]));

/// Signal raised by `orange_irq_display` (NVIC 27) when LCDC completes a scanout.
static DISPLAY_DONE_SIGNAL: Signal<CriticalSectionRawMutex, u32> = Signal::new();
/// Cumulative count of hardware LCDC error interrupts observed in `orange_irq_display`.
static LCDC_ERROR_COUNT: AtomicU32 = AtomicU32::new(0);

/// NVIC 27 (`irq::DISPLAY`) interrupt handler bound in `orange-boot`'s vector table.
///
/// Clears LCDC status bits using Write-0-to-Clear (`0x1C4`) and wakes [`DisplayController::present_async`].
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_display() {
    unsafe {
        let status = read32(base::LCDC + LCDC_IRQ_STATUS);
        let ena = read32(base::LCDC + LCDC_IRQ_ENA);
        if (status & LCDC_IRQ_ERRORS) != 0 {
            write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_ERRORS);
            LCDC_ERROR_COUNT.fetch_add(1, Ordering::Relaxed);
        }
        if (status & LCDC_IRQ_FRAME_A) != 0 {
            // Clear frame completion flags (W0C) even if FRAME_B lags FRAME_A on silicon
            // so NVIC 27 can never spin in an uncleared interrupt storm.
            write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_FRAME_CLEAR);
            DISPLAY_DONE_SIGNAL.signal(status);
        } else {
            let leftover = status & ena;
            if leftover != 0 {
                write32(base::LCDC + LCDC_IRQ_STATUS, !leftover);
            }
        }
    }
}

/// Errors that may occur during display initialization or scanout.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DisplayError {
    /// Display power rails are currently turned off.
    PoweredOff,
    /// Panel silicon ID mismatch (expected `0x87`).
    UnexpectedPanelId { left: u8, right: u8 },
    /// Invalid panel row window (`first > last` or `last >= 280`).
    InvalidRowWindow,
    /// Timed out waiting for LCDC scanout completion.
    ScanoutTimeout,
    /// Panel register configuration or mandatory safety read-back failed before pixel power-up.
    PanelSetupFailed,
    /// Timed out waiting for an LCDC QSPI command completion.
    CommandTimeout,
}

/// Hardware probe report captured during [`DisplayController::init`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DisplayInfo {
    /// I2C bus where MAX77713 (`0x70`) responded, or `None` if unpopulated (e.g., Renode).
    pub supply_bus: Option<I2cBus>,
    /// Silicon ID read from left `IV654DSF` (`0x87` on valid panel / Renode).
    pub left_panel_id: u8,
    /// Silicon ID read from right `IV654DSF` (`0x87` on valid panel / Renode).
    pub right_panel_id: u8,
    /// Hardware board revision probed via PMU GPADC (`-1..=4`; defaults to `4` in Renode).
    pub board_version: i8,
}

impl DisplayInfo {
    /// Return the probed signed hardware board revision (`-1..=4`).
    #[inline]
    pub const fn board_version(&self) -> i8 {
        self.board_version
    }
}

#[derive(Debug, Clone, Copy)]
struct PanelOffsets {
    col: [u8; 2], // 0..=16, default 8 -> reg 0x35 = (col << 2) & 0xF0 = 0x20
    row: [u8; 2], // 0..=16 even, default 8 -> reg 0x18 = row / 2 = 4
}

impl Default for PanelOffsets {
    fn default() -> Self {
        Self {
            col: [8, 8],
            row: [8, 8],
        }
    }
}

/// Dual-eye `IV654DSF` display controller for RayNeo iO / BEST1700.
pub struct DisplayController {
    powered: bool,
    lcdc_configured: bool,
    board: BoardVersion,
    offsets: PanelOffsets,
    info: DisplayInfo,
    brightness: u8,
    distance: DistancePreset,
    first_row: u16,
    last_row: u16,
    presented_first_row: u16,
    presented_last_row: u16,
    hw_rows_programmed: Option<u16>,
    armed_right_span: Option<(u16, u16)>,
    streaming: bool,
    last_scanout_end_us: u64,
    last_scan_us: u32,
    has_presented: bool,
    force_full_scanout: bool,
    frame_count: u32,
}

impl DisplayController {
    /// Probe board revision, safely power on both `IV654DSF` panels, verify silicon ID `0x87`,
    /// configure mirror/format/offset/current-limit/brightness registers with read-back checks,
    /// initialize `MAX77713` pixel supply, program LCDC layer + NVIC 27, send an initial black
    /// clear frame, and set the default `60..=279` active row window.
    pub fn init() -> Result<Self, DisplayError> {
        let mut ctrl = Self {
            powered: false,
            lcdc_configured: false,
            board: BoardVersion::fallback_default(),
            offsets: PanelOffsets::default(),
            info: DisplayInfo {
                supply_bus: None,
                left_panel_id: 0,
                right_panel_id: 0,
                board_version: BoardVersion::fallback_default().as_i8(),
            },
            brightness: DEFAULT_BRIGHTNESS,
            distance: DistancePreset::Medium,
            first_row: DEFAULT_FIRST_ROW,
            last_row: DEFAULT_LAST_ROW,
            presented_first_row: 0,
            presented_last_row: 0,
            hw_rows_programmed: None,
            armed_right_span: None,
            streaming: false,
            last_scanout_end_us: 0,
            last_scan_us: 0,
            has_presented: false,
            force_full_scanout: true,
            frame_count: 0,
        };

        ctrl.power_on()?;
        Ok(ctrl)
    }

    /// Execute the full BEST1700 / `IV654DSF` + `MAX77713` power-on sequence (`display.md` §1–§5).
    pub fn power_on(&mut self) -> Result<(), DisplayError> {
        // Step 1: Cut pixel supply (0x2B) LOW immediately before touching pad muxes.
        gpio::set_output(pins::PANEL_PIXEL_EN, false);
        silicon::configure_pad(pins::PANEL_PIXEL_EN, 0, PinPull::None);

        // Step 2: Probe BoardVersion via PMU GPADC (defaults cleanly to version 4 in Renode).
        self.board = silicon::probe_board_version();
        self.info.board_version = self.board.as_i8();
        self.info.supply_bus = None;
        self.offsets = load_factory_offsets();

        // Put QSPI / CS / supply / reset pads into their safe baseline state.
        self.enter_safe_pad_state();

        // Step 3: Sequence resets high -> 1.8V -> 1.2V -> 5ms reset pulse low -> 5ms high.
        gpio::write_pin(pins::PANEL_RST_LEFT, true);
        gpio::write_pin(pins::PANEL_RST_RIGHT, true);
        time::delay_ms(1);
        gpio::write_pin(pins::PANEL_1V8_EN, true);
        time::delay_ms(1);
        gpio::write_pin(pins::PANEL_1V2_EN, true);
        time::delay_ms(1);

        gpio::write_pin(pins::PANEL_RST_LEFT, false);
        gpio::write_pin(pins::PANEL_RST_RIGHT, false);
        time::delay_ms(5);
        gpio::write_pin(pins::PANEL_RST_LEFT, true);
        gpio::write_pin(pins::PANEL_RST_RIGHT, true);
        time::delay_ms(5);

        if self.board.uses_hw_spi_read() {
            silicon::enable_display_spi_controller();
        }
        // Panel logic internal boot settling time (display.md §3 step 5).
        time::delay_ms(160);

        // Step 4: Configure display power domain, PLL/clocks, LCDC core, and QSPI pads.
        silicon::enable_display_clocks();
        if !self.lcdc_configured {
            lcdc_init_core();
        }
        silicon::configure_display_qspi_pads(self.board.as_i8());
        if self.board.uses_dual_qspi() {
            silicon::enable_display_dual_qspi_clock();
        }

        // Step 5: Probe left & right panel silicon IDs (0x34 -> 0x87) independently.
        let left_id = self.read_panel_reg(Eye::Left, PANEL_REG_SILICON_ID);
        let right_id = self.read_panel_reg(Eye::Right, PANEL_REG_SILICON_ID);
        self.info.left_panel_id = left_id;
        self.info.right_panel_id = right_id;

        if left_id != PANEL_SILICON_ID || right_id != PANEL_SILICON_ID {
            self.power_off();
            return Err(DisplayError::UnexpectedPanelId {
                left: left_id,
                right: right_id,
            });
        }

        // Step 6: Program mirror, 4-bit format, offsets, mandatory 0x3D=0x31 limit, and brightness,
        // then verify read-backs BEFORE ever enabling the high-voltage pixel rail.
        let (limit_l, limit_r) = match self.configure_panel_registers() {
            Ok(limits) => limits,
            Err(e) => {
                self.power_off();
                return Err(e);
            }
        };
        if limit_l != PANEL_CURRENT_LIMIT_SAFE || limit_r != PANEL_CURRENT_LIMIT_SAFE {
            self.power_off();
            return Err(DisplayError::PanelSetupFailed);
        }

        // Step 7: Probe & configure MAX77713 pixel supply (0x70 on preferred bus then fallback).
        // If MAX77713 is absent (e.g., Renode), 0x2B stays LOW safely and init continues.
        let supply_bus = self.configure_max77713_pixel_supply();
        self.info.supply_bus = supply_bus;
        if supply_bus.is_some() {
            time::delay_ms(2);
        }

        // Step 8: Configure LCDC graphic layer + NVIC 27, send a full 280-row black clear frame,
        // and program the active logical row window (default 60..=279).
        if !self.lcdc_configured {
            lcdc_init_layer();
            self.lcdc_configured = true;
        } else {
            unsafe {
                write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_FRAME_CLEAR);
                write32(base::LCDC + LCDC_IRQ_ENA, LCDC_IRQ_ENABLE_MASK);
            }
        }
        nvic_enable(irq::DISPLAY, 0x60);

        if let Err(e) = self.send_initial_black_clear() {
            self.lcdc_configured = false;
            self.power_off();
            return Err(e);
        }
        self.has_presented = false;
        self.force_full_scanout = true;
        self.presented_first_row = 0;
        self.presented_last_row = 0;
        self.hw_rows_programmed = None;
        self.armed_right_span = None;

        self.powered = true;
        let rows = self.active_rows();
        lcdc_program_rows(rows);
        self.hw_rows_programmed = Some(rows);
        if let Err(e) = self.write_row_window_hw(self.first_row, self.last_row) {
            self.power_off();
            return Err(e);
        }

        // Gate display clocks off while idle between frames (re-enabled on each frame/cmd).
        self.streaming = false;
        silicon::disable_display_clocks();

        orange_hal::log_println!(
            "[DISP] IV654DSF ready | rev={} (adc={:?}) | L=0x{:02X} R=0x{:02X} lim=0x{:02X}/0x{:02X} | MAX77713={:?} | win={}..={} | br={}",
            self.board.as_i8(),
            self.board.voltage_mv,
            self.info.left_panel_id,
            self.info.right_panel_id,
            limit_l,
            limit_r,
            self.info.supply_bus,
            self.first_row,
            self.last_row,
            self.brightness,
        );

        Ok(())
    }

    /// Safely power down both panels following `display.md` §3 exact shutdown order:
    /// pixel supply (`0x2B`) low -> 1 ms -> 1.8 V off -> 1 ms -> 1.2 V off -> 1 ms ->
    /// resets low -> chip selects low -> display clocks off.
    pub fn power_off(&mut self) {
        gpio::set_output(pins::PANEL_PIXEL_EN, false);
        time::delay_ms(1);

        gpio::set_output(pins::PANEL_1V8_EN, false);
        time::delay_ms(1);

        gpio::set_output(pins::PANEL_1V2_EN, false);
        time::delay_ms(1);

        gpio::set_output(pins::PANEL_RST_LEFT, false);
        gpio::set_output(pins::PANEL_RST_RIGHT, false);

        // Drive chip selects LOW so no voltage leaks into unpowered panels.
        self.select_eyes(true, true);

        // Only touch LCDC MMIO registers while LCDC clocks are active & out of reset
        // (writing 0x401C_xxxx after disable_display_clocks() causes an AHB bus hang / BusFault
        // on real BEST1700 silicon).
        if self.streaming || silicon::display_clocks_active() {
            if silicon::display_clocks_active() {
                unsafe {
                    write32(base::LCDC + LCDC_IRQ_ENA, 0);
                    write32(base::LCDC + LCDC_IRQ_STATUS, 0);
                }
            }
            self.streaming = false;
            silicon::disable_display_clocks();
        }
        self.hw_rows_programmed = None;
        self.armed_right_span = None;
        self.force_full_scanout = true;
        self.powered = false;
    }

    /// Hardware probe information collected at initialization.
    #[inline]
    pub const fn info(&self) -> DisplayInfo {
        self.info
    }

    /// Signed hardware board revision (`-1..=4`).
    #[inline]
    pub const fn board_version(&self) -> i8 {
        self.board.as_i8()
    }

    /// Returns `true` if the panel power rails are currently active.
    #[inline]
    pub const fn is_powered(&self) -> bool {
        self.powered
    }

    /// Number of presented frames since initialization.
    #[inline]
    pub const fn frame_count(&self) -> u32 {
        self.frame_count
    }

    /// Elapsed microseconds of the most recent per-eye LCDC QSPI scanout pass.
    #[inline]
    pub const fn last_scan_us(&self) -> u32 {
        self.last_scan_us
    }

    /// Active brightness register level (`0..=255`).
    #[inline]
    pub const fn brightness(&self) -> u8 {
        self.brightness
    }

    /// Set panel brightness (`0..=255`, IV654DSF register `0x3E`) on both eyes.
    pub fn set_brightness(&mut self, level: u8) {
        self.brightness = level;
        if !self.powered {
            return;
        }
        let was_streaming = self.streaming;
        if !was_streaming {
            silicon::enable_display_clocks();
        }
        if self.last_scanout_end_us != 0 {
            let elapsed = time::now_us().wrapping_sub(self.last_scanout_end_us);
            if elapsed < 100 {
                time::delay_us((100 - elapsed) as u32);
            }
        }
        let _ = self.write_panel_reg_both(PANEL_REG_BRIGHTNESS, level);
        self.last_scanout_end_us = time::now_us();
        if !was_streaming {
            silicon::disable_display_clocks();
        }
    }

    /// Keep display clocks continuously enabled across back-to-back pipelined frames,
    /// eliminating per-frame clock gate/settle delays. Pair with [`Self::end_streaming`].
    pub fn begin_streaming(&mut self) {
        if self.powered && !self.streaming {
            silicon::enable_display_clocks();
            self.streaming = true;
        }
    }

    /// Release streaming display clock hold and gate display clocks off for idle / Fast OTA.
    pub fn end_streaming(&mut self) {
        if self.streaming {
            self.streaming = false;
            silicon::disable_display_clocks();
        }
    }

    /// Current binocular convergence distance preset.
    #[inline]
    pub const fn distance(&self) -> DistancePreset {
        self.distance
    }

    /// Set the global binocular distance / convergence preset applied via LCDC stride offset.
    #[inline]
    pub fn set_distance(&mut self, preset: DistancePreset) {
        if self.distance != preset {
            self.distance = preset;
            // Changing convergence shifts all 220 rows horizontally; force one full scanout.
            self.force_full_scanout = true;
        }
    }

    /// Current active hardware row window `(first_row, last_row)`.
    #[inline]
    pub const fn row_window(&self) -> (u16, u16) {
        (self.first_row, self.last_row)
    }

    /// Program the hardware IV654DSF row window (`0 <= first_row <= last_row < 280`) via LCDC QSPI.
    pub fn set_row_window(&mut self, first_row: u16, last_row: u16) -> Result<(), DisplayError> {
        if first_row > last_row || last_row >= PANEL_HEIGHT as u16 {
            return Err(DisplayError::InvalidRowWindow);
        }
        self.first_row = first_row;
        self.last_row = last_row;
        if !self.powered {
            return Ok(());
        }

        let was_streaming = self.streaming;
        if !was_streaming {
            silicon::enable_display_clocks();
        }
        let rows = self.active_rows();
        lcdc_program_rows(rows);
        self.hw_rows_programmed = Some(rows);
        self.armed_right_span = None;
        self.force_full_scanout = true;
        let res = self.write_row_window_hw(first_row, last_row);
        if !was_streaming {
            silicon::disable_display_clocks();
        }
        res
    }

    /// Convenience helper for zero-cost hardware vertical positioning / IMU Y-shift.
    ///
    /// Clamps `top_row` to `0..=60` and sets a full `220`-row window `top_row..=(top_row + 219)`.
    #[inline]
    pub fn set_vertical_offset(&mut self, top_row: u16) -> Result<(), DisplayError> {
        let clamped = top_row.min(MAX_FIRST_ROW);
        self.set_row_window(clamped, clamped + (VIEWPORT_HEIGHT as u16) - 1)
    }

    /// Synchronously present a single [`Gray4Canvas`] to both eyes using the current
    /// [`DistancePreset`] convergence offset.
    pub fn present_mono(&mut self, canvas: &Gray4Canvas) -> Result<(), DisplayError> {
        self.present_shifted(
            canvas,
            canvas,
            self.distance.left_shift_px(),
            self.distance.right_shift_px(),
        )
    }

    /// Asynchronously present a single [`Gray4Canvas`] to both eyes using `orange_irq_display`.
    pub async fn present_mono_async(&mut self, canvas: &Gray4Canvas) -> Result<(), DisplayError> {
        self.present_shifted_async(
            canvas,
            canvas,
            self.distance.left_shift_px(),
            self.distance.right_shift_px(),
        )
        .await
    }

    /// Synchronously present a stereo pair `(left, right)` using the active [`DistancePreset`].
    pub fn present(
        &mut self,
        left: &Gray4Canvas,
        right: &Gray4Canvas,
    ) -> Result<(), DisplayError> {
        self.present_shifted(
            left,
            right,
            self.distance.left_shift_px(),
            self.distance.right_shift_px(),
        )
    }

    /// Asynchronously present a stereo pair `(left, right)` using the active [`DistancePreset`]
    /// and awaiting NVIC 27 (`orange_irq_display`) completion.
    pub async fn present_async(
        &mut self,
        left: &Gray4Canvas,
        right: &Gray4Canvas,
    ) -> Result<(), DisplayError> {
        self.present_shifted_async(
            left,
            right,
            self.distance.left_shift_px(),
            self.distance.right_shift_px(),
        )
        .await
    }

    /// Synchronously present a [`StereoFramebuffer`] using the active [`DistancePreset`].
    #[inline]
    pub fn present_stereo(&mut self, fb: &StereoFramebuffer) -> Result<(), DisplayError> {
        self.present(&fb.left, &fb.right)
    }

    /// Asynchronously present a [`StereoFramebuffer`] using the active [`DistancePreset`].
    #[inline]
    pub async fn present_stereo_async(
        &mut self,
        fb: &StereoFramebuffer,
    ) -> Result<(), DisplayError> {
        self.present_async(&fb.left, &fb.right).await
    }

    /// Synchronously present `(left, right)` with zero additional hardware shift.
    #[inline]
    pub fn present_direct(
        &mut self,
        left: &Gray4Canvas,
        right: &Gray4Canvas,
    ) -> Result<(), DisplayError> {
        self.present_shifted(left, right, 0, 0)
    }

    /// Asynchronously present `(left, right)` with zero additional hardware shift.
    #[inline]
    pub async fn present_direct_async(
        &mut self,
        left: &Gray4Canvas,
        right: &Gray4Canvas,
    ) -> Result<(), DisplayError> {
        self.present_shifted_async(left, right, 0, 0).await
    }

    /// Synchronously scan out `(left, right)` with explicit per-eye horizontal pixel shifts
    /// (applied via zero-cost LCDC source pointer offset within the `302`-byte stride).
    pub fn present_shifted(
        &mut self,
        left: &Gray4Canvas,
        right: &Gray4Canvas,
        left_shift_px: i16,
        right_shift_px: i16,
    ) -> Result<(), DisplayError> {
        if !self.powered {
            return Err(DisplayError::PoweredOff);
        }

        let left_ptr = left.scanout_ptr(left_shift_px) as usize;
        let right_ptr = right.scanout_ptr(right_shift_px) as usize;
        let left_src = to_lcdc_bus_addr(left_ptr as u32);
        let right_src = to_lcdc_bus_addr(right_ptr as u32);
        let rows = self.active_rows();
        let bytes = (rows as usize) * STRIDE;

        silicon::dcache_clean_range(left_ptr, bytes);
        if right_ptr != left_ptr {
            silicon::dcache_clean_range(right_ptr, bytes);
        }

        let was_streaming = self.streaming;
        if !was_streaming {
            silicon::enable_display_clocks();
        }
        let res = self.scanout_frame_sync(left_src, right_src, self.first_row, rows);
        let clear_res = if res.is_ok() {
            self.clear_vacated_rows_sync(self.first_row, self.first_row + rows.saturating_sub(1))
        } else {
            Ok(())
        };
        if !was_streaming {
            silicon::disable_display_clocks();
        }

        res?;
        clear_res?;
        self.presented_first_row = self.first_row;
        self.presented_last_row = self.first_row + rows.saturating_sub(1);
        self.has_presented = true;
        self.force_full_scanout = false;
        self.frame_count = self.frame_count.wrapping_add(1);
        Ok(())
    }

    /// Asynchronously scan out `(left, right)` with explicit per-eye horizontal pixel shifts,
    /// yielding to Embassy while awaiting LCDC NVIC 27 completion.
    pub async fn present_shifted_async(
        &mut self,
        left: &Gray4Canvas,
        right: &Gray4Canvas,
        left_shift_px: i16,
        right_shift_px: i16,
    ) -> Result<(), DisplayError> {
        if !self.powered {
            return Err(DisplayError::PoweredOff);
        }

        let left_ptr = left.scanout_ptr(left_shift_px) as usize;
        let right_ptr = right.scanout_ptr(right_shift_px) as usize;
        let left_src = to_lcdc_bus_addr(left_ptr as u32);
        let right_src = to_lcdc_bus_addr(right_ptr as u32);
        let rows = self.active_rows();
        let bytes = (rows as usize) * STRIDE;

        silicon::dcache_clean_range(left_ptr, bytes);
        if right_ptr != left_ptr {
            silicon::dcache_clean_range(right_ptr, bytes);
        }

        let was_streaming = self.streaming;
        if !was_streaming {
            silicon::enable_display_clocks();
        }
        let res = self
            .scanout_frame_async(left_src, right_src, self.first_row, rows)
            .await;
        let clear_res = if res.is_ok() {
            self.clear_vacated_rows_async(self.first_row, self.first_row + rows.saturating_sub(1))
                .await
        } else {
            Ok(())
        };
        if !was_streaming {
            silicon::disable_display_clocks();
        }

        res?;
        clear_res?;
        self.presented_first_row = self.first_row;
        self.presented_last_row = self.first_row + rows.saturating_sub(1);
        self.has_presented = true;
        self.force_full_scanout = false;
        self.frame_count = self.frame_count.wrapping_add(1);
        Ok(())
    }

    /// Asynchronously scan out a single eye (`Eye::Left` or `Eye::Right`) with the active
    /// [`DistancePreset`] horizontal shift, designed for concurrent `join()` pipelining with
    /// GC265 GPU rendering of the opposite eye.
    pub async fn present_eye_async(
        &mut self,
        eye: Eye,
        canvas: &Gray4Canvas,
    ) -> Result<(), DisplayError> {
        self.present_eye_rows_async(eye, canvas, 0, self.active_rows())
            .await
    }

    /// Asynchronously scan out a vertical sub-window `[y_start .. y_start + y_rows)` of a single
    /// eye (`Eye::Left` or `Eye::Right`) over LCDC QSPI.
    ///
    /// On the first frame after [`Self::power_on`], automatically promotes to the full active row
    /// window (`0..active_rows()`) so both physical `IV654DSF` panels and `BesDisplay` latch the
    /// complete 220-row logical viewport. On subsequent frames, scanning only the dirty row span
    /// (union of current + previous frame rows so newly cleared rows are erased to black with zero
    /// ghosting) proportionally cuts QSPI transfer time (`~24 us / row`).
    pub async fn present_eye_rows_async(
        &mut self,
        eye: Eye,
        canvas: &Gray4Canvas,
        y_start: u16,
        y_rows: u16,
    ) -> Result<(), DisplayError> {
        if !self.powered {
            return Err(DisplayError::PoweredOff);
        }

        let full_rows = self.active_rows();
        let (eff_y0, eff_rows) =
            if !self.has_presented || self.force_full_scanout || y_start >= full_rows || y_rows == 0
            {
                (0u16, full_rows)
            } else {
                // Align to 2-row boundaries matching IV654DSF row-offset granularity.
                let y0 = y_start & !1;
                let y1 = (y_start.saturating_add(y_rows).saturating_add(1) & !1).min(full_rows);
                (y0, y1.saturating_sub(y0).max(2.min(full_rows)))
            };

        let shift_px = match eye {
            Eye::Left => self.distance.left_shift_px(),
            Eye::Right => self.distance.right_shift_px(),
        };
        let ptr = (canvas.scanout_ptr(shift_px) as usize) + (eff_y0 as usize) * STRIDE;
        let src_bus = to_lcdc_bus_addr(ptr as u32);
        let panel_first = self.first_row.saturating_add(eff_y0);
        let full_last_row = self.first_row.saturating_add(full_rows.saturating_sub(1));
        silicon::dcache_clean_range(ptr, (eff_rows as usize) * STRIDE);

        let was_streaming = self.streaming;
        if !was_streaming {
            silicon::enable_display_clocks();
        }

        let scan_t0 = time::now_us();

        // Honor IV654DSF >= 100 us CS gap before any QSPI command or scanout transaction.
        if self.last_scanout_end_us != 0 {
            let elapsed = scan_t0.wrapping_sub(self.last_scanout_end_us);
            if elapsed < 100 {
                time::delay_us((100 - elapsed) as u32);
            }
        }

        // IV654DSF does NOT auto-reset its internal GRAM row counter on 0x2C (RAMWR) when
        // scanning a sub-window inside a 280-row panel; sending 0x2A before Left eye resets
        // BOTH panels' row counters simultaneously on shared-QSPI boards (rev >= 1).
        let span_key = (panel_first, eff_rows);
        let need_window = eye == Eye::Left
            || self.board.uses_dual_qspi()
            || self.armed_right_span != Some(span_key);
        let sync_res = if need_window {
            let r = self.program_row_window_hw(panel_first, eff_rows);
            self.armed_right_span = if r.is_ok() && eye == Eye::Left && !self.board.uses_dual_qspi()
            {
                Some(span_key)
            } else {
                None
            };
            r
        } else {
            self.armed_right_span = None;
            if self.hw_rows_programmed != Some(eff_rows) {
                lcdc_program_rows(eff_rows);
                self.hw_rows_programmed = Some(eff_rows);
            }
            Ok(())
        };

        let res = match sync_res {
            Ok(()) => {
                let r = self
                    .scanout_pass_async(eye == Eye::Left, eye == Eye::Right, src_bus)
                    .await;
                let end_us = time::now_us();
                self.last_scanout_end_us = end_us;
                self.last_scan_us = end_us.wrapping_sub(scan_t0) as u32;
                r
            }
            Err(e) => Err(e),
        };

        if !was_streaming {
            silicon::disable_display_clocks();
        }

        res?;
        if eye == Eye::Right {
            self.presented_first_row = self.first_row;
            self.presented_last_row = full_last_row;
            self.has_presented = true;
            self.force_full_scanout = false;
            self.frame_count = self.frame_count.wrapping_add(1);
        }
        Ok(())
    }

    #[inline]
    fn program_row_window_hw(&mut self, first_row: u16, rows: u16) -> Result<(), DisplayError> {
        let last_row = first_row.saturating_add(rows.saturating_sub(1));
        if self.hw_rows_programmed != Some(rows) {
            lcdc_program_rows(rows);
            self.hw_rows_programmed = Some(rows);
        }
        self.write_row_window_hw(first_row, last_row)?;
        time::delay_us(2);
        Ok(())
    }

    #[inline]
    fn active_rows(&self) -> u16 {
        let win_rows = self.last_row.saturating_sub(self.first_row).saturating_add(1);
        win_rows.min(VIEWPORT_HEIGHT as u16)
    }

    // ========================================================================
    // Internal Hardware Bring-Up, Panel Register, MAX77713, & Scanout Helpers
    // ========================================================================

    #[inline]
    fn right_cs_pin(&self) -> u8 {
        if self.board.uses_dual_qspi() {
            PIN_CS_RIGHT_V0
        } else {
            pins::PANEL_CS_RIGHT
        }
    }

    /// Assert/deassert active-low panel chip selects (`0x30` left, `0x37` or `0x58` right).
    #[inline]
    fn select_eyes(&self, left_active: bool, right_active: bool) {
        gpio::write_pin(pins::PANEL_CS_LEFT, !left_active);
        gpio::write_pin(self.right_cs_pin(), !right_active);
    }

    #[inline]
    fn route_qspi_port(&self, right_only: bool) {
        if self.board.uses_dual_qspi() {
            unsafe {
                write32(
                    base::LCDC + LCDC_QSPI_PORT_SEL,
                    if right_only { 0x4701 } else { 0x4702 },
                );
            }
        }
    }

    fn enter_safe_pad_state(&self) {
        let right_cs = self.right_cs_pin();
        if self.board.uses_dual_qspi() {
            silicon::configure_pad(PIN_CS_RIGHT_V0, 0, PinPull::Up);
            for pin in PIN_QSPI_RIGHT_V0_CLK..PIN_QSPI_RIGHT_V0_CLK + 5 {
                silicon::configure_pad(pin, 0, PinPull::Down);
            }
            for pin in PIN_CS_RIGHT_V0..=PIN_QSPI_RIGHT_V0_CLK + 4 {
                gpio::set_input(pin);
                silicon::set_pad_drive(pin, 15);
            }
        }

        silicon::configure_pad(pins::PANEL_CS_LEFT, 0, PinPull::Up);
        for pin in PIN_QSPI_LEFT_CLK..PIN_QSPI_LEFT_CLK + 5 {
            silicon::configure_pad(pin, 0, PinPull::Down);
        }
        for pin in pins::PANEL_CS_LEFT..=PIN_QSPI_LEFT_CLK + 4 {
            gpio::set_input(pin);
            silicon::set_pad_drive(pin, 15);
        }
        time::delay_ms(100);

        for pin in [
            pins::PANEL_1V8_EN,
            pins::PANEL_1V2_EN,
            pins::PANEL_RST_LEFT,
            pins::PANEL_RST_RIGHT,
        ] {
            silicon::configure_pad(pin, 0, PinPull::None);
            gpio::set_output(pin, false);
        }

        silicon::configure_pad(pins::PANEL_CS_LEFT, 0, PinPull::Up);
        silicon::configure_pad(right_cs, 0, PinPull::Up);
        gpio::set_output(pins::PANEL_CS_LEFT, true);
        gpio::set_output(right_cs, true);
        time::delay_ms(1);
    }

    /// Execute an LCDC QSPI command (`code`, up to 8 payload bytes packed MSB-first).
    fn send_qspi_command(
        &self,
        left_cs: bool,
        right_cs: bool,
        code: u8,
        payload: &[u8],
    ) -> Result<(), DisplayError> {
        let mut words = [0u32; 2];
        for (i, &b) in payload.iter().take(8).enumerate() {
            words[i / 4] |= (b as u32) << (24 - 8 * (i % 4));
        }

        self.route_qspi_port(!left_cs && right_cs);
        self.select_eyes(left_cs, right_cs);

        silicon::set_display_bus_clock_command();
        unsafe {
            write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_QSPI_CMD_DONE);
            write32(base::LCDC + LCDC_QSPI_CMD, code as u32);
            let word_count = payload.len().div_ceil(4);
            if word_count >= 1 {
                write32(base::LCDC + LCDC_QSPI_DATA0, words[0]);
            }
            if word_count >= 2 {
                write32(base::LCDC + LCDC_QSPI_DATA1, words[1]);
            }
            let trig = (((payload.len() as u32) << 7).wrapping_sub(0x10)) | 0x03;
            write32(base::LCDC + LCDC_QSPI_TRIG, trig);
        }

        let start_us = time::now_us();
        let mut ok = false;
        while time::now_us().wrapping_sub(start_us) < 6_000 {
            if unsafe { (read32(base::LCDC + LCDC_IRQ_STATUS) & LCDC_IRQ_QSPI_CMD_DONE) != 0 } {
                ok = true;
                break;
            }
            core::hint::spin_loop();
        }
        unsafe {
            write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_QSPI_CMD_DONE);
        }
        time::delay_us(122);
        silicon::set_display_bus_clock_frame();
        self.select_eyes(false, false);

        if ok {
            Ok(())
        } else {
            Err(DisplayError::CommandTimeout)
        }
    }

    fn write_row_window_hw(&self, first_row: u16, last_row: u16) -> Result<(), DisplayError> {
        let payload = [
            0x00,
            0x2A,
            0x00,
            (first_row >> 8) as u8,
            (first_row & 0xFF) as u8,
            (last_row >> 8) as u8,
            (last_row & 0xFF) as u8,
        ];
        if self.board.uses_dual_qspi() {
            self.send_qspi_command(true, false, PANEL_CMD_ROW_WINDOW, &payload)?;
            self.send_qspi_command(false, true, PANEL_CMD_ROW_WINDOW, &payload)
        } else {
            self.send_qspi_command(true, true, PANEL_CMD_ROW_WINDOW, &payload)
        }
    }

    /// Strict panel register writer enforcing the hardware allow-list from `display.md` §2.
    fn write_panel_reg(
        &self,
        left: bool,
        right: bool,
        reg: u8,
        value: u8,
    ) -> Result<(), DisplayError> {
        let allowed = match reg {
            PANEL_REG_LEFT_MIRROR => left && !right && value == 0x01,
            PANEL_REG_RIGHT_MIRROR => !left && right && value == 0x02,
            PANEL_REG_FORMAT => (value & 0x0F) == 0x04,
            PANEL_REG_COL_OFFSET => value <= 0x40 && (value & 0x0F) == 0,
            PANEL_REG_ROW_OFFSET => value <= 8,
            PANEL_REG_PIXEL_CURRENT => value == PANEL_CURRENT_LIMIT_SAFE,
            PANEL_REG_BRIGHTNESS => true,
            _ => false,
        };
        if !allowed {
            return Err(DisplayError::PanelSetupFailed);
        }

        let data = [reg, value];
        if left && right && self.board.uses_dual_qspi() {
            self.send_qspi_command(true, false, PANEL_CMD_WRITE, &data)?;
            self.send_qspi_command(false, true, PANEL_CMD_WRITE, &data)
        } else {
            self.send_qspi_command(left, right, PANEL_CMD_WRITE, &data)
        }
    }

    fn write_panel_reg_both(&self, reg: u8, value: u8) -> Result<(), DisplayError> {
        self.write_panel_reg(true, true, reg, value)
    }

    fn write_panel_reg_pair(&self, reg: u8, left_val: u8, right_val: u8) -> Result<(), DisplayError> {
        if left_val == right_val {
            self.write_panel_reg(true, true, reg, left_val)
        } else {
            self.write_panel_reg(true, false, reg, left_val)?;
            self.write_panel_reg(false, true, reg, right_val)
        }
    }

    /// Read one register from `eye` using `DISPLAY_SPI` (`version > 2`) or GPIO bit-bang SPI (`version <= 2`).
    fn read_panel_reg(&self, eye: Eye, reg: u8) -> u8 {
        let clk_pin = if self.board.uses_dual_qspi() && eye == Eye::Right {
            PIN_QSPI_RIGHT_V0_CLK
        } else {
            PIN_QSPI_LEFT_CLK
        };

        silicon::set_display_qspi_bus_mode(clk_pin, false);
        let value = if self.board.uses_hw_spi_read() {
            silicon::set_display_spi_read_pins(true);
            match eye {
                Eye::Left => self.select_eyes(true, false),
                Eye::Right => self.select_eyes(false, true),
            }
            let val = hw_spi_read_reg(reg);
            self.select_eyes(false, false);
            silicon::set_display_spi_read_pins(false);
            val
        } else {
            // Bit-banged SPI over QSPI CLK / MOSI / MISO pins (boards <= v2)
            silicon::configure_pad(clk_pin + 2, 0, PinPull::Down);
            gpio::set_output(clk_pin, false);
            gpio::set_output(clk_pin + 1, false);
            match eye {
                Eye::Left => self.select_eyes(true, false),
                Eye::Right => self.select_eyes(false, true),
            }
            time::delay_us(200);
            let _ = soft_spi_byte(clk_pin, PANEL_CMD_READ, false);
            let _ = soft_spi_byte(clk_pin, reg, false);
            let val = soft_spi_byte(clk_pin, 0, true);
            self.select_eyes(false, false);
            gpio::set_input(clk_pin);
            gpio::set_input(clk_pin + 1);
            val
        };
        silicon::set_display_qspi_bus_mode(clk_pin, true);
        value
    }

    fn configure_panel_registers(&self) -> Result<(u8, u8), DisplayError> {
        self.write_panel_reg(true, false, PANEL_REG_LEFT_MIRROR, 0x01)?;
        self.write_panel_reg(false, true, PANEL_REG_RIGHT_MIRROR, 0x02)?;

        let fmt_orig = self.read_panel_reg(Eye::Left, PANEL_REG_FORMAT);
        self.write_panel_reg_both(PANEL_REG_FORMAT, (fmt_orig & 0xF0) | 0x04)?;

        let col_l = (self.offsets.col[0] << 2) & 0xF0;
        let col_r = (self.offsets.col[1] << 2) & 0xF0;
        let row_l = self.offsets.row[0] / 2;
        let row_r = self.offsets.row[1] / 2;

        self.write_panel_reg_pair(PANEL_REG_COL_OFFSET, col_l, col_r)?;
        self.write_panel_reg_pair(PANEL_REG_ROW_OFFSET, row_l, row_r)?;
        self.write_panel_reg_both(PANEL_REG_PIXEL_CURRENT, PANEL_CURRENT_LIMIT_SAFE)?;
        self.write_panel_reg_both(PANEL_REG_BRIGHTNESS, self.brightness)?;
        time::delay_ms(1);

        // Mandatory safety read-backs before permitting pixel rail activation.
        let mirror_l = self.read_panel_reg(Eye::Left, PANEL_REG_LEFT_MIRROR);
        let mirror_r = self.read_panel_reg(Eye::Right, PANEL_REG_RIGHT_MIRROR);
        let fmt_l = self.read_panel_reg(Eye::Left, PANEL_REG_FORMAT);
        let fmt_r = self.read_panel_reg(Eye::Right, PANEL_REG_FORMAT);
        if mirror_l != 0x01 || mirror_r != 0x02 || (fmt_l & 0x0F) != 0x04 || (fmt_r & 0x0F) != 0x04
        {
            return Err(DisplayError::PanelSetupFailed);
        }

        // Diagnostic read-backs (offsets) & mandatory current-limit read-back (0x3D == 0x31).
        let _ = self.read_panel_reg(Eye::Left, PANEL_REG_COL_OFFSET);
        let _ = self.read_panel_reg(Eye::Right, PANEL_REG_COL_OFFSET);
        let _ = self.read_panel_reg(Eye::Left, PANEL_REG_ROW_OFFSET);
        let _ = self.read_panel_reg(Eye::Right, PANEL_REG_ROW_OFFSET);
        let mut lim_l = self.read_panel_reg(Eye::Left, PANEL_REG_PIXEL_CURRENT);
        let mut lim_r = self.read_panel_reg(Eye::Right, PANEL_REG_PIXEL_CURRENT);

        // Re-assert mandatory current restriction per display.md §3 step 9.
        self.write_panel_reg_both(PANEL_REG_PIXEL_CURRENT, PANEL_CURRENT_LIMIT_SAFE)?;

        // Mandatory safety gate: both panels MUST confirm 0x3D == 0x31 before enabling MAX77713.
        // If the initial read-back did not match, verify once after the re-assert above.
        if lim_l != PANEL_CURRENT_LIMIT_SAFE || lim_r != PANEL_CURRENT_LIMIT_SAFE {
            time::delay_ms(1);
            lim_l = self.read_panel_reg(Eye::Left, PANEL_REG_PIXEL_CURRENT);
            lim_r = self.read_panel_reg(Eye::Right, PANEL_REG_PIXEL_CURRENT);
            if lim_l != PANEL_CURRENT_LIMIT_SAFE || lim_r != PANEL_CURRENT_LIMIT_SAFE {
                return Err(DisplayError::PanelSetupFailed);
            }
        }
        Ok((lim_l, lim_r))
    }

    /// Probe and configure `MAX77713` (`0x70`) per `display.md` §4.
    ///
    /// - Drives `0x2B` HIGH and waits 10 ms before reading `0x0C` (split read with STOP).
    /// - Tries preferred bus (Bus 2 for `rev >= 0`, Bus 1 for `rev == -1`), falling back to the
    ///   alternate bus if preferred fails.
    /// - Configures `0x11` & `0x12` for `rev >= 1` on Bus 2, programs `0x10 = 0x25` (1850 mV,
    ///   rejecting any higher read-back), and sets `0x0C |= 1`.
    /// - Leaves `0x2B` LOW safely and returns `None` when MAX77713 is absent (Renode).
    fn configure_max77713_pixel_supply(&self) -> Option<I2cBus> {
        let preferred = self.board.preferred_max77713_bus();
        let alternate = match preferred {
            I2cBus::Bus2 => I2cBus::Bus1,
            _ => I2cBus::Bus2,
        };

        for cycle in 0..2u8 {
            silicon::configure_pad(pins::PANEL_PIXEL_EN, 0, PinPull::None);
            gpio::set_output(pins::PANEL_PIXEL_EN, false);
            gpio::write_pin(pins::PANEL_PIXEL_EN, true);
            time::delay_ms(10);

            let mut active_bus = preferred;
            let mut i2c = BesI2c::new(active_bus);
            let mut reg_0c = max77713_read_retry(&i2c, MAX77713_REG_ENABLE, 3);

            if reg_0c.is_none() && cycle == 1 {
                active_bus = alternate;
                i2c = BesI2c::new(active_bus);
                reg_0c = max77713_read_retry(&i2c, MAX77713_REG_ENABLE, 1);
            }

            if let Some(en_orig) = reg_0c {
                let full_cfg =
                    self.board.configures_max77713_limits() && active_bus == I2cBus::Bus2;
                if max77713_apply_config(&i2c, en_orig, full_cfg) {
                    return Some(active_bus);
                }
            }

            // Failed cycle: always cut pixel supply enable pin LOW before retry or exit.
            gpio::write_pin(pins::PANEL_PIXEL_EN, false);
            if cycle == 0 {
                time::delay_ms(10);
            }
        }
        None
    }

    fn black_clear_bus_addr() -> u32 {
        let base_ptr = BLACK_CLEAR_BUF.0.get() as *const u8 as usize;
        let visible_ptr = base_ptr + MARGIN_LEFT_BYTES;
        to_lcdc_bus_addr(visible_ptr as u32)
    }

    fn send_initial_black_clear(&mut self) -> Result<(), DisplayError> {
        let base_ptr = BLACK_CLEAR_BUF.0.get() as *const u8 as usize;
        silicon::dcache_clean_range(base_ptr, PANEL_HEIGHT * STRIDE);
        let src_bus = Self::black_clear_bus_addr();
        self.scanout_frame_sync(src_bus, src_bus, 0, PANEL_HEIGHT as u16)
    }

    /// Clear any IV654DSF on-panel GRAM rows vacated when the active row window shifts
    /// vertically (e.g. during hardware Y stabilization or page switches).
    fn clear_vacated_rows_sync(&mut self, new_first: u16, new_last: u16) -> Result<(), DisplayError> {
        if !self.has_presented {
            return Ok(());
        }
        let src_bus = Self::black_clear_bus_addr();
        if new_first > self.presented_first_row {
            let clear_end = new_first.saturating_sub(1).min(self.presented_last_row);
            if clear_end >= self.presented_first_row {
                let count = clear_end - self.presented_first_row + 1;
                self.scanout_frame_sync(src_bus, src_bus, self.presented_first_row, count)?;
            }
        }
        if new_last < self.presented_last_row {
            let clear_start = new_last.saturating_add(1).max(self.presented_first_row);
            if self.presented_last_row >= clear_start {
                let count = self.presented_last_row - clear_start + 1;
                self.scanout_frame_sync(src_bus, src_bus, clear_start, count)?;
            }
        }
        Ok(())
    }

    /// Async counterpart to [`Self::clear_vacated_rows_sync`].
    async fn clear_vacated_rows_async(
        &mut self,
        new_first: u16,
        new_last: u16,
    ) -> Result<(), DisplayError> {
        if !self.has_presented {
            return Ok(());
        }
        let src_bus = Self::black_clear_bus_addr();
        if new_first > self.presented_first_row {
            let clear_end = new_first.saturating_sub(1).min(self.presented_last_row);
            if clear_end >= self.presented_first_row {
                let count = clear_end - self.presented_first_row + 1;
                self.scanout_frame_async(src_bus, src_bus, self.presented_first_row, count)
                    .await?;
            }
        }
        if new_last < self.presented_last_row {
            let clear_start = new_last.saturating_add(1).max(self.presented_first_row);
            if self.presented_last_row >= clear_start {
                let count = self.presented_last_row - clear_start + 1;
                self.scanout_frame_async(src_bus, src_bus, clear_start, count)
                    .await?;
            }
        }
        Ok(())
    }

    fn scanout_frame_sync(
        &mut self,
        left_src: u32,
        right_src: u32,
        first_row: u16,
        rows: u16,
    ) -> Result<(), DisplayError> {
        self.armed_right_span = None;
        self.program_row_window_hw(first_row, rows)?;

        if !self.board.uses_dual_qspi() && left_src == right_src {
            self.scanout_pass_sync(true, true, left_src)
        } else {
            self.scanout_pass_sync(true, false, left_src)?;
            time::delay_us(100);
            self.scanout_pass_sync(false, true, right_src)
        }
    }

    async fn scanout_frame_async(
        &mut self,
        left_src: u32,
        right_src: u32,
        first_row: u16,
        rows: u16,
    ) -> Result<(), DisplayError> {
        self.armed_right_span = None;
        self.program_row_window_hw(first_row, rows)?;

        if !self.board.uses_dual_qspi() && left_src == right_src {
            self.scanout_pass_async(true, true, left_src).await
        } else {
            self.scanout_pass_async(true, false, left_src).await?;
            time::delay_us(100);
            self.scanout_pass_async(false, true, right_src).await
        }
    }

    fn scanout_pass_sync(
        &self,
        left_cs: bool,
        right_cs: bool,
        src_bus_addr: u32,
    ) -> Result<(), DisplayError> {
        DISPLAY_DONE_SIGNAL.reset();
        self.route_qspi_port(!left_cs && right_cs);
        self.select_eyes(left_cs, right_cs);
        unsafe {
            trigger_lcdc_scanout(src_bus_addr);
        }

        let start_us = time::now_us();
        let res = loop {
            if DISPLAY_DONE_SIGNAL.try_take().is_some() {
                break Ok(());
            }
            let raw = unsafe { read32(base::LCDC + LCDC_IRQ_STATUS) };
            if (raw & LCDC_IRQ_FRAME_A) != 0 && (raw & LCDC_IRQ_FRAME_B) != 0 {
                unsafe { write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_FRAME_CLEAR) };
                break Ok(());
            }
            if time::now_us().wrapping_sub(start_us) > SCANOUT_TIMEOUT_MS * 1_000 {
                break Err(DisplayError::ScanoutTimeout);
            }
            core::hint::spin_loop();
        };

        self.select_eyes(false, false);
        res
    }

    async fn scanout_pass_async(
        &self,
        left_cs: bool,
        right_cs: bool,
        src_bus_addr: u32,
    ) -> Result<(), DisplayError> {
        DISPLAY_DONE_SIGNAL.reset();
        self.route_qspi_port(!left_cs && right_cs);
        self.select_eyes(left_cs, right_cs);
        unsafe {
            // Clear any stale latched LCDC status before enabling NVIC 27 for this scanout pass.
            write32(base::LCDC + LCDC_IRQ_STATUS, !(LCDC_IRQ_FRAME_CLEAR | LCDC_IRQ_ERRORS));
            write32(base::LCDC + LCDC_IRQ_ENA, LCDC_IRQ_ENABLE_MASK);
            trigger_lcdc_scanout(src_bus_addr);
        }

        let res = match with_timeout(
            Duration::from_millis(SCANOUT_TIMEOUT_MS),
            DISPLAY_DONE_SIGNAL.wait(),
        )
        .await
        {
            Ok(_) => Ok(()),
            Err(_) => {
                let raw = unsafe { read32(base::LCDC + LCDC_IRQ_STATUS) };
                if (raw & LCDC_IRQ_FRAME_A) != 0 {
                    unsafe { write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_FRAME_CLEAR) };
                    Ok(())
                } else {
                    Err(DisplayError::ScanoutTimeout)
                }
            }
        };

        unsafe {
            write32(base::LCDC + LCDC_IRQ_ENA, 0);
        }
        self.select_eyes(false, false);
        res
    }
}

// ============================================================================
// Low-Level Bus, LCDC Init, SPI Read, MAX77713, and Factory Geometry Helpers
// ============================================================================

/// Translate CPU-local Cortex-M55 DTCM addresses (`0x2000_0000..0x203F_FFFF`) to the global
/// system bus alias (`0x2100_0000..0x213F_FFFF`) visible to LCDC/DMA masters on BEST1700 and Renode.
#[inline]
const fn to_lcdc_bus_addr(cpu_addr: u32) -> u32 {
    if cpu_addr >= 0x2000_0000 && cpu_addr < 0x2040_0000 {
        cpu_addr + 0x0100_0000
    } else {
        cpu_addr
    }
}

#[derive(Clone, Copy)]
struct RegOp {
    offset: u16,
    clear: u32,
    set: u32,
}

impl RegOp {
    const fn write(offset: u16, value: u32) -> Self {
        Self {
            offset,
            clear: u32::MAX,
            set: value,
        }
    }

    const fn set_bits(offset: u16, bits: u32) -> Self {
        Self {
            offset,
            clear: 0,
            set: bits,
        }
    }

    const fn clear_bits(offset: u16, bits: u32) -> Self {
        Self {
            offset,
            clear: bits,
            set: 0,
        }
    }

    const fn mask_set(offset: u16, clear: u32, set: u32) -> Self {
        Self { offset, clear, set }
    }
}

fn apply_lcdc_ops(ops: &[RegOp]) {
    for op in ops {
        let addr = base::LCDC + op.offset as u32;
        unsafe {
            if op.clear == u32::MAX {
                write32(addr, op.set);
            } else {
                modify32(addr, |v| (v & !op.clear) | op.set);
            }
        }
    }
}

/// Program the BEST1700 LCDC core controller timing & QSPI registers (`display.md` §5).
fn lcdc_init_core() {
    let full_size = ((PANEL_HEIGHT as u32) << 16) | LCDC_WIDTH_UNITS;

    const EARLY: [RegOp; 8] = [
        RegOp::write(0x2A8, 0x0000_4702),
        RegOp::write(0x1A8, 0x0000_0001),
        RegOp::write(0x1F8, 0x0000_0043),
        RegOp::write(0x180, 0x0200_1789),
        RegOp::set_bits(0x2A8, 0x1000_0000),
        RegOp::write(0x22C, 0x1600_2C00),
        RegOp::write(0x194, 0x0000_0081),
        RegOp::set_bits(0x188, 0x0000_2000),
    ];

    let main: [RegOp; 33] = [
        RegOp::set_bits(0x210, 0x2000_0000),
        RegOp::set_bits(0x188, 0x0000_0001),
        RegOp::write(0x118, full_size),
        RegOp::write(0x058, full_size),
        RegOp::write(0x124, 0),
        RegOp::write(0x064, 0),
        RegOp::clear_bits(0x188, 0x0000_0F10),
        RegOp::set_bits(0x188, 0x0000_0300),
        RegOp::write(0x2C4, 1),
        RegOp::set_bits(0x2C4, 0x0000_00C0),
        RegOp::set_bits(0x194, 0x8000_0000),
        RegOp::clear_bits(0x214, 0x0000_FFFF),
        RegOp::set_bits(0x214, 5),
        RegOp::clear_bits(0x214, 0x03FF_0000),
        RegOp::clear_bits(0x188, 0x0000_C000),
        RegOp::set_bits(0x188, 0x0000_4000),
        RegOp::clear_bits(0x210, 0x00FF_C000),
        RegOp::mask_set(0x1DC, 0x0000_FF00, 0x0000_5500),
        RegOp::mask_set(0x63C, 0x0000_000C, 0x0000_0004),
        RegOp::clear_bits(0x054, 0x1000_0000),
        RegOp::mask_set(0x200, 0x0000_1F00, 0x0000_0400),
        RegOp::mask_set(0x20C, 0x0020_0000, 0x0010_0000),
        RegOp::set_bits(0x1EC, 0x0000_0202),
        RegOp::clear_bits(0x1EC, 0x0000_7171),
        RegOp::clear_bits(0x1F8, 2),
        RegOp::set_bits(0x260, 0x0800_0000),
        RegOp::set_bits(0x264, 0x0000_8000),
        RegOp::set_bits(0x264, 0xFFFF_0000),
        RegOp::set_bits(0x210, 2),
        RegOp::set_bits(0x210, 1),
        RegOp::mask_set(0x2C0, 0x11C0_0000, 0x01C0_0000),
        RegOp::set_bits(0x2C8, 0x0C00_0000),
        RegOp::set_bits(0x720, 0x0000_001F),
    ];

    apply_lcdc_ops(&EARLY);
    silicon::pulse_display_lcdc_resets();
    apply_lcdc_ops(&main);
    time::delay_ms(100);
}

/// Configure the 4-bit graphic layer (`0x0C0` source, `0x0E0` stride `302`, `0x0EC`/`0x0F0` size)
/// and arm LCDC interrupts on `0x1C0`.
fn lcdc_init_layer() {
    let full_size = ((PANEL_HEIGHT as u32) << 16) | LCDC_WIDTH_UNITS;
    let layer: [RegOp; 12] = [
        RegOp::mask_set(0x190, 0x0000_000E, 0x0000_0002),
        RegOp::mask_set(LCDC_GRA_PITCH as u16, 0x0000_FFFF, STRIDE as u32),
        RegOp::write(LCDC_GRA_SIZE as u16, full_size),
        RegOp::set_bits(0x26C, 0x0200_0000),
        RegOp::mask_set(0x724, 0x003F_0000, 0x0020_0000),
        RegOp::mask_set(0x190, 0x0000_0F12, 0x0000_0200),
        RegOp::write(0x0E8, 0x8000_0000),
        RegOp::clear_bits(0x1BC, 0x0000_2000),
        RegOp::write(LCDC_GRA_ZOOM as u16, full_size),
        RegOp::set_bits(0x194, 0x0001_0000),
        RegOp::set_bits(0x190, 0x0000_0001),
        RegOp::write(LCDC_IRQ_ENA as u16, 0),
    ];
    apply_lcdc_ops(&layer);
    unsafe {
        write32(base::LCDC + LCDC_IRQ_STATUS, 0);
        write32(base::LCDC + LCDC_IRQ_ENA, LCDC_IRQ_ENABLE_MASK);
    }
}

#[inline]
fn lcdc_program_rows(rows: u16) {
    let size = ((rows as u32) << 16) | LCDC_WIDTH_UNITS;
    unsafe {
        write32(base::LCDC + LCDC_SIZE_REG_118, size);
        write32(base::LCDC + LCDC_SIZE_REG_058, size);
        write32(base::LCDC + LCDC_GRA_SIZE, size);
        write32(base::LCDC + LCDC_GRA_ZOOM, size);
    }
}

#[inline]
unsafe fn trigger_lcdc_scanout(src_bus_addr: u32) {
    unsafe {
        write32(base::LCDC + LCDC_IRQ_STATUS, !LCDC_IRQ_FRAME_CLEAR);
        write32(base::LCDC + LCDC_GRA_SRC, src_bus_addr);
        write32(base::LCDC + LCDC_TRIGGER, 1);
    }
}

fn spi_wait_status(mask: u32, expected: u32) -> bool {
    let start_us = time::now_us();
    while time::now_us().wrapping_sub(start_us) < 4_000 {
        if unsafe { (read32(base::DISPLAY_SPI + SPI_SR) & mask) == expected } {
            return true;
        }
        core::hint::spin_loop();
    }
    false
}

/// Perform a real-silicon / `BesDisplay.cs`-compatible `DISPLAY_SPI` (`0x4000_9000`) register read.
fn hw_spi_read_reg(reg: u8) -> u8 {
    unsafe {
        write32(base::DISPLAY_SPI + SPI_TXCR, 0);
        let _ = spi_wait_status(SPI_SR_TNF, SPI_SR_TNF);
        write32(base::DISPLAY_SPI + SPI_DR, PANEL_CMD_READ as u32);
        let _ = spi_wait_status(SPI_SR_TNF, SPI_SR_TNF);
        write32(base::DISPLAY_SPI + SPI_DR, reg as u32);
        let _ = spi_wait_status(SPI_SR_TFE | SPI_SR_BSY, SPI_SR_TFE);
    }
    time::delay_us(10);
    unsafe {
        // Flush echo bytes captured while transmitting [0x19, reg].
        for _ in 0..16 {
            if (read32(base::DISPLAY_SPI + SPI_SR) & SPI_SR_RNE) == 0 {
                break;
            }
            let _ = read32(base::DISPLAY_SPI + SPI_DR);
        }
        write32(base::DISPLAY_SPI + SPI_ICR, 0xFFFF_FFFF);
        write32(base::DISPLAY_SPI + SPI_TXCR, 0);
        write32(base::DISPLAY_SPI + SPI_DR, 0xFFFF_FFFF);
        let _ = spi_wait_status(SPI_SR_RNE, SPI_SR_RNE);
        (read32(base::DISPLAY_SPI + SPI_DR) & 0xFF) as u8
    }
}

fn soft_spi_byte(clk_pin: u8, out: u8, receive: bool) -> u8 {
    let mut rx = 0u8;
    for bit_idx in (0..8u8).rev() {
        if !receive {
            gpio::write_pin(clk_pin + 1, ((out >> bit_idx) & 1) != 0);
        }
        time::delay_us(200);
        gpio::write_pin(clk_pin, true);
        time::delay_us(200);
        rx = (rx << 1) | u8::from(gpio::read_pin(clk_pin + 2));
        gpio::write_pin(clk_pin, false);
        time::delay_us(200);
    }
    rx
}

fn max77713_read_retry(i2c: &BesI2c, reg: u8, tries: u8) -> Option<u8> {
    for attempt in 0..tries {
        if attempt > 0 {
            time::delay_ms(5);
        }
        if let Ok(val) = i2c.read_reg_split(i2c_addr::PANEL_SUPPLY_MAX77713, reg) {
            return Some(val);
        }
    }
    None
}

fn max77713_write_readback(i2c: &BesI2c, reg: u8, desired: u8) -> Option<u8> {
    let mut wrote = false;
    for attempt in 0..3u8 {
        if attempt > 0 {
            time::delay_ms(5);
        }
        if i2c
            .write_reg(i2c_addr::PANEL_SUPPLY_MAX77713, reg, desired)
            .is_ok()
        {
            wrote = true;
            break;
        }
    }
    if !wrote {
        return None;
    }
    max77713_read_retry(i2c, reg, 3)
}

fn max77713_apply_config(i2c: &BesI2c, reg_0c_orig: u8, configure_limits: bool) -> bool {
    if configure_limits {
        let Some(lim_orig) = max77713_read_retry(i2c, MAX77713_REG_LIMITS, 3) else {
            return false;
        };
        let Some(clk_orig) = max77713_read_retry(i2c, MAX77713_REG_CLOCK, 3) else {
            return false;
        };
        let Some(lim_actual) =
            max77713_write_readback(i2c, MAX77713_REG_LIMITS, (lim_orig & 0xE0) | 0x11)
        else {
            return false;
        };
        if (lim_actual & 0x1F) != 0x11 {
            return false;
        }
        let Some(clk_actual) =
            max77713_write_readback(i2c, MAX77713_REG_CLOCK, clk_orig | 0x10)
        else {
            return false;
        };
        if (clk_actual & 0x10) == 0 {
            return false;
        }
    }

    // Read current voltage, write 1850 mV (0x25), and refuse any higher read-back.
    if max77713_read_retry(i2c, MAX77713_REG_VOLTAGE, 3).is_none() {
        return false;
    }
    let Some(volt_actual) =
        max77713_write_readback(i2c, MAX77713_REG_VOLTAGE, MAX77713_VOLTAGE_1850MV)
    else {
        return false;
    };
    if volt_actual > MAX77713_VOLTAGE_1850MV {
        return false;
    }

    // Enable the pixel boost converter (0x0C |= 1).
    max77713_write_readback(i2c, MAX77713_REG_ENABLE, reg_0c_orig | 0x01).is_some()
}

/// Read optional per-eye factory row offsets from NOR factory sector `0x30FF_2000`.
/// Falls back cleanly to standard centered offsets (`col = 8`, `row = 8`) when uncalibrated.
fn load_factory_offsets() -> PanelOffsets {
    let mut offsets = PanelOffsets::default();
    let magic = unsafe { read32(mem::FACTORY_MOUNT_ANGLES + 0x1FFC) };
    if magic != FACTORY_MAGIC {
        return offsets;
    }

    let mut row_buf = [0u8; 31];
    for (i, slot) in row_buf.iter_mut().enumerate() {
        *slot = unsafe { read8(mem::FACTORY_MOUNT_ANGLES + 0x265 + i as u32) };
    }
    if let Some((l, r)) = parse_two_i32_csv(&row_buf)
        && (0..=16).contains(&l)
        && (l & 1) == 0
        && (0..=16).contains(&r)
        && (r & 1) == 0
    {
        offsets.row = [l as u8, r as u8];
    }

    offsets
}

fn parse_two_i32_csv(bytes: &[u8]) -> Option<(i32, i32)> {
    let (first, rest) = parse_signed_int(bytes)?;
    if *rest.first()? != b',' {
        return None;
    }
    let (second, _) = parse_signed_int(&rest[1..])?;
    Some((first, second))
}

fn parse_signed_int(mut bytes: &[u8]) -> Option<(i32, &[u8])> {
    while let Some(&b' ') = bytes.first() {
        bytes = &bytes[1..];
    }
    let neg = if let Some(&b'-') = bytes.first() {
        bytes = &bytes[1..];
        true
    } else if let Some(&b'+') = bytes.first() {
        bytes = &bytes[1..];
        false
    } else {
        false
    };
    let mut val: i32 = 0;
    let mut digits = 0usize;
    while let Some(&b) = bytes.first() {
        if !b.is_ascii_digit() {
            break;
        }
        val = val.checked_mul(10)?.checked_add((b - b'0') as i32)?;
        bytes = &bytes[1..];
        digits += 1;
    }
    if digits == 0 {
        return None;
    }
    Some((if neg { -val } else { val }, bytes))
}
