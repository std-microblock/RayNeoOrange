//! ITCM-resident BEST1700 analog supply (`vana` 1100 mV -> 1250 mV) and RF trim setup.
//!
//! Hardware & silicon safety architecture (per `docs/hw/boot.md` §2 & `docs/hw/bt.md` §2):
//! - Runs strictly from zero-wait-state ITCM (`#[unsafe(link_section = ".itcm")]`) with
//!   self-contained ISPI, timer, and watchdog primitives so NOR XIP is never needed while
//!   supply rails or analog trims transition.
//! - Multi-layer Step 0 entry gate checks BEFORE a single register is written:
//!   1. Previous `BootRecord` check ("not twice"): if the prior run failed or hung inside
//!      `analog_boot()`, immediately returns [`AnalogState::SkippedAfterFail`].
//!   2. PMU chip identity (`0x0000` == `0x18Fx` type 6, `0x0001` == `0x0650`).
//!   3. CMU system/NOR clock mux (`0x4000_0060 & 0x1FFFF == 0x1E702`).
//!   4. PSRAM controller handoff state (`0x4032_0024 == 0x0A`, `0x4032_00A4 == 0x7D0`,
//!      `0x4032_00E8 == 0`).
//!   5. PSRAM PHY DLL lock status (`0x5051` bit 6 set and non-zero delay count).
//!   6. `vana` registers (`0x0047` & `0x0075`) matching BOOT2's 1100 mV trimmed band
//!      (`0x75..=0x93`).
//!   7. All six RF trim registers (`0x2C16`, `0x2C18`, `0x2C2B`, `0x2C2A`, `0x2C15`,
//!      `0x2C28`) matching BOOT2's expected masked values.
//!   8. Entry PSRAM read/write integrity probe.
//! - On Renode standalone (zeroed CMU/PSRAM/analog regs) or real silicon with unlocked
//!   PSRAM DLL (`0x5051 == 0x0020`, as observed in Trial 201), exits cleanly at Step 0
//!   with zero writes and returns [`AnalogState::SkippedSimulator`].
//! - If any post-write readback, DLL lock check, NOR checksum, or PSRAM test fails,
//!   rolls back in safe order (`vana` down to 1100 mV FIRST, then BOOT2 trims) and
//!   returns [`AnalogState::UndoneSafe`].

use core::arch::asm;
use core::cell::Cell;
use core::ptr::{read_volatile, write_volatile};
use cortex_m::interrupt::Mutex;
use orange_pac::{base, cmu, mem};

use crate::{BOOT_RECORD_MAGIC, BootRecord};

// ============================================================================
// Public Types & Record Constants
// ============================================================================

/// `BootRecord.analog_state` before `analog_boot()` has run.
pub const ANALOG_STATE_NOT_RUN: u32 = 0;

/// Sentinel stored in `BootRecord.analog_state` while `analog_boot_itcm()` is executing.
/// If the watchdog or a fault fires mid-sequence, the next boot detects this sentinel and
/// skips `analog_boot()` via [`AnalogState::SkippedAfterFail`].
pub const ANALOG_STATE_RUNNING: u32 = 0xFFFF_FFFF;

/// Outcome of the ITCM-resident [`analog_boot`] step.
#[repr(u32)]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum AnalogState {
    /// Real silicon BOOT2 1100 mV state matched; 1250 mV `vana` + RF trims applied and verified.
    StockApplied = 1,
    /// Skipped cleanly with zero writes (simulator or unmatched cold-boot entry state).
    SkippedSimulator = 2,
    /// A verification step failed; BOOT2's saved `vana` and trims were cleanly restored.
    UndoneSafe = 3,
    /// Skipped automatically because the previous boot failed or hung inside `analog_boot()`.
    SkippedAfterFail = 4,
}

impl AnalogState {
    /// Short diagnostic label for UART / BLE telemetry.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::StockApplied => "stock",
            Self::SkippedSimulator => "skipped_sim",
            Self::UndoneSafe => "undone",
            Self::SkippedAfterFail => "skipped_after_fail",
        }
    }
}

