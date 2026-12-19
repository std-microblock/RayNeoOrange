//! BEST1700 real-silicon board bring-up helpers: CMU clocks/resets, IOMUX pad
//! muxing/pulls/drive strength, display power domain (`0x4008_50BC`), hardware
//! semaphores, eFuse reads, and PMU GPADC `BOARD_ID` probing.
//!
//! All register addresses and sequences are derived from the BEST1700 / RayNeo iO
//! hardware specifications and remain 100% compatible with the Renode board model.

use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};

use orange_pac::{base, cmu, modify32, read32, write32};

use crate::gpio;
use crate::i2c::I2cBus;
use crate::ispi;
use crate::time;

// ============================================================================
// Hardware Register Offsets (CMU / AON_CMU / PSC / IOMUX / EFUSE / DISPLAY_SPI)
// ============================================================================

// CMU (0x4000_0000) extra offsets beyond orange_pac::cmu
const CMU_FLASH_CLK_SET: u32 = 0x060;
const CMU_FLASH_CLK_CLR: u32 = 0x064;
const CMU_GPU_CLK_CFG: u32 = 0x070;
const CMU_PERIPH_CLK_CFG: u32 = 0x074;
const CMU_SPI_CLK_CFG: u32 = 0x0A8;
const CMU_LOCK_MEMSC0: u32 = 0x0C0;
const CMU_LOCK_PMU: u32 = 0x0C8;
const CMU_PLL1_EN: u32 = 0x0E4;
const CMU_PLL1_DIS: u32 = 0x0E8;
const CMU_DISP_DIV_CFG: u32 = 0x10C;
const CMU_GPU_PLL_GATE: u32 = 0x13C;
const CMU_XCLK_EN: u32 = 0x160;
const CMU_XCLK_DIS: u32 = 0x164;
const CMU_XRST_SET: u32 = 0x170;
const CMU_XRST_CLR: u32 = 0x174;
const CMU_QCLK_EN: u32 = 0x178;
const CMU_QCLK_DIS: u32 = 0x17C;
const CMU_QRST_SET: u32 = 0x188;
const CMU_QRST_CLR: u32 = 0x18C;
const CMU_AXI_LP_REQ: u32 = 0x1A0;
const CMU_AXI_LP_ACK: u32 = 0x1AC;

// Shared Display+GPU clock/reset/refcount bitmasks
const DISP_BUS_0E_MASK: u32 = 0x0000_4000;
const GPU_CLK0_MASK: u32 = 0x0000_1000;
const GPU_QCLK_MASK: u32 = 0x0000_0004;
const GPU_CLK2_MASK: u32 = 0x1000_0000;
const GPU_PLL_GATE_BIT: u32 = 0x0008_0000;
const GPU_AXI_LP_BIT: u32 = 0x0000_0020;

const PSC_MOD_GPU: u8 = 1;
const PSC_MOD_DISPLAY: u8 = 2;
const DISP_BUS_0E_USER_DISPLAY: u8 = 1 << 0;
const DISP_BUS_0E_USER_GPU: u8 = 1 << 1;
const PLL1_USER_GPU: u8 = 4;
const PLL1_USER_DISPLAY: u8 = 6;

// FLASH2 / SPI NAND CMU masks
const HCLK_FLASH2_MASK: u32 = 0x2000_0000;
const OCLK_FLASH2_MASK: u32 = 0x0020_0000;
const FLASH2_CLK_24M_CLR_MASK: u32 = 0x08F8_0000;

// AON_CMU (0x4008_0000) offsets
const AON_CLK_EN: u32 = 0x004;
const AON_CLK_DIS: u32 = 0x008;
const AON_LOCK_IOMUX: u32 = 0x100;
const AON_LOCK_RF_SPI: u32 = 0x108;
const AON_FLASH2_CFG: u32 = 0x154;
const AON_FLASH2_EN_BIT: u32 = 0x0080_0000;
const AON_CLK_DCDC_BIT: u32 = 1 << 9;

// PSC / PIN_ROUTER (0x4008_5000) Display Power Domain
const PSC_DISP_DOMAIN: u32 = 0x0BC;
const PSC_WRITE_KEY: u32 = 0xCAFE_0000;

// IOMUX (0x4008_6000) special routing offsets
const IOMUX_I2C1_ROUTE: u32 = 0x048;
const IOMUX_SPI_ROUTE: u32 = 0x09C;

// EFUSE block (0x4008_E000)
const EFUSE_BASE: u32 = 0x4008_E000;
const EFUSE_DATA: u32 = 0x00;
const EFUSE_CTRL: u32 = 0x04;

// DISPLAY_SPI (0x4000_9000) setup offsets
const DISP_SPI_CR0: u32 = 0x00;
const DISP_SPI_CR1: u32 = 0x04;
const DISP_SPI_CPSR: u32 = 0x10;
const DISP_SPI_DMACR: u32 = 0x24;
const DISP_SPI_RXCR: u32 = 0x2C;
const DISP_SPI_CFG88: u32 = 0x88;

// Cortex-M55 D-cache invalidate / clean by MVA to PoC (DCIMVAC / DCCMVAC)
const SCB_DCIMVAC: u32 = 0xE000_EF5C;
const SCB_DCCMVAC: u32 = 0xE000_EF68;

// Board pins used by silicon bring-up
const PIN_BOARD_ID_EN: u8 = 0x4F;
const BOARD_RAIL_PINS: [u8; 2] = [0x1A, 0x1B];
const BOARD_PRE_NAND_RAIL_PIN: u8 = 0x0D;
const DISP_QSPI_LEFT_START: u8 = 0x31;
const DISP_QSPI_RIGHT_V0_START: u8 = 0x59;
const DISP_SPI_READ_PINS: [u8; 3] = [0x3C, 0x3F, 0x3E];

// PMU GPADC register map (slave 0 over ISPI)
const PMU_REG_CHIP_ID: u16 = 0x00;
const PMU_REG_REV_ID: u16 = 0x01;
const PMU_REG_BG_CTRL: u16 = 0x03;
const PMU_REG_ADC_RST: u16 = 0x1E;
const PMU_REG_ATP_EN: u16 = 0x1F;
const PMU_REG_ATP_CFG: u16 = 0x23;
const PMU_REG_ADC_CH_EN: u16 = 0x24;
const PMU_REG_ADC_STAT_MASK: u16 = 0x27;
const PMU_REG_ADC_START: u16 = 0x4F;
const PMU_REG_BG_TRIM: u16 = 0x50;
const PMU_REG_ADC_STATUS: u16 = 0x52;
const PMU_REG_ADC_DATA_CH3: u16 = 0x59;
const PMU_ADC_CH3_BIT: u16 = 1 << 3;

// Persistent runtime bring-up & shared Display+GPU refcounting state
static BOARD_RAILS_READY: AtomicBool = AtomicBool::new(false);
static NAND_HW_ENABLED: AtomicBool = AtomicBool::new(false);
static PSC_DISPLAY_USERS: AtomicU16 = AtomicU16::new(0);
static DISP_BUS_0E_USERS: AtomicU8 = AtomicU8::new(0);
static PLL1_USERS: AtomicU16 = AtomicU16::new(0);
static DISP_LCDC_RESET_DONE: AtomicBool = AtomicBool::new(false);
static DISP_CLOCKS_ACTIVE: AtomicBool = AtomicBool::new(false);
static GPU_ENABLED: AtomicBool = AtomicBool::new(false);
static GPU_AWAKE: AtomicBool = AtomicBool::new(false);
static GPU_USES_PLL1: AtomicBool = AtomicBool::new(false);

/// Pad internal resistor pull configuration for [`configure_pad`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PinPull {
    None,
    Up,
    Down,
}

/// Hardware board revision determined by PMU GPADC channel 3 (`BOARD_ID`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BoardVersion {
    /// Signed revision (`-1` = legacy/unmatched, `0` = dual-QSPI proto, `1..=4` = shared-QSPI).
    /// Defaults to `4` when GPADC is unpopulated (e.g., Renode model).
    pub version: i8,
    /// Mean raw GPADC code if conversion succeeded.
    pub raw_adc: Option<u16>,
    /// Calibrated voltage in millivolts if conversion succeeded.
    pub voltage_mv: Option<u16>,
    /// `true` when measured via live GPADC conversion, `false` when using emulator fallback.
    pub from_gpadc: bool,
}

