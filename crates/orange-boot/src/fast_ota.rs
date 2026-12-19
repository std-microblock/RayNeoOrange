//! Zero-brick, ITCM-resident Fast Rust BLE OTA flasher for Dual-Payload `1.0.8.13` (`OrangeBootMux`).
//!
//! Safety invariants:
//! 1. **Physical 8 KiB sector isolation**:
//!    - `OrangeBootMux` : `0x00A9_0000..0x00A9_2000` (NEVER erased or modified!)
//!    - `RayNeoOrange`  : `0x00A9_2000..0x00B5_0000` (760 KiB Fast-OTA slot — ONLY payload region touched!)
//!    - `BTRD` radio    : `0x00B5_0000..0x00BF_0000` (640 KiB static BT radio blob — NEVER touched!)
//!    - `Trial Latch`   : `0x00BF_0000..0x00BF_2000` (8 KiB sector — erased ONLY AFTER 100% readback verify!)
//!    - `BES v5 Footer` : `0x00BF_2000..0x00BF_4000` (8 KiB sector — NEVER touched!)
//! 2. **100% ITCM execution**: [`itcm_fast_ota_flash_and_reset`] executes entirely from zero-wait-state
//!    ITCM (`0x0010_xxxx`) with zero `.rodata` NOR reads, zero external function calls, interrupts masked,
//!    and MPU kept active with ONLY Region 12 (`NOR_CTRL`) switched to RW (keeping Region 5 DTCM &
//!    Region 9 `0x3000_0000` strictly Non-Cacheable for exact physical readback).
//! 3. **Power-cut & corruption immunity**:
//!    - During erasing/programming of `0x00A9_2000`, the Trial Latch at `0x30BF_0000` is ALREADY
//!      `0x0000_0000` (consumed by `OrangeBootMux` on boot). Power loss at any point drops straight
//!      into Stock `1.0.8.13` on next boot.
//!    - `0x00BF_0000` is re-armed (`0xFFFF_FFFF`) ONLY AFTER every byte of `0x30A9_2000..+len` matches
//!      the DTCM staging buffer AND recomputed IEEE 802.3 CRC-32 matches `expected_crc32`.
//!    - On the following boot, `OrangeBootMux` ALSO independently verifies `'ORNG'` + length + trampoline +
//!      full CRC-32 before burning the one-shot latch and jumping to the new `RayNeoOrange` image.

use core::ptr::{read_volatile, write_volatile};

use crate::{BootRecord, display_emergency_off, guard, mpu};
use orange_pac::mem;

/// NOR byte offset of the 8 KiB-aligned `RayNeoOrange` Fast-OTA slot (`0x30A9_2000` / `0x10A9_2000`).
pub const FAST_OTA_NOR_OFFSET: u32 = 0x00A9_2000;
/// Uncached linear read address of the `RayNeoOrange` Fast-OTA slot.
pub const FAST_OTA_UNCACHED: u32 = 0x30A9_2000;
/// Maximum slot size in NOR (`760 KiB = 0x000B_E000`, ends strictly before `BTRD @ 0x00B5_0000`).
pub const FAST_OTA_SLOT_MAX: u32 = 0x000B_E000;
/// Exclusive NOR end of the Fast-OTA payload slot (`0x00B5_0000`).
pub const FAST_OTA_NOR_END: u32 = FAST_OTA_NOR_OFFSET + FAST_OTA_SLOT_MAX;
/// Dedicated 8 KiB Trial Latch NOR offset (`0x30BF_0000`, isolated from BES v5 footer @ `0x30BF_2000`).
pub const FAST_OTA_LATCH_OFFSET: u32 = 0x00BF_0000;
/// Uncached linear address of the Trial Latch (`0x30BF_0000`).
pub const FAST_OTA_LATCH_UNCACHED: u32 = 0x30BF_0000;
/// Expected payload head magic `"ORNG"`.
pub const FAST_OTA_MAGIC: u32 = 0x4F52_4E47;
/// Expected Thumb entry trampoline literal at `+0x64` (`0x10A9_2015`).
pub const FAST_OTA_EXPECTED_TRAMP: u32 = 0x10A9_2015;
/// Minimum accepted payload size (4 KiB).
pub const FAST_OTA_MIN_SIZE: u32 = 0x1000;