/// Diagnostic snapshot captured during [`analog_boot`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct AnalogReport {
    pub state: AnalogState,
    pub pmu_id: u16,
    pub pmu_sub_id: u16,
    pub cmu60: u32,
    pub dll_before: u16,
    pub dll_after: u16,
    pub vana_before: u16,
    pub vana_after: u16,
    pub failed_step: u8,
}

impl AnalogReport {
    const fn empty() -> Self {
        Self {
            state: AnalogState::SkippedSimulator,
            pmu_id: 0,
            pmu_sub_id: 0,
            cmu60: 0,
            dll_before: 0,
            dll_after: 0,
            vana_before: 0,
            vana_after: 0,
            failed_step: 0,
        }
    }
}

static LAST_REPORT: Mutex<Cell<AnalogReport>> = Mutex::new(Cell::new(AnalogReport::empty()));

// ============================================================================
// Hardware Constants (BEST1700 PMU Type 6 / ISPI / CMU / PSRAM)
// ============================================================================

const ISPI_CR1: u32 = base::ISPI + 0x04;
const ISPI_DR: u32 = base::ISPI + 0x08;
const ISPI_SR: u32 = base::ISPI + 0x0C;
const ISPI_SR_RX_NOT_EMPTY: u32 = 1 << 2;

// Hardware spinlocks guarding the shared analog SPI bus
const CMU_ISPI_LOCK: u32 = base::CMU + 0x0C8;
const AON_RF_LOCK: u32 = base::AON_CMU + 0x108;

// Logical analog bus addresses: `(slave << 12) | (page << 10) | reg10`
const REG_PMU_ID: u16 = 0x0000;
const REG_PMU_SUB_ID: u16 = 0x0001;
const REG_VANA_ACTIVE: u16 = 0x0047;
const REG_VANA_LP: u16 = 0x0075;
const REG_PSRAM_DLL: u16 = 0x5051;

const PMU_TYPE6_PREFIX: u16 = 0x18F0;
const PMU_TYPE6_MASK: u16 = 0xFFF0;
const PMU_TYPE6_SUB_ID: u16 = 0x0650;

// BOOT2 `vana` 1100 mV trimmed band: 0x84 +/- 15 -> 0x75..=0x93; stock raises by +0x2A (1250 mV)
const VANA_BOOT2_MIN: u16 = 0x75;
const VANA_BOOT2_MAX: u16 = 0x93;
const VANA_STEP_1100_TO_1250: u16 = 0x2A;

// PSRAM PHY DLL register 0x5051 bits
const DLL_LOCK_BIT: u16 = 1 << 6;
const DLL_COUNT_MASK: u16 = 0x003F;

// CMU system/NOR clock handoff register (0x4000_0060)
const CMU_SYS_NOR_CLK: u32 = base::CMU + 0x060;
const CMU60_BOOT2_MASK: u32 = 0x0001_FFFF;
const CMU60_BOOT2_WANT: u32 = 0x0001_E702;

// PSRAM controller registers (0x4032_0000)
const PSRAM_REG_24: u32 = base::PSRAM_CTRL + 0x024;
const PSRAM_REG_A4: u32 = base::PSRAM_CTRL + 0x0A4;
const PSRAM_REG_E8: u32 = base::PSRAM_CTRL + 0x0E8;
const PSRAM_REG_STATUS: u32 = base::PSRAM_CTRL + 0x404;
const PSRAM_STATUS_IDLE: u32 = 1 << 10;

// Uncached PSRAM scratch probe locations inside AP's `.psram` window (0x1A10_0000..0x1B60_0000)
const PSRAM_TEST_LO: u32 = mem::PSRAM_AP_BASE + mem::PSRAM_UNCACHED_OFFSET; // 0x3A10_0000
const PSRAM_TEST_HI: u32 = mem::PSRAM_AP_END + mem::PSRAM_UNCACHED_OFFSET - 0x400; // 0x3B5F_FC00
const PSRAM_TEST_WORDS: usize = 64;

// AP NOR XIP checksum probe window (first 2 KiB of AP image)
const NOR_CHECK_BASE: u32 = mem::AP_XIP_BASE;
const NOR_CHECK_WORDS: u32 = 512; // 2048 bytes