impl BoardVersion {
    /// Default fallback revision used when GPADC is absent (Renode).
    pub const fn fallback_default() -> Self {
        Self {
            version: 4,
            raw_adc: None,
            voltage_mv: None,
            from_gpadc: false,
        }
    }

    /// Return the signed revision number (`-1..=4`).
    #[inline]
    pub const fn as_i8(self) -> i8 {
        self.version
    }

    /// Boards above version 2 read `IV654DSF` registers via hardware `DISPLAY_SPI` (`0x4000_9000`).
    #[inline]
    pub const fn uses_hw_spi_read(self) -> bool {
        self.version > 2
    }

    /// Board version 0 routes left and right eyes over separate QSPI pin groups.
    #[inline]
    pub const fn uses_dual_qspi(self) -> bool {
        self.version == 0
    }

    /// Versions `>= 1` configure MAX77713 current-limit and clock registers (`0x11` and `0x12`).
    #[inline]
    pub const fn configures_max77713_limits(self) -> bool {
        self.version > 0
    }

    /// Primary I2C bus for the `MAX77713` pixel supply (`0x70`).
    #[inline]
    pub const fn preferred_max77713_bus(self) -> I2cBus {
        if self.version == -1 {
            I2cBus::Bus1
        } else {
            I2cBus::Bus2
        }
    }
}

// ============================================================================
// Inter-Processor Hardware Semaphores (CMU +0xC8 / AON_CMU +0x100)
// ============================================================================

#[inline]
fn read_slow_ticks() -> u32 {
    unsafe { read32(base::AON_CMU + cmu::AON_SLOW_TICKS) }
}

/// Attempt to acquire a BEST1700 hardware semaphore (`read == 1` acquires, `write 1` releases)
/// within ~5 ms (82 slow ticks at ~16 kHz) while executing `f` inside a critical section.
///
/// If `run_on_timeout` is `true`, `f` still executes under a critical section on timeout
/// without releasing the lock we do not own (used for IOMUX pads so critical rail writes
/// never stall behind a dead peer core).
fn with_hw_lock<R>(lock_addr: u32, run_on_timeout: bool, f: impl FnOnce() -> R) -> Option<R> {
    let start = read_slow_ticks();
    let mut expired = false;
    let mut func = Some(f);
    loop {
        let maybe_res = critical_section::with(|_| unsafe {
            if (read32(lock_addr) & 1) != 0 {
                let res = func.take().unwrap()();
                write32(lock_addr, 1);
                Some(res)
            } else {
                None
            }
        });
        if let Some(res) = maybe_res {
            return Some(res);
        }
        if expired {
            if run_on_timeout {
                return Some(critical_section::with(|_| func.take().unwrap()()));
            }
            return None;
        }
        expired = read_slow_ticks().wrapping_sub(start) > 82;
        core::hint::spin_loop();
    }
}

/// Run `f` while holding the cross-core PMU/ISPI hardware semaphore (`0x4000_00C8`).
/// Returns `None` if another core holds the semaphore past the 5 ms bound.
pub(crate) fn try_with_pmu_lock<R>(f: impl FnOnce() -> R) -> Option<R> {
    with_hw_lock(base::CMU + CMU_LOCK_PMU, false, f)
}

/// Run `f` while holding BOTH the BEST1700 RF SPI AON semaphore (`0x4008_0108`,
/// `hal_memsc_aon_lock(2)`) and the ISPI semaphore (`0x4000_00C8`, `MEMSC2`),
/// matching Stock `1.0.8.13` `0x00106d84` / `0x00106e98` for `SLAVE_RF = 2`.
pub(crate) fn try_with_rf_lock<R>(f: impl FnOnce() -> R) -> Option<R> {
    with_hw_lock(base::AON_CMU + AON_LOCK_RF_SPI, false, || {
        with_hw_lock(base::CMU + CMU_LOCK_PMU, false, f)
    })
    .flatten()
}

// ============================================================================
// IOMUX Pad Muxing, Pull Resistors, and Drive Strength
// ============================================================================

#[inline]
const fn pad_mux_offset(pin: u8) -> u32 {
    if pin < 0x48 {
        0x04 + ((pin as u32) >> 3) * 4
    } else if pin < 0x50 {
        0x4C
    } else if pin < 0x58 {
        0x74
    } else {
        0x7C
    }
}

#[inline]
const fn pad_drive_offset(pin: u8) -> u32 {
    if pin < 0x50 {
        0x50 + ((pin as u32) >> 4) * 4
    } else {
        0x78
    }
}

/// Configure pad function (`0..=15`) and internal pull resistor for `pin` under the
/// cross-core IOMUX hardware semaphore (`0x4008_0100`).
pub fn configure_pad(pin: u8, function: u8, pull: PinPull) {
    const PULL_UP_OFFS: [u32; 3] = [0x64, 0x68, 0x80];
    const PULL_DN_OFFS: [u32; 3] = [0x6C, 0x70, 0x84];

    let bank = ((pin >> 5) as usize).min(2);
    let bit = 1u32 << (pin & 31);
    let mux_addr = base::IOMUX + pad_mux_offset(pin);
    let shift = ((pin & 7) as u32) * 4;
    let func_bits = ((function & 0x0F) as u32) << shift;
    let up_addr = base::IOMUX + PULL_UP_OFFS[bank];
    let dn_addr = base::IOMUX + PULL_DN_OFFS[bank];

    let _ = with_hw_lock(base::AON_CMU + AON_LOCK_IOMUX, true, || unsafe {
        modify32(mux_addr, |v| (v & !(0xFu32 << shift)) | func_bits);
        match pull {
            PinPull::None => {
                modify32(up_addr, |v| v & !bit);
                modify32(dn_addr, |v| v & !bit);
            }
            PinPull::Up => {
                modify32(dn_addr, |v| v & !bit);
                modify32(up_addr, |v| v | bit);
            }
            PinPull::Down => {
                modify32(up_addr, |v| v & !bit);
                modify32(dn_addr, |v| v | bit);
            }
        }
    });
}

/// Set the 4-bit drive strength (`0..=15`) for `pin` under the IOMUX semaphore.
pub fn set_pad_drive(pin: u8, strength: u8) {
    let addr = base::IOMUX + pad_drive_offset(pin);
    let shift = (((pin & 15) / 2) as u32) * 4;
    let val = ((strength & 0x0F) as u32) << shift;

    let _ = with_hw_lock(base::AON_CMU + AON_LOCK_IOMUX, true, || unsafe {
        modify32(addr, |v| (v & !(0xFu32 << shift)) | val);
    });
}

// ============================================================================
// CMU Clock Gate & Reset Helpers
// ============================================================================

#[inline]
unsafe fn cmu_write_synced(offset: u32, mask: u32, sync_barrier: bool) {
    unsafe {
        write32(base::CMU + offset, mask);
        if sync_barrier {
            let _ = read32(base::CMU);
            cortex_m::asm::dsb();
        }
    }
}

#[inline]
unsafe fn pulse_cmu_reset_us(assert_off: u32, release_off: u32, mask: u32, duration_us: u32) {
    unsafe {
        cmu_write_synced(assert_off, mask, true);
    }
    time::delay_us(duration_us);
    unsafe {
        cmu_write_synced(release_off, mask, true);
    }
}

#[inline]
unsafe fn pulse_cmu_reset(assert_off: u32, release_off: u32, mask: u32) {
    unsafe {
        pulse_cmu_reset_us(assert_off, release_off, mask, 61);
    }
}

/// Execute the one-time early board power-rail pre-initialization (`board_later_pre_init`).
///
/// Drives board supply pins `0x1A` and `0x1B` HIGH (and `0x0D` ONLY if [`enable_nand_hardware`]
/// has not yet claimed `0x08..=0x0D` for FLASH2 QSPI), then waits 2 ms for rail settle.
/// Guaranteed to run at most once and never overwrite pin `0x0D` once NAND is enabled.
pub fn init_board_rails_once() {
    if !BOARD_RAILS_READY.swap(true, Ordering::AcqRel) {
        for pin in BOARD_RAIL_PINS {
            configure_pad(pin, 0, PinPull::Up);
            gpio::set_output(pin, true);
        }
        if !NAND_HW_ENABLED.load(Ordering::Acquire) {
            configure_pad(BOARD_PRE_NAND_RAIL_PIN, 0, PinPull::Up);
            gpio::set_output(BOARD_PRE_NAND_RAIL_PIN, true);
        }
        time::delay_ms(2);
    }
}

