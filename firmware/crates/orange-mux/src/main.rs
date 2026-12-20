#![no_std]
#![no_main]
//! `OrangeBootMux`: Ultra-minimal, fail-safe A/B one-shot trial boot switcher for Strix OS 1.0.8.13.
//!
//! Why this exists:
//! - In Strix OS `1.0.8.13` (`venus10_ota6_20261127`), RayNeo removed `handle_post_boot_rollback_if_needed()`
//!   and `restore_ota_images_from_backup()` from `nuttx_ota.bin`, while leaving `BOOT2` `BootSelect`
//!   jumping into Recovery whenever `OTAV == PEND && attempts >= 1`.
//! - Therefore, an unconfirmed standalone AP image on `1.0.8.13` cannot roll back through `nuttx_ota.bin`;
//!   instead, Recovery re-installs `/mnt/nand_data/ota/nuttx_ap.bin` in an infinite loop.
//!
//! How `OrangeBootMux` makes `1.0.8.13` 100% unbrickable and self-recovering:
//! 1. Stock `1.0.8.13` `nuttx_ap.bin` stays 100% intact at `0x1019_0000..0x10A8_2768`; ONLY its
//!    4-byte entry literal at `+0x64` (`0x1019_0015`) is pointed to `_mux_entry` (`0x10A9_0001`).
//! 2. **Stock fallback path (default on ALL non-trial boots)**: reads 4 uncached words only,
//!    writes ZERO RAM / ZERO stack / ZERO peripherals, and branches straight to Stock `0x1019_0015`:
//!    - Boot 2 (`OTAV == PEND` right after OTA install): boots Stock `1.0.8.13` FIRST so Stock
//!      confirms `OTAV = IDLE` and cleans `/mnt/nand_data/ota/` (zero Recovery loop possible!).
//!    - Boot 4+ (`0x30B5_E000 != 0xFFFF_FFFF`): trial latch already consumed -> instant Stock boot!
//!    - Previous burn-crash guard (`0x202E_00F0 == 0xB007_DEAD`): never retry -> instant Stock boot!
//!    - Missing/invalid `RayNeoOrange` magic at `0x30A9_1000 != 'ORNG'` -> instant Stock boot!
//! 3. **One-shot Trial path (Boot 3: `OTAV == IDLE`, `latch == 0xFFFF_FFFF`, valid `'ORNG'`)**:
//!    - Writes RAM guard `0x202E_00F0 = 0xB007_DEAD` + D-cache clean.
//!    - Arms 8 s SP805 hardware watchdog (`0x4008_2000`).
//!    - Copies `mux_burn_latch_itcm` to ITCM `0x0010_0000` and programs 4 zero bytes (`0x0000_0000`)
//!      to NOR offset `0x00B5_E000` (NO ERASE; continuous-read exit + dual-chip TX split + WIP poll).
//!    - Reads back uncached `0x30B5_E000` twice:
//!      - If `!= 0x0000_0000`: disables SP805 watchdog and jumps straight to Stock `0x1019_0015`!
//!      - If `== 0x0000_0000`: marks `0x202E_00F0 = 'ORNG'` and jumps to `RayNeoOrange` (`0x10A9_1015`)!
//!    - On ANY subsequent crash, HardFault, 8 s watchdog timeout, 180 s trial expiry, BLE `EndTrial`,
//!      or battery pull, `0x30B5_E000` is permanently `0x0000_0000` in NOR flash, so the next boot
//!      returns to Stock `1.0.8.13` in milliseconds!

use core::arch::global_asm;
use core::panic::PanicInfo;
use core::ptr::{read_volatile, write_volatile};

// Fixed memory addresses matching `link-mux-10813.ld` & `pack_dual_10813.py` (8 KiB sector isolated).
const STOCK_10813_ENTRY: u32 = 0x1019_0015;
const ORANGE_ENTRY: u32 = 0x10A9_2015;
const ORANGE_MAGIC_UNCACHED: u32 = 0x30A9_2000;
const ORANGE_MAGIC: u32 = 0x4F52_4E47; // "ORNG"
const ORANGE_MIN_LEN: u32 = 0x1000;
const ORANGE_MAX_LEN: u32 = 0x000B_E000; // 760 KiB (`0x30A9_2000..0x30B5_0000`)

const LATCH_NOR_OFFSET: u32 = 0x00BF_0000;
const LATCH_UNCACHED: u32 = 0x30BF_0000;

const RAM_GUARD_ADDR: u32 = 0x202E_00F0;
const RAM_GUARD_CRASH: u32 = 0xB007_DEAD;

