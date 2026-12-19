//! PL011-compatible UART0 console (`0x4000_B000`) with persistent RAM ring mirror.

use core::fmt::{self, Write};
use orange_pac::{base, mem, read32, write32, write8};

const UART_DR: u32 = 0x00;
const UART_FR: u32 = 0x18;
const UART_IBRD: u32 = 0x24;
const UART_FBRD: u32 = 0x28;
const UART_LCRH: u32 = 0x2C;
const UART_CR: u32 = 0x30;
const UART_IMSC: u32 = 0x38;
const UART_ICR: u32 = 0x44;
const FR_TXFF: u32 = 1 << 5;

const LOG_MAGIC: u32 = 0x4F52_474C; // "ORGL"

/// Persistent RAM ring buffer header at `0x202E_2000`.
#[repr(C)]
struct RamLogHeader {
    magic: u32,
    write_pos: u32,
    total_written: u32,
    reserved: u32,
}

const LOG_HEADER_SIZE: usize = core::mem::size_of::<RamLogHeader>();
const LOG_BODY_SIZE: usize = mem::RAM_LOG_SIZE - LOG_HEADER_SIZE;

/// Initialize UART0 clocks, 921600 8N1 TX/RX framing, and the persistent RAM ring log header.
pub fn init() {
    crate::silicon::enable_uart0_pads();
    unsafe {
        write32(base::UART0 + UART_CR, 0);
        write32(base::UART0 + UART_IMSC, 0);
        write32(base::UART0 + UART_ICR, 0xFFFF_FFFF);
        // 24 MHz / (16 * 1.625) = 921600 baud (matches BOOT2 console)
        write32(base::UART0 + UART_IBRD, 1);
        write32(base::UART0 + UART_FBRD, 0x28);
        write32(base::UART0 + UART_LCRH, 0x70); // 8-bit, FIFOs enabled
        // Enable UART + TX + RX (bits 0, 8, 9)
        write32(base::UART0 + UART_CR, 0x0301);

        let hdr = mem::RAM_LOG_ADDR as *mut RamLogHeader;
        if core::ptr::read_volatile(&(*hdr).magic) != LOG_MAGIC {
            core::ptr::write_volatile(&mut (*hdr).magic, LOG_MAGIC);
            core::ptr::write_volatile(&mut (*hdr).write_pos, 0);
            core::ptr::write_volatile(&mut (*hdr).total_written, 0);
            core::ptr::write_volatile(&mut (*hdr).reserved, 0);
        }
    }
}

/// Write a single byte to UART0 and mirror into persistent RAM log.
#[inline]
pub fn put_byte(b: u8) {
    unsafe {
        let mut spins = 0u32;
        while (read32(base::UART0 + UART_FR) & FR_TXFF) != 0 && spins < 10_000 {
            spins += 1;
        }
        write32(base::UART0 + UART_DR, b as u32);
        append_ram_log(b);
    }
}

#[inline]
unsafe fn append_ram_log(b: u8) {
    unsafe {
        let hdr = mem::RAM_LOG_ADDR as *mut RamLogHeader;
        if core::ptr::read_volatile(&(*hdr).magic) != LOG_MAGIC {
            return;
        }
        let pos = core::ptr::read_volatile(&(*hdr).write_pos) as usize % LOG_BODY_SIZE;
        write8(mem::RAM_LOG_ADDR + LOG_HEADER_SIZE as u32 + pos as u32, b);
        let next = ((pos + 1) % LOG_BODY_SIZE) as u32;
        core::ptr::write_volatile(&mut (*hdr).write_pos, next);
        let tot = core::ptr::read_volatile(&(*hdr).total_written).wrapping_add(1);
        core::ptr::write_volatile(&mut (*hdr).total_written, tot);
    }
}

pub fn write_str_raw(s: &str) {
    for &b in s.as_bytes() {
        put_byte(b);
    }
}

pub struct UartWriter;

impl Write for UartWriter {
    fn write_str(&mut self, s: &str) -> fmt::Result {
        write_str_raw(s);
        Ok(())
    }
}

pub fn _print(args: fmt::Arguments<'_>) {
    critical_section::with(|_| {
        let _ = UartWriter.write_fmt(args);
    });
}

#[macro_export]
macro_rules! log_print {
    ($($arg:tt)*) => {
        $crate::uart::_print(core::format_args!($($arg)*))
    };
}

#[macro_export]
macro_rules! log_println {
    () => {
        $crate::uart::_print(core::format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::uart::_print(core::format_args!("{}\n", core::format_args!($($arg)*)))
    };
}
