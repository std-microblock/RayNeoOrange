#![no_std]
//! Early boot, BES1700 v5 image header, Cortex-M55 vector table, ITCM relocation,
//! cache & 16-region Armv8-M MPU protection, SP805 watchdog, trial auto-rollback guard,
//! ITCM-resident `analog_boot()`, emergency panel power-off, persistent crash record,
//! and safe chip reset.

pub mod analog;
pub mod fast_ota;
pub mod guard;
pub mod mpu;

pub use analog::{
    ANALOG_STATE_NOT_RUN, ANALOG_STATE_RUNNING, AnalogReport, AnalogState, analog_boot,
    last_analog_report,
};
pub use guard::{
    BOOT_REASON_TRIAL_END, DEFAULT_TRIAL_DURATION_MS, OTAV_ATTEMPTS_ADDR, OTAV_MAGIC,
    OTAV_MAGIC_ADDR, OTAV_STATE_ADDR, OTAV_STATE_ADOP, OTAV_STATE_IDLE, OTAV_STATE_PEND,
    OTAV_STATE_RBK, TrialConfig, TrialState, boot_guard, end_trial_and_rollback,
    inspect_trial_state, is_real_trial, read_boot_records, read_ram_log_chunk, trial_elapsed_ms,
    trial_expired, trial_remaining_ms, trial_state,
};

use core::arch::global_asm;
use core::fmt::Write;
use core::panic::PanicInfo;
use core::sync::atomic::{AtomicBool, Ordering};
use orange_pac::{base, cmu, irq, mem, nvic_enable, pins, read32, write32};