/// Returns `true` if [`enable_nand_hardware`] has brought up FLASH2 clocks and muxed `0x08..=0x0D`.
#[inline]
pub fn is_nand_hardware_enabled() -> bool {
    NAND_HW_ENABLED.load(Ordering::Acquire)
}

/// Bring up BEST1700 FLASH2 / SPI NAND hardware clocks, resets, AON routing, and QSPI pads.
///
/// Matches stock StrixOS `board_bes_nand_initialize()`:
/// 1. Ensures [`init_board_rails_once`] has pulsed the board rails and settled (2 ms).
/// 2. Enables `OCLK_FLASH2` (`CMU +0x010 = 0x0020_0000`) & `HCLK_FLASH2` (`CMU +0x000 = 0x2000_0000`).
/// 3. Releases resets `OCLK_FLASH2` (`CMU +0x048`) & `HCLK_FLASH2` (`CMU +0x038`).
/// 4. Sets `AON_CMU +0x154 |= 0x0080_0000`.
/// 5. Under IOMUX semaphore (`0x4008_0100`), muxes pins `0x08..=0x0D` to func 7 (`IOMUX +0x08`)
///    and clears pull-up/pull-down (`IOMUX +0x64/+0x6C`).
/// 6. Selects the safe 24 MHz oscillator clock source via `CMU +0x064 = 0x08F8_0000`
///    (skipped cleanly in Renode when `CMU +0x060 == 0`).
pub fn enable_nand_hardware() {
    if NAND_HW_ENABLED.load(Ordering::Acquire) {
        return;
    }

    init_board_rails_once();
    if NAND_HW_ENABLED.swap(true, Ordering::AcqRel) {
        return;
    }

    unsafe {
        // Enable OCLK_FLASH2 & HCLK_FLASH2, then readback + DSB
        write32(base::CMU + cmu::CLK_ENABLE_2, OCLK_FLASH2_MASK);
        write32(base::CMU + cmu::CLK_ENABLE_0, HCLK_FLASH2_MASK);
        let _ = read32(base::CMU + cmu::CLK_ENABLE_0);
        cortex_m::asm::dsb();

        // Release resets for OCLK_FLASH2 & HCLK_FLASH2, then readback + DSB
        write32(base::CMU + cmu::RST_CLEAR_2, OCLK_FLASH2_MASK);
        write32(base::CMU + cmu::RST_CLEAR_0, HCLK_FLASH2_MASK);
        let _ = read32(base::CMU + cmu::CLK_ENABLE_0);
        cortex_m::asm::dsb();
    }

    // Enable FLASH2 AON interface bit
    critical_section::with(|_| unsafe {
        modify32(base::AON_CMU + AON_FLASH2_CFG, |v| v | AON_FLASH2_EN_BIT);
    });

    // Mux pins 0x08..=0x0D to func 7 (FLASH2 QSPI) and clear pulls under IOMUX hw semaphore
    let _ = with_hw_lock(base::AON_CMU + AON_LOCK_IOMUX, true, || unsafe {
        modify32(base::IOMUX + 0x08, |v| (v & 0xFF00_0000) | 0x0077_7777);
        modify32(base::IOMUX + 0x64, |v| v & !0x0000_3F00);
        modify32(base::IOMUX + 0x6C, |v| v & !0x0000_3F00);
    });

    // Select safe 24 MHz oscillator source for FLASH2 on real silicon (CMU+0x060 != 0).
    // In Renode CMU+0x060 stays 0 so we skip the clock-mux write cleanly.
    if unsafe { read32(base::CMU + CMU_FLASH_CLK_SET) } != 0 {
        critical_section::with(|_| unsafe {
            write32(base::CMU + cmu::CLK_DISABLE_2, OCLK_FLASH2_MASK);
            write32(base::CMU + cmu::CLK_DISABLE_0, HCLK_FLASH2_MASK);
            write32(base::CMU + CMU_FLASH_CLK_CLR, FLASH2_CLK_24M_CLR_MASK);
            write32(base::CMU + cmu::CLK_ENABLE_0, HCLK_FLASH2_MASK);
            write32(base::CMU + cmu::CLK_ENABLE_2, OCLK_FLASH2_MASK);
            let _ = read32(base::CMU + CMU_FLASH_CLK_SET);
            cortex_m::asm::dsb();
        });
    }
}

/// Enable IOMUX pad muxing, pull-ups, CMU clock gates, and reset release for an I2C bus.
///
/// - **Bus 0**: pins `0x04`/`0x05` (func 2, pull-up), `CMU +0x10/+0x48 = 0x200`, `+0x08/+0x40 = 0x40`.
/// - **Bus 1**: pins `0x2E`/`0x2F` (func 2, pull-up), `IOMUX +0x48 |= bit 2`, `CMU +0x10/+0x48 = 0x400`, `+0x08/+0x40 = 0x80`.
/// - **Bus 2**: ensures [`init_board_rails_once`] ran (never disturbing pin `0x0D` once NAND is
///   enabled), configures pins `0x1E`/`0x1F` (func 4, pull-up -> `IOMUX +0x10[31:24]=0x44`,
///   `+0x64/+0x6C[31:30]`), `CMU +0x10/+0x48 = 1<<30` (clk ID `0x5B`) and `+0x08/+0x40 = 1<<21`
///   (clk ID `0x34`) with CMU readback + `DSB` per write.
pub fn enable_i2c_bus(bus: I2cBus) {
    match bus {
        I2cBus::Bus0 => {
            configure_pad(0x04, 2, PinPull::Up);
            configure_pad(0x05, 2, PinPull::Up);
            unsafe {
                cmu_write_synced(cmu::CLK_ENABLE_2, 0x0000_0200, false);
                cmu_write_synced(cmu::CLK_ENABLE_1, 0x0000_0040, false);
                cmu_write_synced(cmu::RST_CLEAR_2, 0x0000_0200, false);
                cmu_write_synced(cmu::RST_CLEAR_1, 0x0000_0040, false);
            }
        }
        I2cBus::Bus1 => {
            configure_pad(0x2E, 2, PinPull::Up);
            configure_pad(0x2F, 2, PinPull::Up);
            let _ = with_hw_lock(base::AON_CMU + AON_LOCK_IOMUX, true, || unsafe {
                modify32(base::IOMUX + IOMUX_I2C1_ROUTE, |v| v | (1 << 2));
            });
            unsafe {
                cmu_write_synced(cmu::CLK_ENABLE_2, 0x0000_0400, false);
                cmu_write_synced(cmu::CLK_ENABLE_1, 0x0000_0080, false);
                cmu_write_synced(cmu::RST_CLEAR_2, 0x0000_0400, false);
                cmu_write_synced(cmu::RST_CLEAR_1, 0x0000_0080, false);
            }
        }
        I2cBus::Bus2 => {
            // Ensure early board supply rails are up (once); never touches 0x0D after NAND init.
            init_board_rails_once();
            configure_pad(0x1E, 4, PinPull::Up);
            configure_pad(0x1F, 4, PinPull::Up);
            const CLK_5B_MASK: u32 = 1 << 30;
            const CLK_34_MASK: u32 = 1 << 21;
            unsafe {
                cmu_write_synced(cmu::CLK_ENABLE_2, CLK_5B_MASK, true);
                cmu_write_synced(cmu::CLK_ENABLE_1, CLK_34_MASK, true);
                cmu_write_synced(cmu::RST_CLEAR_2, CLK_5B_MASK, true);
                cmu_write_synced(cmu::RST_CLEAR_1, CLK_34_MASK, true);
            }
        }
        I2cBus::Bus3 | I2cBus::Bus4 => {}
    }

    // Select 24 MHz source / divider 0 shared across I2C controllers (clear CMU +0x74 mask 0x0200_0038).
    critical_section::with(|_| unsafe {
        modify32(base::CMU + CMU_PERIPH_CLK_CFG, |v| v & !0x0200_0038);
    });
}

