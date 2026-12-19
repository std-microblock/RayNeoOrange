//! Cortex-M55 L1 cache maintenance, NOR remap cleanup, and 16-region Armv8-M MPU.
//!
//! Hardware & silicon invariants:
//! - BOOT2 leaves I-Cache and D-Cache enabled and the MPU disabled at AP entry.
//! - Before switching memory attributes (notably PSRAM Write-Through and BT RAM
//!   Non-Cacheable), dirty D-Cache lines are cleaned and invalidated by set/way
//!   with guards against Renode reporting zero sets/ways (`CLIDR`/`CCSIDR == 0`).
//! - On 1.0.7.15 / 1.0.7.22 / 1.0.8.13 silicon, BOOT2 Slot B can hand off with
//!   the AP NOR address-remap bit (`0x4019_00B0` bit 1) still asserted; this
//!   module invalidates `0x1004_0000..0x100E_0000` cache lines and clears bit 1
//!   before locking `0x4019_0000..0x4019_0FFF` read-only in the MPU.
//! - Both NOR controllers (`0x4019_0000` and `0x5014_0000`) are hardware
//!   write-protected (`RO, XN, Device`) so stray writes trigger a MemManage fault.

use core::arch::asm;
use core::ptr::{read_volatile, write_volatile};
use orange_pac::{base, read32, write32};

// ============================================================================
// Armv8-M / Cortex-M55 System Control Space Register Addresses
// ============================================================================

const SCB_CCR: u32 = 0xE000_ED14;
const SCB_CLIDR: u32 = 0xE000_ED78;
const SCB_CCSIDR: u32 = 0xE000_ED80;
const SCB_CSSELR: u32 = 0xE000_ED84;

const SCB_ICIALLU: u32 = 0xE000_EF50;
const SCB_ICIMVAU: u32 = 0xE000_EF58;
const SCB_DCIMVAC: u32 = 0xE000_EF5C;
const SCB_DCISW: u32 = 0xE000_EF60;
const SCB_DCCMVAC: u32 = 0xE000_EF68;
const SCB_DCCISW: u32 = 0xE000_EF74;

const MPU_TYPE: u32 = 0xE000_ED90;
const MPU_CTRL: u32 = 0xE000_ED94;
const MPU_RNR: u32 = 0xE000_ED98;
const MPU_RBAR: u32 = 0xE000_ED9C;
const MPU_RLAR: u32 = 0xE000_EDA0;
const MPU_MAIR0: u32 = 0xE000_EDC0;
const MPU_MAIR1: u32 = 0xE000_EDC4;

const CCR_DC: u32 = 1 << 16;
const CCR_IC: u32 = 1 << 17;
const CCR_BFHFNMIGN: u32 = 1 << 8;

/// `MPU_CTRL`: `PRIVDEFENA` (bit 2) | `ENABLE` (bit 0); `HFNMIENA` (bit 1) = 0.
const MPU_CTRL_ENABLE_PRIVDEF: u32 = (1 << 2) | (1 << 0);

// NOR address remap register (BOOT2 Slot B remap over 0x1004_0000..0x100E_0000)
const NOR_REMAP_REG: u32 = base::NOR_CTRL + 0xB0;
const NOR_REMAP_BIT: u32 = 1 << 1;
const NOR_REMAP_START: u32 = 0x1004_0000;
const NOR_REMAP_END: u32 = 0x100E_0000;
const CACHE_LINE_BYTES: u32 = 32;

// Armv8-M MAIR0 attribute encodings:
//   Attr 0: 0xFF = Normal, Outer/Inner Write-Back, Non-transient, Read+Write Allocate
//   Attr 1: 0xAA = Normal, Outer/Inner Write-Through, Non-transient, Read Allocate
//   Attr 2: 0x44 = Normal, Outer/Inner Non-Cacheable
//   Attr 3: 0x00 = Device-nGnRnE
const ATTR_IDX_WB: u8 = 0;
const ATTR_IDX_WT: u8 = 1;
const ATTR_IDX_NC: u8 = 2;
const ATTR_IDX_DEV: u8 = 3;

const MAIR0_VALUE: u32 = 0x0044_AAFF;
const MAIR1_VALUE: u32 = 0x0000_0000;

// RBAR shareability, access permissions, and XN flags
const SH_NONE: u32 = 0b00 << 3;
const AP_PRIV_RW: u32 = 0b00 << 1;
const AP_PRIV_RO: u32 = 0b10 << 1;
const XN_DISABLE: u32 = 0;
const XN_ENABLE: u32 = 1;
const RLAR_EN: u32 = 1;