// ============================================================================
// BES1700 v5 Header, Entry Trampoline, and Reset Sequence
// ============================================================================
// Matches `RayNeo-emulator/scripts/boot-ap.py::ap_entry`:
//   +0x00: 0xFFFFFFFF (OTA installer / Renode writes 0xBE57EC1C)
//   +0x04: 0x00050000 (BES v5 format)
//   +0x08: 0x00000000
//   +0x0C: __build_info_uncached (0x3019xxxx)
//   +0x10: ldr r0, [pc, #0x50]; bx r0  (loads literal at +0x64 = 0x10190015)
//   +0x14: b.w _orange_reset_body
//   +0x64: .word 0x10190015, _stack_top
global_asm!(
    r#"
    .section .bes_header, "ax"
    .align 2
    .global _bes_header_entry
_bes_header_entry:
    .word 0xFFFFFFFF
    .word 0x00050000
    .word 0x00000000
    .word __build_info_uncached
    .hword 0x4814
    .hword 0x4700
    .thumb_func
_bes_trampoline_target:
    b.w _orange_reset_body
    .space (0x64 - (. - _bes_header_entry)), 0x00
    .word _bes_trampoline_target
    .word _stack_top

    .section .build_info, "a"
    .align 2
    .ascii "\nCHIP=best1700\nSW_VER=RayNeoOrange-0.1.0\nPROFILE=TRIAL 180S\n\0"

    .section .text._orange_reset_body, "ax"
    .align 2
    .thumb_func
    .global _orange_reset_body
_orange_reset_body:
    cpsid i

    // 1. Immediately arm SP805 watchdog (8 s IRQ / 16 s hard reset @ 16384 Hz = 131,072 ticks).
    // Do NOT set 0x4000_0194 |= 0x0C (which pauses WDT on silicon); re-lock WDT_LOCK=1 + readback.
    ldr r0, =0x40082000
    ldr r1, =0x1ACCE551
    str r1, [r0, #0xC00]
    ldr r1, =131072
    str r1, [r0, #0x00]
    movs r1, #1
    str r1, [r0, #0x0C]
    movs r1, #3
    str r1, [r0, #0x08]
    movs r1, #1
    str r1, [r0, #0xC00]
    ldr r1, [r0, #0xC00]

    // 2. Take over VTOR immediately so faults never fall back to unknown mask ROM
    ldr r0, =0xE000ED08
    ldr r1, =__vector_table
    str r1, [r0]
    // Enable MemManage (bit 16), BusFault (bit 17), UsageFault (bit 18) in SCB->SHCSR
    ldr r0, =0xE000ED24
    ldr r1, [r0]
    orr r1, r1, #0x00070000
    str r1, [r0]
    dsb
    isb

    // 3. Configure MSP and hardware stack limit (Armv8-M MSPLIM)
    //    (Panel safety power-off runs in _orange_rust_entry right after GPIO clocks are enabled.)
    ldr r0, =_stack_limit
    msr msplim, r0
    ldr r0, =_stack_top
    msr msp, r0

    // 4. Enable FPU (CP10 & CP11 full access in CPACR)
    ldr r0, =0xE000ED88
    ldr r1, [r0]
    orr r1, r1, #(0xF << 20)
    str r1, [r0]
    dsb
    isb

    // 5. Copy .itcm from NOR FLASH (__siitcm) to zero-wait-state ITCM (__sitcm..__eitcm)
    //    and invalidate I-cache afterwards.
    ldr r0, =__sitcm
    ldr r1, =__eitcm
    ldr r2, =__siitcm
10:
    cmp r0, r1
    bhs 11f
    ldr r3, [r2], #4
    str r3, [r0], #4
    b 10b
11:
    dsb
    ldr r0, =0xE000EF50
    movs r1, #0
    str r1, [r0]
    dsb
    isb

    // 7. Copy .data from NOR FLASH to DTCM
    ldr r0, =__sdata
    ldr r1, =__edata
    ldr r2, =__sidata
1:
    cmp r0, r1
    bhs 2f
    ldr r3, [r2], #4
    str r3, [r0], #4
    b 1b
2:
    // 8. Zero .bss in DTCM
    ldr r0, =__sbss
    ldr r1, =__ebss
    movs r2, #0
3:
    cmp r0, r1
    bhs 4f
    str r2, [r0], #4
    b 3b
4:
    // 9. Jump into Rust early boot entry
    bl _orange_rust_entry
5:
    wfi
    b 5b

    // Default empty handler for unused IRQs (bound via PROVIDE in link.ld)
    .thumb_func
    .global _orange_default_irq
_orange_default_irq:
    bx lr

    // Fault/NMI trampolines capturing exact stacked exception frame (MSP/PSP -> PC & LR)
    .thumb_func
    .global _orange_fault_nmi
_orange_fault_nmi:
    movs r0, #8
    b _orange_fault_tramp

    .thumb_func
    .global _orange_fault_hard
_orange_fault_hard:
    movs r0, #2
    b _orange_fault_tramp

    .thumb_func
    .global _orange_fault_mm
_orange_fault_mm:
    movs r0, #3
    b _orange_fault_tramp

    .thumb_func
    .global _orange_fault_bus
_orange_fault_bus:
    movs r0, #4
    b _orange_fault_tramp

    .thumb_func
    .global _orange_fault_usage
_orange_fault_usage:
    movs r0, #5
    b _orange_fault_tramp

    .thumb_func
    .global _orange_watchdog_irq
_orange_watchdog_irq:
    movs r0, #6
    b _orange_fault_tramp

    .thumb_func
_orange_fault_tramp:
    tst lr, #4
    ite eq
    mrseq r1, msp
    mrsne r1, psp
    b _orange_fault_dispatch
    "#
);

// ============================================================================
// Cortex-M55 Vector Table (16 system + 128 external = 144 vectors)
// ============================================================================

#[repr(C)]
pub union Vector {
    handler: unsafe extern "C" fn(),
    reserved: u32,
}

unsafe extern "C" {
    static _stack_top: u8;
    fn _orange_reset_body();
    fn _orange_default_irq();
    fn _orange_fault_nmi();
    fn _orange_fault_hard();
    fn _orange_fault_mm();
    fn _orange_fault_bus();
    fn _orange_fault_usage();
    fn _orange_watchdog_irq();
    fn orange_irq_systick();
    fn orange_irq_pin_router();
    fn orange_irq_watchdog();
    fn orange_irq_display();
    fn orange_irq_gpu();
    fn orange_irq_i2c0();
    fn orange_irq_i2c1();
    fn orange_irq_i2c2();
    fn orange_irq_uart0();
    fn orange_irq_slow_timer1();
    fn orange_irq_fast_timer1();
    fn orange_irq_audio_rx();
    fn orange_irq_audio_done();
    fn orange_irq_bt_tx_done();
    fn orange_irq_bt_aux_tx_done();
    fn orange_irq_bt_rx_ready();
    fn orange_main() -> !;
}

const fn build_external_vectors() -> [Vector; 128] {
    let mut table = [const { Vector { handler: _orange_default_irq } }; 128];
    table[irq::PIN_ROUTER as usize] = Vector { handler: orange_irq_pin_router };
    table[irq::WATCHDOG as usize] = Vector { handler: orange_irq_watchdog };
    table[irq::DISPLAY as usize] = Vector { handler: orange_irq_display };
    table[irq::GPU as usize] = Vector { handler: orange_irq_gpu };
    table[irq::I2C0 as usize] = Vector { handler: orange_irq_i2c0 };
    table[irq::I2C1 as usize] = Vector { handler: orange_irq_i2c1 };
    table[irq::I2C2 as usize] = Vector { handler: orange_irq_i2c2 };
    table[irq::UART0 as usize] = Vector { handler: orange_irq_uart0 };
    table[irq::SLOW_TIMER1 as usize] = Vector { handler: orange_irq_slow_timer1 };
    table[irq::FAST_TIMER1 as usize] = Vector { handler: orange_irq_fast_timer1 };
    table[irq::AUDIO_RX as usize] = Vector { handler: orange_irq_audio_rx };
    table[irq::AUDIO_DONE as usize] = Vector { handler: orange_irq_audio_done };
    table[irq::BT_TX_DONE as usize] = Vector { handler: orange_irq_bt_tx_done };
    table[irq::BT_AUX_TX_DONE as usize] = Vector { handler: orange_irq_bt_aux_tx_done };
    table[irq::BT_RX_READY as usize] = Vector { handler: orange_irq_bt_rx_ready };
    table
}

#[repr(C, align(1024))]
pub struct VectorTable {
    sp: unsafe extern "C" fn(),
    exceptions: [Vector; 15],
    irqs: [Vector; 128],
}

#[unsafe(link_section = ".vector_table")]
#[unsafe(no_mangle)]
pub static __VECTOR_TABLE: VectorTable = VectorTable {
    // Word 0 holds initial stack address; VTOR redirects faults/IRQs using words 1..143.
    sp: _orange_reset_body,
    exceptions: [
        Vector { handler: _orange_reset_body }, // 1: Reset
        Vector { handler: _orange_fault_nmi },  // 2: NMI
        Vector { handler: _orange_fault_hard }, // 3: HardFault
        Vector { handler: _orange_fault_mm },   // 4: MemManage
        Vector { handler: _orange_fault_bus },  // 5: BusFault
        Vector { handler: _orange_fault_usage },// 6: UsageFault
        Vector { reserved: 0 },                 // 7: SecureFault
        Vector { reserved: 0 },                 // 8
        Vector { reserved: 0 },                 // 9
        Vector { reserved: 0 },                 // 10
        Vector { handler: _orange_default_irq },// 11: SVCall
        Vector { handler: _orange_default_irq },// 12: DebugMon
        Vector { reserved: 0 },                 // 13
        Vector { handler: _orange_default_irq },// 14: PendSV
        Vector { handler: orange_irq_systick }, // 15: SysTick
    ],
    irqs: build_external_vectors(),
};

// ============================================================================
// Persistent Boot Record & Watchdog / Reset / Fault Safety
// ============================================================================

pub const BOOT_RECORD_MAGIC: u32 = 0x4F52_4742; // "ORGB"

#[repr(C)]
#[derive(Debug, Clone, Copy)]
pub struct BootRecord {
    pub magic: u32,
    pub boot_count: u32,
    pub stage: u32,
    pub reason: u32, // 0=running, 1=panic, 2=hardfault, 3=memfault, 4=busfault, 5=usagefault, 6=watchdog, 7=trial_end
    pub cfsr: u32,
    pub hfsr: u32,
    pub mmfar: u32,
    pub bfar: u32,
    pub chip_id: u32,
    pub pmu_id: u32,
    pub mpu_regions: u32,
    pub nor_remap_cleared: u32,
    pub otav_state: u32,
    pub otav_attempts: u32,
    pub analog_state: u32,
}

static FAULT_IN_PROGRESS: AtomicBool = AtomicBool::new(false);

/// Feed the SP805 hardware watchdog (resets the 8 s IRQ / 16 s hard-reset countdown).
#[inline]
pub fn watchdog_feed() {
    unsafe {
        write32(base::WDT_SP805 + 0xC00, 0x1ACC_E551);
        write32(base::WDT_SP805, 131_072); // 8 s IRQ / 16 s hard reset @ 16384 Hz
        write32(base::WDT_SP805 + 0x0C, 1);
        write32(base::WDT_SP805 + 0xC00, 1);
        let _ = read32(base::WDT_SP805 + 0xC00);
    }
}

/// Shorten the SP805 hardware watchdog to 250 ms (`4096` ticks @ 16384 Hz) during fault cleanup.
#[inline]
fn watchdog_shorten_for_reset() {
    unsafe {
        write32(base::WDT_SP805 + 0xC00, 0x1ACC_E551);
        write32(base::WDT_SP805, 4_096); // ~250 ms IRQ / 500 ms reset @ 16384 Hz
        write32(base::WDT_SP805 + 0x0C, 1);
        write32(base::WDT_SP805 + 0xC00, 1);
        let _ = read32(base::WDT_SP805 + 0xC00);
    }
}

/// Program a 16-byte or 32-byte non-volatile flight-recorder slot inside the disposable
/// 1.0.8.13 Trial Latch sector (`0x00B5_E040..0x00B5_E13F`) WITHOUT erasing.
///
/// Strictly NO-OP unless `0x30A9_1000 == 'ORNG' && 0x30B5_E000 == 0x0000_0000` (1.0.8.13 Mux trial)
/// and the target slot is still blank `0xFFFF_FFFF`. Executes entirely from zero-wait-state ITCM.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_program_flight_16b(nor_offset: u32, w0: u32, w1: u32, w2: u32, w3: u32) {
    const NOR_CTRL: u32 = 0x4019_0000;
    const NOR_CMD: u32 = 0x00;
    const NOR_MODE: u32 = 0x04;
    const NOR_TX: u32 = 0x08;
    const NOR_STATUS: u32 = 0x0C;
    const NOR_RX: u32 = 0x10;
    const NOR_CLEAR: u32 = 0x18;
    const NOR_HIGH_ADDR: u32 = 0x30;
    const NOR_BUS: u32 = 0x34;
    const NOR_CHIPS: u32 = 0x204;

    unsafe {
        let wait_idle = || -> bool {
            let mut n = 0u32;
            while (core::ptr::read_volatile((NOR_CTRL + NOR_STATUS) as *const u32) & 1) != 0 {
                n += 1;
                if n > 2_000_000 {
                    return false;
                }
            }
            true
        };

        let bus = core::ptr::read_volatile((NOR_CTRL + NOR_BUS) as *const u32);
        let chips = core::ptr::read_volatile((NOR_CTRL + NOR_CHIPS) as *const u32);
        let mode = core::ptr::read_volatile((NOR_CTRL + NOR_MODE) as *const u32);
        let dual = (chips & (1 << 19)) != 0;

        core::ptr::write_volatile((NOR_CTRL + NOR_BUS) as *mut u32, bus | (1 << 8));
        let mut ok = wait_idle();
        if ok && (mode & (1 << 25)) != 0 {
            if dual {
                core::ptr::write_volatile(
                    (NOR_CTRL + NOR_CHIPS) as *mut u32,
                    chips | (1 << 19) | (1 << 21),
                );
            }
            core::ptr::write_volatile((NOR_CTRL + NOR_MODE) as *mut u32, mode & !(1 << 25));
            ok = wait_idle();
            if ok {
                let m = core::ptr::read_volatile((NOR_CTRL + NOR_MODE) as *const u32) & !0xFF0;
                core::ptr::write_volatile((NOR_CTRL + NOR_MODE) as *mut u32, m);
                ok = wait_idle();
            }
            if ok {
                core::ptr::write_volatile((NOR_CTRL + NOR_CLEAR) as *mut u32, 1);
                ok = wait_idle();
            }
            if ok {
                let m = (core::ptr::read_volatile((NOR_CTRL + NOR_MODE) as *const u32)
                    & !(0x1FFF << 12)
                    & !1)
                    | (4 << 12);
                core::ptr::write_volatile((NOR_CTRL + NOR_MODE) as *mut u32, m);
                core::ptr::write_volatile((NOR_CTRL + NOR_CMD) as *mut u32, 0xEB);
                ok = wait_idle();
            }
            if ok {
                core::ptr::write_volatile((NOR_CTRL + NOR_CLEAR) as *mut u32, 1);
                ok = wait_idle();
            }
        }

        if ok {
            if dual {
                core::ptr::write_volatile(
                    (NOR_CTRL + NOR_CHIPS) as *mut u32,
                    (chips | (1 << 19)) & !(1 << 21),
                );
            }
            core::ptr::write_volatile((NOR_CTRL + NOR_CLEAR) as *mut u32, 2);
            ok = wait_idle();
        }
        if ok {
            let pm = (core::ptr::read_volatile((NOR_CTRL + NOR_MODE) as *const u32)
                & !(0x1FFF << 12)
                & !1)
                | (16 << 12);
            core::ptr::write_volatile((NOR_CTRL + NOR_MODE) as *mut u32, pm);
            for w in [w0, w1, w2, w3] {
                for b in w.to_le_bytes() {
                    core::ptr::write_volatile((NOR_CTRL + NOR_TX) as *mut u8, b);
                }
            }
            core::ptr::write_volatile((NOR_CTRL + NOR_CMD) as *mut u32, 0x06);
            ok = wait_idle();
        }
        if ok {
            core::ptr::write_volatile((NOR_CTRL + NOR_HIGH_ADDR) as *mut u32, 0);
            core::ptr::write_volatile(
                (NOR_CTRL + NOR_CMD) as *mut u32,
                0x02 | (nor_offset << 8),
            );
            ok = wait_idle();
        }
        if ok {
            let t0 = core::ptr::read_volatile(0x4000_0288 as *const u32);
            let mut settle = 2_000_000u32;
            while core::ptr::read_volatile(0x4000_0288 as *const u32).wrapping_sub(t0) < 450 * 6
                && settle > 0
            {
                settle -= 1;
            }
            let rx_len: u32 = if dual { 2 } else { 1 };
            let mut spins = 0u32;
            while spins < 100_000 {
                if !wait_idle() {
                    break;
                }
                core::ptr::write_volatile((NOR_CTRL + NOR_CLEAR) as *mut u32, 3);
                if !wait_idle() {
                    break;
                }
                // EXT_CMD (bit 0 = 1): NOR_MODE[24:12] = TX_LEN (0 for 0x05 RDSR1), NOR_CMD[25:13] = RX_LEN
                let ext = (core::ptr::read_volatile((NOR_CTRL + NOR_MODE) as *const u32)
                    & !(0x1FFF << 12))
                    | 1;
                core::ptr::write_volatile((NOR_CTRL + NOR_MODE) as *mut u32, ext);
                core::ptr::write_volatile(
                    (NOR_CTRL + NOR_CMD) as *mut u32,
                    0x05 | 0x100 | (rx_len << 13),
                );
                let mut rs = 0u32;
                while (core::ptr::read_volatile((NOR_CTRL + NOR_STATUS) as *const u32) & 8) != 0
                    && rs < 500_000
                {
                    rs += 1;
                }
                let b0 = core::ptr::read_volatile((NOR_CTRL + NOR_RX) as *const u32);
                let wip = if dual {
                    let mut rs2 = 0u32;
                    while (core::ptr::read_volatile((NOR_CTRL + NOR_STATUS) as *const u32) & 8)
                        != 0
                        && rs2 < 500_000
                    {
                        rs2 += 1;
                    }
                    let b1 = core::ptr::read_volatile((NOR_CTRL + NOR_RX) as *const u32);
                    (b1 & 0x11) != 0
                } else {
                    (b0 & 1) != 0
                };
                if !wait_idle() {
                    break;
                }
                core::ptr::write_volatile(
                    (NOR_CTRL + NOR_MODE) as *mut u32,
                    core::ptr::read_volatile((NOR_CTRL + NOR_MODE) as *const u32) & !1,
                );
                if !wip {
                    break;
                }
                spins += 1;
            }
        }
        let _ = wait_idle();
        core::ptr::write_volatile((NOR_CTRL + NOR_CHIPS) as *mut u32, chips);
        core::ptr::write_volatile(
            (NOR_CTRL + NOR_MODE) as *mut u32,
            mode & !(1 | (1 << 25) | 0xFF0),
        );
        let _ = wait_idle();
        core::ptr::write_volatile((NOR_CTRL + NOR_BUS) as *mut u32, bus);
        core::arch::asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

/// Safely write a 16-byte non-volatile milestone into the 1.0.8.13 Trial Latch sector
/// (`slot_off` MUST be one of `0x40, 0x60, 0x80, 0xA0, 0xC0, 0xE0, 0x100, 0x110`).
pub fn record_flight_slot(slot_off: u32, w0: u32, w1: u32, w2: u32, w3: u32) {
    if !(0x40..=0x130).contains(&slot_off) || (slot_off & 0xF) != 0 {
        return;
    }
    unsafe {
        if read32(0x30A9_2000) != 0x4F52_4E47 || read32(0x30BF_0000) != 0 {
            return;
        }
        if read32(0x30BF_0000 + slot_off) != 0xFFFF_FFFF {
            return;
        }
        let nor_off = 0x00BF_0000 + slot_off;
        mpu::with_nor_ctrl_writable(|| {
            itcm_program_flight_16b(nor_off, w0, w1, w2, w3);
        });
    }
}

/// Record the current boot progress milestone in persistent RAM.
#[inline]
pub fn set_boot_stage(stage: u32) {
    unsafe {
        let rec = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        core::ptr::write_volatile(&mut (*rec).stage, stage);
    }
    watchdog_feed();
}

/// Emergency panel pixel-supply cut (GPIO 0x2B low) before any fault/reset.
#[inline]
pub fn display_emergency_off() {
    orange_hal::gpio::set_output(pins::PANEL_PIXEL_EN, false);
    orange_hal::gpio::set_output(pins::PANEL_1V8_EN, false);
    orange_hal::gpio::set_output(pins::PANEL_1V2_EN, false);
}

/// Low-level warm BES1700 chip reset with RAM retention (no logging / display I/O).
#[inline]
fn raw_soc_reset(enter_recovery: bool) -> ! {
    cortex_m::interrupt::disable();
    mpu::disable();
    unsafe {
        let mut bm = read32(base::AON_CMU + cmu::AON_SW_BOOTMODE);
        bm = (bm | 0x0001_0000) & !0xF;
        if enter_recovery {
            bm |= 0x0080_0000;
        } else {
            bm &= !0x0080_0000;
        }
        write32(base::AON_CMU + cmu::AON_SW_BOOTMODE, bm);
        write32(mem::DTCM_BOOT_PARAMS, 0);

        // Preserve RAM banks across reset (exact Stock 1.0.8.13 hal_psc_ram_ret_during_reset 0x1048afb8)
        const RET_REGS: [u32; 9] = [0x88, 0x90, 0xB0, 0xE8, 0x24, 0x2C, 0x16C, 0xD4, 0x144];
        write32(base::AON_CMU + 0x84, 1);
        for off in RET_REGS {
            write32(base::AON_CMU + off, 0xFFFF);
        }
        write32(base::AON_CMU + 0x9C, 0x00FF_0000);
        let _ = read32(base::AON_CMU + 0x88);
        cortex_m::asm::dsb();
        write32(base::PIN_ROUTER + 0x168, 0);
        write32(base::PIN_ROUTER + 0x16C, 0);
        write32(base::PIN_ROUTER + 0x174, 0);
        let _ = read32(base::PIN_ROUTER + 0x174);
        cortex_m::asm::dsb();
        write32(base::AON_CMU + cmu::AON_RESET_SET, 0x4000);
        // Fallback: Cortex-M AIRCR SYSRESETREQ
        write32(base::SCB_AIRCR, 0x05FA_0004);
    }
    loop {
        cortex_m::asm::wfi();
    }
}

/// Trigger a warm BES1700 chip reset while preserving RAM banks (proven sequence).
pub fn soc_reset(enter_recovery: bool) -> ! {
    cortex_m::interrupt::disable();
    mpu::disable();
    display_emergency_off();
    raw_soc_reset(enter_recovery)
}

#[unsafe(no_mangle)]
extern "C" fn _orange_fault_dispatch(reason: u32, frame: *const u32) -> ! {
    cortex_m::interrupt::disable();
    // MUST disable MPU before touching any fault registers, display GPIOs, or UART.
    mpu::disable();
    mpu::set_ignore_bus_fault_in_hardfault();

    // If a second fault occurred inside the fault handler, reset immediately without recursing.
    if FAULT_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        raw_soc_reset(false);
    }

    watchdog_shorten_for_reset();

    let (stacked_pc, stacked_lr) = unsafe {
        let addr = frame as u32;
        if (0x2010_0000..=0x202F_FFE0).contains(&addr) && (addr & 3) == 0 {
            (
                core::ptr::read_volatile(frame.add(6)),
                core::ptr::read_volatile(frame.add(5)),
            )
        } else {
            (0, 0)
        }
    };

    unsafe {
        let rec = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        let stage = core::ptr::read_volatile(&(*rec).stage);
        let cfsr = read32(base::SCB_CFSR);
        let hfsr = read32(base::SCB_HFSR);
        let mmfar = read32(base::SCB_MMFAR);
        let bfar = read32(base::SCB_BFAR);
        core::ptr::write_volatile(&mut (*rec).reason, reason);
        core::ptr::write_volatile(&mut (*rec).cfsr, cfsr);
        core::ptr::write_volatile(&mut (*rec).hfsr, hfsr);
        core::ptr::write_volatile(&mut (*rec).mmfar, mmfar);
        core::ptr::write_volatile(&mut (*rec).bfar, bfar);
        record_flight_slot(0x100, reason, stage, cfsr, hfsr);
        record_flight_slot(0x110, stacked_pc, stacked_lr, mmfar, bfar);
    }

    let tag = match reason {
        2 => "HardFault",
        3 => "MemManage",
        4 => "BusFault",
        5 => "UsageFault",
        6 => "WatchdogFirstExpiry",
        8 => "NMI/AON_WDT",
        _ => "Fault",
    };

    display_emergency_off();
    orange_hal::uart::write_str_raw("\n[ORANGE-FAULT] ");
    orange_hal::uart::write_str_raw(tag);
    orange_hal::uart::write_str_raw(" -> resetting chip\n");
    raw_soc_reset(false)
}

#[panic_handler]
fn orange_panic(info: &PanicInfo) -> ! {
    cortex_m::interrupt::disable();
    mpu::disable();
    if FAULT_IN_PROGRESS.swap(true, Ordering::SeqCst) {
        raw_soc_reset(false);
    }
    watchdog_shorten_for_reset();
    display_emergency_off();
    unsafe {
        let rec = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        let stage = core::ptr::read_volatile(&(*rec).stage);
        core::ptr::write_volatile(&mut (*rec).reason, 1);
        record_flight_slot(0x100, 1, stage, 0x5041_4E49, 0);
    }
    let _ = writeln!(orange_hal::uart::UartWriter, "\n[ORANGE-PANIC] {}", info);
    raw_soc_reset(false)
}

/// Rust early boot entry called right after `.itcm`/`.data`/`.bss` setup.
#[unsafe(no_mangle)]
pub extern "C" fn _orange_rust_entry() -> ! {
    // 1. Archive previous boot record (if valid) and start a fresh record in persistent DTCM
    let prev_record = unsafe {
        let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        let prev = mem::BOOT_RECORD_PREV_ADDR as *mut BootRecord;
        let (prev_count, archived) =
            if core::ptr::read_volatile(&(*cur).magic) == BOOT_RECORD_MAGIC {
                let snap = core::ptr::read_volatile(cur);
                core::ptr::write_volatile(prev, snap);
                (snap.boot_count, Some(snap))
            } else {
                (0, None)
            };
        core::ptr::write_volatile(
            cur,
            BootRecord {
                magic: BOOT_RECORD_MAGIC,
                boot_count: prev_count.wrapping_add(1),
                stage: 1,
                reason: 0,
                cfsr: 0,
                hfsr: 0,
                mmfar: 0,
                bfar: 0,
                chip_id: 0,
                pmu_id: 0,
                mpu_regions: 0,
                nor_remap_cleared: 0,
                otav_state: 0,
                otav_attempts: 0,
                analog_state: ANALOG_STATE_NOT_RUN,
            },
        );
        archived
    };

    // Stage 1 non-volatile breadcrumb: proves CPU reached Rust `_orange_rust_entry()`!
    record_flight_slot(0x40, 0x5331_4F4B, 1, 0, 0);

    // 2. Clean/invalidate caches, clear NOR remap bit (0x4019_00B0 bit 1) if set, and lock 16-region MPU
    let mpu_report = mpu::init();
    let nor_remap_flag = match mpu_report.nor_remap {
        mpu::NorRemapStatus::AlreadyClear => 0,
        mpu::NorRemapStatus::Cleared => 1,
        mpu::NorRemapStatus::ClearFailed(_) => 2,
    };
    unsafe {
        let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        core::ptr::write_volatile(&mut (*cur).mpu_regions, mpu_report.region_count as u32);
        core::ptr::write_volatile(&mut (*cur).nor_remap_cleared, nor_remap_flag);
    }

    // 3. Initialize core HAL (UART0 + persistent RAM ring log, Embassy time driver, GPIO PinRouter)
    orange_hal::init();
    display_emergency_off();

    // 4. Enable watchdog first-expiry IRQ at highest priority (0x00)
    nvic_enable(irq::WATCHDOG, 0x00);

    let chip_id = orange_hal::ispi::read_chip_id();
    let pmu_id = orange_hal::ispi::read_pmu_id();
    unsafe {
        let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        core::ptr::write_volatile(&mut (*cur).chip_id, chip_id as u32);
        core::ptr::write_volatile(&mut (*cur).pmu_id, pmu_id as u32);
    }
    record_flight_slot(
        0x60,
        0x5332_4F4B,
        (mpu_report.region_count as u32)
            | (if mpu_report.enabled { 0x100 } else { 0 })
            | (nor_remap_flag << 16),
        chip_id as u32,
        pmu_id as u32,
    );

    orange_hal::log_println!(
        "[BOOT] RayNeoOrange OS v0.1.0 | chip=0x{:04X} pmu=0x{:04X} | WDT=8s armed",
        chip_id,
        pmu_id
    );

    if mpu_report.enabled {
        orange_hal::log_println!(
            "[BOOT] MPU enabled ({} regions, NOR_CTRL RO, icache={}, dcache={})",
            mpu_report.region_count,
            mpu_report.icache_enabled,
            mpu_report.dcache_enabled
        );
    } else {
        orange_hal::log_println!(
            "[BOOT] WARNING: MPU reports {} regions (< {}), skipping MPU enable",
            mpu_report.region_count,
            mpu::REQUIRED_REGIONS
        );
    }

    match mpu_report.nor_remap {
        mpu::NorRemapStatus::AlreadyClear => {}
        mpu::NorRemapStatus::Cleared => {
            orange_hal::log_println!("[BOOT] NOR remap bit (0x4019_00B0[1]) cleared");
        }
        mpu::NorRemapStatus::ClearFailed(raw) => {
            orange_hal::log_println!(
                "[BOOT] WARNING: NOR remap bit failed to clear (0x4019_00B0=0x{:08X})",
                raw
            );
        }
    }

    if let Some(prev) = prev_record {
        orange_hal::log_println!(
            "[BOOT] prev boot={} stage={} reason={} cfsr=0x{:08X} mmfar=0x{:08X} analog={}",
            prev.boot_count,
            prev.stage,
            prev.reason,
            prev.cfsr,
            prev.mmfar,
            prev.analog_state
        );
    }

    // 5. Inspect OTAV trial state & arm dual-clock trial timer before analog/main
    let _trial = guard::boot_guard();
    set_boot_stage(2);

    // 6. Run ITCM-resident analog_boot() with ONLY priority-0 watchdog unmasked (BASEPRI=0x20)
    unsafe {
        cortex_m::register::basepri::write(0x20);
        cortex_m::interrupt::enable();
    }
    let analog_st = analog::analog_boot();
    unsafe {
        cortex_m::register::basepri::write(0);
    }
    let arep = analog::last_analog_report();
    record_flight_slot(
        0x80,
        0x5333_4F4B,
        (analog_st as u32) | ((arep.failed_step as u32) << 8),
        ((arep.vana_before as u32) << 16) | (arep.vana_after as u32),
        ((arep.dll_before as u32) << 16) | (arep.dll_after as u32),
    );

    set_boot_stage(3);
    unsafe {
        orange_main()
    }
}