/// Ensure UART0 module/bus clocks and reset releases remain active cleanly without disturbing
/// the pad routing already configured by BOOT2.
pub fn enable_uart0_pads() {
    unsafe {
        cmu_write_synced(cmu::CLK_ENABLE_2, 0x0000_4000, true);
        cmu_write_synced(cmu::CLK_ENABLE_1, 0x0000_0800, true);
        cmu_write_synced(cmu::RST_CLEAR_2, 0x0000_4000, true);
        cmu_write_synced(cmu::RST_CLEAR_1, 0x0000_0800, true);
    }
}

// ============================================================================
// Shared Display + GPU Refcounted Resources (PSC 0x4008_50BC, Bus 0x0E, PLL1)
// ============================================================================

/// Acquire a reference on PLL1 (`CMU +0x0E4/+0x0E8`, `user_bit`: `4` = GPU, `6` = Display).
fn pll1_enable(user_bit: u8) {
    let mask = 1u16 << (user_bit & 15);
    let prev = critical_section::with(|_| PLL1_USERS.fetch_or(mask, Ordering::AcqRel));
    if prev == 0 {
        unsafe {
            write32(base::CMU + CMU_PLL1_EN, 0x02);
            let _ = read32(base::CMU);
            cortex_m::asm::dsb();
        }
        time::delay_us(20);
        let start_us = time::now_us();
        while unsafe { (read32(base::CMU + CMU_PLL1_EN) & 0x20) == 0 }
            && time::now_us().wrapping_sub(start_us) < 2_000
        {
            core::hint::spin_loop();
        }
        unsafe {
            write32(base::CMU + CMU_PLL1_EN, 0x20);
            let _ = read32(base::CMU);
            cortex_m::asm::dsb();
        }
    } else {
        let start_us = time::now_us();
        while unsafe { (read32(base::CMU + CMU_PLL1_EN) & 0x20) == 0 }
            && time::now_us().wrapping_sub(start_us) < 2_000
        {
            core::hint::spin_loop();
        }
    }
}

/// Release a reference on PLL1 (`CMU +0x0E8 = 0x22` only when all users drop to `0`).
fn pll1_disable(user_bit: u8) {
    let mask = 1u16 << (user_bit & 15);
    critical_section::with(|_| {
        let prev = PLL1_USERS.fetch_and(!mask, Ordering::AcqRel);
        if prev != 0 && (prev & !mask) == 0 {
            unsafe {
                write32(base::CMU + CMU_PLL1_DIS, 0x22);
                let _ = read32(base::CMU);
                cortex_m::asm::dsb();
            }
        }
    });
}

/// Acquire a reference on the shared Display/GPU bus gate (`CMU +0x000/+0x038 = 0x4000`).
/// `user_bit` is a bitmask: `1 << 0` = Display/LCDC, `1 << 1` = GPU.
fn disp_bus_0e_enable(user_bit: u8) {
    critical_section::with(|_| {
        let prev = DISP_BUS_0E_USERS.fetch_or(user_bit, Ordering::AcqRel);
        if prev == 0 {
            unsafe {
                cmu_write_synced(cmu::CLK_ENABLE_0, DISP_BUS_0E_MASK, true);
                cmu_write_synced(cmu::RST_CLEAR_0, DISP_BUS_0E_MASK, true);
            }
        }
    });
}

/// Release a reference on the shared Display/GPU bus gate (`0x4000`), asserting reset and
/// gating clock only when the last user releases it.
fn disp_bus_0e_disable(user_bit: u8) {
    critical_section::with(|_| {
        let prev = DISP_BUS_0E_USERS.fetch_and(!user_bit, Ordering::AcqRel);
        if prev != 0 && (prev & !user_bit) == 0 {
            unsafe {
                cmu_write_synced(cmu::RST_SET_0, DISP_BUS_0E_MASK, true);
                cmu_write_synced(cmu::CLK_DISABLE_0, DISP_BUS_0E_MASK, true);
            }
        }
    });
}

/// Power on and refcount the BEST1700 Display/GPU PSC domain (`0x4008_50BC`, key `0xCAFE`).
///
/// `module`: `1` = GPU, `2` = Display/LCDC.
/// Only the first user (`prev == 0`) runs the power-rail ramp and transient GPU clock pulse;
/// subsequent callers skip clock toggling (preventing live GPU corruption) and perform a
/// bounded wait until the domain isolation bit (`0x002`) clears.
fn psc_display_enable(module: u8) {
    let bit = 1u16 << (module & 15);
    let prev = critical_section::with(|_| PSC_DISPLAY_USERS.fetch_or(bit, Ordering::AcqRel));
    let gate = base::PIN_ROUTER + PSC_DISP_DOMAIN;

    if prev == 0 {
        let was = unsafe { read32(gate) };
        if (was & 0x008) != 0 {
            unsafe {
                write32(gate, PSC_WRITE_KEY | 0x3F7);
                let _ = read32(base::PIN_ROUTER);
                cortex_m::asm::dsb();
            }
            time::delay_ms(1);
        }
        if (was & 0x100) != 0 {
            unsafe {
                write32(gate, PSC_WRITE_KEY | 0x2F7);
                let _ = read32(base::PIN_ROUTER);
                cortex_m::asm::dsb();
            }
            time::delay_ms(1);
        }
        if (was & 0x001) != 0 {
            unsafe {
                write32(gate, PSC_WRITE_KEY | 0x2F6);
                let _ = read32(base::PIN_ROUTER);
                cortex_m::asm::dsb();
            }
        }

        // Transient GPU clock pulse required by BEST1700 PSC before de-asserting domain clamp.
        unsafe {
            write32(base::CMU + cmu::CLK_ENABLE_0, GPU_CLK0_MASK);
            write32(base::CMU + CMU_QCLK_EN, GPU_QCLK_MASK);
            write32(base::CMU + cmu::CLK_ENABLE_2, GPU_CLK2_MASK);
            let _ = read32(base::CMU);
            cortex_m::asm::dsb();
        }
        time::delay_us(5);
        unsafe {
            write32(base::CMU + CMU_QCLK_DIS, GPU_QCLK_MASK);
            write32(base::CMU + cmu::CLK_DISABLE_2, GPU_CLK2_MASK);
            let _ = read32(base::CMU);
            cortex_m::asm::dsb();
        }

        if (was & 0x004) != 0 {
            unsafe {
                write32(gate, PSC_WRITE_KEY | 0x2F2);
                let _ = read32(base::PIN_ROUTER);
                cortex_m::asm::dsb();
            }
        }
        critical_section::with(|_| unsafe {
            if (was & 0x002) != 0 {
                write32(gate, PSC_WRITE_KEY | 0x2F0);
                let _ = read32(base::PIN_ROUTER);
                cortex_m::asm::dsb();
            }
            write32(base::CMU + cmu::CLK_DISABLE_0, GPU_CLK0_MASK);
            let _ = read32(base::CMU);
            cortex_m::asm::dsb();
        });
    } else {
        // Domain already powered or powering up: never disturb live GPU clocks.
        let start_us = time::now_us();
        while unsafe { (read32(gate) & 0x002) != 0 }
            && time::now_us().wrapping_sub(start_us) < 10_000
        {
            core::hint::spin_loop();
        }
    }
}

/// Release a reference on the BEST1700 Display/GPU PSC domain (`0x4008_50BC`).
/// Powers down the domain only when the last active user (`module`) drops the mask to `0`.
fn psc_display_disable(module: u8) {
    let bit = 1u16 << (module & 15);
    critical_section::with(|_| {
        let prev = PSC_DISPLAY_USERS.fetch_and(!bit, Ordering::AcqRel);
        if prev != 0 && (prev & !bit) == 0 {
            let gate = base::PIN_ROUTER + PSC_DISP_DOMAIN;
            unsafe {
                let was = read32(gate) & 0xFFFF;
                for step in [0x02F1u32, 0x02F3, 0x02F7, 0x03F7, 0x03FF] {
                    write32(gate, PSC_WRITE_KEY | was | step);
                    let _ = read32(base::PIN_ROUTER);
                    cortex_m::asm::dsb();
                }
            }
            DISP_LCDC_RESET_DONE.store(false, Ordering::Release);
        }
    });
}

// ============================================================================
// Display PLL, Power Domain (0x4008_50BC), Clocks, and QSPI/SPI Pads
// ============================================================================

fn ensure_display_pll_on() {
    pll1_enable(PLL1_USER_DISPLAY);
}

