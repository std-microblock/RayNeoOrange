#![no_std]
//! Peripheral Access Crate (PAC) for Bestechnic BEST1700 on RayNeo iO smart glasses.
//!
//! All base addresses, register offsets, memory map regions, and IRQ numbers are
//! verified against the RayNeo iO hardware documentation and `best1700-ap.repl`.

use core::ptr::{read_volatile, write_volatile};

/// Memory map constants for the BEST1700 AP (Cortex-M55).
pub mod mem {
    pub const ITCM_BASE: u32 = 0x0010_0000;
    pub const ITCM_SIZE: u32 = 0x0010_0000;

    pub const NOR_XIP_BASE: u32 = 0x1000_0000;
    pub const NOR_UNCACHED_BASE: u32 = 0x3000_0000;
    pub const NOR_SIZE: u32 = 0x0100_0000;

    pub const AP_XIP_BASE: u32 = 0x1019_0000;
    pub const AP_UNCACHED_BASE: u32 = 0x3019_0000;
    pub const AP_PARTITION_SIZE: u32 = 0x009F_0000;

    pub const OTA_INFO_UNCACHED: u32 = 0x3018_0000;
    pub const OTA_FLAG_UNCACHED: u32 = 0x3018_8000;
    pub const FACTORY_MOUNT_ANGLES: u32 = 0x30FF_2000;
    pub const FACTORY_CALIB_BASE: u32 = 0x30FF_C000;
    pub const FACTORY_CALIB_BACKUP: u32 = 0x30FF_E000;

    pub const PSRAM_BASE: u32 = 0x1800_0000;
    pub const PSRAM_AP_BASE: u32 = 0x1A10_0000;
    pub const PSRAM_AP_END: u32 = 0x1B60_0000;
    pub const PSRAM_UNCACHED_OFFSET: u32 = 0x2000_0000;

    pub const DTCM_BASE: u32 = 0x2010_0000;
    pub const DTCM_BOOT_PARAMS: u32 = 0x2010_0400;
    pub const DTCM_USABLE_BASE: u32 = 0x2010_0500;
    pub const DTCM_USABLE_END: u32 = 0x202E_0000;

    /// Persistent RAM area preserved across warm chip resets.
    pub const BOOT_RECORD_ADDR: u32 = 0x202E_0000;
    pub const BOOT_RECORD_PREV_ADDR: u32 = 0x202E_0800;
    pub const RAM_LOG_ADDR: u32 = 0x202E_2000;
    pub const RAM_LOG_SIZE: usize = 0x4000; // 16 KiB

    pub const BTH_NOR_UNCACHED: u32 = 0x2800_0000;
    pub const BTH_RAM_BASE: u32 = 0x2300_0000;
    pub const AON_RAM_BASE: u32 = 0x23C0_0000;

    pub const BT_RAM_BASE: u32 = 0x6800_0000;
    pub const BT_RADIO_LOAD_ADDR: u32 = 0x6840_0000;
    pub const BT_HCI_TABLE_ADDR: u32 = 0x6800_4000;
    pub const BT_EXCHANGE_RAM: u32 = 0x6D02_0000;
}

/// Peripheral MMIO base addresses.
pub mod base {
    // Clocks & Reset
    pub const CMU: u32 = 0x4000_0000;
    pub const AON_CMU: u32 = 0x4008_0000;

    // Timers & Watchdog
    pub const FAST_TIMER0: u32 = 0x4000_5000;
    pub const FAST_TIMER1: u32 = 0x4000_5020;
    pub const WDT_SP805: u32 = 0x4008_2000;
    pub const SLOW_TIMER0: u32 = 0x4008_3000;
    pub const SLOW_TIMER1: u32 = 0x4008_3020;

    // UART (PL011 compatible)
    pub const UART0: u32 = 0x4000_B000;
    pub const UART1: u32 = 0x4000_C000;

    // I2C (DesignWare APB I2C)
    pub const I2C0: u32 = 0x4000_6000;
    pub const I2C1: u32 = 0x4000_7000;
    pub const I2C2: u32 = 0x4007_5000;
    pub const I2C3: u32 = 0x4007_6000;
    pub const I2C4: u32 = 0x4007_7000;

    // Internal SPI (PMU / RF / ChipID / RTC)
    pub const ISPI: u32 = 0x4000_A000;

    // GPIO & IOMUX & Pin IRQ Router
    pub const GPIO0: u32 = 0x4008_1000;
    pub const PIN_ROUTER: u32 = 0x4008_5000;
    pub const IOMUX: u32 = 0x4008_6000;
    pub const GPIO1_PANEL: u32 = 0x4008_9000;
    pub const GPIO2: u32 = 0x4008_A000;