// BES1700 hardware registers (verified against 1.0.8.13 & BOOT-AND-ROLLBACK.md §4.4)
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

const CMU_FAST_LOW: u32 = 0x4000_0288;
const WDT_BASE: u32 = 0x4008_2000;
const SCB_ICIALLU: u32 = 0xE000_EF50;
const SCB_DCIMVAC: u32 = 0xE000_EF5C;
const SCB_DCCMVAC: u32 = 0xE000_EF68;

const SPIN_LIMIT: u32 = 4_000_000;

global_asm!(
    r#"
    .section .mux_entry, "ax"
    .align 2
    .thumb_func
    .global _mux_entry
_mux_entry:
    // ---- PURE-READ FAST PATH (ZERO RAM / ZERO STACK / ZERO PERIPHERAL WRITES) ----

    // 1. Check OTAV block @ 0x30188020: if OTAV magic present AND state != 0xFFFFFFFF (e.g. PEND),
    //    boot Stock 1.0.8.13 immediately so Stock confirms OTAV = IDLE and cleans /mnt/nand_data/ota.
    ldr r0, =0x30188020
    ldr r1, [r0, #0]
    ldr r2, =0x4F544156          // 'OTAV'
    cmp r1, r2
    bne 1f
    ldr r1, [r0, #4]             // OTAV state word @ 0x30188024
    cmn r1, #1                   // compare with 0xFFFFFFFF (IDLE)
    bne _mux_jump_stock          // PEND / RBK! / ADOP -> Stock 1.0.8.13!

1:
    // 2. Check one-shot NOR trial latch @ 0x30BF0000: MUST be 0xFFFFFFFF (ARMED).
    ldr r0, =0x30BF0000
    ldr r1, [r0]
    cmn r1, #1
    bne _mux_jump_stock          // Already consumed (0x00000000) -> Stock 1.0.8.13!

    // 3. Check persistent RAM burn-crash guard @ 0x202E00F0: if 0xB007DEAD, a previous
    //    latch-burn attempt crashed/hung -> NEVER retry, boot Stock 1.0.8.13!
    ldr r0, =0x202E00F0
    ldr r1, [r0]
    ldr r2, =0xB007DEAD
    cmp r1, r2
    beq _mux_jump_stock

    // 4. Verify RayNeoOrange payload magic @ 0x30A92000 == 'ORNG' (0x4F524E47).
    ldr r0, =0x30A92000
    ldr r1, [r0]
    ldr r2, =0x4F524E47
    cmp r1, r2
    bne _mux_jump_stock

    // ---- ONE-SHOT TRIAL LAUNCH PATH ----
    // CRITICAL BES1700 SILICON FIX:
    // At BOOT2 handoff, AP DTCM (0x2010_0000..0x202F_FFFF) and ITCM banks are NOT yet powered on
    // or mapped to AP! Stock 1.0.8.13 calls 0x101960f8 as its very first instruction using AON/BTH
    // RAM (0x2304_0000) as a temporary stack to power on PSC 0x4008_5044, enable SRAM bank switches,
    // and map all ITCM/DTCM banks to AP via AON_CMU 0xDC/0xE0/0x17C.
    // Note: 0x101960f8 internally resets MSP=0x2304_0000, MSPLIM=0x2302_0000 and returns via `bx r4`.
    cpsid i
    ldr r0, =0x23020000
    msr msplim, r0
    ldr r0, =0x23040000
    msr msp, r0
    dsb
    isb
    ldr r0, =0x101960f9          // Stock 1.0.8.13 AP SRAM/ITCM/DTCM power-on & bank mapping
    blx r0
    // All ITCM (0x0010_0000) & DTCM (0x2010_0000..0x202F_FFFF) banks are now powered on & mapped!
    movs r0, #0
    msr msplim, r0
    ldr r0, =0x202FF800
    msr msp, r0
    dsb
    isb
    bl _mux_launch_trial

_mux_jump_stock:
    ldr r0, =0x10190015
    bx r0

    // ---- BOOT 2 AUTO-REBOOT HOOK @ 0x10A90100 ----
    // Patched into Stock 1.0.8.13 `ota_validation_confirm()` at 0x1081F92A
    // (replacing `bl 0x104AD574` syslog call right after OTAV=IDLE is verified in NOR).
    // On Boot 2 ONLY (ok == 1, OTAV == IDLE, latch == 0xFFFFFFFF, no burn-crash, valid 'ORNG'):
    // calls Stock's own `boardctl(BOARDIOC_RESET, 0)` (0x10987609) to reboot cleanly into
    // Boot 3 (RayNeoOrange) with ZERO manual button press required!
    // On Boot 4+ (latch == 0x00000000), returns immediately with zero side effects.
    .section .mux_post_confirm, "ax"
    .align 2
    .thumb_func
    .global _mux_post_confirm
_mux_post_confirm:
    push {{r4, r5, r6, lr}}      // sp -= 16 (8B aligned); caller [sp,#0] now at [sp,#16]
    mov  r4, r2                  // save `ok` (1 = OTAV confirmed IDLE, 0 = fail)
    sub  sp, sp, #8              // keep 8B stack alignment for varargs syslog
    ldr  r5, [sp, #24]           // forward 5th arg (`state`) from caller stack
    str  r5, [sp, #0]
    ldr  r5, =0x104AD575         // original Stock 1.0.8.13 syslog (Thumb)
    blx  r5
    add  sp, sp, #8

    // Guard 1: confirm succeeded (`ok == 1`)
    cmp  r4, #1
    bne  2f
    // Invalidate D-cache lines for OTAV (0x30188020) and Trial Latch (0x30BF0000) before reading!
    ldr  r5, =0xE000EF5C         // SCB_DCIMVAC
    ldr  r6, =0x30188020
    str  r6, [r5]
    ldr  r6, =0x30BF0000
    str  r6, [r5]
    dsb
    isb
    // Guard 2 & 3: OTAV block == ('OTAV', 0xFFFFFFFF IDLE)
    ldr  r5, =0x30188020
    ldr  r6, [r5, #0]
    ldr  r4, =0x4F544156
    cmp  r6, r4
    bne  2f
    ldr  r6, [r5, #4]
    cmn  r6, #1
    bne  2f
    // Guard 4: NOR Trial Latch @ 0x30BF0000 == 0xFFFFFFFF (still ARMED)
    ldr  r5, =0x30BF0000
    ldr  r6, [r5, #0]
    cmn  r6, #1
    bne  2f
    // Guard 5: RAM burn-crash guard != 0xB007DEAD
    ldr  r5, =0x202E00F0
    ldr  r6, [r5, #0]
    ldr  r4, =0xB007DEAD
    cmp  r6, r4
    beq  2f
    // Guard 6: RayNeoOrange payload magic == 'ORNG'
    ldr  r5, =0x30A92000
    ldr  r6, [r5, #0]
    ldr  r4, =0x4F524E47
    cmp  r6, r4
    bne  2f

    // ALL 6 GUARDS PASSED -> Boot 2 confirmed OTAV=IDLE, auto-reboot cleanly into Boot 3!
    movw r0, #0xFF04             // BOARDIOC_RESET
    movs r1, #0                  // arg = 0 (normal full-chip PMU reboot, NOT Recovery)
    ldr  r5, =0x10987609         // Stock 1.0.8.13 boardctl (Thumb)
    blx  r5
2:
    pop  {{r4, r5, r6, pc}}

    // ---- BOOT-4 STOCK BLE DIAGNOSTIC HOOK @ 0x10A90180 ----
    // Patched into Stock 1.0.8.13 `sendGlassOsVersionReplyInternal` at 0x10812FB8
    // (replacing `bl 0x106F4058` cJSON_AddStringToObject(root, "OsVersion", ver)).
    // Calls original cJSON_AddStringToObject first, then appends `"OrangeDiag"` with
    // persistent DTCM BootRecord + NOR latch + RAM guard + RamLog tail so Stock BLE
    // acts as wireless post-mortem telemetry if Boot 3 ever resets back to Stock!
    .section .mux_diag_osver, "ax"
    .align 2
    .thumb_func
    .global _mux_diag_osver
_mux_diag_osver:
    push {{r4, r5, r6, lr}}      // keep 8-byte AAPCS stack alignment!
    mov  r4, r0                  // save cJSON *root
    ldr  r5, =0x106F4059         // Stock 1.0.8.13 cJSON_AddStringToObject (Thumb)
    blx  r5
    mov  r5, r0                  // save original return value
    mov  r0, r4                  // pass root to Rust formatter
    bl   _mux_append_orange_diag
    mov  r0, r5
    pop  {{r4, r5, r6, pc}}
    "#
);

unsafe extern "C" {
    static __sitcm_mux: u32;
    static __eitcm_mux: u32;
    static __siitcm_mux: u32;
}

#[inline(always)]
unsafe fn r32(addr: u32) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[inline(always)]
unsafe fn w32(addr: u32, val: u32) {
    unsafe { write_volatile(addr as *mut u32, val) }
}

#[inline(always)]
unsafe fn w8(addr: u32, val: u8) {
    unsafe { write_volatile(addr as *mut u8, val) }
}

#[inline(always)]
unsafe fn dsb_isb() {
    unsafe {
        core::arch::asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

#[inline(always)]
unsafe fn nor_wait_idle() -> bool {
    let mut spins = SPIN_LIMIT;
    while unsafe { (r32(NOR_CTRL + NOR_STATUS) & 1) != 0 } {
        spins -= 1;
        if spins == 0 {
            return false;
        }
    }
    true
}

/// ITCM-resident 16-byte NOR program at `nor_offset` (`0x00B5_E000`: `[0, w1, w2, 'OMUX']`, NO ERASE).
///
/// Runs 100% from zero-wait-state ITCM (`0x0010_0000`) with interrupts disabled and zero external
/// calls, so NOR XIP is never fetched while the SPI NOR controller is in command mode.
#[unsafe(link_section = ".itcm_mux")]
#[inline(never)]
unsafe extern "C" fn mux_burn_latch_itcm(nor_offset: u32, w1: u32, w2: u32) -> u32 {
    unsafe {
        let bus = r32(NOR_CTRL + NOR_BUS);
        let mode = r32(NOR_CTRL + NOR_MODE);
        let chips = r32(NOR_CTRL + NOR_CHIPS);
        let dual = (chips & (1 << 19)) != 0;

        // 1. Hold memory-mapped XIP reads and wait for controller idle.
        w32(NOR_CTRL + NOR_BUS, bus | 0x100);
        let mut ok = nor_wait_idle();

        // 2. Exit continuous read mode (MODE bit 25) on both dies if active.
        if ok && (mode & (1 << 25)) != 0 {
            if dual {
                w32(NOR_CTRL + NOR_CHIPS, chips | (1 << 19) | (1 << 21));
            }
            w32(NOR_CTRL + NOR_MODE, mode & !(1 << 25));
            ok = nor_wait_idle();
            if ok {
                w32(NOR_CTRL + NOR_MODE, r32(NOR_CTRL + NOR_MODE) & !0xFF0);
                ok = nor_wait_idle();
            }
            if ok {
                w32(NOR_CTRL + NOR_CLEAR, 1);
                ok = nor_wait_idle();
            }
            if ok {
                let m = (r32(NOR_CTRL + NOR_MODE) & !(0x1FFF << 12) & !1) | (4 << 12);
                w32(NOR_CTRL + NOR_MODE, m);
                w32(NOR_CTRL + NOR_CMD, 0xEB); // Quad I/O read @ 0 with mode byte 0x00
                ok = nor_wait_idle();
            }
            if ok {
                w32(NOR_CTRL + NOR_CLEAR, 1);
                ok = nor_wait_idle();
            }
        }

        // 3. Program 4 zero bytes (`0x00, 0x00, 0x00, 0x00`) at `nor_offset` (even addr, even len).
        if ok {
            if dual {
                // TX copy bit 21 MUST be 0 during program so 4 bytes split evenly across both dies.
                w32(NOR_CTRL + NOR_CHIPS, (chips | (1 << 19)) & !(1 << 21));
            }
            w32(NOR_CTRL + NOR_CLEAR, 2); // clear TX FIFO
            ok = nor_wait_idle();
        }
        if ok {
            let prog_mode = (r32(NOR_CTRL + NOR_MODE) & !(0x1FFF << 12) & !1) | (16 << 12);
            w32(NOR_CTRL + NOR_MODE, prog_mode);
            // Preload 16 bytes into TX FIFO BEFORE WREN -> PP (silicon HAL order):
            //   +0x00: 0x00000000 (one-shot Trial Latch consumed)
            //   +0x04: w1 (initial NOR_MODE)
            //   +0x08: w2 (initial NOR_CHIPS)
            //   +0x0C: 0x4F4D5558 ("OMUX" sentinel)
            w8(NOR_CTRL + NOR_TX, 0x00);
            w8(NOR_CTRL + NOR_TX, 0x00);
            w8(NOR_CTRL + NOR_TX, 0x00);
            w8(NOR_CTRL + NOR_TX, 0x00);
            let b1 = w1.to_le_bytes();
            w8(NOR_CTRL + NOR_TX, b1[0]);
            w8(NOR_CTRL + NOR_TX, b1[1]);
            w8(NOR_CTRL + NOR_TX, b1[2]);
            w8(NOR_CTRL + NOR_TX, b1[3]);
            let b2 = w2.to_le_bytes();
            w8(NOR_CTRL + NOR_TX, b2[0]);
            w8(NOR_CTRL + NOR_TX, b2[1]);
            w8(NOR_CTRL + NOR_TX, b2[2]);
            w8(NOR_CTRL + NOR_TX, b2[3]);
            w8(NOR_CTRL + NOR_TX, b'X');
            w8(NOR_CTRL + NOR_TX, b'U');
            w8(NOR_CTRL + NOR_TX, b'M');
            w8(NOR_CTRL + NOR_TX, b'O');
            // WREN (0x06)
            w32(NOR_CTRL + NOR_CMD, 0x06);
            ok = nor_wait_idle();
        }
        if ok {
            // HIGH_ADDRESS = 0, then PAGE PROGRAM (0x02 | offset << 8)
            w32(NOR_CTRL + NOR_HIGH_ADDR, 0);
            w32(NOR_CTRL + NOR_CMD, 0x02 | (nor_offset << 8));
            ok = nor_wait_idle();
        }

        // 4. Wait 450 us settle + poll RDSR1 (0x05) until WIP clears on both dies (max 100 ms).
        if ok {
            let start = r32(CMU_FAST_LOW);
            let mut settle_spins = SPIN_LIMIT;
            while r32(CMU_FAST_LOW).wrapping_sub(start) < 450 * 6 && settle_spins > 0 {
                settle_spins -= 1;
            }
            let rx_len: u32 = if dual { 2 } else { 1 };
            let mut done = false;
            let mut outer = 0u32;
            while outer < 200_000 {
                if !nor_wait_idle() {
                    ok = false;
                    break;
                }
                w32(NOR_CTRL + NOR_CLEAR, 3);
                if !nor_wait_idle() {
                    ok = false;
                    break;
                }
                // CRITICAL REAL-SILICON FIX (verified from Stock 1.0.8.13 nuttx_ota.bin 0x8528):
                // In EXT_CMD mode (NOR_MODE bit 0 = 1), NOR_MODE[24:12] is TX_LEN (MUST be 0 for
                // 0x05 RDSR1!), while NOR_CMD[25:13] is RX_LEN (2 in dual-chip, 1 in single-chip).
                // Setting TX_LEN=2 caused the controller to wait for 2 TX bytes and time out!
                let ext = (r32(NOR_CTRL + NOR_MODE) & !(0x1FFF << 12)) | 1;
                w32(NOR_CTRL + NOR_MODE, ext);
                w32(NOR_CTRL + NOR_CMD, 0x05 | 0x100 | (rx_len << 13));
                let mut rx_spins = SPIN_LIMIT;
                while (r32(NOR_CTRL + NOR_STATUS) & 8) != 0 {
                    rx_spins -= 1;
                    if rx_spins == 0 {
                        ok = false;
                        break;
                    }
                }
                if !ok {
                    break;
                }
                let b0 = r32(NOR_CTRL + NOR_RX);
                let wip = if dual {
                    let mut rx_spins2 = SPIN_LIMIT;
                    while (r32(NOR_CTRL + NOR_STATUS) & 8) != 0 {
                        rx_spins2 -= 1;
                        if rx_spins2 == 0 {
                            ok = false;
                            break;
                        }
                    }
                    if !ok {
                        break;
                    }
                    let b1 = r32(NOR_CTRL + NOR_RX);
                    (b1 & 0x11) != 0
                } else {
                    (b0 & 0x01) != 0
                };
                if !nor_wait_idle() {
                    ok = false;
                    break;
                }
                w32(NOR_CTRL + NOR_MODE, r32(NOR_CTRL + NOR_MODE) & !1);
                if !wip {
                    done = true;
                    break;
                }
                if r32(CMU_FAST_LOW).wrapping_sub(start) > 100_000 * 6 {
                    break;
                }
                outer += 1;
            }
            ok = ok && done;
        }

        // 5. Restore controller registers and release XIP reads.
        // CRITICAL REAL-SILICON FIX: after exiting continuous read (step 2), we MUST keep
        // bit 25 (CONT_READ) and bits 11:4 (continuous mode byte) CLEARED! Restoring bit 25=1
        // without re-entering continuous read on the GigaDevice flash dies causes the very next
        // XIP fetch to omit opcode 0xEB and read garbage -> instant HardFault on silicon!
        let _ = nor_wait_idle();
        w32(NOR_CTRL + NOR_CHIPS, chips);
        w32(NOR_CTRL + NOR_MODE, mode & !(1 | (1 << 25) | 0xFF0));
        let _ = nor_wait_idle();
        w32(NOR_CTRL + NOR_BUS, bus);
        dsb_isb();

        if ok { 1 } else { 0 }
    }
}

#[inline(never)]
fn diag_push_bytes(b: &mut [u8; 384], p: &mut usize, s: &[u8]) {
    for &c in s {
        if *p + 1 < b.len() {
            b[*p] = c;
            *p += 1;
        }
    }
}

#[inline(never)]
fn diag_push_hex32(b: &mut [u8; 384], p: &mut usize, v: u32) {
    const HEX: &[u8; 16] = b"0123456789ABCDEF";
    let mut i = 8;
    while i > 0 {
        i -= 1;
        if *p + 1 < b.len() {
            b[*p] = HEX[((v >> (i * 4)) & 0xF) as usize];
            *p += 1;
        }
    }
}

#[inline(never)]
fn diag_push_kv(b: &mut [u8; 384], p: &mut usize, k: &[u8], v: u32) {
    diag_push_bytes(b, p, k);
    diag_push_hex32(b, p, v);
}

/// Append `"OrangeDiag"` to Stock 1.0.8.13 `0x09 kind=1` JSON reply from non-volatile NOR.
#[unsafe(no_mangle)]
unsafe extern "C" fn _mux_append_orange_diag(cjson_root: *mut u8) {
    if cjson_root.is_null() {
        return;
    }

    const KEY: &[u8] = b"OrangeDiag\0";
    const CJSON_ADD_STR: u32 = 0x106F_4059;

    let mut buf = [0u8; 384];
    let mut pos = 0usize;

    unsafe {
        // Invalidate D-cache lines for non-volatile NOR flight-recorder slots (0x30B5_E000..0x30B5_E13F)
        let mut off = 0u32;
        while off < 0x140 {
            w32(SCB_DCIMVAC, (LATCH_UNCACHED + off) & !0x1F);
            off += 32;
        }
        dsb_isb();

        let latch = r32(LATCH_UNCACHED);
        let mode_in = r32(LATCH_UNCACHED + 0x04);
        let chips_in = r32(LATCH_UNCACHED + 0x08);
        let mux_tag = r32(LATCH_UNCACHED + 0x0C);

        let s1 = r32(LATCH_UNCACHED + 0x40);
        let s2 = r32(LATCH_UNCACHED + 0x60);
        let s2_chip = r32(LATCH_UNCACHED + 0x68);
        let s2_pmu = r32(LATCH_UNCACHED + 0x6C);
        let s3 = r32(LATCH_UNCACHED + 0x80);
        let s3_st = r32(LATCH_UNCACHED + 0x84);
        let s10 = r32(LATCH_UNCACHED + 0x90);
        let s10_id = r32(LATCH_UNCACHED + 0x94);
        let s20 = r32(LATCH_UNCACHED + 0xA0);
        let s20_d = r32(LATCH_UNCACHED + 0xA4);
        let s30 = r32(LATCH_UNCACHED + 0xC0);
        let s30_st = r32(LATCH_UNCACHED + 0xC4);
        let s30_d2 = r32(LATCH_UNCACHED + 0xC8);
        let s40 = r32(LATCH_UNCACHED + 0xE0);
        let s40_d1 = r32(LATCH_UNCACHED + 0xE4);
        let s40_d2 = r32(LATCH_UNCACHED + 0xE8);
        let f_reason = r32(LATCH_UNCACHED + 0x100);
        let f_stage = r32(LATCH_UNCACHED + 0x104);
        let f_cfsr = r32(LATCH_UNCACHED + 0x108);
        let f_hfsr = r32(LATCH_UNCACHED + 0x10C);
        let f_pc = r32(LATCH_UNCACHED + 0x110);
        let f_lr = r32(LATCH_UNCACHED + 0x114);

        diag_push_kv(&mut buf, &mut pos, b"L=", latch);
        diag_push_kv(&mut buf, &mut pos, b" M=", mode_in);
        diag_push_kv(&mut buf, &mut pos, b" C=", chips_in);
        diag_push_kv(&mut buf, &mut pos, b" X=", mux_tag);
        diag_push_kv(&mut buf, &mut pos, b" S1=", s1);
        diag_push_kv(&mut buf, &mut pos, b" S2=", s2);
        if s2 != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b"/", (s2_chip << 16) | (s2_pmu & 0xFFFF));
        }
        diag_push_kv(&mut buf, &mut pos, b" S3=", s3);
        if s3 != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b"/", s3_st);
        }
        diag_push_kv(&mut buf, &mut pos, b" S10=", s10);
        if s10 != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b"/", s10_id);
        }
        diag_push_kv(&mut buf, &mut pos, b" S20=", s20);
        if s20 != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b"/", s20_d);
        }
        diag_push_kv(&mut buf, &mut pos, b" S30=", s30);
        if s30 != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b"/", s30_st);
            diag_push_kv(&mut buf, &mut pos, b"/", s30_d2);
        }
        if s40 != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b" S40=", s40);
            diag_push_kv(&mut buf, &mut pos, b"/", s40_d1);
            diag_push_kv(&mut buf, &mut pos, b"/", s40_d2);
        }
        if f_reason != 0xFFFF_FFFF {
            diag_push_kv(&mut buf, &mut pos, b" FLT=", f_reason);
            diag_push_kv(&mut buf, &mut pos, b"/", f_stage);
            diag_push_kv(&mut buf, &mut pos, b" CF=", f_cfsr);
            diag_push_kv(&mut buf, &mut pos, b" HF=", f_hfsr);
            diag_push_kv(&mut buf, &mut pos, b" PC=", f_pc);
            diag_push_kv(&mut buf, &mut pos, b" LR=", f_lr);
        }
        buf[pos] = 0;

        let add_str: unsafe extern "C" fn(*mut u8, *const u8, *const u8) -> *mut u8 =
            core::mem::transmute(CJSON_ADD_STR);
        let _ = add_str(cjson_root, KEY.as_ptr(), buf.as_ptr());
    }
}