fn select_display_pixel_clock() {
    critical_section::with(|_| unsafe {
        modify32(base::CMU + CMU_DISP_DIV_CFG, |v| v | 0x0F00_0000);
    });
    ensure_display_pll_on();
    unsafe {
        write32(base::CMU + cmu::DISP_CLK_SET, 0x0000_0900);
        write32(base::CMU + cmu::DISP_CLK_CLR, 0x0000_1600);
    }
}

/// Switch the LCDC bus clock to 48 MHz frame-transfer speed (`CMU +0x100/+0x104`).
pub fn set_display_bus_clock_frame() {
    unsafe {
        write32(base::CMU + cmu::DISP_CLK_SET, 0x0000_8000);
        write32(base::CMU + cmu::DISP_CLK_CLR, 0x0003_6000);
    }
}

/// Switch the LCDC bus clock to command speed (~16 MHz) for QSPI register/window commands.
pub fn set_display_bus_clock_command() {
    critical_section::with(|_| unsafe {
        modify32(base::CMU + CMU_DISP_DIV_CFG, |v| v | 0x000C_0000);
    });
    ensure_display_pll_on();
    unsafe {
        write32(base::CMU + cmu::DISP_CLK_SET, 0x0001_2000);
        write32(base::CMU + cmu::DISP_CLK_CLR, 0x0002_C000);
    }
}

/// Enable the BEST1700 display power domain (`0x4008_50BC`), display PLL, pixel/bus clock
/// selections (`CMU +0x100/+0x104`), and display clock gates (`CMU +0x000, +0x038, +0x160, +0x178, +0x18C`).
pub fn enable_display_clocks() {
    if DISP_CLOCKS_ACTIVE.load(Ordering::Acquire) {
        return;
    }

    let first_powerup = !DISP_LCDC_RESET_DONE.load(Ordering::Acquire);
    select_display_pixel_clock();
    psc_display_enable(PSC_MOD_DISPLAY);
    disp_bus_0e_enable(DISP_BUS_0E_USER_DISPLAY);

    unsafe {
        write32(base::CMU + CMU_QCLK_EN, 0x0000_0080);
        write32(base::CMU + CMU_QRST_CLR, 0x0000_0080);
        write32(base::CMU + cmu::CLK_ENABLE_0, 0x0000_8000);
        write32(base::CMU + CMU_QCLK_EN, 0x0000_0040);
        write32(base::CMU + CMU_XCLK_EN, 0x0000_0040);
        write32(base::CMU + CMU_XCLK_EN, 0x0000_0080);

        if first_powerup {
            pulse_cmu_reset(cmu::RST_SET_0, cmu::RST_CLEAR_0, 0x0000_2000);
            pulse_cmu_reset(cmu::RST_SET_0, cmu::RST_CLEAR_0, 0x0000_8000);
            pulse_cmu_reset(CMU_QRST_SET, CMU_QRST_CLR, 0x0000_0040);
            write32(base::CMU + CMU_XRST_SET, 0x0000_0040);
            write32(base::CMU + CMU_XRST_SET, 0x0000_0080);
            time::delay_us(61);
            write32(base::CMU + CMU_XRST_CLR, 0x0000_0040);
            write32(base::CMU + CMU_XRST_CLR, 0x0000_0080);
        }

        set_display_bus_clock_frame();
        write32(base::CMU + CMU_XCLK_EN, 0x0000_0100);
        write32(base::CMU + CMU_XCLK_EN, 0x0000_0400);
        if first_powerup {
            write32(base::CMU + CMU_XRST_CLR, 0x0000_0100);
            write32(base::CMU + CMU_XRST_CLR, 0x0000_0400);
            DISP_LCDC_RESET_DONE.store(true, Ordering::Release);
        }
    }

    time::delay_us(100);
    DISP_CLOCKS_ACTIVE.store(true, Ordering::Release);
}

/// Return `true` while the BEST1700 display/LCDC clocks are active and out of reset.
#[inline]
pub fn display_clocks_active() -> bool {
    DISP_CLOCKS_ACTIVE.load(Ordering::Acquire)
}

/// Gate off the BEST1700 display clocks (`CMU +0x004, +0x034, +0x104, +0x164, +0x17C, +0x188`)
/// and release `PLL1_USER_DISPLAY` without disturbing an active GPU via shared bus/PLL1 refcounting.
pub fn disable_display_clocks() {
    if !DISP_CLOCKS_ACTIVE.swap(false, Ordering::AcqRel) {
        return;
    }

    unsafe {
        write32(base::CMU + CMU_XCLK_DIS, 0x0000_0100);
        write32(base::CMU + CMU_XCLK_DIS, 0x0000_0400);
        write32(base::CMU + cmu::DISP_CLK_CLR, 0x0003_E000);
    }
    disp_bus_0e_disable(DISP_BUS_0E_USER_DISPLAY);
    unsafe {
        write32(base::CMU + CMU_QRST_SET, 0x0000_0080);
        write32(base::CMU + CMU_QCLK_DIS, 0x0000_0080);
        write32(base::CMU + cmu::CLK_DISABLE_0, 0x0000_8000);
        write32(base::CMU + CMU_QCLK_DIS, 0x0000_0040);
        write32(base::CMU + CMU_XCLK_DIS, 0x0000_0040);
        write32(base::CMU + CMU_XCLK_DIS, 0x0000_0080);
        write32(base::CMU + cmu::DISP_CLK_CLR, 0x0000_1F00);
    }
    pll1_disable(PLL1_USER_DISPLAY);
}

// ============================================================================
// GPU (GC265 / GCNanoUltraV) Clocks, Power, Reset, and Light Sleep
// ============================================================================

/// Configure the BEST1700 GPU clock source and divider (`CMU +0x070`, `+0x13C`, PLL1).
///
/// Supported targets:
/// - `0`: release GPU PLL1 vote without changing mux
/// - `24`, `48`, `96`: oscillator / RC / fixed clocks (releases GPU PLL1 vote)
/// - other (e.g. `200`): enables PLL1 (bit 4), sets `CMU +0x13C` bit 19, and configures divider.
pub fn set_gpu_freq_mhz(mhz: u32) {
    match mhz {
        0 => {
            GPU_USES_PLL1.store(false, Ordering::Release);
            pll1_disable(PLL1_USER_GPU);
        }
        24 => {
            critical_section::with(|_| unsafe {
                modify32(base::CMU + CMU_GPU_CLK_CFG, |v| v & !0x0003_8000);
                let _ = read32(base::CMU);
                cortex_m::asm::dsb();
            });
            GPU_USES_PLL1.store(false, Ordering::Release);
            pll1_disable(PLL1_USER_GPU);
        }
        48 => {
            critical_section::with(|_| unsafe {
                modify32(base::CMU + CMU_GPU_CLK_CFG, |v| (v & !0x0002_0000) | 0x0001_8000);
                let _ = read32(base::CMU);
                cortex_m::asm::dsb();
            });
            GPU_USES_PLL1.store(false, Ordering::Release);
            pll1_disable(PLL1_USER_GPU);
        }
        96 => {
            critical_section::with(|_| unsafe {
                modify32(base::CMU + CMU_GPU_CLK_CFG, |v| (v & !0x0002_8000) | 0x0001_0000);
                let _ = read32(base::CMU);
                cortex_m::asm::dsb();
            });
            GPU_USES_PLL1.store(false, Ordering::Release);
            pll1_disable(PLL1_USER_GPU);
        }
        _ => {
            let div = (mhz.saturating_add(199) / mhz).clamp(1, 5);
            GPU_USES_PLL1.store(true, Ordering::Release);
            pll1_enable(PLL1_USER_GPU);
            critical_section::with(|_| unsafe {
                modify32(base::CMU + CMU_GPU_PLL_GATE, |v| v | GPU_PLL_GATE_BIT);
                modify32(base::CMU + CMU_GPU_CLK_CFG, |v| v & !0x0001_8000);
                if div <= 1 {
                    modify32(base::CMU + CMU_GPU_CLK_CFG, |v| (v & !0x0000_4000) | 0x0006_0000);
                } else {
                    let enc = (div - 2).min(3);
                    modify32(base::CMU + CMU_GPU_CLK_CFG, |v| {
                        (v & !0x001C_0000) | (enc << 19) | 0x0002_4000
                    });
                }
                let _ = read32(base::CMU);
                cortex_m::asm::dsb();
            });
        }
    }
}

