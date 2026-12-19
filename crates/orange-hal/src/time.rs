//! BEST1700 hardware timers + `embassy-time-driver` (1 MHz tick rate).
//!
//! Uses CMU 6 MHz 64-bit monotonic counter (`0x4000_0288 / 0x28C`) for `now()`,
//! and the Cortex-M55 core `SysTick` (`0xE000_E010`, Exception #15, external 16 kHz
//! reference clock — identical to Stock Strix OS `1.0.8.13` `0x104b3b6e` and Renode's
//! `systickFrequency: 16000`) for one-shot alarm wakeups with zero CMU clock-gate
//! dependencies.

use core::cell::RefCell;
use core::task::Waker;
use critical_section::Mutex;
use embassy_time_driver::Driver;
use embassy_time_queue_utils::Queue;
use orange_pac::{base, cmu, read32, write8, write32};

// ARMv8-M Cortex-M55 core SysTick registers (always clocked, external 16 kHz source)
const SYSTICK_CTRL: u32 = 0xE000_E010;
const SYSTICK_LOAD: u32 = 0xE000_E014;
const SYSTICK_VAL: u32 = 0xE000_E018;
const SCB_SHPR3_SYSTICK_PRI: u32 = 0xE000_ED23;

// CLKSOURCE = 0 (external 16 kHz / 16.384 kHz AON clock), TICKINT = bit 1, ENABLE = bit 0
const SYSTICK_CTRL_DISABLED: u32 = 0x02;
const SYSTICK_CTRL_ARM: u32 = 0x03;
const SYSTICK_MAX_RELOAD: u64 = 0x00FF_FFFF; // 24-bit max (~1024 s @ 16 kHz)

/// Read the 64-bit 6 MHz hardware monotonic counter atomically.
#[inline]
pub fn read_fast_ticks_6mhz() -> u64 {
    unsafe {
        loop {
            let hi1 = read32(base::CMU + cmu::FAST_TICKS_HI);
            let lo = read32(base::CMU + cmu::FAST_TICKS_LO);
            let hi2 = read32(base::CMU + cmu::FAST_TICKS_HI);
            if hi1 == hi2 {
                return ((hi1 as u64) << 32) | (lo as u64);
            }
        }
    }
}

/// Microseconds elapsed since boot (1 MHz = 6 MHz / 6).
#[inline]
pub fn now_us() -> u64 {
    read_fast_ticks_6mhz() / 6
}

/// Milliseconds elapsed since boot.
#[inline]
pub fn now_ms() -> u64 {
    now_us() / 1_000
}

/// Blocking microsecond delay using the 6 MHz hardware counter.
#[inline]
pub fn delay_us(us: u32) {
    let start = read_fast_ticks_6mhz();
    let wait = (us as u64) * 6;
    while read_fast_ticks_6mhz().wrapping_sub(start) < wait {
        core::hint::spin_loop();
    }
}

/// Blocking millisecond delay.
#[inline]
pub fn delay_ms(ms: u32) {
    delay_us(ms.saturating_mul(1_000));
}

struct AlarmState {
    queue: Queue,
}

struct Best1700TimeDriver {
    state: Mutex<RefCell<AlarmState>>,
}

embassy_time_driver::time_driver_impl!(static DRIVER: Best1700TimeDriver = Best1700TimeDriver {
    state: Mutex::new(RefCell::new(AlarmState {
        queue: Queue::new(),
    })),
});

impl Best1700TimeDriver {
    fn arm_hw_timer(&self, at_us: u64) {
        if at_us == u64::MAX {
            unsafe {
                write32(SYSTICK_CTRL, SYSTICK_CTRL_DISABLED);
                write32(SYSTICK_VAL, 0);
            }
            return;
        }
        let now = now_us();
        let delta_us = at_us.saturating_sub(now);
        // External SysTick reference is 16.384 kHz on real BEST1700 silicon (16.000 kHz in Renode).
        // Rounding up at 16 kHz guarantees we wake within <= 1 ms; if real 16.384 kHz wakes 2.4%
        // early, on_irq() immediately re-arms for the remaining microseconds.
        let ticks_16k = (delta_us.saturating_mul(16).saturating_add(999) / 1_000)
            .clamp(1, SYSTICK_MAX_RELOAD) as u32;
        unsafe {
            write32(SYSTICK_CTRL, SYSTICK_CTRL_DISABLED);
            write32(SYSTICK_LOAD, ticks_16k);
            write32(SYSTICK_VAL, 0);
            write32(SYSTICK_VAL, 0);
            write32(SYSTICK_CTRL, SYSTICK_CTRL_ARM);
            cortex_m::asm::dsb();
        }
    }

    fn on_irq(&self) {
        unsafe {
            // Stop periodic re-firing until next_expiration() schedules the next alarm.
            write32(SYSTICK_CTRL, SYSTICK_CTRL_DISABLED);
            let _ = read32(SYSTICK_CTRL);
        }
        critical_section::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            let now = now_us();
            let next = state.queue.next_expiration(now);
            self.arm_hw_timer(next);
        });
    }
}

impl Driver for Best1700TimeDriver {
    fn now(&self) -> u64 {
        now_us()
    }

    fn schedule_wake(&self, at: u64, waker: &Waker) {
        critical_section::with(|cs| {
            let mut state = self.state.borrow(cs).borrow_mut();
            if state.queue.schedule_wake(at, waker) {
                let now = now_us();
                let next = state.queue.next_expiration(now);
                self.arm_hw_timer(next);
            }
        });
    }
}

/// Initialize the Cortex-M55 core `SysTick` alarm timer (Exception #15, external 16 kHz source).
pub fn init() {
    unsafe {
        write8(SCB_SHPR3_SYSTICK_PRI, 0x80);
        write32(SYSTICK_CTRL, SYSTICK_CTRL_DISABLED);
        write32(SYSTICK_LOAD, 0x00FF_FFFF);
        write32(SYSTICK_VAL, 0);
        cortex_m::asm::dsb();
    }
}

/// Called from `orange-boot`'s vector table on Exception #15 (`SysTick`).
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_systick() {
    DRIVER.on_irq();
}

/// Legacy NVIC 73 symbol kept for compatibility if linked directly.
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_fast_timer1() {
    DRIVER.on_irq();
}