// Six stock RF/PLL trims paired with 1250 mV `vana` (slave 2, page 3)
#[derive(Clone, Copy)]
struct RfTrim {
    addr: u16,
    mask: u16,
    boot2_val: u16,
    stock_val: u16,
}

// ============================================================================
// Self-Contained ITCM Primitives (Zero Calls to NOR FLASH `.text`)
// ============================================================================

#[unsafe(link_section = ".itcm")]
#[inline(always)]
unsafe fn itcm_read32(addr: u32) -> u32 {
    unsafe { read_volatile(addr as *const u32) }
}

#[unsafe(link_section = ".itcm")]
#[inline(always)]
unsafe fn itcm_write32(addr: u32, val: u32) {
    unsafe { write_volatile(addr as *mut u32, val) }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_feed_wdt() {
    unsafe {
        itcm_write32(base::WDT_SP805 + 0xC00, 0x1ACC_E551);
        itcm_write32(base::WDT_SP805, 65_535);
        itcm_write32(base::WDT_SP805 + 0x0C, 1);
        itcm_write32(base::WDT_SP805 + 0xC00, 1);
        let _ = itcm_read32(base::WDT_SP805 + 0xC00);
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_fast_ticks_6mhz() -> u64 {
    unsafe {
        for _ in 0..8 {
            let hi1 = itcm_read32(base::CMU + cmu::FAST_TICKS_HI);
            let lo = itcm_read32(base::CMU + cmu::FAST_TICKS_LO);
            let hi2 = itcm_read32(base::CMU + cmu::FAST_TICKS_HI);
            if hi1 == hi2 {
                return ((hi1 as u64) << 32) | (lo as u64);
            }
        }
        let hi = itcm_read32(base::CMU + cmu::FAST_TICKS_HI);
        let lo = itcm_read32(base::CMU + cmu::FAST_TICKS_LO);
        ((hi as u64) << 32) | (lo as u64)
    }
}

/// Bounded microsecond wait executed from ITCM using the 6 MHz counter with spin fallback.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_delay_us(us: u32) {
    unsafe {
        let start = itcm_fast_ticks_6mhz();
        let wait_ticks = (us as u64).saturating_mul(6);
        let max_spins = us.saturating_mul(200).max(1_000);
        let mut spins = 0u32;
        while itcm_fast_ticks_6mhz().wrapping_sub(start) < wait_ticks && spins < max_spins {
            asm!("nop", options(nostack, preserves_flags));
            spins += 1;
        }
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_lock_acquire(lock_addr: u32) -> bool {
    unsafe {
        for _ in 0..50_000u32 {
            if itcm_read32(lock_addr) == 1 {
                return true;
            }
            asm!("nop", options(nostack, preserves_flags));
        }
        false
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(always)]
unsafe fn itcm_lock_release(lock_addr: u32) {
    unsafe {
        itcm_write32(lock_addr, 1);
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_ispi_raw_read(slave: u8, reg10: u16) -> u16 {
    unsafe {
        let cr1 = (itcm_read32(ISPI_CR1) & !(0xF << 7)) | (((slave & 0xF) as u32) << 7);
        itcm_write32(ISPI_CR1, cr1);
        let cmd = (1u32 << 28) | (((reg10 & 0x3FF) as u32) << 18);
        itcm_write32(ISPI_DR, cmd);
        let mut spins = 0u32;
        while (itcm_read32(ISPI_SR) & ISPI_SR_RX_NOT_EMPTY) == 0 && spins < 20_000 {
            spins += 1;
        }
        ((itcm_read32(ISPI_DR) >> 2) & 0xFFFF) as u16
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_ispi_raw_write(slave: u8, reg10: u16, val: u16) {
    unsafe {
        let cr1 = (itcm_read32(ISPI_CR1) & !(0xF << 7)) | (((slave & 0xF) as u32) << 7);
        itcm_write32(ISPI_CR1, cr1);
        let cmd = (((reg10 & 0x3FF) as u32) << 18) | ((val as u32) << 2);
        itcm_write32(ISPI_DR, cmd);
        let mut spins = 0u32;
        while (itcm_read32(ISPI_SR) & ISPI_SR_RX_NOT_EMPTY) == 0 && spins < 20_000 {
            spins += 1;
        }
        let _ = itcm_read32(ISPI_DR);
    }
}

/// Read a 16-bit register using BEST1700 logical analog addressing `(slave<<12 | page<<10 | reg)`.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_analog_read(addr: u16) -> Option<u16> {
    let slave = ((addr >> 12) & 0xF) as u8;
    let page = (addr >> 10) & 0x3;
    let reg = addr & 0x3FF;
    unsafe {
        if !itcm_lock_acquire(CMU_ISPI_LOCK) {
            return None;
        }
        let rf_locked = if slave == 2 {
            if !itcm_lock_acquire(AON_RF_LOCK) {
                itcm_lock_release(CMU_ISPI_LOCK);
                return None;
            }
            true
        } else {
            false
        };

        if page != 0 {
            itcm_ispi_raw_write(slave, 0, 0xA000 | (page << 4));
        }
        let val = itcm_ispi_raw_read(slave, reg);
        if page != 0 {
            itcm_ispi_raw_write(slave, 0, 0xA000);
        }

        if rf_locked {
            itcm_lock_release(AON_RF_LOCK);
        }
        itcm_lock_release(CMU_ISPI_LOCK);
        Some(val)
    }
}

/// Write a 16-bit register using BEST1700 logical analog addressing `(slave<<12 | page<<10 | reg)`.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_analog_write(addr: u16, val: u16) -> bool {
    let slave = ((addr >> 12) & 0xF) as u8;
    let page = (addr >> 10) & 0x3;
    let reg = addr & 0x3FF;
    unsafe {
        if !itcm_lock_acquire(CMU_ISPI_LOCK) {
            return false;
        }
        let rf_locked = if slave == 2 {
            if !itcm_lock_acquire(AON_RF_LOCK) {
                itcm_lock_release(CMU_ISPI_LOCK);
                return false;
            }
            true
        } else {
            false
        };

        if page != 0 {
            itcm_ispi_raw_write(slave, 0, 0xA000 | (page << 4));
        }
        itcm_ispi_raw_write(slave, reg, val);
        if page != 0 {
            itcm_ispi_raw_write(slave, 0, 0xA000);
        }

        if rf_locked {
            itcm_lock_release(AON_RF_LOCK);
        }
        itcm_lock_release(CMU_ISPI_LOCK);
        true
    }
}

/// Compute a fast FNV-1a 32-bit digest over the first 2 KiB of NOR XIP to verify flash reads.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_nor_digest() -> u32 {
    let mut hash: u32 = 0x811C_9DC5;
    let mut i = 0u32;
    while i < NOR_CHECK_WORDS {
        let word = unsafe { itcm_read32(NOR_CHECK_BASE + i * 4) };
        hash ^= word;
        hash = hash.wrapping_mul(0x0100_0193);
        i += 1;
    }
    hash
}

/// Probe a small uncached PSRAM window (`base_addr`) with alternating address-dependent patterns.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_psram_probe_window(base_addr: u32, seed: u32) -> bool {
    let mut i = 0usize;
    while i < PSRAM_TEST_WORDS {
        let addr = base_addr + (i as u32) * 4;
        let pat = if (i & 1) == 0 {
            addr ^ seed
        } else {
            !(addr ^ seed)
        };
        unsafe { itcm_write32(addr, pat) };
        i += 1;
    }
    unsafe { asm!("dsb sy", options(nostack, preserves_flags)) };

    let mut j = 0usize;
    while j < PSRAM_TEST_WORDS {
        let addr = base_addr + (j as u32) * 4;
        let want = if (j & 1) == 0 {
            addr ^ seed
        } else {
            !(addr ^ seed)
        };
        let got = unsafe { itcm_read32(addr) };
        if got != want {
            return false;
        }
        j += 1;
    }
    true
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_psram_check(seed: u32) -> bool {
    unsafe {
        itcm_psram_probe_window(PSRAM_TEST_LO, seed)
            && itcm_psram_probe_window(PSRAM_TEST_HI, seed ^ 0xA55A_5AA5)
    }
}

#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn itcm_wait_psram_idle() -> bool {
    unsafe {
        for _ in 0..50_000u32 {
            if (itcm_read32(PSRAM_REG_STATUS) & PSRAM_STATUS_IDLE) != 0 {
                return true;
            }
            asm!("nop", options(nostack, preserves_flags));
        }
        false
    }
}

// ============================================================================
// Core ITCM Sequence
// ============================================================================

/// ITCM-resident core analog sequence. Never branches outside `.itcm` (`0x0010_0000`).
#[unsafe(link_section = ".itcm")]
#[inline(never)]
unsafe fn analog_boot_itcm(report: &mut AnalogReport) {
    let trims: [RfTrim; 6] = [
        RfTrim {
            addr: 0x2C16,
            mask: 0x3E00,
            boot2_val: 0x0800,
            stock_val: 0x1000,
        },
        RfTrim {
            addr: 0x2C18,
            mask: 0xF380,
            boot2_val: 0x4000,
            stock_val: 0x8200,
        },
        RfTrim {
            addr: 0x2C2B,
            mask: 0x0FFF,
            boot2_val: 0x0444,
            stock_val: 0x0888,
        },
        RfTrim {
            addr: 0x2C2A,
            mask: 0x01FF,
            boot2_val: 0x0000,
            stock_val: 0x0124,
        },
        RfTrim {
            addr: 0x2C15,
            mask: 0xF000,
            boot2_val: 0x4000,
            stock_val: 0x8000,
        },
        RfTrim {
            addr: 0x2C28,
            mask: 0x0FFF,
            boot2_val: 0x0444,
            stock_val: 0x0888,
        },
    ];

    unsafe {
        itcm_feed_wdt();

        // --------------------------------------------------------------------
        // Step 0: Read-only safety gates (ZERO register writes before all pass)
        // --------------------------------------------------------------------

        // Gate 1: PMU identity (must be PMU chip type 6: 0x18Fx / 0x0650)
        let Some(pmu_id) = itcm_analog_read(REG_PMU_ID) else {
            report.failed_step = 1;
            return;
        };
        let Some(pmu_sub) = itcm_analog_read(REG_PMU_SUB_ID) else {
            report.failed_step = 1;
            return;
        };
        report.pmu_id = pmu_id;
        report.pmu_sub_id = pmu_sub;
        if (pmu_id & PMU_TYPE6_MASK) != PMU_TYPE6_PREFIX || pmu_sub != PMU_TYPE6_SUB_ID {
            report.failed_step = 1;
            return;
        }

        // Gate 2: CMU clock mux (0x4000_0060 must match BOOT2 handoff; Renode reads 0)
        let cmu60 = itcm_read32(CMU_SYS_NOR_CLK);
        report.cmu60 = cmu60;
        if (cmu60 & CMU60_BOOT2_MASK) != CMU60_BOOT2_WANT {
            report.failed_step = 2;
            return;
        }

        // Gate 3: PSRAM controller handoff registers (Renode reads 0)
        if itcm_read32(PSRAM_REG_24) != 0x0A
            || itcm_read32(PSRAM_REG_A4) != 0x7D0
            || itcm_read32(PSRAM_REG_E8) != 0
        {
            report.failed_step = 3;
            return;
        }

        // Gate 4: PSRAM PHY DLL lock status (0x5051 bit 6 must be set, non-zero count)
        let Some(dll_before) = itcm_analog_read(REG_PSRAM_DLL) else {
            report.failed_step = 4;
            return;
        };
        report.dll_before = dll_before;
        report.dll_after = dll_before;
        if (dll_before & DLL_LOCK_BIT) == 0 || (dll_before & DLL_COUNT_MASK) == 0 {
            report.failed_step = 4;
            return;
        }

        // Gate 5: BOOT2 `vana` 1100 mV trimmed level (0x0047 & 0x0075 must agree in 0x75..=0x93)
        let Some(vana_47) = itcm_analog_read(REG_VANA_ACTIVE) else {
            report.failed_step = 5;
            return;
        };
        let Some(vana_75) = itcm_analog_read(REG_VANA_LP) else {
            report.failed_step = 5;
            return;
        };
        report.vana_before = vana_47;
        report.vana_after = vana_47;

        let v_lo = vana_47 & 0xFF;
        let v_hi = (vana_47 >> 8) & 0xFF;
        if v_lo != v_hi
            || (vana_75 & 0xFF) != v_lo
            || !(VANA_BOOT2_MIN..=VANA_BOOT2_MAX).contains(&v_lo)
        {
            report.failed_step = 5;
            return;
        }

        // Gate 6: All 6 RF trims must match BOOT2's expected masked values
        let mut saved_trims = [0xFFFFu16; 6];
        let mut idx = 0usize;
        while idx < 6 {
            let t = trims[idx];
            let Some(cur) = itcm_analog_read(t.addr) else {
                report.failed_step = 6;
                return;
            };
            if (cur & t.mask) != t.boot2_val {
                report.failed_step = 6;
                return;
            }
            saved_trims[idx] = cur;
            idx += 1;
        }

        // Gate 7: Verify NOR checksum baseline and entry PSRAM integrity before any write
        let nor_hash_before = itcm_nor_digest();
        if !itcm_psram_check(0x55AA_33CC) {
            report.failed_step = 7;
            return;
        }

        // --------------------------------------------------------------------
        // Step 1: Wait for PSRAM controller idle
        // --------------------------------------------------------------------
        if !itcm_wait_psram_idle() {
            report.state = AnalogState::UndoneSafe;
            report.failed_step = 10;
            return;
        }

        // --------------------------------------------------------------------
        // Step 2: Apply stock RF trims with readback verification
        // --------------------------------------------------------------------
        let mut written_trims = 0usize;
        let mut step_ok = true;
        let mut fail_code = 0u8;

        while written_trims < 6 {
            let t = trims[written_trims];
            let next_val = (saved_trims[written_trims] & !t.mask) | t.stock_val;
            if !itcm_analog_write(t.addr, next_val) {
                step_ok = false;
                fail_code = 20;
                break;
            }
            let rb = itcm_analog_read(t.addr).unwrap_or(0xFFFF);
            if (rb & t.mask) != t.stock_val {
                step_ok = false;
                fail_code = 21;
                written_trims += 1;
                break;
            }
            written_trims += 1;
        }

        // --------------------------------------------------------------------
        // Step 3: Raise `vana` DC-DC from 1100 mV to 1250 mV (+0x2A), settle 2 ms
        // --------------------------------------------------------------------
        let mut vana_raised = false;
        if step_ok {
            let v_new = v_lo + VANA_STEP_1100_TO_1250;
            let target_47 = (v_new << 8) | v_new;
            let target_75 = (vana_75 & 0xFF00) | v_new;

            if !itcm_analog_write(REG_VANA_ACTIVE, target_47)
                || !itcm_analog_write(REG_VANA_LP, target_75)
            {
                step_ok = false;
                fail_code = 30;
                vana_raised = true;
            } else {
                vana_raised = true;
                itcm_delay_us(2_000);
                itcm_feed_wdt();

                let rb47 = itcm_analog_read(REG_VANA_ACTIVE).unwrap_or(0);
                let rb75 = itcm_analog_read(REG_VANA_LP).unwrap_or(0);
                report.vana_after = rb47;
                if rb47 != target_47 || rb75 != target_75 {
                    step_ok = false;
                    fail_code = 31;
                }
            }
        }

        // --------------------------------------------------------------------
        // Step 4: Verify PSRAM DLL lock, NOR XIP digest, and PSRAM integrity
        // --------------------------------------------------------------------
        if step_ok {
            let dll_after = itcm_analog_read(REG_PSRAM_DLL).unwrap_or(0);
            report.dll_after = dll_after;
            if (dll_after & DLL_LOCK_BIT) == 0 || (dll_after & DLL_COUNT_MASK) == 0 {
                step_ok = false;
                fail_code = 40;
            } else if itcm_nor_digest() != nor_hash_before {
                step_ok = false;
                fail_code = 41;
            } else if !itcm_psram_check(0xA5A5_1234) {
                step_ok = false;
                fail_code = 42;
            }
        }

        if step_ok {
            report.state = AnalogState::StockApplied;
            report.failed_step = 0;
            return;
        }

        // --------------------------------------------------------------------
        // Safe Rollback: Lower `vana` to 1100 mV FIRST, then restore BOOT2 trims
        // --------------------------------------------------------------------
        if vana_raised {
            let _ = itcm_analog_write(REG_VANA_ACTIVE, vana_47);
            let _ = itcm_analog_write(REG_VANA_LP, vana_75);
            itcm_delay_us(2_000);
            itcm_feed_wdt();
        }

        let mut r = written_trims;
        while r > 0 {
            r -= 1;
            let _ = itcm_analog_write(trims[r].addr, saved_trims[r]);
        }
        itcm_delay_us(500);
        itcm_feed_wdt();

        report.vana_after = itcm_analog_read(REG_VANA_ACTIVE).unwrap_or(vana_47);
        report.dll_after = itcm_analog_read(REG_PSRAM_DLL).unwrap_or(dll_before);
        report.state = AnalogState::UndoneSafe;
        report.failed_step = fail_code;
    }
}

// ============================================================================
// Public Entry Point & Telemetry Accessor
// ============================================================================

/// Return the [`AnalogReport`] captured during the most recent [`analog_boot`] call.
pub fn last_analog_report() -> AnalogReport {
    cortex_m::interrupt::free(|cs| LAST_REPORT.borrow(cs).get())
}

/// Run the ITCM-resident BEST1700 analog boot sequence with "not twice" crash protection.
///
/// Updates `BootRecord.analog_state` before and after execution and logs the outcome.
pub fn analog_boot() -> AnalogState {
    // 1. "Not twice" safety latch: if the previous run failed or hung inside analog_boot(), skip.
    let prev_failed = unsafe {
        let prev = mem::BOOT_RECORD_PREV_ADDR as *const BootRecord;
        if read_volatile(&(*prev).magic) == BOOT_RECORD_MAGIC {
            let st = read_volatile(&(*prev).analog_state);
            st == ANALOG_STATE_RUNNING
                || st == AnalogState::UndoneSafe as u32
                || st == AnalogState::SkippedAfterFail as u32
        } else {
            false
        }
    };

    if prev_failed {
        let mut rep = AnalogReport::empty();
        rep.state = AnalogState::SkippedAfterFail;
        cortex_m::interrupt::free(|cs| LAST_REPORT.borrow(cs).set(rep));
        unsafe {
            let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
            write_volatile(&mut (*cur).analog_state, AnalogState::SkippedAfterFail as u32);
        }
        orange_hal::log_println!("[BOOT] analog: skipped (previous run failed or hung)");
        return AnalogState::SkippedAfterFail;
    }

    // 2. Mark running sentinel in persistent BootRecord before entering ITCM.
    unsafe {
        let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        write_volatile(&mut (*cur).analog_state, ANALOG_STATE_RUNNING);
    }

    // 3. Execute ITCM-resident sequence (report pre-initialized in DTCM stack before ITCM entry).
    let mut report = AnalogReport::empty();
    unsafe { analog_boot_itcm(&mut report) };

    // 4. Record final state in persistent BootRecord & static snapshot.
    unsafe {
        let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        write_volatile(&mut (*cur).analog_state, report.state as u32);
    }
    cortex_m::interrupt::free(|cs| LAST_REPORT.borrow(cs).set(report));

    match report.state {
        AnalogState::StockApplied => {
            orange_hal::log_println!(
                "[BOOT] analog: stock applied (vana 0x{:04X}->0x{:04X}, dll 0x{:04X}->0x{:04X})",
                report.vana_before,
                report.vana_after,
                report.dll_before,
                report.dll_after
            );
        }
        AnalogState::SkippedSimulator => {
            orange_hal::log_println!(
                "[BOOT] analog: skipped (simulator/unmatched entry state) | gate={} pmu=0x{:04X} cmu60=0x{:08X} dll=0x{:04X} vana=0x{:04X}",
                report.failed_step,
                report.pmu_id,
                report.cmu60,
                report.dll_before,
                report.vana_before
            );
        }
        AnalogState::UndoneSafe => {
            orange_hal::log_println!(
                "[BOOT] analog: undone safely at step={} (restored vana=0x{:04X}, dll=0x{:04X})",
                report.failed_step,
                report.vana_after,
                report.dll_after
            );
        }
        AnalogState::SkippedAfterFail => {
            orange_hal::log_println!("[BOOT] analog: skipped (previous run failed or hung)");
        }
    }

    report.state
}