/// Power on the Display/GPU domain (refcounted), configure GPU frequency (`mhz`), enable
/// shared bus `0x4000` and all 3 GPU clocks, and execute the sequential hardware reset pulses.
pub fn enable_gpu_clocks(mhz: u32) {
    psc_display_enable(PSC_MOD_GPU);
    set_gpu_freq_mhz(mhz);
    disp_bus_0e_enable(DISP_BUS_0E_USER_GPU);

    unsafe {
        cmu_write_synced(cmu::CLK_ENABLE_0, GPU_CLK0_MASK, true);
        cmu_write_synced(CMU_QCLK_EN, GPU_QCLK_MASK, true);
        cmu_write_synced(cmu::CLK_ENABLE_2, GPU_CLK2_MASK, true);

        pulse_cmu_reset_us(cmu::RST_SET_0, cmu::RST_CLEAR_0, GPU_CLK0_MASK, 61);
        pulse_cmu_reset_us(CMU_QRST_SET, CMU_QRST_CLR, GPU_QCLK_MASK, 61);
        pulse_cmu_reset_us(cmu::RST_SET_2, cmu::RST_CLEAR_2, GPU_CLK2_MASK, 122);
    }

    GPU_ENABLED.store(true, Ordering::Release);
    GPU_AWAKE.store(true, Ordering::Release);
}

/// Gracefully quiesce the GPU AXI port (`CMU +0x1A0/+0x1AC` bit 5 under `MEMSC0`), assert
/// GPU resets, gate clocks, restore 24 MHz clock mux, and release PSC/bus references.
pub fn disable_gpu_clocks() {
    // 1. AXI low-power handshake under cross-core MEMSC0 semaphore (up to 10 ms bounded wait).
    let _ = with_hw_lock(base::CMU + CMU_LOCK_MEMSC0, true, || unsafe {
        modify32(base::CMU + CMU_AXI_LP_REQ, |v| v | GPU_AXI_LP_BIT);
        let _ = read32(base::CMU);
        cortex_m::asm::dsb();
    });
    for _ in 0..1000 {
        if unsafe { (read32(base::CMU + CMU_AXI_LP_ACK) & GPU_AXI_LP_BIT) != 0 } {
            break;
        }
        time::delay_us(10);
    }

    // 2. Assert all 3 GPU resets and settle for 5 us.
    unsafe {
        cmu_write_synced(cmu::RST_SET_0, GPU_CLK0_MASK, true);
        cmu_write_synced(CMU_QRST_SET, GPU_QCLK_MASK, true);
        cmu_write_synced(cmu::RST_SET_2, GPU_CLK2_MASK, true);
    }
    time::delay_us(5);

    // 3. Release shared bus 0x4000, gate GPU clocks, return freq to 24 MHz, release PSC domain.
    disp_bus_0e_disable(DISP_BUS_0E_USER_GPU);
    unsafe {
        cmu_write_synced(cmu::CLK_DISABLE_0, GPU_CLK0_MASK, true);
        cmu_write_synced(CMU_QCLK_DIS, GPU_QCLK_MASK, true);
        cmu_write_synced(cmu::CLK_DISABLE_2, GPU_CLK2_MASK, true);
    }
    set_gpu_freq_mhz(24);
    psc_display_disable(PSC_MOD_GPU);

    // 4. Clear AXI low-power request bit under MEMSC0.
    let _ = with_hw_lock(base::CMU + CMU_LOCK_MEMSC0, true, || unsafe {
        modify32(base::CMU + CMU_AXI_LP_REQ, |v| v & !GPU_AXI_LP_BIT);
        let _ = read32(base::CMU);
        cortex_m::asm::dsb();
    });

    GPU_AWAKE.store(false, Ordering::Release);
    GPU_ENABLED.store(false, Ordering::Release);
}

/// Ungate GPU clocks (re-enabling `PLL1_USER_GPU` first if configured for PLL1)
/// without resetting GPU state or touching the PSC domain.
/// Safe no-op if the GPU is not enabled or is already awake.
pub fn gpu_wakeup() {
    if !GPU_ENABLED.load(Ordering::Acquire) || GPU_AWAKE.load(Ordering::Acquire) {
        return;
    }
    if GPU_USES_PLL1.load(Ordering::Acquire) {
        pll1_enable(PLL1_USER_GPU);
    }
    disp_bus_0e_enable(DISP_BUS_0E_USER_GPU);
    unsafe {
        cmu_write_synced(cmu::CLK_ENABLE_0, GPU_CLK0_MASK, true);
        cmu_write_synced(CMU_QCLK_EN, GPU_QCLK_MASK, true);
        cmu_write_synced(cmu::CLK_ENABLE_2, GPU_CLK2_MASK, true);
    }
    GPU_AWAKE.store(true, Ordering::Release);
}

/// Gate off GPU clocks and release `PLL1_USER_GPU` for light sleep without asserting resets
/// or powering down PSC. Safe no-op if the GPU is not enabled or is already asleep.
pub fn gpu_sleep() {
    if !GPU_ENABLED.load(Ordering::Acquire) || !GPU_AWAKE.load(Ordering::Acquire) {
        return;
    }
    GPU_AWAKE.store(false, Ordering::Release);
    unsafe {
        cmu_write_synced(cmu::CLK_DISABLE_0, GPU_CLK0_MASK, true);
        cmu_write_synced(CMU_QCLK_DIS, GPU_QCLK_MASK, true);
        cmu_write_synced(cmu::CLK_DISABLE_2, GPU_CLK2_MASK, true);
    }
    disp_bus_0e_disable(DISP_BUS_0E_USER_GPU);
    if GPU_USES_PLL1.load(Ordering::Acquire) {
        pll1_disable(PLL1_USER_GPU);
    }
}

/// Return `true` when GPU clocks are enabled, awake, and the PSC display domain reports ready.
pub fn gpu_clocks_ready() -> bool {
    GPU_ENABLED.load(Ordering::Acquire)
        && GPU_AWAKE.load(Ordering::Acquire)
        && unsafe { (read32(base::PIN_ROUTER + PSC_DISP_DOMAIN) & 0x10F) == 0 }
}

/// Pulse the LCDC sub-block resets required between early and main LCDC initialization.
pub fn pulse_display_lcdc_resets() {
    unsafe {
        pulse_cmu_reset(CMU_XRST_SET, CMU_XRST_CLR, 0x0000_0040);
        pulse_cmu_reset(CMU_QRST_SET, CMU_QRST_CLR, 0x0000_0040);
        pulse_cmu_reset(CMU_XRST_SET, CMU_XRST_CLR, 0x0000_0080);
    }
}

/// Enable the auxiliary dual-QSPI clock routing bit required on board version 0.
pub fn enable_display_dual_qspi_clock() {
    critical_section::with(|_| unsafe {
        modify32(base::CMU + CMU_PERIPH_CLK_CFG, |v| v | 0x1800_0000);
    });
}

/// Enable clocks, reset release, and 6 MHz / 8-bit framing for `DISPLAY_SPI` (`0x4000_9000`).
pub fn enable_display_spi_controller() {
    unsafe {
        write32(base::CMU + cmu::CLK_ENABLE_2, 0x0000_1000);
        write32(base::CMU + cmu::CLK_ENABLE_1, 0x0000_0200);
        write32(base::CMU + cmu::RST_CLEAR_2, 0x0000_1000);
        write32(base::CMU + cmu::RST_CLEAR_1, 0x0000_0200);

        write32(base::DISPLAY_SPI + DISP_SPI_CR0, 0x0007_0100);
        write32(base::DISPLAY_SPI + DISP_SPI_CFG88, 0);
        write32(base::DISPLAY_SPI + DISP_SPI_CR1, 2);
        write32(base::DISPLAY_SPI + DISP_SPI_CPSR, 2);
        write32(base::DISPLAY_SPI + DISP_SPI_DMACR, 0);
        write32(base::DISPLAY_SPI + DISP_SPI_RXCR, 0);
    }
    critical_section::with(|_| unsafe {
        modify32(base::CMU + CMU_SPI_CLK_CFG, |v| v & !0x2380_0000);
    });
}