/// Verify `RayNeoOrange` payload header (`'ORNG'`, length, trampoline `0x10A9_2015`, and IEEE
/// 802.3 CRC-32 over `[0x00..0x20] + [0x24..len]`) in uncached NOR before burning the latch.
#[inline(never)]
unsafe fn verify_orange_payload_crc32() -> bool {
    const TAB: [u32; 16] = [
        0x0000_0000,
        0x1DB7_1064,
        0x3B6E_20C8,
        0x26D9_30AC,
        0x76DC_4190,
        0x6B6B_51F4,
        0x4DB2_6158,
        0x5005_713C,
        0xEDB8_8320,
        0xF00F_9344,
        0xD6D6_A3E8,
        0xCB61_B38C,
        0x9B64_C2B0,
        0x86D3_D2D4,
        0xA00A_E278,
        0xBDBD_F21C,
    ];
    unsafe {
        let magic = r32(ORANGE_MAGIC_UNCACHED);
        let payload_len = r32(ORANGE_MAGIC_UNCACHED + 0x08);
        let expected_crc = r32(ORANGE_MAGIC_UNCACHED + 0x20);
        let tramp = r32(ORANGE_MAGIC_UNCACHED + 0x64);
        if magic != ORANGE_MAGIC
            || !(ORANGE_MIN_LEN..=ORANGE_MAX_LEN).contains(&payload_len)
            || (payload_len & 3) != 0
            || tramp != ORANGE_ENTRY
        {
            return false;
        }
        let mut crc = 0xFFFF_FFFFu32;
        let mut off = 0u32;
        while off < payload_len {
            if off == 0x20 {
                off = 0x24;
                continue;
            }
            let bytes = r32(ORANGE_MAGIC_UNCACHED + off).to_le_bytes();
            let mut i = 0usize;
            while i < 4 {
                crc ^= bytes[i] as u32;
                crc = (crc >> 4) ^ TAB[(crc & 0xF) as usize];
                crc = (crc >> 4) ^ TAB[(crc & 0xF) as usize];
                i += 1;
            }
            off += 4;
        }
        (!crc) == expected_crc
    }
}