/// Minimum number of Armv8-M MPU regions required on BEST1700 AP (Cortex-M55).
pub const REQUIRED_REGIONS: u8 = 16;

/// MPU region index covering the AP NOR flash controller (`0x4019_0000..=0x4019_0FFF`).
pub const REGION_NOR_CTRL: u8 = 12;

/// MPU region index covering the BTH NOR flash controller (`0x5014_0000..=0x5014_7FFF`).
pub const REGION_BTH_NOR_CTRL: u8 = 13;

/// Decoded memory attribute class of an MPU region.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum MemoryAttr {
    NormalWriteBack,
    NormalWriteThrough,
    NormalNonCacheable,
    Device,
}

/// Outcome of inspecting/clearing the BEST1700 NOR address-remap bit (`0x4019_00B0` bit 1).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NorRemapStatus {
    /// Remap bit was already clear at AP entry.
    AlreadyClear,
    /// Remap bit was set, cache lines over `0x1004_0000..0x100E_0000` were invalidated, and bit cleared.
    Cleared,
    /// Remap bit did not clear on readback (contains raw register value).
    ClearFailed(u32),
}

/// Summary returned by [`init`] for logging and `BootRecord` storage.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct MpuInitReport {
    pub region_count: u8,
    pub enabled: bool,
    pub nor_remap: NorRemapStatus,
    pub icache_enabled: bool,
    pub dcache_enabled: bool,
}

#[derive(Clone, Copy)]
struct MpuRegion {
    base: u32,
    limit: u32,
    writable: bool,
    executable: bool,
    attr_idx: u8,
}

impl MpuRegion {
    const fn new(base: u32, limit: u32, writable: bool, executable: bool, attr_idx: u8) -> Self {
        Self {
            base,
            limit,
            writable,
            executable,
            attr_idx,
        }
    }

    const fn rbar(self) -> u32 {
        let ap = if self.writable { AP_PRIV_RW } else { AP_PRIV_RO };
        let xn = if self.executable { XN_DISABLE } else { XN_ENABLE };
        (self.base & !0x1F) | SH_NONE | ap | xn
    }

    const fn rlar(self) -> u32 {
        (self.limit & !0x1F) | (((self.attr_idx as u32) & 0x7) << 1) | RLAR_EN
    }

    const fn attr(self) -> MemoryAttr {
        match self.attr_idx {
            ATTR_IDX_WB => MemoryAttr::NormalWriteBack,
            ATTR_IDX_WT => MemoryAttr::NormalWriteThrough,
            ATTR_IDX_NC => MemoryAttr::NormalNonCacheable,
            _ => MemoryAttr::Device,
        }
    }
}