/// Switch a 5-pin display QSPI lane group (`clock_pin..clock_pin+5`) between QSPI (func 2)
/// and high-impedance GPIO input (func 0).
pub fn set_display_qspi_bus_mode(clock_pin: u8, qspi_mode: bool) {
    let func = if qspi_mode { 2 } else { 0 };
    for offset in 0..5u8 {
        configure_pad(clock_pin + offset, func, PinPull::None);
    }
    if !qspi_mode {
        for offset in 0..5u8 {
            gpio::set_input(clock_pin + offset);
        }
    }
}

/// Mux the 3 hardware SPI readback pins (`0x3C`, `0x3F`, `0x3E`) into func 2 during
/// `DISPLAY_SPI` reads, or back into idle GPIO input when QSPI owns the panel bus.
pub fn set_display_spi_read_pins(active: bool) {
    if active {
        for pin in DISP_SPI_READ_PINS {
            configure_pad(pin, 2, PinPull::None);
        }
        let _ = with_hw_lock(base::AON_CMU + AON_LOCK_IOMUX, true, || unsafe {
            modify32(base::IOMUX + IOMUX_SPI_ROUTE, |v| v & !0x02);
        });
    } else {
        for pin in DISP_SPI_READ_PINS {
            configure_pad(pin, 0, PinPull::None);
            gpio::set_input(pin);
        }
    }
}

/// Configure display QSPI pads (`0x31..=0x35`, func 2, drive 15; plus right route `0x59..=0x5D`
/// for board version `0`) and prepare the hardware SPI read pins (`0x3C`, `0x3F`, `0x3E`).
pub fn configure_display_qspi_pads(board_version: i8) {
    for pin in 0x30..=0x35u8 {
        set_pad_drive(pin, 15);
    }
    set_display_qspi_bus_mode(DISP_QSPI_LEFT_START, true);

    if board_version == 0 {
        for pin in 0x58..=0x5Du8 {
            set_pad_drive(pin, 15);
        }
        set_display_qspi_bus_mode(DISP_QSPI_RIGHT_V0_START, true);
    }

    // Leave SPI readback pins idle (GPIO input) with IOMUX routing prepared; they are
    // transiently switched to func 2 only while a hardware SPI read transaction runs.
    set_display_spi_read_pins(false);
    let _ = with_hw_lock(base::AON_CMU + AON_LOCK_IOMUX, true, || unsafe {
        modify32(base::IOMUX + IOMUX_SPI_ROUTE, |v| v & !0x02);
    });
}

/// Clean Cortex-M55 D-cache lines over `[start_addr, start_addr + len)` and issue `DSB`.
///
/// DTCM (`0x2000_0000..0x2040_0000`) is hardware tightly-coupled and configured Non-Cacheable
/// in the MPU, so a single `DSB` guarantees DMA visibility without thousands of `DCCMVAC` writes.
pub fn dcache_clean_range(start_addr: usize, len: usize) {
    if len == 0 {
        cortex_m::asm::dsb();
        return;
    }
    let end = start_addr.saturating_add(len);
    if start_addr >= 0x2000_0000 && end <= 0x2040_0000 {
        cortex_m::asm::dsb();
        return;
    }
    let mut addr = start_addr & !31usize;
    while addr < end {
        unsafe { write32(SCB_DCCMVAC, addr as u32) };
        addr = addr.saturating_add(32);
    }
    cortex_m::asm::dsb();
}

/// Invalidate Cortex-M55 D-cache lines over `[start_addr, start_addr + len)` and issue `DSB`.
pub fn dcache_invalidate_range(start_addr: usize, len: usize) {
    if len == 0 {
        cortex_m::asm::dsb();
        return;
    }
    let end = start_addr.saturating_add(len);
    if start_addr >= 0x2000_0000 && end <= 0x2040_0000 {
        cortex_m::asm::dsb();
        return;
    }
    let mut addr = start_addr & !31usize;
    while addr < end {
        unsafe { write32(SCB_DCIMVAC, addr as u32) };
        addr = addr.saturating_add(32);
    }
    cortex_m::asm::dsb();
}

// ============================================================================
// eFuse Reader & PMU GPADC BOARD_ID Probing
// ============================================================================

/// Read a 16-bit eFuse calibration word (`0..=255`) twice and verify both readings match.
pub fn read_efuse_word(word: u8) -> Option<u16> {
    let mut readings = [0u16; 2];
    for slot in &mut readings {
        unsafe {
            write32(EFUSE_BASE + EFUSE_CTRL, 0x0004_0000);
            write32(EFUSE_BASE + EFUSE_CTRL, 0x0006_0000);
            write32(EFUSE_BASE + EFUSE_CTRL, 0x0006_0000 | (word as u32));
        }
        time::delay_us(30);
        unsafe { write32(EFUSE_BASE + EFUSE_CTRL, 0x0007_0000 | (word as u32)) };
        time::delay_us(5);
        unsafe { write32(EFUSE_BASE + EFUSE_CTRL, 0x0006_0000 | (word as u32)) };
        time::delay_us(2);
        let raw = unsafe { read32(EFUSE_BASE + EFUSE_DATA) };
        *slot = ((raw | (raw >> 16)) & 0xFFFF) as u16;
        unsafe { write32(EFUSE_BASE + EFUSE_CTRL, 0x0004_0000) };
        time::delay_us(30);
        unsafe { write32(EFUSE_BASE + EFUSE_CTRL, 0) };
    }
    if readings[0] == readings[1] {
        Some(readings[0])
    } else {
        None
    }
}

struct GpadcCurve {
    split_code: u16,
    low_slope: f32,
    low_intercept: f32,
    high_slope: f32,
    high_intercept: f32,
}

impl GpadcCurve {
    fn from_efuses(adc_bits: u32) -> Self {
        let p400 = read_efuse_word(0x10).unwrap_or(0);
        let p900 = read_efuse_word(0x11).unwrap_or(0);
        let p1400 = read_efuse_word(0x12).unwrap_or(0);

        if p400 != 0 && p900 != 0 && p1400 != 0 && p400 != p900 && p900 != p1400 {
            let a = p400 as f32;
            let b = p900 as f32;
            let c = p1400 as f32;
            return Self {
                split_code: p900,
                low_slope: 500.0 / (b - a),
                low_intercept: (400.0 * b - 900.0 * a) / (b - a),
                high_slope: 500.0 / (c - b),
                high_intercept: (900.0 * c - 1400.0 * b) / (c - b),
            };
        }

        let shift = adc_bits.saturating_sub(10);
        let default_lo = (428u32 << shift) as f32;
        let default_hi = (565u32 << shift) as f32;

        let f3 = read_efuse_word(0x03).unwrap_or(0);
        let f4 = read_efuse_word(0x04).unwrap_or(0);
        let mut lo = if f3 != 0 { f3 as f32 } else { default_lo };
        let mut hi = if f4 != 0 { f4 as f32 } else { default_hi };
        if lo == hi {
            lo = default_lo;
            hi = default_hi;
        }
        Self {
            split_code: 0,
            low_slope: 250.0 / (hi - lo),
            low_intercept: (800.0 * hi - 1050.0 * lo) / (hi - lo),
            high_slope: 0.0,
            high_intercept: 0.0,
        }
    }

    fn code_to_mv(&self, raw: u16) -> u16 {
        let (slope, intercept) = if self.split_code > 0 && raw > self.split_code {
            (self.high_slope, self.high_intercept)
        } else {
            (self.low_slope, self.low_intercept)
        };
        let mv = ((raw as f64) * (slope as f64) + (intercept as f64)) as f32;
        if mv > 0.0 {
            (mv as u32).min(u16::MAX as u32) as u16
        } else {
            0
        }
    }
}

/// Match calibrated `BOARD_ID` millivolts against the strict open bounds from `input.md`.
const fn match_board_version_mv(mv: u16) -> i8 {
    // Open bounds: (center - tol, center + tol)
    const BOUNDS: [(u16, u16); 5] = [
        (750, 1050), // v0: 900 ± 150 mV
        (450, 750),  // v1: 600 ± 150 mV
        (230, 370),  // v2: 300 ± 70 mV
        (90, 230),   // v3: 160 ± 70 mV
        (0, 87),     // v4: 17 +70/-17 mV
    ];
    let mut i = 0;
    while i < BOUNDS.len() {
        let (lo, hi) = BOUNDS[i];
        if mv > lo && mv < hi {
            return i as i8;
        }
        i += 1;
    }
    -1
}