#[unsafe(no_mangle)]
unsafe extern "C" fn _mux_launch_trial() -> ! {
    unsafe {
        // 1. Capture initial NOR_MODE & NOR_CHIPS, mark DTCM burn-in-progress guard.
        let mode_before = r32(NOR_CTRL + NOR_MODE);
        let chips_before = r32(NOR_CTRL + NOR_CHIPS);
        w32(RAM_GUARD_ADDR, RAM_GUARD_CRASH);
        w32(RAM_GUARD_ADDR + 4, mode_before);
        w32(RAM_GUARD_ADDR + 8, chips_before);
        dsb_isb();
        w32(SCB_DCCMVAC, RAM_GUARD_ADDR & !0x1F);
        dsb_isb();

        // 2. Arm SP805 watchdog (4 s IRQ / 8 s hard reset @ 16384 Hz = 65,535 ticks).
        // Match Stock 1.0.8.13 hal_wdt_start (0x1049a83c) & tiny_ap.c: do NOT touch 0x4000_0194
        // (bits 0x0C pause/disable WDT), and re-lock WDT_LOCK=1 with read-back barrier.
        w32(WDT_BASE + 0xC00, 0x1ACC_E551);
        w32(WDT_BASE, 65_535);
        w32(WDT_BASE + 0x0C, 1);
        w32(WDT_BASE + 0x08, 3);
        w32(WDT_BASE + 0xC00, 1);
        let _ = r32(WDT_BASE + 0xC00);
        dsb_isb();

        // 2.5 Verify full `RayNeoOrange` payload CRC-32 BEFORE burning the latch or jumping!
        //     If a Fast OTA write was interrupted or corrupted, return cleanly to Stock 1.0.8.13.
        if !verify_orange_payload_crc32() {
            w32(RAM_GUARD_ADDR, 0x4352_4345); // "CRCE"
            dsb_isb();
            w32(SCB_DCCMVAC, RAM_GUARD_ADDR & !0x1F);
            w32(WDT_BASE + 0xC00, 0x1ACC_E551);
            w32(WDT_BASE + 0x08, 0);
            w32(WDT_BASE + 0x0C, 1);
            w32(WDT_BASE + 0xC00, 1);
            let _ = r32(WDT_BASE + 0xC00);
            dsb_isb();
            let stock: extern "C" fn() -> ! = core::mem::transmute(STOCK_10813_ENTRY);
            stock()
        }

        // 3. Copy ITCM NOR programmer from NOR (__siitcm_mux) to ITCM (0x0010_0000).
        let mut dst = (&raw const __sitcm_mux) as *mut u32;
        let end = &raw const __eitcm_mux;
        let mut src = &raw const __siitcm_mux;
        while (dst as *const u32) < end {
            write_volatile(dst, read_volatile(src));
            dst = dst.add(1);
            src = src.add(1);
        }
        dsb_isb();
        w32(SCB_ICIALLU, 0);
        dsb_isb();

        // 4. Burn the one-shot NOR trial latch + NOR_MODE/NOR_CHIPS breadcrumbs (16 B @ 0x00B5_E000).
        let burn_fn: unsafe extern "C" fn(u32, u32, u32) -> u32 = mux_burn_latch_itcm;
        let ok = burn_fn(LATCH_NOR_OFFSET, mode_before, chips_before);

        // Invalidate I-cache and D-cache lines for latch & payload after NOR mode change.
        w32(SCB_ICIALLU, 0);
        w32(SCB_DCIMVAC, LATCH_UNCACHED & !0x1F);
        w32(SCB_DCIMVAC, ORANGE_MAGIC_UNCACHED & !0x1F);
        dsb_isb();

        // 5. Read back uncached latch twice to prove it stuck non-volatile in NOR flash.
        let v1 = r32(LATCH_UNCACHED);
        let v2 = r32(LATCH_UNCACHED);
        let orange_ok = r32(ORANGE_MAGIC_UNCACHED) == ORANGE_MAGIC;
        let mode_after = r32(NOR_CTRL + NOR_MODE);
        w32(
            RAM_GUARD_ADDR + 8,
            (ok << 24)
                | (if v1 == 0 && v2 == 0 { 1 << 20 } else { 0 })
                | (if orange_ok { 1 << 16 } else { 0 })
                | (mode_after & 0xFFFF),
        );
        dsb_isb();
        w32(SCB_DCCMVAC, RAM_GUARD_ADDR & !0x1F);
        dsb_isb();

        if ok == 1 && v1 == 0 && v2 == 0 && orange_ok {
            // Non-volatile latch verified! Record clean trial entry and jump to RayNeoOrange.
            w32(RAM_GUARD_ADDR, ORANGE_MAGIC);
            dsb_isb();
            w32(SCB_DCCMVAC, RAM_GUARD_ADDR & !0x1F);
            dsb_isb();
            let entry: extern "C" fn() -> ! = core::mem::transmute(ORANGE_ENTRY);
            entry()
        } else {
            // Latch did NOT stick -> abort trial! Disarm SP805 WDT and boot Stock 1.0.8.13.
            w32(WDT_BASE + 0xC00, 0x1ACC_E551);
            w32(WDT_BASE + 0x08, 0);
            w32(WDT_BASE + 0x0C, 1);
            w32(WDT_BASE + 0xC00, 1);
            let _ = r32(WDT_BASE + 0xC00);
            dsb_isb();
            let stock: extern "C" fn() -> ! = core::mem::transmute(STOCK_10813_ENTRY);
            stock()
        }
    }
}

#[panic_handler]
fn panic(_info: &PanicInfo) -> ! {
    unsafe {
        let stock: extern "C" fn() -> ! = core::mem::transmute(STOCK_10813_ENTRY);
        stock()
    }
}
