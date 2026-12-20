//! GPIO banks 0/1/2 and `BesPinRouter` (`0x4008_5000`, NVIC 2) driver.

use orange_pac::{base, irq, nvic_enable, read32, write32};

// BesPanelPins / GPIO bank register offsets (verified from BesDisplay.cs)
const OUT_SET: u32 = 0x00;
const DIR_SET: u32 = 0x04;
const OUT_CLR: u32 = 0x0C;
const DIR_CLR: u32 = 0x10;
#[allow(dead_code)]
const INT_EN_CLR: u32 = 0x18;
const INT_MASK_CLR: u32 = 0x1C;
const INT_EDGE_CLR: u32 = 0x20;
const INT_POL_CLR: u32 = 0x24;
const INT_EN_SET: u32 = 0x30;
#[allow(dead_code)]
const INT_MASK_SET: u32 = 0x34;
const INT_EDGE_SET: u32 = 0x38;
const INT_POL_SET: u32 = 0x3C;
const INT_STATUS: u32 = 0x40;
const INT_CLR: u32 = 0x4C;
const LEVELS: u32 = 0x50;

// BesPinRouter offsets
const ROUTER_MASK_BANK0: u32 = 0x0FC;
const ROUTER_STAT_BANK0: u32 = 0x108;
const ROUTER_MASK_BANK1: u32 = 0x1A4;
const ROUTER_STAT_BANK1: u32 = 0x1A8;
const ROUTER_MASK_BANK2: u32 = 0x1C8;
const ROUTER_STAT_BANK2: u32 = 0x1CC;

#[inline]
pub const fn bank_base(pin: u8) -> u32 {
    match pin / 32 {
        0 => base::GPIO0,
        1 => base::GPIO1_PANEL,
        _ => base::GPIO2,
    }
}

#[inline]
pub const fn pin_mask(pin: u8) -> u32 {
    1u32 << (pin % 32)
}

/// Configure pin as output and set its initial level.
#[inline]
pub fn set_output(pin: u8, high: bool) {
    let b = bank_base(pin);
    let m = pin_mask(pin);
    unsafe {
        if high {
            write32(b + OUT_SET, m);
        } else {
            write32(b + OUT_CLR, m);
        }
        write32(b + DIR_SET, m);
    }
}

/// Set output pin high or low (assumes already configured as output).
#[inline]
pub fn write_pin(pin: u8, high: bool) {
    let b = bank_base(pin);
    let m = pin_mask(pin);
    unsafe {
        if high {
            write32(b + OUT_SET, m);
        } else {
            write32(b + OUT_CLR, m);
        }
    }
}

/// Configure pin as input.
#[inline]
pub fn set_input(pin: u8) {
    let b = bank_base(pin);
    let m = pin_mask(pin);
    unsafe {
        write32(b + DIR_CLR, m);
    }
}

/// Read current logic level of a pin (`true` = high).
#[inline]
pub fn read_pin(pin: u8) -> bool {
    let b = bank_base(pin);
    let m = pin_mask(pin);
    unsafe { (read32(b + LEVELS) & m) != 0 }
}

/// Read entire 32-bit level word of a bank (0, 1, or 2).
#[inline]
pub fn read_bank_levels(bank: u8) -> u32 {
    let b = match bank {
        0 => base::GPIO0,
        1 => base::GPIO1_PANEL,
        _ => base::GPIO2,
    };
    unsafe { read32(b + LEVELS) }
}

/// Enable edge/level interrupt on a GPIO pin and unmask it in the PinRouter.
pub fn enable_pin_irq(pin: u8, edge: bool, active_high: bool) {
    let bank = pin / 32;
    let b = bank_base(pin);
    let m = pin_mask(pin);
    unsafe {
        write32(b + DIR_CLR, m);
        write32(b + INT_CLR, m);
        if edge {
            write32(b + INT_EDGE_SET, m);
        } else {
            write32(b + INT_EDGE_CLR, m);
        }
        if active_high {
            write32(b + INT_POL_SET, m);
        } else {
            write32(b + INT_POL_CLR, m);
        }
        write32(b + INT_MASK_CLR, m);
        write32(b + INT_EN_SET, m);

        let router_mask_reg = match bank {
            0 => ROUTER_MASK_BANK0,
            1 => ROUTER_MASK_BANK1,
            _ => ROUTER_MASK_BANK2,
        };
        let cur = read32(base::PIN_ROUTER + router_mask_reg);
        write32(base::PIN_ROUTER + router_mask_reg, cur | m);
    }
}

/// Read & clear pending latched interrupts for all three GPIO banks.
pub fn clear_pending_irqs() -> [u32; 3] {
    unsafe {
        let s0 = read32(base::PIN_ROUTER + ROUTER_STAT_BANK0) | read32(base::GPIO0 + INT_STATUS);
        let s1 = read32(base::PIN_ROUTER + ROUTER_STAT_BANK1) | read32(base::GPIO1_PANEL + INT_STATUS);
        let s2 = read32(base::PIN_ROUTER + ROUTER_STAT_BANK2) | read32(base::GPIO2 + INT_STATUS);
        if s0 != 0 {
            write32(base::GPIO0 + INT_CLR, s0);
        }
        if s1 != 0 {
            write32(base::GPIO1_PANEL + INT_CLR, s1);
        }
        if s2 != 0 {
            write32(base::GPIO2 + INT_CLR, s2);
        }
        [s0, s1, s2]
    }
}

/// Initialize the GPIO interrupt router on NVIC line 2.
pub fn init_router() {
    nvic_enable(irq::PIN_ROUTER, 0xA0);
}