/// `BootRecord.reason` recorded on successful Fast Rust OTA commit + reboot.
pub const BOOT_REASON_FAST_OTA: u32 = 9;
/// `BootRecord.reason` recorded if NOR write or readback failed (latch left consumed -> Stock fallback).
pub const BOOT_REASON_FAST_OTA_FAIL: u32 = 10;

// Hardware register constants (duplicated locally so ITCM code has zero external references)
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
const MPU_CTRL: u32 = 0xE000_ED94;

const AON_CMU_BASE: u32 = 0x4008_0000;
const AON_SW_BOOTMODE: u32 = 0x038;
const AON_RESET_SET: u32 = 0x0C8;
const PIN_ROUTER_BASE: u32 = 0x4008_5000;
const SCB_AIRCR: u32 = 0xE000_ED0C;

const SPIN_LIMIT: u32 = 4_000_000;

/// Compute IEEE 802.3 CRC-32 over `[0x00..0x20] + [0x24..len]`, matching `OrangeBootMux`
/// and `tools/pack_dual_10813.py`.
pub fn compute_orange_payload_crc32(data: &[u8]) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut i = 0usize;
    while i < data.len() {
        if i == 0x20 {
            i = 0x24;
            continue;
        }
        crc ^= data[i] as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        i += 1;
    }
    !crc
}

/// Validate a staged `orange-payload.bin` image in DTCM RAM BEFORE touching NOR flash.
///
/// Returns `Ok(header_crc32)` if and only if:
/// - The device is running under `OrangeBootMux` (`0x30A9_2000 == 'ORNG'` & latch consumed)
/// - `data.len()` is 4-byte aligned and in `[4096, 760 KiB]`
/// - Head magic is `'ORNG'`, header `+0x08` matches `data.len()`, trampoline `+0x64` is `0x10A9_2015`
/// - Recomputed IEEE 802.3 CRC-32 matches header `+0x20`
pub fn validate_staged_payload(data: &[u8]) -> Result<u32, &'static str> {
    if !guard::is_mux_10813_trial() {
        return Err("not_mux_10813");
    }
    let len = data.len() as u32;
    if !(FAST_OTA_MIN_SIZE..=FAST_OTA_SLOT_MAX).contains(&len) || (len & 3) != 0 {
        return Err("bad_size");
    }
    let magic = u32::from_le_bytes([data[0], data[1], data[2], data[3]]);
    if magic != FAST_OTA_MAGIC {
        return Err("bad_magic");
    }
    let hdr_len = u32::from_le_bytes([data[8], data[9], data[10], data[11]]);
    if hdr_len != len {
        return Err("hdr_len_mismatch");
    }
    let tramp = u32::from_le_bytes([data[0x64], data[0x65], data[0x66], data[0x67]]);
    if tramp != FAST_OTA_EXPECTED_TRAMP {
        return Err("bad_trampoline");
    }
    let expected_crc = u32::from_le_bytes([data[0x20], data[0x21], data[0x22], data[0x23]]);
    let actual_crc = compute_orange_payload_crc32(data);
    if actual_crc != expected_crc {
        return Err("crc32_mismatch");
    }
    Ok(expected_crc)
}

/// Execute the complete ITCM-resident Fast Rust OTA NOR flash + readback verify + latch re-arm +
/// warm chip reset sequence. **NEVER RETURNS.**
///
/// # Safety
/// `src_ram` MUST point to `len` valid bytes residing in DTCM (`0x2010_0000..0x202D_FFFF`) that
/// already passed [`validate_staged_payload`] with `expected_crc`.
pub unsafe fn commit_and_reboot(src_ram: *const u8, len: u32, expected_crc: u32) -> ! {
    cortex_m::interrupt::disable();
    display_emergency_off();
    crate::watchdog_feed();
    // Open ONLY MPU Region 12 (`NOR_CTRL`) while keeping Region 5 (DTCM NC) & Region 9
    // (`0x3000_0000` uncached NOR NC) strictly Non-Cacheable for exact physical readback.
    mpu::set_nor_ctrl_writable(true);
    unsafe { itcm_fast_ota_flash_and_reset(src_ram, len, expected_crc) }
}