    // Flash & PSRAM controllers
    pub const NOR_CTRL: u32 = 0x4019_0000;
    pub const NAND_CTRL: u32 = 0x4019_8000;
    pub const NAND_CACHE: u32 = 0x3400_0000;
    pub const BTH_NOR_CTRL: u32 = 0x5014_0000;
    pub const PSRAM_CTRL: u32 = 0x4032_0000;

    // DMA
    pub const DMA0: u32 = 0x401A_0000;
    pub const DMA1: u32 = 0x401A_8000;
    pub const DMA2: u32 = 0x4026_0000;

    // Display & GPU
    pub const DISPLAY_SPI: u32 = 0x4000_9000;
    pub const LCDC: u32 = 0x401C_0000;
    pub const GPU: u32 = 0x401F_0000;
    pub const GPU_RAM: u32 = 0x2250_0000;

    // Bluetooth HCI controller & doorbell
    pub const BT_CMU: u32 = 0x6E03_0000;
    pub const BT_DOORBELL: u32 = 0x4000_0140;

    // Audio IPC
    pub const AUDIO_IPC: u32 = 0x4000_0090;
    pub const AUDIO_DTCM: u32 = 0x20A8_0000;

    // Cortex-M55 System Control Space
    pub const SCB_VTOR: u32 = 0xE000_ED08;
    pub const SCB_AIRCR: u32 = 0xE000_ED0C;
    pub const SCB_CFSR: u32 = 0xE000_ED28;
    pub const SCB_HFSR: u32 = 0xE000_ED2C;
    pub const SCB_MMFAR: u32 = 0xE000_ED34;
    pub const SCB_BFAR: u32 = 0xE000_ED38;
    pub const SCB_CPACR: u32 = 0xE000_ED88;
    pub const NVIC_ISER0: u32 = 0xE000_E100;
    pub const NVIC_ICER0: u32 = 0xE000_E180;
    pub const NVIC_ICPR0: u32 = 0xE000_E280;
    pub const NVIC_IPR0: u32 = 0xE000_E400;
}

/// External NVIC interrupt numbers (0..127, vector index = irq + 16).
pub mod irq {
    pub const PIN_ROUTER: u16 = 2;
    pub const WATCHDOG: u16 = 10;
    pub const DISPLAY: u16 = 27;
    pub const GPU: u16 = 33;
    pub const DMA0: u16 = 37;
    pub const DMA1: u16 = 38;
    pub const DMA2: u16 = 39;
    pub const I2C0: u16 = 50;
    pub const I2C1: u16 = 51;
    pub const I2C2: u16 = 52;
    pub const I2C3: u16 = 53;
    pub const I2C4: u16 = 54;
    pub const UART0: u16 = 55;
    pub const UART1: u16 = 56;
    pub const SLOW_TIMER0: u16 = 58;
    pub const SLOW_TIMER1: u16 = 59;
    pub const FAST_TIMER0: u16 = 72;
    pub const FAST_TIMER1: u16 = 73;
    pub const AUDIO_RX: u16 = 76;
    pub const AUDIO_DONE: u16 = 79;
    pub const BT_TX_DONE: u16 = 102;
    pub const BT_AUX_TX_DONE: u16 = 103;
    pub const BT_RX_READY: u16 = 104;
}

/// Board GPIO pin numbers (`pin = bank * 32 + bit`).
pub mod pins {
    // Bank 0 (0x4008_1000)
    pub const TEMPLE_HALL: u8 = 0x00; // P0_0: 0 = open, 1 = folded
    pub const CROWN_BUTTON: u8 = 0x01; // P0_1: active-low press
    pub const IMU_INT: u8 = 0x11;

    // Bank 1 / panelPins (0x4008_9000)
    pub const PANEL_PIXEL_EN: u8 = 0x2B; // bit 11: high = pixel supply on
    pub const PANEL_1V2_EN: u8 = 0x2C; // bit 12
    pub const PANEL_1V8_EN: u8 = 0x2D; // bit 13
    pub const PANEL_CS_LEFT: u8 = 0x30; // bit 16: active-low
    pub const PANEL_CS_RIGHT: u8 = 0x37; // bit 23: active-low

    // Bank 2 (0x4008_A000)
    pub const PANEL_RST_LEFT: u8 = 0x4C; // bit 12
    pub const PANEL_RST_RIGHT: u8 = 0x4D; // bit 13
    pub const CROWN_OTS_INT: u8 = 0x4E; // bit 14: active-low optical crown IRQ
}