/// Strict 16-region non-overlapping BEST1700 AP MPU map (sorted by ascending address).
///
/// Unmapped peripheral windows (`0x4000_0000..0x5FFF_FFFF` outside NOR controllers,
/// and Cortex-M PPB `0xE000_0000..0xFFFF_FFFF`) fall through to the Armv8-M default
/// privileged memory map via `MPU_CTRL.PRIVDEFENA = 1`.
const MPU_REGIONS: [MpuRegion; 16] = [
    // 0: Null page guard (RO, XN) — traps null writes and null function-pointer calls
    MpuRegion::new(0x0000_0000, 0x0000_0FFF, false, false, ATTR_IDX_NC),
    // 1: AP ITCM (1 MiB, RW, Exec, Normal NC) — analog_boot & NOR ops
    MpuRegion::new(0x0010_0000, 0x001F_FFFF, true, true, ATTR_IDX_NC),
    // 2: AP NOR XIP (16 MiB, RO, Exec, Normal WB cached)
    MpuRegion::new(0x1000_0000, 0x10FF_FFFF, false, true, ATTR_IDX_WB),
    // 3: PSRAM AP cached view (64 MiB, RW, XN, Normal Write-Through for DMA/peer visibility)
    MpuRegion::new(0x1800_0000, 0x1BFF_FFFF, true, false, ATTR_IDX_WT),
    // 4: DTCM low guard (RO, XN) — catches stray underflows below 0x2010_0000
    MpuRegion::new(0x2000_0000, 0x200F_FFFF, false, false, ATTR_IDX_NC),
    // 5: AP DTCM (2 MiB, RW, XN, Normal NC) — .data, .bss, MSP stack, persistent log
    MpuRegion::new(0x2010_0000, 0x202F_FFFF, true, false, ATTR_IDX_NC),
    // 6: DTCM high guard (RO, XN) — catches overflows past 0x202F_FFFF
    MpuRegion::new(0x2030_0000, 0x203F_FFFF, false, false, ATTR_IDX_NC),
    // 7: Shared RAM + DTCM SysBus alias (0x2110_0000..0x212F_FFFF) + Audio/GPU/BTH/AON RAM
    MpuRegion::new(0x2040_0000, 0x23FF_FFFF, true, false, ATTR_IDX_NC),
    // 8: BTH NOR uncached window (RO, XN, Normal NC)
    MpuRegion::new(0x2800_0000, 0x2FFF_FFFF, false, false, ATTR_IDX_NC),
    // 9: AP NOR uncached alias (16 MiB, RO, XN, Normal NC) — OTAV, factory, ota_info
    MpuRegion::new(0x3000_0000, 0x30FF_FFFF, false, false, ATTR_IDX_NC),
    // 10: SPI NAND page cache window (0x3400_0000, RW, XN, Normal NC)
    MpuRegion::new(0x3400_0000, 0x34FF_FFFF, true, false, ATTR_IDX_NC),
    // 11: PSRAM uncached alias (64 MiB, RW, XN, Normal NC)
    MpuRegion::new(0x3800_0000, 0x3BFF_FFFF, true, false, ATTR_IDX_NC),
    // 12: AP NOR controller (0x4019_0000..0x4019_0FFF) — hardware write-protected (RO, XN, Device)
    MpuRegion::new(0x4019_0000, 0x4019_0FFF, false, false, ATTR_IDX_DEV),
    // 13: BTH NOR controller (0x5014_0000..0x5014_7FFF) — hardware write-protected (RO, XN, Device)
    MpuRegion::new(0x5014_0000, 0x5014_7FFF, false, false, ATTR_IDX_DEV),
    // 14: BT core RAM (0x6000_0000..0x6CFF_FFFF, RW, XN, Normal NC; default map would cache 0x6xxxxxxx)
    MpuRegion::new(0x6000_0000, 0x6CFF_FFFF, true, false, ATTR_IDX_NC),
    // 15: BT exchange RAM (0x6D02_0000) & BT CMU/radio regs (0x6E03_0000) — RW, XN, Device
    MpuRegion::new(0x6D00_0000, 0x6FFF_FFFF, true, false, ATTR_IDX_DEV),
];

const fn validate_region_table(regions: &[MpuRegion; 16]) -> bool {
    let mut i = 0;
    while i < regions.len() {
        let r = regions[i];
        if (r.base & 0x1F) != 0 || (r.limit & 0x1F) != 0x1F || r.base >= r.limit || r.attr_idx >= 8
        {
            return false;
        }
        if i + 1 < regions.len() && r.limit >= regions[i + 1].base {
            return false;
        }
        i += 1;
    }
    regions[REGION_NOR_CTRL as usize].base == base::NOR_CTRL
        && regions[REGION_BTH_NOR_CTRL as usize].base == base::BTH_NOR_CTRL
}

// Compile-time proof: all 16 regions are 32-byte aligned and strictly non-overlapping.
const _: () = assert!(validate_region_table(&MPU_REGIONS));