// ============================================================================
// 100% ITCM-Resident NOR Flasher, Byte-for-Byte Verifier & Warm Reset
// ============================================================================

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
unsafe fn itcm_dsb_isb() {
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

#[inline(always)]
unsafe fn itcm_feed_wdt() {
    unsafe {
        w32(WDT_BASE + 0xC00, 0x1ACC_E551);
        w32(WDT_BASE, 131_072); // 8 s IRQ / 16 s hard reset @ 16384 Hz
        w32(WDT_BASE + 0x0C, 1);
        w32(WDT_BASE + 0xC00, 1);
        let _ = r32(WDT_BASE + 0xC00);
    }
}

#[inline(always)]
unsafe fn itcm_wait_idle() -> bool {
    let mut spins = SPIN_LIMIT;
    while unsafe { (r32(NOR_CTRL + NOR_STATUS) & 1) != 0 } {
        spins -= 1;
        if spins == 0 {
            return false;
        }
    }
    true
}

#[inline(always)]
unsafe fn itcm_settle_450us() {
    unsafe {
        let start = r32(CMU_FAST_LOW);
        let mut spins = SPIN_LIMIT;
        while r32(CMU_FAST_LOW).wrapping_sub(start) < 450 * 6 && spins > 0 {
            spins -= 1;
        }
    }
}

#[inline(always)]
unsafe fn itcm_wait_wip(dual: bool, max_ms: u32) -> bool {
    unsafe {
        if !itcm_wait_idle() {
            return false;
        }
        itcm_settle_450us();
        let start = r32(CMU_FAST_LOW);
        let max_ticks = max_ms.saturating_mul(6_000);
        let rx_len: u32 = if dual { 2 } else { 1 };
        let mut outer = 0u32;
        while outer < 1_000_000 {
            if !itcm_wait_idle() {
                return false;
            }
            w32(NOR_CTRL + NOR_CLEAR, 3);
            if !itcm_wait_idle() {
                return false;
            }
            // EXT_CMD (bit 0 = 1): NOR_MODE[24:12] = TX_LEN (0 for 0x05 RDSR1),
            // NOR_CMD[25:13] = RX_LEN (2 in dual-chip, 1 in single-chip).
            let ext = (r32(NOR_CTRL + NOR_MODE) & !(0x1FFF << 12)) | 1;
            w32(NOR_CTRL + NOR_MODE, ext);
            w32(NOR_CTRL + NOR_CMD, 0x05 | 0x100 | (rx_len << 13));

            let mut rs = SPIN_LIMIT;
            while (r32(NOR_CTRL + NOR_STATUS) & 8) != 0 {
                rs -= 1;
                if rs == 0 {
                    return false;
                }
            }
            let b0 = r32(NOR_CTRL + NOR_RX);
            let wip = if dual {
                let mut rs2 = SPIN_LIMIT;
                while (r32(NOR_CTRL + NOR_STATUS) & 8) != 0 {
                    rs2 -= 1;
                    if rs2 == 0 {
                        return false;
                    }
                }
                let b1 = r32(NOR_CTRL + NOR_RX);
                (b1 & 0x11) != 0
            } else {
                (b0 & 0x01) != 0
            };

            if !itcm_wait_idle() {
                return false;
            }
            w32(NOR_CTRL + NOR_MODE, r32(NOR_CTRL + NOR_MODE) & !1);
            if !wip {
                return true;
            }
            if r32(CMU_FAST_LOW).wrapping_sub(start) > max_ticks {
                return false;
            }
            outer += 1;
        }
        false
    }
}

#[inline(always)]
unsafe fn itcm_exit_cont_read(mode: u32, chips: u32, dual: bool) -> bool {
    if (mode & (1 << 25)) == 0 {
        return true;
    }
    unsafe {
        if dual {
            w32(NOR_CTRL + NOR_CHIPS, chips | (1 << 19) | (1 << 21));
        }
        w32(NOR_CTRL + NOR_MODE, mode & !(1 << 25));
        if !itcm_wait_idle() {
            return false;
        }
        w32(NOR_CTRL + NOR_MODE, r32(NOR_CTRL + NOR_MODE) & !0xFF0);
        if !itcm_wait_idle() {
            return false;
        }
        w32(NOR_CTRL + NOR_CLEAR, 1);
        if !itcm_wait_idle() {
            return false;
        }
        let m = (r32(NOR_CTRL + NOR_MODE) & !(0x1FFF << 12) & !1) | (4 << 12);
        w32(NOR_CTRL + NOR_MODE, m);
        w32(NOR_CTRL + NOR_CMD, 0xEB);
        if !itcm_wait_idle() {
            return false;
        }
        w32(NOR_CTRL + NOR_CLEAR, 1);
        itcm_wait_idle()
    }
}

#[inline(always)]
unsafe fn itcm_erase_sector(nor_off: u32, chips: u32, dual: bool) -> bool {
    unsafe {
        if dual {
            w32(NOR_CTRL + NOR_CHIPS, chips | (1 << 19) | (1 << 21));
        }
        w32(NOR_CTRL + NOR_MODE, r32(NOR_CTRL + NOR_MODE) & !1);
        w32(NOR_CTRL + NOR_CMD, 0x06); // WREN
        if !itcm_wait_idle() {
            return false;
        }
        w32(NOR_CTRL + NOR_HIGH_ADDR, 0);
        w32(NOR_CTRL + NOR_CMD, 0x20 | (nor_off << 8)); // 4 KiB/die (8 KiB dual-chip) sector erase
        itcm_wait_wip(dual, 600)
    }
}

#[inline(always)]
unsafe fn itcm_program_page(
    nor_off: u32,
    page_ptr: *const u8,
    page_len: u32,
    chips: u32,
    dual: bool,
) -> bool {
    unsafe {
        if dual {
            // TX copy bit 21 MUST be 0 during Page Program so bytes split evenly across both dies.
            w32(NOR_CTRL + NOR_CHIPS, (chips | (1 << 19)) & !(1 << 21));
        }
        w32(NOR_CTRL + NOR_CLEAR, 2); // clear TX FIFO
        if !itcm_wait_idle() {
            return false;
        }
        let prog_mode =
            (r32(NOR_CTRL + NOR_MODE) & !(0x1FFF << 12) & !1) | ((page_len & 0x1FFF) << 12);
        w32(NOR_CTRL + NOR_MODE, prog_mode);

        // Preload initial TX FIFO bytes BEFORE WREN -> PP (exact Stock 1.0.8.13 HAL order).
        let room = (r32(NOR_CTRL + NOR_STATUS) >> 9) & 0x1F;
        let pre = if room < page_len { room } else { page_len };
        let mut i = 0u32;
        while i < pre {
            w8(NOR_CTRL + NOR_TX, read_volatile(page_ptr.add(i as usize)));
            i += 1;
        }

        // WREN (0x06)
        w32(NOR_CTRL + NOR_CMD, 0x06);
        if !itcm_wait_idle() {
            return false;
        }
        // PAGE PROGRAM (0x02 | nor_off << 8)
        w32(NOR_CTRL + NOR_HIGH_ADDR, 0);
        w32(NOR_CTRL + NOR_CMD, 0x02 | (nor_off << 8));

        // Stream remaining bytes while TX FIFO reports free slots (`STATUS[13:9] > 0`).
        while i < page_len {
            let mut spins = SPIN_LIMIT;
            let mut free = (r32(NOR_CTRL + NOR_STATUS) >> 9) & 0x1F;
            while free == 0 {
                spins -= 1;
                if spins == 0 {
                    return false;
                }
                free = (r32(NOR_CTRL + NOR_STATUS) >> 9) & 0x1F;
            }
            let rem = page_len - i;
            let burst = if free < rem { free } else { rem };
            let mut k = 0u32;
            while k < burst {
                w8(NOR_CTRL + NOR_TX, read_volatile(page_ptr.add(i as usize)));
                i += 1;
                k += 1;
            }
        }
        itcm_wait_wip(dual, 100)
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe extern "C" fn itcm_fast_ota_flash_and_reset(
    src_ptr: *const u8,
    len: u32,
    expected_crc: u32,
) -> ! {
    unsafe {
        let mut ok = (FAST_OTA_MIN_SIZE..=FAST_OTA_SLOT_MAX).contains(&len) && (len & 3) == 0;

        let bus = r32(NOR_CTRL + NOR_BUS);
        let mode = r32(NOR_CTRL + NOR_MODE);
        let chips = r32(NOR_CTRL + NOR_CHIPS);
        let dual = (chips & (1 << 19)) != 0;
        let sector_size: u32 = if dual { 8192 } else { 4096 };
        let page_size: u32 = if dual { 512 } else { 256 };

        // 1. Hold XIP reads and exit continuous read once before erasing/programming.
        if ok {
            w32(NOR_CTRL + NOR_BUS, bus | 0x100);
            ok = itcm_wait_idle() && itcm_exit_cont_read(mode, chips, dual);
        }

        // 2. Erase + program ONLY sectors covering `0x00A9_2000 .. 0x00A9_2000 + len`.
        let mut off = 0u32;
        while ok && off < len {
            itcm_feed_wdt();
            let target_sector = FAST_OTA_NOR_OFFSET.wrapping_add(off);
            // Hard-wired safety fence: NEVER leave `[0x00A9_2000, 0x00B5_0000)`.
            if target_sector < FAST_OTA_NOR_OFFSET
                || target_sector.wrapping_add(sector_size) > FAST_OTA_NOR_END
            {
                ok = false;
                break;
            }
            if !itcm_erase_sector(target_sector, chips, dual) {
                ok = false;
                break;
            }
            let sec_end = if off.wrapping_add(sector_size) < len {
                off.wrapping_add(sector_size)
            } else {
                len
            };
            let mut pos = off;
            while ok && pos < sec_end {
                let rem = sec_end - pos;
                let plen = if rem < page_size { rem } else { page_size };
                if !itcm_program_page(
                    FAST_OTA_NOR_OFFSET.wrapping_add(pos),
                    src_ptr.add(pos as usize),
                    plen,
                    chips,
                    dual,
                ) {
                    ok = false;
                    break;
                }
                pos = pos.wrapping_add(plen);
            }
            off = off.wrapping_add(sector_size);
        }

        // 3. Release XIP hold (keeping continuous-read bit 25 & mode byte cleared!) and flush I-cache.
        let _ = itcm_wait_idle();
        w32(NOR_CTRL + NOR_CHIPS, chips);
        w32(NOR_CTRL + NOR_MODE, mode & !(1 | (1 << 25) | 0xFF0));
        let _ = itcm_wait_idle();
        w32(NOR_CTRL + NOR_BUS, bus);
        itcm_dsb_isb();
        w32(SCB_ICIALLU, 0);
        itcm_dsb_isb();

        // 4. Full byte-for-byte + bit-by-bit IEEE 802.3 CRC-32 readback from uncached `0x30A9_2000`
        //    (zero NOR `.rodata` tables!). Feed SP805 WDT inline every 32 KiB.
        let mut verified = ok;
        if verified {
            let mut crc = 0xFFFF_FFFFu32;
            let mut i = 0u32;
            while i < len {
                if (i & 0x7FFF) == 0 {
                    itcm_feed_wdt();
                }
                let actual = read_volatile((FAST_OTA_UNCACHED.wrapping_add(i)) as *const u8);
                let expect = read_volatile(src_ptr.add(i as usize));
                if actual != expect {
                    verified = false;
                    break;
                }
                if !(0x20..0x24).contains(&i) {
                    crc ^= actual as u32;
                    let mut b = 0u32;
                    while b < 8 {
                        if (crc & 1) != 0 {
                            crc = (crc >> 1) ^ 0xEDB8_8320;
                        } else {
                            crc >>= 1;
                        }
                        b += 1;
                    }
                }
                i = i.wrapping_add(1);
            }
            if (!crc) != expected_crc {
                verified = false;
            }
        }

        // 5. ONLY IF 100% readback + CRC-32 passed: erase the dedicated 8 KiB Trial Latch sector
        //    `0x00BF_0000` (re-arming `0x30BF_0000 = 0xFFFF_FFFF`)!
        let mut rearmed = false;
        if verified {
            itcm_feed_wdt();
            w32(NOR_CTRL + NOR_BUS, bus | 0x100);
            let mut eok = itcm_wait_idle() && itcm_erase_sector(FAST_OTA_LATCH_OFFSET, chips, dual);
            if eok && !dual {
                // Single-chip mode: erase second 4 KiB half so flight recorder slots are clean too.
                eok = itcm_erase_sector(FAST_OTA_LATCH_OFFSET + 4096, chips, dual);
            }
            let _ = itcm_wait_idle();
            w32(NOR_CTRL + NOR_CHIPS, chips);
            w32(NOR_CTRL + NOR_MODE, mode & !(1 | (1 << 25) | 0xFF0));
            let _ = itcm_wait_idle();
            w32(NOR_CTRL + NOR_BUS, bus);
            itcm_dsb_isb();
            rearmed = eok && r32(FAST_OTA_LATCH_UNCACHED) == 0xFFFF_FFFF;
        }

        // 6. Record result in persistent DTCM BootRecord (`reason = 9` OK, `10` FAIL).
        let rec = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        write_volatile(
            &mut (*rec).reason,
            if rearmed {
                BOOT_REASON_FAST_OTA
            } else {
                BOOT_REASON_FAST_OTA_FAIL
            },
        );

        // 7. Inline warm BES1700 chip reset with RAM retention (never touches NOR again).
        itcm_dsb_isb();
        w32(MPU_CTRL, 0);
        itcm_dsb_isb();

        let mut bm = r32(AON_CMU_BASE + AON_SW_BOOTMODE);
        bm = (bm | 0x0001_0000) & !0x0080_000F;
        w32(AON_CMU_BASE + AON_SW_BOOTMODE, bm);
        w32(mem::DTCM_BOOT_PARAMS, 0);

        w32(AON_CMU_BASE + 0x84, 1);
        w32(AON_CMU_BASE + 0x88, 0xFFFF);
        w32(AON_CMU_BASE + 0x90, 0xFFFF);
        w32(AON_CMU_BASE + 0xB0, 0xFFFF);
        w32(AON_CMU_BASE + 0xE8, 0xFFFF);
        w32(AON_CMU_BASE + 0x24, 0xFFFF);
        w32(AON_CMU_BASE + 0x2C, 0xFFFF);
        w32(AON_CMU_BASE + 0x16C, 0xFFFF);
        w32(AON_CMU_BASE + 0xD4, 0xFFFF);
        w32(AON_CMU_BASE + 0x144, 0xFFFF);
        w32(AON_CMU_BASE + 0x9C, 0x00FF_0000);
        let _ = r32(AON_CMU_BASE + 0x88);
        itcm_dsb_isb();

        w32(PIN_ROUTER_BASE + 0x168, 0);
        w32(PIN_ROUTER_BASE + 0x16C, 0);
        w32(PIN_ROUTER_BASE + 0x174, 0);
        let _ = r32(PIN_ROUTER_BASE + 0x174);
        itcm_dsb_isb();

        w32(AON_CMU_BASE + AON_RESET_SET, 0x4000);
        w32(SCB_AIRCR, 0x05FA_0004);
        loop {
            #[cfg(target_arch = "arm")]
            core::arch::asm!("wfi", options(nostack, nomem, preserves_flags));
        }
    }
}