/// Perform one blocking PMU GPADC channel 3 (`BOARD_ID`) conversion and restore all modified
/// PMU/clock/GPIO state afterwards. Returns `None` on busy, bus failure, or timeout.
fn sample_gpadc_board_id(adc_mask: u16) -> Option<u16> {
    const SETUP: [(u16, u16, u16); 7] = [
        (PMU_REG_BG_CTRL, 0x0000, 0x00F0),
        (PMU_REG_BG_TRIM, 0x0000, 0x3000),
        (PMU_REG_ADC_STAT_MASK, 0x0000, PMU_ADC_CH3_BIT),
        (PMU_REG_ATP_EN, 0x0000, 0x1000),
        (PMU_REG_ATP_CFG, 0xFFFF, 0x007A),
        (PMU_REG_ADC_CH_EN, 0x0000, PMU_ADC_CH3_BIT),
        (PMU_REG_ADC_START, 0x0000, 0x0020),
    ];
    const STEP_MASK_IDX: usize = 2;
    const STEP_CH_IDX: usize = 5;
    const STEP_START_IDX: usize = 6;

    let mut saved = [0u16; SETUP.len()];
    for (i, &(reg, _, _)) in SETUP.iter().enumerate() {
        saved[i] = ispi::try_read_reg(ispi::SLAVE_PMU, reg)?;
    }
    let init_status = ispi::try_read_reg(ispi::SLAVE_PMU, PMU_REG_ADC_STATUS)?;
    if (saved[STEP_CH_IDX] & 0x00FF) != 0
        || (saved[STEP_START_IDX] & 0x0030) != 0
        || (init_status & PMU_ADC_CH3_BIT) != 0
    {
        return None;
    }

    let dcdc_clk_was_on = unsafe { (read32(base::AON_CMU + AON_CLK_EN) & AON_CLK_DCDC_BIT) != 0 };

    // Enable board-ID resistor divider (GPIO 0x4F high) and settle.
    configure_pad(PIN_BOARD_ID_EN, 0, PinPull::None);
    gpio::set_output(PIN_BOARD_ID_EN, true);
    time::delay_ms(50);
    time::delay_us(1_000);

    let mut applied = 0usize;
    let mut ok = true;
    for (i, &(reg, clear, set)) in SETUP.iter().enumerate() {
        if i == STEP_MASK_IDX {
            time::delay_us(200);
            if !dcdc_clk_was_on {
                unsafe { write32(base::AON_CMU + AON_CLK_EN, AON_CLK_DCDC_BIT) };
            }
        }
        applied = i + 1;
        let next = (saved[i] & !clear) | set;
        if !ispi::try_write_reg(ispi::SLAVE_PMU, reg, next) {
            ok = false;
            break;
        }
        if i == STEP_MASK_IDX && !ispi::try_write_reg(ispi::SLAVE_PMU, PMU_REG_ADC_STATUS, PMU_ADC_CH3_BIT) {
            ok = false;
            break;
        }
    }

    let mut raw_sample = None;
    if ok {
        time::delay_us(200);
        let fast_start = time::read_fast_ticks_6mhz();
        let slow_start = read_slow_ticks();
        let mut ready = false;
        loop {
            match ispi::try_read_reg(ispi::SLAVE_PMU, PMU_REG_ADC_STATUS) {
                Some(st) if (st & PMU_ADC_CH3_BIT) != 0 => {
                    ready = true;
                    break;
                }
                None => break,
                _ => {}
            }
            if time::read_fast_ticks_6mhz().wrapping_sub(fast_start) >= 12_000
                || read_slow_ticks().wrapping_sub(slow_start) >= 35
            {
                break;
            }
            core::hint::spin_loop();
        }
        if ready
            && ispi::try_write_reg(ispi::SLAVE_PMU, PMU_REG_ADC_STATUS, PMU_ADC_CH3_BIT)
            && let Some(data) = ispi::try_read_reg(ispi::SLAVE_PMU, PMU_REG_ADC_DATA_CH3)
        {
            raw_sample = Some(data & adc_mask);
        }
    }

    // Restore PMU controls, pulse ADC reset, and drop DCDC clock vote if we added it.
    let started = applied > STEP_START_IDX;
    while applied > 0 {
        applied -= 1;
        let (reg, _, _) = SETUP[applied];
        let _ = ispi::try_write_reg(ispi::SLAVE_PMU, reg, saved[applied]);
        if applied == STEP_MASK_IDX {
            if started {
                if let Some(rst_orig) = ispi::try_read_reg(ispi::SLAVE_PMU, PMU_REG_ADC_RST) {
                    let _ = ispi::try_write_reg(
                        ispi::SLAVE_PMU,
                        PMU_REG_ADC_RST,
                        (rst_orig & !0x0C00) | 0x0800,
                    );
                    let _ = ispi::try_write_reg(ispi::SLAVE_PMU, PMU_REG_ADC_RST, rst_orig);
                }
                let _ = ispi::try_write_reg(ispi::SLAVE_PMU, PMU_REG_ADC_STATUS, PMU_ADC_CH3_BIT);
            }
            if !dcdc_clk_was_on {
                unsafe { write32(base::AON_CMU + AON_CLK_DIS, AON_CLK_DCDC_BIT) };
            }
        }
    }

    // Leave BOARD_ID divider disabled (output low) per stock adc_service_init.
    gpio::set_output(PIN_BOARD_ID_EN, false);
    raw_sample
}

/// Probe hardware board revision safely via PMU GPADC channel 3 (`BOARD_ID`).
///
/// Averages two GPADC conversions calibrated against eFuse words `0x10..=0x12` (or `0x03`/`0x04`).
/// When GPADC is unpopulated or unresponsive (such as in Renode), cleanly falls back to
/// version `4` (`from_gpadc = false`) without disturbing panel SPI/QSPI bring-up.
pub fn probe_board_version() -> BoardVersion {
    let pmu_id = match ispi::try_read_reg(ispi::SLAVE_PMU, PMU_REG_CHIP_ID) {
        Some(v) => v,
        None => return BoardVersion::fallback_default(),
    };
    let pmu_rev = match ispi::try_read_reg(ispi::SLAVE_PMU, PMU_REG_REV_ID) {
        Some(v) => v,
        None => return BoardVersion::fallback_default(),
    };

    // Only PMU family 0x18F (type 6 = 0x0650, type 7 = 0x1050) speaks the 29-bit framing.
    if (pmu_id >> 4) != 0x18F {
        return BoardVersion::fallback_default();
    }
    let adc_bits = match pmu_rev {
        0x0650 => 12u32,
        0x1050 => 15u32,
        _ => return BoardVersion::fallback_default(),
    };
    let adc_mask = ((1u32 << adc_bits) - 1) as u16;

    // Take sample 0 first; if GPADC is unpopulated (Renode), bail before touching eFuses.
    let first = match sample_gpadc_board_id(adc_mask) {
        Some(raw) => raw,
        None => return BoardVersion::fallback_default(),
    };

    let curve = GpadcCurve::from_efuses(adc_bits);
    let second = sample_gpadc_board_id(adc_mask);

    let mut raw_sum = 0u32;
    let mut raw_cnt = 0u32;
    let mut valid_mv_sum = 0u32;
    let mut valid_cnt = 0u32;
    let mut all_mv_sum = 0u32;

    for sample in [Some(first), second].into_iter().flatten() {
        let mv = curve.code_to_mv(sample);
        raw_sum += sample as u32;
        raw_cnt += 1;
        all_mv_sum += mv as u32;
        if mv > 10 {
            valid_mv_sum += mv as u32;
            valid_cnt += 1;
        }
    }

    let mean_raw = (raw_sum / raw_cnt) as u16;
    let mean_mv = if valid_cnt > 0 {
        (valid_mv_sum / valid_cnt) as u16
    } else {
        (all_mv_sum / raw_cnt) as u16
    };
    let version = if valid_cnt > 0 {
        match_board_version_mv(mean_mv)
    } else {
        -1
    };

    BoardVersion {
        version,
        raw_adc: Some(mean_raw),
        voltage_mv: Some(mean_mv),
        from_gpadc: true,
    }
}