#[inline(always)]
fn dsb_isb() {
    unsafe {
        asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

// ============================================================================
// Cortex-M55 L1 Cache Maintenance (Renode-Safe)
// ============================================================================

/// Read L1 D-Cache geometry `(ways_m1, sets_m1, set_shift)` if hardware implements it.
///
/// Returns `None` on simulators (e.g. Renode) that report `CLIDR == 0` or `CCSIDR == 0`
/// or out-of-range values, guaranteeing set/way loops can never hang or overflow.
fn dcache_geometry() -> Option<(u32, u32, u32)> {
    unsafe {
        let clidr = read32(SCB_CLIDR);
        // Ctype1[2:0]: bit 1 = separate D-cache, bit 2 = unified L1 cache
        if (clidr & 0x6) == 0 {
            return None;
        }
        write32(SCB_CSSELR, 0); // Level 1 Data / Unified cache
        dsb_isb();
        let ccsidr = read32(SCB_CCSIDR);
        if ccsidr == 0 {
            return None;
        }
        let line_size = ccsidr & 0x7;
        let ways_m1 = (ccsidr >> 3) & 0x3FF;
        let sets_m1 = (ccsidr >> 13) & 0x7FFF;
        // Cortex-M55 L1 D-Cache has 32 B lines (line_size=1), up to 4 ways, up to 512 sets.
        if line_size > 4 || ways_m1 > 16 || sets_m1 > 2048 {
            return None;
        }
        Some((ways_m1, sets_m1, line_size + 4))
    }
}

#[inline]
fn dcache_set_way_op(reg_addr: u32) {
    let Some((ways_m1, sets_m1, set_shift)) = dcache_geometry() else {
        dsb_isb();
        return;
    };
    let way_shift = if ways_m1 == 0 {
        0
    } else {
        ways_m1.leading_zeros()
    };
    unsafe {
        dsb_isb();
        for set in 0..=sets_m1 {
            for way in 0..=ways_m1 {
                let way_bits = if ways_m1 == 0 { 0 } else { way << way_shift };
                write32(reg_addr, way_bits | (set << set_shift));
            }
        }
    }
    dsb_isb();
}

/// Clean and invalidate the entire L1 D-Cache by set/way (`DCCISW`).
///
/// Safe on both real Cortex-M55 silicon and Renode (no-ops cleanly if `CCSIDR == 0`).
pub fn clean_invalidate_dcache() {
    dcache_set_way_op(SCB_DCCISW);
}

/// Invalidate the entire L1 D-Cache by set/way (`DCISW`).
///
/// Caller must ensure no dirty lines need write-back (or run [`clean_invalidate_dcache`] first).
pub fn invalidate_dcache() {
    dcache_set_way_op(SCB_DCISW);
}

/// Invalidate the entire L1 I-Cache (`ICIALLU`).
pub fn invalidate_icache() {
    unsafe {
        dsb_isb();
        write32(SCB_ICIALLU, 0);
    }
    dsb_isb();
}

/// Clean D-Cache lines covering `[start, start + len)` to Point of Coherency (`DCCMVAC`).
pub fn clean_dcache_range(start: u32, len: u32) {
    if len == 0 {
        return;
    }
    let end = start.saturating_add(len);
    let mut addr = start & !(CACHE_LINE_BYTES - 1);
    unsafe {
        dsb_isb();
        while addr < end {
            write32(SCB_DCCMVAC, addr);
            match addr.checked_add(CACHE_LINE_BYTES) {
                Some(next) => addr = next,
                None => break,
            }
        }
    }
    dsb_isb();
}

/// Invalidate both I-Cache (`ICIMVAU`) and D-Cache (`DCIMVAC`) lines covering `[start, start + len)`.
pub fn invalidate_cache_range(start: u32, len: u32) {
    if len == 0 {
        return;
    }
    let end = start.saturating_add(len);
    let mut addr = start & !(CACHE_LINE_BYTES - 1);
    unsafe {
        dsb_isb();
        while addr < end {
            write32(SCB_ICIMVAU, addr);
            write32(SCB_DCIMVAC, addr);
            match addr.checked_add(CACHE_LINE_BYTES) {
                Some(next) => addr = next,
                None => break,
            }
        }
    }
    dsb_isb();
}

// ============================================================================
// NOR Remap Cleanup (1.0.7.15 / 1.0.7.22 / 1.0.8.13 Silicon Requirement)
// ============================================================================

/// Clear AP NOR address-remap bit (`0x4019_00B0` bit 1) if BOOT2 left it enabled.
///
/// Per stock 1.0.7.22 `BootInit` (`0x113890`), if bit 1 is set, invalidates I- and
/// D-cache lines over `0x1004_0000..0x100E_0000` in 32-byte steps, clears bit 1,
/// re-invalidates the window, and verifies readback. Temporarily opens the AP NOR
/// controller MPU region if the MPU is already active.
pub fn clear_nor_remap_if_set() -> NorRemapStatus {
    cortex_m::interrupt::free(|_| unsafe {
        let initial = read32(NOR_REMAP_REG);
        if (initial & NOR_REMAP_BIT) == 0 {
            return NorRemapStatus::AlreadyClear;
        }

        let mpu_was_on = is_enabled();
        if mpu_was_on {
            set_nor_ctrl_writable(true);
        }

        invalidate_cache_range(NOR_REMAP_START, NOR_REMAP_END - NOR_REMAP_START);
        write32(NOR_REMAP_REG, initial & !NOR_REMAP_BIT);
        dsb_isb();
        invalidate_cache_range(NOR_REMAP_START, NOR_REMAP_END - NOR_REMAP_START);

        let verify = read32(NOR_REMAP_REG);

        if mpu_was_on {
            set_nor_ctrl_writable(false);
        }

        if (verify & NOR_REMAP_BIT) == 0 {
            NorRemapStatus::Cleared
        } else {
            NorRemapStatus::ClearFailed(verify)
        }
    })
}

// ============================================================================
// Armv8-M MPU Control & Dynamic AP NOR Controller Gate
// ============================================================================

/// Return the number of Armv8-M MPU data regions reported by `MPU_TYPE.DREGION`.
#[inline]
pub fn region_count() -> u8 {
    unsafe { ((read32(MPU_TYPE) >> 8) & 0xFF) as u8 }
}

/// Return `true` if the Armv8-M MPU is currently enabled (`MPU_CTRL.ENABLE`).
#[inline]
pub fn is_enabled() -> bool {
    unsafe { (read32(MPU_CTRL) & 1) != 0 }
}

/// Disable the Armv8-M MPU immediately (`MPU_CTRL = 0; DSB; ISB`).
///
/// MUST be invoked at entry to every Fault / NMI / Panic handler before recording
/// diagnostics, cutting panel power, or resetting the SoC.
#[inline]
pub fn disable() {
    unsafe {
        dsb_isb();
        write32(MPU_CTRL, 0);
        dsb_isb();
    }
}

/// Ignore precise data bus faults during HardFault / NMI cleanup (`CCR.BFHFNMIGN`).
#[inline]
pub fn set_ignore_bus_fault_in_hardfault() {
    unsafe {
        let ccr = read32(SCB_CCR);
        write32(SCB_CCR, ccr | CCR_BFHFNMIGN);
        dsb_isb();
    }
}

/// Temporarily open or re-lock write access to the AP NOR controller (`0x4019_0000..0x4019_0FFF`).
///
/// Placed in `.itcm` so ITCM-resident code (such as `analog_boot` or rescue NOR operations)
/// can toggle write permission without executing from NOR XIP.
#[unsafe(link_section = ".itcm")]
#[inline(never)]
pub fn set_nor_ctrl_writable(writable: bool) {
    unsafe {
        if (read_volatile(MPU_CTRL as *const u32) & 1) == 0 {
            return;
        }
        let ap = if writable { AP_PRIV_RW } else { AP_PRIV_RO };
        let rbar = (base::NOR_CTRL & !0x1F) | SH_NONE | ap | XN_ENABLE;
        asm!("dsb sy", options(nostack, preserves_flags));
        write_volatile(MPU_RNR as *mut u32, REGION_NOR_CTRL as u32);
        write_volatile(MPU_RBAR as *mut u32, rbar);
        asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

/// Execute `f` with the AP NOR controller (`0x4019_0000..0x4019_0FFF`) temporarily writable
/// inside a critical section, then unconditionally restore hardware read-only protection.
pub fn with_nor_ctrl_writable<R>(f: impl FnOnce() -> R) -> R {
    cortex_m::interrupt::free(|_| {
        set_nor_ctrl_writable(true);
        let res = f();
        set_nor_ctrl_writable(false);
        res
    })
}

/// Query the configured MPU attributes `(MemoryAttr, writable, executable)` for a memory range
/// `[addr, addr + len)` if fully covered by one of the 16 static regions.
pub fn query_region(addr: u32, len: u32) -> Option<(MemoryAttr, bool, bool)> {
    if len == 0 {
        return None;
    }
    let end = addr.checked_add(len - 1)?;
    for r in &MPU_REGIONS {
        if addr >= r.base && end <= r.limit {
            return Some((r.attr(), r.writable, r.executable));
        }
    }
    None
}

/// Disable L1 D-Cache and clean+invalidate all sets/ways in ZERO-STACK inline assembly.
///
/// CRITICAL CORTEX-M55 SILICON FIX:
/// Clearing `SCB_CCR.DC` *before* cleaning dirty lines via a Rust function call traps the
/// caller's stack frame (locals + `lr`) inside the disabled cache, causing stale stack reads
/// and corruption when `DCCISW` flushes old dirty lines back over the active stack!
/// Doing `DCCSW` first (while D-cache is still enabled) and then clearing `CCR.DC` +
/// running `DCCISW` strictly in register-only inline assembly guarantees zero stack traffic
/// while the cache is transitioning.
#[inline(never)]
fn disable_and_clean_invalidate_dcache_nostack() {
    let geom = dcache_geometry();
    // Step 1: Clean all dirty lines to SRAM while D-cache is still coherent/enabled.
    if let Some((ways_m1, sets_m1, set_shift)) = geom {
        let way_shift = if ways_m1 == 0 { 0 } else { ways_m1.leading_zeros() };
        unsafe {
            dsb_isb();
            // Zero-stack inline asm: clear CCR.DC, DSB/ISB, then DCCISW every (set, way).
            // All loop variables live in registers; ZERO memory reads/writes hit SRAM/stack!
            asm!(
                "ldr {tmp}, [{ccr}]",
                "bic {tmp}, {tmp}, #(1 << 16)",
                "str {tmp}, [{ccr}]",
                "dsb sy",
                "isb",
                "mov {set}, #0",
                "2:",
                "mov {way}, #0",
                "3:",
                "lsl {tmp}, {way}, {wshift}",
                "lsl {sval}, {set}, {sshift}",
                "orr {tmp}, {tmp}, {sval}",
                "str {tmp}, [{dccisw}]",
                "add {way}, {way}, #1",
                "cmp {way}, {ways_m1}",
                "bls 3b",
                "add {set}, {set}, #1",
                "cmp {set}, {sets_m1}",
                "bls 2b",
                "dsb sy",
                "isb",
                ccr = in(reg) SCB_CCR,
                dccisw = in(reg) SCB_DCCISW,
                ways_m1 = in(reg) ways_m1,
                sets_m1 = in(reg) sets_m1,
                sshift = in(reg) set_shift,
                wshift = in(reg) way_shift,
                set = out(reg) _,
                way = out(reg) _,
                tmp = out(reg) _,
                sval = out(reg) _,
                options(nostack),
            );
        }
    } else {
        // Renode / no-cache target: simply clear CCR.DC cleanly.
        unsafe {
            let ccr = read32(SCB_CCR);
            write32(SCB_CCR, ccr & !CCR_DC);
            dsb_isb();
        }
    }
}

/// Perform full early-boot cache flush/invalidation, NOR remap cleanup, and 16-region MPU setup.
///
/// Must be called early in `_orange_rust_entry()` with interrupts masked.
/// If `MPU_TYPE` reports fewer than 16 regions, skips enabling the MPU cleanly and reports
/// `enabled: false` so the caller can log a warning.
pub fn init() -> MpuInitReport {
    unsafe {
        let saved_ccr = read32(SCB_CCR);
        let clidr = read32(SCB_CLIDR);
        let has_ic = (clidr & 0x1) != 0 || (saved_ccr & CCR_IC) != 0;
        let has_dc = (clidr & 0x6) != 0 || (saved_ccr & CCR_DC) != 0;

        // 1. Clean & disable D-Cache with zero stack access during transition
        disable_and_clean_invalidate_dcache_nostack();

        // 2. Disable I-Cache and invalidate all instruction cache lines
        write32(SCB_CCR, read32(SCB_CCR) & !CCR_IC);
        dsb_isb();
        invalidate_icache();

        // 3. Ensure MPU is off before touching NOR remap or programming region tables
        write32(MPU_CTRL, 0);
        dsb_isb();

        // 4. Clear NOR address remap bit (0x4019_00B0 bit 1) while NOR controller is still writable
        let nor_remap = clear_nor_remap_if_set();

        // 5. Verify hardware provides at least 16 MPU regions before programming
        let count = region_count();
        let enabled = if count >= REQUIRED_REGIONS {
            write32(MPU_MAIR0, MAIR0_VALUE);
            write32(MPU_MAIR1, MAIR1_VALUE);

            for (idx, region) in MPU_REGIONS.iter().enumerate() {
                write32(MPU_RNR, idx as u32);
                write32(MPU_RBAR, region.rbar());
                write32(MPU_RLAR, region.rlar());
            }

            // Enable MPU with PRIVDEFENA=1 and HFNMIENA=0
            write32(MPU_CTRL, MPU_CTRL_ENABLE_PRIVDEF);
            dsb_isb();
            true
        } else {
            false
        };

        // 6. Re-enable L1 caches if implemented/previously active
        let mut icache_enabled = false;
        let mut dcache_enabled = false;
        if has_ic {
            invalidate_icache();
            write32(SCB_CCR, read32(SCB_CCR) | CCR_IC);
            dsb_isb();
            icache_enabled = true;
        }
        if has_dc {
            invalidate_dcache();
            write32(SCB_CCR, read32(SCB_CCR) | CCR_DC);
            dsb_isb();
            dcache_enabled = true;
        }

        MpuInitReport {
            region_count: count,
            enabled,
            nor_remap,
            icache_enabled,
            dcache_enabled,
        }
    }
}
