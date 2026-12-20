//! Internal SPI (`0x4000_A000`) for BEST1700 PMU, Chip ID, and Battery-Backed Calendar RTC.
//!
//! Uses the cross-core PMU hardware semaphore (`CMU + 0x0C8`) and initializes the 29-bit
//! ISPI framing on first access for real BEST1700 silicon while staying 100% compatible with
//! `BesInternalSpi.cs` in Renode.

use core::sync::atomic::{AtomicBool, Ordering};

use orange_pac::{base, cmu, modify32, read32, write32};

use crate::silicon;

const ISPI_CR0: u32 = 0x00;
const ISPI_CR1: u32 = 0x04;
const ISPI_DR: u32 = 0x08;
const ISPI_SR: u32 = 0x0C;
const ISPI_CPSR: u32 = 0x10;
const ISPI_ICR: u32 = 0x20;
const ISPI_DMACR: u32 = 0x24;
const ISPI_RXCR: u32 = 0x2C;
const ISPI_TXCR: u32 = 0x30;
const ISPI_CFG88: u32 = 0x88;

const CMU_SPI_CLK_CFG: u32 = 0x0A8;
const ISPI_CR1_BASE: u32 = 0x0802;

const SR_RX_NOT_EMPTY: u32 = 1 << 2;
const SR_BUSY: u32 = 1 << 4;

pub const SLAVE_PMU: u8 = 0;
pub const SLAVE_RF: u8 = 2;
pub const SLAVE_ANA: u8 = 5;
pub const SLAVE_CHIP_ID: u8 = 7;

/// Page-select values written to RF register `0x00` when accessing RF pages `1..=3`
/// (`addr14` bits `[13:12]`, verified from Stock `1.0.8.13` `0x00106df8`).
const RF_PAGE_VALS: [u16; 4] = [0xA000, 0xA010, 0xA020, 0xA030];

static ISPI_INITIALIZED: AtomicBool = AtomicBool::new(false);

unsafe fn ensure_ispi_ready() {
    if !ISPI_INITIALIZED.swap(true, Ordering::AcqRel) {
        unsafe {
            write32(base::CMU + cmu::CLK_ENABLE_2, 0x0000_2000);
            write32(base::CMU + cmu::CLK_ENABLE_1, 0x0000_0400);
            write32(base::CMU + cmu::RST_CLEAR_2, 0x0000_2000);
            write32(base::CMU + cmu::RST_CLEAR_1, 0x0000_0400);

            write32(base::ISPI + ISPI_CR0, 0x001C_0100); // 29-bit analog SPI frame
            write32(base::ISPI + ISPI_CFG88, 0);
            write32(base::ISPI + ISPI_CR1, ISPI_CR1_BASE);
            write32(base::ISPI + ISPI_CPSR, 2);
            write32(base::ISPI + ISPI_DMACR, 0);
            write32(base::ISPI + ISPI_RXCR, 0);
            modify32(base::CMU + CMU_SPI_CLK_CFG, |v| v & !0x4400_0000);
        }
    }
}

/// Perform one raw 29-bit ISPI frame while the caller already holds the appropriate lock(s).
unsafe fn raw_transfer_unlocked(slave: u8, word: u32, is_read: bool) -> Option<u32> {
    unsafe {
        ensure_ispi_ready();
        write32(
            base::ISPI + ISPI_CR1,
            ISPI_CR1_BASE | (((slave & 0x0F) as u32) << 7),
        );
        // Drain any stale RX FIFO entries before issuing the new frame.
        for _ in 0..16 {
            if (read32(base::ISPI + ISPI_SR) & SR_RX_NOT_EMPTY) == 0 {
                break;
            }
            let _ = read32(base::ISPI + ISPI_DR);
        }
        if is_read {
            write32(base::ISPI + ISPI_ICR, 0xFFFF_FFFF);
        }
        write32(base::ISPI + ISPI_TXCR, 0);
        write32(base::ISPI + ISPI_DR, word);

        for _ in 0..20_000u32 {
            let sr = read32(base::ISPI + ISPI_SR);
            if (sr & SR_RX_NOT_EMPTY) != 0 && (sr & SR_BUSY) == 0 {
                return Some(read32(base::ISPI + ISPI_DR));
            }
        }
        None
    }
}

fn transfer_locked(slave: u8, word: u32, is_read: bool) -> Option<u32> {
    silicon::try_with_pmu_lock(|| unsafe { raw_transfer_unlocked(slave, word, is_read) }).flatten()
}

#[inline]
unsafe fn raw_rf_write(reg10: u16, val: u16) -> bool {
    let cmd = (((reg10 & 0x3FF) as u32) << 18) | ((val as u32) << 2);
    unsafe { raw_transfer_unlocked(SLAVE_RF, cmd, false).is_some() }
}