/// Known I2C 7-bit device addresses on RayNeo iO.
pub mod i2c_addr {
    // Bus 0
    pub const STATUS_LED_AW21104: u8 = 0x30;
    pub const GAUGE_LEFT_MAX17335: u8 = 0x36;
    pub const GAUGE_LEFT_NV: u8 = 0x0B;
    pub const CROWN_MIXO_OTS: u8 = 0x74;
    pub const GAUGE_RIGHT_MAX17335: u8 = 0x76;
    pub const GAUGE_RIGHT_NV: u8 = 0x4B;

    // Bus 1 / Bus 2
    pub const IMU_TDK_ICM45608: u8 = 0x68;
    pub const IMU_ST_LSM6DSR: u8 = 0x6A;
    pub const PANEL_SUPPLY_MAX77713: u8 = 0x70;
    pub const LIGHT_SENSOR_W1160: u8 = 0x38;
    pub const CHARGER_SC8315: u8 = 0x6B;
}

/// CMU / AON_CMU register offsets.
pub mod cmu {
    pub const CLK_ENABLE_0: u32 = 0x000;
    pub const CLK_DISABLE_0: u32 = 0x004;
    pub const CLK_ENABLE_1: u32 = 0x008;
    pub const CLK_DISABLE_1: u32 = 0x00C;
    pub const CLK_ENABLE_2: u32 = 0x010;
    pub const CLK_DISABLE_2: u32 = 0x014;
    pub const RST_CLEAR_0: u32 = 0x038;
    pub const RST_SET_0: u32 = 0x034;
    pub const RST_CLEAR_1: u32 = 0x040;
    pub const RST_SET_1: u32 = 0x03C;
    pub const RST_CLEAR_2: u32 = 0x048;
    pub const RST_SET_2: u32 = 0x044;
    pub const DISP_CLK_SET: u32 = 0x100;
    pub const DISP_CLK_CLR: u32 = 0x104;
    pub const WDT_GATE: u32 = 0x194;
    pub const FAST_TICKS_LO: u32 = 0x288; // 6 MHz 64-bit monotonic counter
    pub const FAST_TICKS_HI: u32 = 0x28C;

    // AON_CMU offsets (from 0x4008_0000)
    pub const AON_SW_BOOTMODE: u32 = 0x038;
    pub const AON_SLOW_TICKS: u32 = 0x050; // ~16 kHz counter
    pub const AON_RESET_SET: u32 = 0x0C8;
}

/// Volatile 32-bit MMIO read.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned MMIO or memory address for a volatile 32-bit read.
#[inline(always)]
pub unsafe fn read32(addr: u32) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

/// Volatile 32-bit MMIO write.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned MMIO or memory address for a volatile 32-bit write,
/// and writing `val` must not violate memory safety invariants.
#[inline(always)]
pub unsafe fn write32(addr: u32, val: u32) {
    unsafe { write_volatile(addr as *mut u32, val) }
}

/// Volatile 32-bit MMIO read-modify-write.
///
/// # Safety
/// `addr` must be a valid, 4-byte-aligned MMIO or memory address supporting read-modify-write,
/// and no concurrent writer may race with this access.
#[inline(always)]
pub unsafe fn modify32(addr: u32, f: impl FnOnce(u32) -> u32) {
    unsafe {
        let v = read32(addr);
        write32(addr, f(v));
    }
}

/// Volatile 8-bit MMIO read.
///
/// # Safety
/// `addr` must be a valid MMIO or memory address for a volatile 8-bit read.
#[inline(always)]
pub unsafe fn read8(addr: u32) -> u8 {
    unsafe { read_volatile(addr as *const u8) }
}

/// Volatile 8-bit MMIO write.
///
/// # Safety
/// `addr` must be a valid MMIO or memory address for a volatile 8-bit write,
/// and writing `val` must not violate memory safety invariants.
#[inline(always)]
pub unsafe fn write8(addr: u32, val: u8) {
    unsafe { write_volatile(addr as *mut u8, val) }
}

/// Enable an external NVIC interrupt line and set its priority (0x00..=0xE0, multiple of 0x20).
#[inline]
pub fn nvic_enable(irq_num: u16, priority: u8) {
    let idx = (irq_num / 32) as u32;
    let bit = 1u32 << (irq_num % 32);
    unsafe {
        write8(base::NVIC_IPR0 + irq_num as u32, priority);
        write32(base::NVIC_ICPR0 + idx * 4, bit);
        write32(base::NVIC_ISER0 + idx * 4, bit);
    }
}

/// Disable an external NVIC interrupt line.
#[inline]
pub fn nvic_disable(irq_num: u16) {
    let idx = (irq_num / 32) as u32;
    let bit = 1u32 << (irq_num % 32);
    unsafe {
        write32(base::NVIC_ICER0 + idx * 4, bit);
    }
}