#[inline]
unsafe fn raw_rf_read(reg10: u16) -> Option<u16> {
    let cmd = (1u32 << 28) | (((reg10 & 0x3FF) as u32) << 18);
    unsafe { raw_transfer_unlocked(SLAVE_RF, cmd, true) }
        .map(|reply| ((reply >> 2) & 0xFFFF) as u16)
}

/// Read a 16-bit paged BEST1700 2.4 GHz RF transceiver register (`SLAVE_RF = 2`).
///
/// `addr14` encodes page in bits `[13:12]` (`0..=3`) and register index in bits `[9:0]`.
/// Holds both `AON_CMU + 0x108` and `CMU + 0xC8`, switching RF page via reg `0x00` and
/// restoring `0xA000` before releasing the locks (matching Stock `1.0.8.13` `0x00106d84`).
pub fn rf_read_reg(addr14: u16) -> Option<u16> {
    let page = ((addr14 >> 12) & 0x03) as usize;
    let reg = addr14 & 0x03FF;
    silicon::try_with_rf_lock(|| unsafe {
        if page != 0 {
            let _ = raw_rf_write(0x000, RF_PAGE_VALS[page]);
        }
        let res = raw_rf_read(reg);
        if page != 0 {
            let _ = raw_rf_write(0x000, RF_PAGE_VALS[0]);
        }
        res
    })
    .flatten()
}

/// Write a 16-bit paged BEST1700 2.4 GHz RF transceiver register (`SLAVE_RF = 2`).
pub fn rf_write_reg(addr14: u16, val: u16) -> bool {
    let page = ((addr14 >> 12) & 0x03) as usize;
    let reg = addr14 & 0x03FF;
    silicon::try_with_rf_lock(|| unsafe {
        if page != 0 {
            let _ = raw_rf_write(0x000, RF_PAGE_VALS[page]);
        }
        let ok = raw_rf_write(reg, val);
        if page != 0 {
            let _ = raw_rf_write(0x000, RF_PAGE_VALS[0]);
        }
        ok
    })
    .unwrap_or(false)
}

/// Read-modify-write a 16-bit paged RF transceiver register `(old & !clear_mask) | (set_val & clear_mask)`.
pub fn rf_modify_reg(addr14: u16, clear_mask: u16, set_val: u16) -> bool {
    let Some(cur) = rf_read_reg(addr14) else {
        return false;
    };
    rf_write_reg(addr14, (cur & !clear_mask) | (set_val & clear_mask))
}

/// Fallible 16-bit register read from an internal SPI slave (`0..=15`) under the PMU semaphore.
pub fn try_read_reg(slave: u8, reg: u16) -> Option<u16> {
    let cmd = (1u32 << 28) | (((reg & 0x3FF) as u32) << 18);
    transfer_locked(slave, cmd, true).map(|reply| ((reply >> 2) & 0xFFFF) as u16)
}

/// Fallible 16-bit register write on an internal SPI slave (`0..=15`) under the PMU semaphore.
pub fn try_write_reg(slave: u8, reg: u16, val: u16) -> bool {
    let cmd = (((reg & 0x3FF) as u32) << 18) | ((val as u32) << 2);
    transfer_locked(slave, cmd, false).is_some()
}

/// Read a 16-bit register from an internal SPI slave (0..15).
pub fn read_reg(slave: u8, reg: u16) -> u16 {
    try_read_reg(slave, reg).unwrap_or(0)
}

/// Write a 16-bit register on an internal SPI slave (0..15).
pub fn write_reg(slave: u8, reg: u16, val: u16) {
    let _ = try_write_reg(slave, reg, val);
}

/// Read chip identifier (expected `0x1700` on BEST1700).
pub fn read_chip_id() -> u16 {
    read_reg(SLAVE_CHIP_ID, 0x00)
}

/// Read PMU silicon ID (expected `0x18F0` on RayNeo iO).
pub fn read_pmu_id() -> u16 {
    read_reg(SLAVE_PMU, 0x00)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct RtcDateTime {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

#[inline]
fn bcd(tens: u16, units: u16) -> u8 {
    ((tens * 10) + (units & 0xF)) as u8
}

/// Read the battery-backed PMU calendar RTC (`0x17D..0x180`).
pub fn read_rtc() -> RtcDateTime {
    let ms = read_reg(SLAVE_PMU, 0x17D);
    let hr = read_reg(SLAVE_PMU, 0x17E);
    let dt = read_reg(SLAVE_PMU, 0x17F);
    let yr = read_reg(SLAVE_PMU, 0x180);
    RtcDateTime {
        year: 2000 + bcd((yr >> 4) & 0xF, yr & 0xF) as u16,
        month: bcd((dt >> 12) & 0x1, (dt >> 8) & 0xF),
        day: bcd((dt >> 4) & 0x3, dt & 0xF),
        weekday: ((dt >> 13) & 0x7) as u8,
        hour: bcd((hr >> 4) & 0x3, hr & 0xF),
        minute: bcd((ms >> 12) & 0x7, (ms >> 8) & 0xF),
        second: bcd((ms >> 4) & 0x7, ms & 0xF),
    }
}
