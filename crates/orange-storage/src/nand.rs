//! BEST1700 SPI NAND Flash driver (`0x4019_8000`) + `NAND_CACHE` (`0x3400_0000`).
//!
//! Hardware model verified against `BesFlashController.cs` (`BesNandController`):
//! - Controller MMIO base: `0x4019_8000`
//! - Cache RAM window: `0x3400_0000` (holds 2048 B data + 128 B spare of the loaded page)
//! - Expected JEDEC ID (`0x9F`): `[0xC8, 0x81, 0xC8]` (GigaDevice 128 MiB SPI NAND)
//! - Geometry: 1024 blocks × 64 pages/block × (2048 B data + 128 B spare) = 128 MiB (65,536 pages)
//!
//! Write safety:
//! - Default type is [`NandFlash<ReadOnly>`]; erase/program methods exist ONLY on
//!   [`NandFlash<RescueWritable>`] and refuse `nand_map` (block 0), `nand_ota` (BOOT2 rollback
//!   backup), and `nand_spare`.

use core::marker::PhantomData;
use core::sync::atomic::{AtomicU32, Ordering};

use orange_pac::{base, read8, read32, write8, write32};

use crate::guard::{self, FlashMode, ReadOnly, RescueWritable, StorageError};

// Controller register offsets (from `orange_pac::base::NAND_CTRL` = 0x4019_8000)
const REG_CMD: u32 = 0x00;
const REG_CONFIG: u32 = 0x04;
const REG_TX_FIFO: u32 = 0x08;
const REG_STATUS: u32 = 0x0C;
const REG_RX_FIFO: u32 = 0x10;
const REG_TIMING: u32 = 0x14;
const REG_FIFO_CLR: u32 = 0x18;
const REG_DMACTRL: u32 = 0x1C;
const REG_HIGH_ADDR: u32 = 0x30;
const REG_BUS_CFG: u32 = 0x34;
const REG_ADDR_CFG: u32 = 0x44;

const ADDR_CFG_3BYTE: u32 = 0x00; // 3-byte row address (0x13 PAGE_READ, 0x10 PROG_EXEC, 0xD8 ERASE)
const ADDR_CFG_2BYTE: u32 = 0x04; // 2-byte column address (0x03/0x0B READ_CACHE, 0x02 PROG_LOAD)

const STATUS_BUSY: u32 = 1 << 0;
const STATUS_RX_EMPTY: u32 = 1 << 3;
const STATUS_RX_COUNT_SHIFT: u32 = 4;
const STATUS_RX_COUNT_MASK: u32 = 0x1F;
const STATUS_TX_FREE_SHIFT: u32 = 9;
const STATUS_TX_FREE_MASK: u32 = 0x1F;

const CONFIG_EXT_CMD: u32 = 1 << 0;
const CONFIG_COUNT_SHIFT: u32 = 12;
const CONFIG_COUNT_MASK: u32 = 0x1FFF;

const CMD_EXT_RX_EN: u32 = 1 << 8;
const CMD_EXT_COUNT_SHIFT: u32 = 13;

const FIFO_CLR_RX: u32 = 1 << 0;
const FIFO_CLR_TX: u32 = 1 << 1;

// SPI NAND opcodes (matching `BesNandController.cs` & GigaDevice GD5F1GQ5x)
const OP_WREN: u8 = 0x06;
const OP_RDID: u8 = 0x9F;
const OP_GET_FEATURE: u8 = 0x0F;
const OP_PAGE_READ: u8 = 0x13;
const OP_READ_CACHE_FAST: u8 = 0x0B;
const OP_PROGRAM_LOAD: u8 = 0x02;
const OP_PROGRAM_EXEC: u8 = 0x10;
const OP_BLOCK_ERASE: u8 = 0xD8;
const OP_RESET: u8 = 0xFF;

// SPI NAND feature register addresses
pub const FEATURE_PROTECT: u8 = 0xA0;
pub const FEATURE_CONFIG: u8 = 0xB0;
pub const FEATURE_STATUS: u8 = 0xC0;

const NAND_STATUS_OIP: u8 = 1 << 0;
const NAND_STATUS_E_FAIL: u8 = 1 << 2;
const NAND_STATUS_P_FAIL: u8 = 1 << 3;

const SPIN_TIMEOUT: u32 = 2_000_000;

/// Sentinel indicating the NAND chip's on-die 2 KiB cache contents are unknown/invalid.
const NO_LOADED_PAGE: u32 = u32::MAX;

/// Row address (`0..TOTAL_PAGES`) of the page currently loaded in the SPI NAND chip's
/// internal 2 KiB + 128 B on-die data buffer (`0x13 PAGE_READ`), or [`NO_LOADED_PAGE`].
///
/// Skipping redundant `0x13 PAGE_READ` + `wait_oip_clear()` (~60–100 µs flash array sense)
/// whenever consecutive reads hit the same 2 KiB page accelerates LittleFS metadata scans,
/// CTZ skip-list pointer lookups, and unaligned 2 KiB font streaming reads that straddle
/// physical page boundaries.
static LAST_LOADED_PAGE: AtomicU32 = AtomicU32::new(NO_LOADED_PAGE);

#[inline]
fn invalidate_loaded_page() {
    LAST_LOADED_PAGE.store(NO_LOADED_PAGE, Ordering::Release);
}

/// Main data bytes per SPI NAND page (2 KiB).
pub const PAGE_SIZE: usize = 2048;
/// Out-of-band spare bytes per SPI NAND page (128 B).
pub const SPARE_SIZE: usize = 128;
/// Total raw page size (data + spare = 2176 B).
pub const RAW_PAGE_SIZE: usize = PAGE_SIZE + SPARE_SIZE;
/// Number of pages per erase block (64 pages = 128 KiB).
pub const PAGES_PER_BLOCK: u32 = 64;
/// Total erase blocks in the 128 MiB device.
pub const TOTAL_BLOCKS: u32 = 1024;
/// Total addressable pages (`TOTAL_BLOCKS * PAGES_PER_BLOCK` = 65,536).
pub const TOTAL_PAGES: u32 = TOTAL_BLOCKS * PAGES_PER_BLOCK;
/// Erase block size in main data bytes (128 KiB).
pub const BLOCK_SIZE_BYTES: u32 = PAGES_PER_BLOCK * (PAGE_SIZE as u32);
/// Total usable main-data capacity in bytes (128 MiB).
pub const TOTAL_SIZE_BYTES: u32 = TOTAL_PAGES * (PAGE_SIZE as u32);
/// Expected GigaDevice SPI NAND JEDEC ID on RayNeo iO.
pub const EXPECTED_JEDEC_ID: [u8; 3] = [0xC8, 0x81, 0xC8];
/// Hardware NAND page cache MMIO window (`0x3400_0000`).
pub const NAND_CACHE_BASE: u32 = base::NAND_CACHE;

/// Descriptor for one partition in the 128 MiB SPI NAND flash (page units).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NandPartition {
    pub name: &'static str,
    pub start_page: u32,
    pub page_count: u32,
    pub write_protected: bool,
}

impl NandPartition {
    /// Exclusive end page index.
    #[inline]
    pub const fn end_page(&self) -> u32 {
        self.start_page + self.page_count
    }

    /// Usable main-data partition size in bytes.
    #[inline]
    pub const fn size_bytes(&self) -> u32 {
        self.page_count * (PAGE_SIZE as u32)
    }

    /// Returns `true` if `page` lies inside `[self.start_page, self.end_page())`.
    #[inline]
    pub const fn contains_page(&self, page: u32) -> bool {
        page >= self.start_page && page < self.end_page()
    }
}

/// Complete 7-partition BEST1700 SPI NAND table (128 MiB = 65,536 pages, verified against
/// StrixOS `nand_partition` table and `BesNandController.cs`).
pub const NAND_PARTITIONS: [NandPartition; 7] = [
    NandPartition { name: "nand_map",        start_page: 0x0000, page_count: 0x0040, write_protected: true  },
    NandPartition { name: "nand_font",       start_page: 0x0040, page_count: 0x2800, write_protected: false },
    NandPartition { name: "nand_resource_a", start_page: 0x2840, page_count: 0x1400, write_protected: false },
    NandPartition { name: "nand_ota",        start_page: 0x3C40, page_count: 0x2400, write_protected: true  },
    NandPartition { name: "nand_resource_b", start_page: 0x6040, page_count: 0x1400, write_protected: false },
    NandPartition { name: "nand_data",       start_page: 0x7440, page_count: 0x86C0, write_protected: false },
    NandPartition { name: "nand_spare",      start_page: 0xFB00, page_count: 0x0500, write_protected: true  },
];

/// Type-state guarded driver for the BEST1700 SPI NAND controller (`0x4019_8000`).
///
/// Defaults to [`ReadOnly`], making NAND erases and writes impossible unless explicitly
/// unlocked via [`RescueWritable`].
pub struct NandFlash<Mode: FlashMode = ReadOnly> {
    _mode: PhantomData<Mode>,
}

impl Default for NandFlash<ReadOnly> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl NandFlash<ReadOnly> {
    /// Create a read-only SPI NAND driver handle (safe for all normal and Trial boots).
    #[inline]
    pub const fn new() -> Self {
        Self { _mode: PhantomData }
    }

    /// Upgrade this handle to [`RescueWritable`] mode using an explicit capability token.
    #[inline]
    pub const fn into_rescue(self, _token: RescueWritable) -> NandFlash<RescueWritable> {
        NandFlash { _mode: PhantomData }
    }
}

impl NandFlash<RescueWritable> {
    /// Construct a rescue-writable SPI NAND handle directly from a [`RescueWritable`] token.
    #[inline]
    pub const fn new_rescue(_token: RescueWritable) -> Self {
        Self { _mode: PhantomData }
    }

    /// Relinquish write privileges and downgrade back to [`ReadOnly`].
    #[inline]
    pub const fn into_read_only(self) -> NandFlash<ReadOnly> {
        NandFlash { _mode: PhantomData }
    }
}

// ============================================================================
// Low-level Controller Helpers
// ============================================================================

#[inline]
fn wait_ctrl_idle() -> Result<(), StorageError> {
    let mut spins = 0u32;
    while unsafe { (read32(base::NAND_CTRL + REG_STATUS) & STATUS_BUSY) != 0 } {
        spins += 1;
        if spins >= SPIN_TIMEOUT {
            return Err(StorageError::Timeout);
        }
    }
    Ok(())
}

#[inline]
fn read_rx_byte() -> Result<u8, StorageError> {
    let mut spins = 0u32;
    while unsafe { (read32(base::NAND_CTRL + REG_STATUS) & STATUS_RX_EMPTY) != 0 } {
        spins += 1;
        if spins >= SPIN_TIMEOUT {
            return Err(StorageError::Timeout);
        }
    }
    Ok(unsafe { read8(base::NAND_CTRL + REG_RX_FIFO) })
}

#[inline]
fn write_tx_byte(byte: u8) -> Result<(), StorageError> {
    let mut spins = 0u32;
    while unsafe {
        ((read32(base::NAND_CTRL + REG_STATUS) >> STATUS_TX_FREE_SHIFT) & STATUS_TX_FREE_MASK) == 0
    } {
        spins += 1;
        if spins >= SPIN_TIMEOUT {
            return Err(StorageError::Timeout);
        }
    }
    unsafe { write8(base::NAND_CTRL + REG_TX_FIFO, byte) };
    Ok(())
}

fn get_feature_inner(feature_addr: u8) -> Result<u8, StorageError> {
    wait_ctrl_idle()?;
    let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
    unsafe {
        write32(base::NAND_CTRL + REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
    }
    wait_ctrl_idle()?;
    write_tx_byte(feature_addr)?;
    unsafe {
        let ext_cfg = (cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT))
            | (1u32 << CONFIG_COUNT_SHIFT)
            | CONFIG_EXT_CMD;
        write32(base::NAND_CTRL + REG_CONFIG, ext_cfg);
        write32(
            base::NAND_CTRL + REG_CMD,
            (OP_GET_FEATURE as u32) | CMD_EXT_RX_EN | (1u32 << CMD_EXT_COUNT_SHIFT),
        );
    }
    let byte = read_rx_byte();
    let idle = wait_ctrl_idle();
    unsafe {
        write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
    }
    match (byte, idle) {
        (Ok(b), Ok(())) => Ok(b),
        (Err(e), _) => Err(e),
        (Ok(_), Err(e)) => Err(e),
    }
}

fn wait_oip_clear() -> Result<u8, StorageError> {
    let mut polls = 0u32;
    while polls < SPIN_TIMEOUT {
        let st = get_feature_inner(FEATURE_STATUS)?;
        if (st & NAND_STATUS_OIP) == 0 {
            return Ok(st);
        }
        polls += 1;
    }
    Err(StorageError::Timeout)
}

#[inline(always)]
fn ensure_page_loaded_with<F>(page_idx: u32, load_hw: F) -> Result<(), StorageError>
where
    F: FnOnce(u32) -> Result<(), StorageError>,
{
    if LAST_LOADED_PAGE.load(Ordering::Acquire) == page_idx {
        return Ok(());
    }
    // Invalidate before starting 0x13 so any timeout/error leaves cache state cleanly unknown.
    invalidate_loaded_page();
    load_hw(page_idx)?;
    LAST_LOADED_PAGE.store(page_idx, Ordering::Release);
    Ok(())
}

fn load_page_to_cache_hw(page_idx: u32) -> Result<(), StorageError> {
    wait_ctrl_idle()?;
    let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
    unsafe {
        write32(base::NAND_CTRL + REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
    }
    wait_ctrl_idle()?;
    unsafe {
        // GD5F1GQ5x 0x13 PAGE_READ takes a 24-bit (3-byte) row address (`REG_ADDR_CFG = 0x00`).
        write32(base::NAND_CTRL + REG_ADDR_CFG, ADDR_CFG_3BYTE);
        write32(base::NAND_CTRL + REG_HIGH_ADDR, 0);
        write32(
            base::NAND_CTRL + REG_CONFIG,
            cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT) & !CONFIG_EXT_CMD,
        );
        write32(
            base::NAND_CTRL + REG_CMD,
            (OP_PAGE_READ as u32) | ((page_idx & 0xFFFF) << 8),
        );
    }
    wait_ctrl_idle()?;
    let _ = wait_oip_clear()?;
    Ok(())
}

fn load_page_to_cache_inner(page_idx: u32) -> Result<(), StorageError> {
    ensure_page_loaded_with(page_idx, load_page_to_cache_hw)
}

/// Drain `out.len()` bytes from the SPI NAND RX FIFO using `REG_STATUS` bits `[8:4]`
/// (`STATUS_RX_COUNT`, `0..=31`) to pop available bytes in tight bursts without re-reading
/// `REG_STATUS` on every single byte.
///
/// Compatible with both real BEST1700 `norflaship_v2` silicon and Renode
/// `BesFlashController.cs` (`0x3e02 | (rx.Count == 0 ? 8 : 0) | (min(rx.Count, 31) << 4)`).
#[inline(always)]
fn drain_rx_fifo_with<S, R>(
    out: &mut [u8],
    spin_limit: u32,
    mut read_status: S,
    mut read_rx: R,
) -> Result<(), StorageError>
where
    S: FnMut() -> u32,
    R: FnMut() -> u8,
{
    let mut idx = 0usize;
    let len = out.len();
    while idx < len {
        let mut spins = 0u32;
        let avail = loop {
            let st = read_status();
            if (st & STATUS_RX_EMPTY) == 0 {
                let cnt = ((st >> STATUS_RX_COUNT_SHIFT) & STATUS_RX_COUNT_MASK) as usize;
                // Defensive fallback: if RX_EMPTY is clear yet RX_COUNT reads 0, drain 1 byte.
                break cnt.max(1);
            }
            spins += 1;
            if spins >= spin_limit {
                return Err(StorageError::Timeout);
            }
        };
        let chunk = avail.min(len - idx);
        for slot in &mut out[idx..idx + chunk] {
            *slot = read_rx();
        }
        idx += chunk;
    }
    Ok(())
}

fn read_from_cache_xfer(col: u16, count: u32, out: &mut [u8]) -> Result<(), StorageError> {
    wait_ctrl_idle()?;
    let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
    unsafe {
        write32(base::NAND_CTRL + REG_FIFO_CLR, FIFO_CLR_RX);
    }
    wait_ctrl_idle()?;
    unsafe {
        // GD5F1GQ5x 0x0B FAST READ FROM CACHE takes a 16-bit (2-byte) column address + 8 dummy clocks.
        write32(base::NAND_CTRL + REG_ADDR_CFG, ADDR_CFG_2BYTE);
        write32(base::NAND_CTRL + REG_HIGH_ADDR, 0);
        let read_cfg = (cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT) & !CONFIG_EXT_CMD)
            | (count << CONFIG_COUNT_SHIFT);
        write32(base::NAND_CTRL + REG_CONFIG, read_cfg);
        write32(
            base::NAND_CTRL + REG_CMD,
            (OP_READ_CACHE_FAST as u32) | (((col as u32) & 0x0FFF) << 8),
        );
    }
    let res = drain_rx_fifo_with(
        out,
        SPIN_TIMEOUT,
        || unsafe { read32(base::NAND_CTRL + REG_STATUS) },
        || unsafe { read8(base::NAND_CTRL + REG_RX_FIFO) },
    );
    let idle = wait_ctrl_idle();
    unsafe {
        write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
    }
    res.and(idle)
}

fn read_from_cache_inner(col: u16, out: &mut [u8]) -> Result<(), StorageError> {
    let count = u32::try_from(out.len()).map_err(|_| StorageError::OutOfBounds)?;
    if count > CONFIG_COUNT_MASK {
        return Err(StorageError::OutOfBounds);
    }
    let res = read_from_cache_xfer(col, count, out);
    if res.is_err() {
        invalidate_loaded_page();
    }
    res
}

// ============================================================================
// Read & Probe Operations (Available in ALL Modes: ReadOnly & RescueWritable)
// ============================================================================

impl<M: FlashMode> NandFlash<M> {
    /// Returns the static 7-entry BEST1700 SPI NAND partition table.
    #[inline]
    pub const fn partition_table() -> &'static [NandPartition; 7] {
        &NAND_PARTITIONS
    }

    /// Look up the NAND partition containing `page_idx`.
    pub const fn find_partition(page_idx: u32) -> Option<&'static NandPartition> {
        let mut i = 0;
        while i < NAND_PARTITIONS.len() {
            if NAND_PARTITIONS[i].contains_page(page_idx) {
                return Some(&NAND_PARTITIONS[i]);
            }
            i += 1;
        }
        None
    }

    /// Look up a NAND partition by name (e.g. `"nand_font"`, `"nand_ota"`, `"nand_data"`).
    pub fn partition_by_name(name: &str) -> Option<&'static NandPartition> {
        NAND_PARTITIONS.iter().find(|p| p.name == name)
    }

    /// Initialize BEST1700 FLASH2 hardware clocks/pads, configure the SPI NAND controller
    /// registers (`0x4019_8000`), reset the NAND chip (`0xFF`), and probe its 3-byte JEDEC ID.
    ///
    /// Safe on both real BEST1700 silicon and Renode (`BesNandController`). Never hangs on
    /// timeout; returns `Err(StorageError::Timeout)` if the controller or chip fails to respond.
    pub fn init_controller(&self) -> Result<[u8; 3], StorageError> {
        invalidate_loaded_page();
        #[cfg(target_arch = "arm")]
        orange_hal::silicon::enable_nand_hardware();

        critical_section::with(|_| unsafe {
            invalidate_loaded_page();
            // +0x1C (DMACTRL): select NAND mode (bit 0), clear DMA bits [2:1], RX thr=4, TX thr=8
            let dma = read32(base::NAND_CTRL + REG_DMACTRL);
            write32(
                base::NAND_CTRL + REG_DMACTRL,
                (dma & !0x3FFF) | 0x0001 | (4 << 4) | (8 << 9),
            );
            // +0x34: clear bits [21:18]
            let bus_cfg = read32(base::NAND_CTRL + REG_BUS_CFG);
            write32(base::NAND_CTRL + REG_BUS_CFG, bus_cfg & !(0xF << 18));
            // +0x14 (TIMING): divider [23:16]=8, samdly [15:12]=4, clear quad/dual bits [5:4]
            let timing = read32(base::NAND_CTRL + REG_TIMING);
            write32(
                base::NAND_CTRL + REG_TIMING,
                (timing & !((0xFF << 16) | (0xF << 12) | (0x3 << 4)))
                    | (8 << 16)
                    | (4 << 12),
            );
            // +0x18: clear RX & TX FIFOs
            write32(base::NAND_CTRL + REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
        });

        // Send SPI NAND Reset (0xFF, EXT_CMD TX_LEN=0), wait idle, settle 500 us, clear EXT_CMD
        let saved_cfg = critical_section::with(|_| -> Result<u32, StorageError> {
            invalidate_loaded_page();
            wait_ctrl_idle()?;
            let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
            unsafe {
                let ext_cfg = (cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT)) | CONFIG_EXT_CMD;
                write32(base::NAND_CTRL + REG_CONFIG, ext_cfg);
                write32(base::NAND_CTRL + REG_CMD, OP_RESET as u32);
            }
            wait_ctrl_idle()?;
            Ok(cfg)
        })?;

        #[cfg(target_arch = "arm")]
        orange_hal::time::delay_us(500);

        critical_section::with(|_| unsafe {
            write32(base::NAND_CTRL + REG_CONFIG, saved_cfg & !CONFIG_EXT_CMD);
            // +0x44 = 0x04 (2-byte column address mode)
            write32(base::NAND_CTRL + REG_ADDR_CFG, 0x04);
        });

        self.probe_jedec_id_checked()
    }

    /// Probe the 3-byte SPI NAND JEDEC ID (`cmd 0x9F` + 1 dummy byte `0x00`) via `0x4019_8000`,
    /// returning `Err(StorageError::Timeout)` if the controller fails to respond.
    ///
    /// Expected result on RayNeo iO: `[0xC8, 0x81, 0xC8]`.
    pub fn probe_jedec_id_checked(&self) -> Result<[u8; 3], StorageError> {
        let out = critical_section::with(|_| {
            wait_ctrl_idle()?;
            let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
            unsafe {
                write32(base::NAND_CTRL + REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
            }
            // GigaDevice SPI NAND 0x9F RDID requires 1 dummy address byte (0x00) before the 3 ID bytes.
            write_tx_byte(0x00)?;
            unsafe {
                // EXT_CMD (bit 0 = 1): REG_CONFIG[24:12] is TX_LEN = 1 (the 0x00 dummy byte).
                let ext_cfg = (cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT))
                    | (1u32 << CONFIG_COUNT_SHIFT)
                    | CONFIG_EXT_CMD;
                write32(base::NAND_CTRL + REG_CONFIG, ext_cfg);
                write32(
                    base::NAND_CTRL + REG_CMD,
                    (OP_RDID as u32) | CMD_EXT_RX_EN | (3u32 << CMD_EXT_COUNT_SHIFT),
                );
            }
            let mut id = [0u8; 3];
            let mut res = Ok(());
            for slot in &mut id {
                match read_rx_byte() {
                    Ok(b) => *slot = b,
                    Err(e) => {
                        res = Err(e);
                        break;
                    }
                }
            }
            let idle = wait_ctrl_idle();
            unsafe {
                write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
            }
            res.and(idle).map(|()| id)
        });
        if out.is_err() {
            invalidate_loaded_page();
        }
        out
    }

    /// Probe the 3-byte SPI NAND JEDEC ID (`cmd 0x9F`) via `0x4019_8000`.
    ///
    /// Expected result on RayNeo iO: `[0xC8, 0x81, 0xC8]`. Returns `[0, 0, 0]` on timeout.
    pub fn probe_jedec_id(&self) -> [u8; 3] {
        self.probe_jedec_id_checked().unwrap_or([0u8; 3])
    }

    /// Read one SPI NAND feature register (`0x0F`, e.g. `FEATURE_STATUS = 0xC0`).
    pub fn get_feature(&self, feature_addr: u8) -> Result<u8, StorageError> {
        let res = critical_section::with(|_| get_feature_inner(feature_addr));
        if res.is_err() {
            invalidate_loaded_page();
        }
        res
    }

    /// Invalidate the tracked on-die 2 KiB NAND page cache row (`LAST_LOADED_PAGE`), forcing
    /// the next read to issue a fresh `0x13` (Page Read to Cache).
    #[inline]
    pub fn invalidate_page_cache(&self) {
        invalidate_loaded_page();
    }

    /// Return the page row currently tracked as resident in the SPI NAND on-die 2 KiB cache,
    /// or `None` if invalidated or not yet loaded.
    #[inline]
    pub fn cached_page(&self) -> Option<u32> {
        let p = LAST_LOADED_PAGE.load(Ordering::Acquire);
        if p < TOTAL_PAGES { Some(p) } else { None }
    }

    /// Read one full 2048-byte main data page (`page_idx` in `0..65536`) using
    /// `0x13` (Page Read to Cache, skipped when `page_idx` is already cached on-die)
    /// followed by `0x0B` (Fast Read From Cache).
    pub fn read_page(&self, page_idx: u32, out: &mut [u8; PAGE_SIZE]) -> Result<(), StorageError> {
        if page_idx >= TOTAL_PAGES {
            return Err(StorageError::OutOfBounds);
        }
        critical_section::with(|_| {
            load_page_to_cache_inner(page_idx)?;
            read_from_cache_inner(0, out)
        })
    }

    /// Read a contiguous slice of bytes (`col..col + out.len()`) from `page_idx` (`0..65536`)
    /// using `0x13` (Page Read to Cache, skipped when `page_idx` is already cached on-die)
    /// followed by `0x0B` (Fast Read From Cache) at column `col`.
    ///
    /// Avoids redundant ~60–100 µs flash-array sense on consecutive same-page slices, avoids
    /// clocking unused trailing bytes out of the SPI NAND RX FIFO during small metadata or CTZ
    /// skip-pointer reads, and avoids an intermediate 2 KiB stack copy when reading directly
    /// into caller buffers (e.g. PSRAM font streaming).
    pub fn read_page_slice(
        &self,
        page_idx: u32,
        col: u16,
        out: &mut [u8],
    ) -> Result<(), StorageError> {
        if page_idx >= TOTAL_PAGES {
            return Err(StorageError::OutOfBounds);
        }
        if out.is_empty() {
            return Ok(());
        }
        let end = (col as usize)
            .checked_add(out.len())
            .ok_or(StorageError::OutOfBounds)?;
        if end > RAW_PAGE_SIZE {
            return Err(StorageError::OutOfBounds);
        }
        critical_section::with(|_| {
            load_page_to_cache_inner(page_idx)?;
            read_from_cache_inner(col, out)
        })
    }

    /// Read the 128-byte spare (OOB) region of `page_idx` using `0x13` (skipped when already
    /// cached on-die) + `0x0B` at column 2048.
    pub fn read_spare(
        &self,
        page_idx: u32,
        out: &mut [u8; SPARE_SIZE],
    ) -> Result<(), StorageError> {
        if page_idx >= TOTAL_PAGES {
            return Err(StorageError::OutOfBounds);
        }
        critical_section::with(|_| {
            load_page_to_cache_inner(page_idx)?;
            read_from_cache_inner(PAGE_SIZE as u16, out)
        })
    }
}

// ============================================================================
// Rescue-Only Write Operations (ONLY on NandFlash<RescueWritable>)
// ============================================================================

impl NandFlash<RescueWritable> {
    /// Erase one 64-page (128 KiB) NAND block (`block_idx` in `0..1024`) via `0x06` + `0xD8`.
    ///
    /// Unconditionally refuses protected NAND partitions (`nand_map`, `nand_ota`, `nand_spare`).
    pub fn erase_block(&mut self, block_idx: u32) -> Result<(), StorageError> {
        if block_idx >= TOTAL_BLOCKS {
            return Err(StorageError::OutOfBounds);
        }
        let first_page = block_idx * PAGES_PER_BLOCK;
        guard::check_nand_write_pages(first_page, PAGES_PER_BLOCK)?;

        #[cfg(target_arch = "arm")]
        orange_boot::watchdog_feed();
        let res = critical_section::with(|_| {
            invalidate_loaded_page();
            wait_ctrl_idle()?;
            let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
            unsafe {
                write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
                write32(base::NAND_CTRL + REG_CMD, OP_WREN as u32);
            }
            wait_ctrl_idle()?;
            unsafe {
                write32(base::NAND_CTRL + REG_ADDR_CFG, ADDR_CFG_3BYTE);
                write32(base::NAND_CTRL + REG_HIGH_ADDR, 0);
                write32(
                    base::NAND_CTRL + REG_CMD,
                    (OP_BLOCK_ERASE as u32) | ((first_page & 0xFFFF) << 8),
                );
            }
            wait_ctrl_idle()?;
            let status = wait_oip_clear()?;
            unsafe {
                write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
            }
            if (status & NAND_STATUS_E_FAIL) != 0 {
                return Err(StorageError::DeviceFault);
            }
            Ok(())
        });
        #[cfg(target_arch = "arm")]
        orange_boot::watchdog_feed();
        res
    }

    /// Program one 2048-byte main data page (`page_idx` in `0..65536`) via `0x02` (Program Load),
    /// `0x06` (WREN), and `0x10` (Program Execute).
    ///
    /// Unconditionally refuses protected NAND partitions (`nand_map`, `nand_ota`, `nand_spare`).
    pub fn program_page(
        &mut self,
        page_idx: u32,
        data: &[u8; PAGE_SIZE],
    ) -> Result<(), StorageError> {
        guard::check_nand_write_pages(page_idx, 1)?;

        #[cfg(target_arch = "arm")]
        orange_boot::watchdog_feed();
        let res = critical_section::with(|_| {
            invalidate_loaded_page();
            wait_ctrl_idle()?;
            let cfg = unsafe { read32(base::NAND_CTRL + REG_CONFIG) };
            unsafe {
                write32(base::NAND_CTRL + REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
            }
            wait_ctrl_idle()?;
            unsafe {
                write32(base::NAND_CTRL + REG_ADDR_CFG, ADDR_CFG_2BYTE);
                write32(base::NAND_CTRL + REG_HIGH_ADDR, 0);
                let load_cfg = (cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT) & !CONFIG_EXT_CMD)
                    | ((PAGE_SIZE as u32) << CONFIG_COUNT_SHIFT);
                write32(base::NAND_CTRL + REG_CONFIG, load_cfg);
                write32(base::NAND_CTRL + REG_CMD, OP_PROGRAM_LOAD as u32);
            }
            for &b in data.iter() {
                if let Err(e) = write_tx_byte(b) {
                    unsafe {
                        write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
                    }
                    return Err(e);
                }
            }
            wait_ctrl_idle()?;
            unsafe {
                write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
                write32(base::NAND_CTRL + REG_CMD, OP_WREN as u32);
            }
            wait_ctrl_idle()?;
            unsafe {
                write32(base::NAND_CTRL + REG_ADDR_CFG, ADDR_CFG_3BYTE);
                write32(base::NAND_CTRL + REG_HIGH_ADDR, 0);
                write32(
                    base::NAND_CTRL + REG_CMD,
                    (OP_PROGRAM_EXEC as u32) | ((page_idx & 0xFFFF) << 8),
                );
            }
            wait_ctrl_idle()?;
            let status = wait_oip_clear()?;
            unsafe {
                write32(base::NAND_CTRL + REG_CONFIG, cfg & !CONFIG_EXT_CMD);
            }
            if (status & NAND_STATUS_P_FAIL) != 0 {
                return Err(StorageError::DeviceFault);
            }
            Ok(())
        });
        #[cfg(target_arch = "arm")]
        orange_boot::watchdog_feed();
        res
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::Cell;
    use std::sync::Mutex;

    static CACHE_TEST_LOCK: Mutex<()> = Mutex::new(());

    #[test]
    fn rx_fifo_burst_drain_matches_bes_controller_status() {
        // Exact Renode `BesFlashController.cs` REG_STATUS formula:
        // `0x3e02 | (rx.Count == 0 ? 8 : 0) | (min(rx.Count, 31) << 4)`
        let expected: Vec<u8> = (0..PAGE_SIZE)
            .map(|i| ((i * 73 + (i >> 4) * 19) & 0xFF) as u8)
            .collect();
        let cursor = Cell::new(0usize);
        let status_reads = Cell::new(0usize);
        let mut out = [0u8; PAGE_SIZE];

        drain_rx_fifo_with(
            &mut out,
            SPIN_TIMEOUT,
            || {
                status_reads.set(status_reads.get() + 1);
                let rem = expected.len() - cursor.get();
                let empty_bit = if rem == 0 { STATUS_RX_EMPTY } else { 0 };
                let count_bits = (rem.min(31) as u32) << STATUS_RX_COUNT_SHIFT;
                0x3E02 | empty_bit | count_bits
            },
            || {
                let c = cursor.get();
                cursor.set(c + 1);
                expected[c]
            },
        )
        .expect("burst drain 2 KiB page");

        assert_eq!(&out[..], &expected[..]);
        assert_eq!(cursor.get(), PAGE_SIZE);
        // 2048 bytes drained in 31-byte bursts -> ceil(2048 / 31) = 67 REG_STATUS reads (30x fewer!).
        assert_eq!(status_reads.get(), PAGE_SIZE.div_ceil(31));
    }

    #[test]
    fn rx_fifo_burst_drain_handles_silicon_trickle_fallback_and_timeout() {
        // 1. Simulate real-silicon SPI arrival: empty spins interleaved with 1, 4, 8, 16-byte bursts.
        let expected: Vec<u8> = (0..64u8).map(|i| i.wrapping_mul(11).wrapping_add(3)).collect();
        let schedule: &[usize] = &[0, 0, 1, 0, 4, 8, 0, 0, 0, 16, 3, 0, 16, 16];
        let sched_idx = Cell::new(0usize);
        let fifo_avail = Cell::new(0usize);
        let cursor = Cell::new(0usize);
        let mut out = [0u8; 64];

        drain_rx_fifo_with(
            &mut out,
            100,
            || {
                if fifo_avail.get() == 0 && sched_idx.get() < schedule.len() {
                    let s = sched_idx.get();
                    fifo_avail.set(schedule[s]);
                    sched_idx.set(s + 1);
                }
                let avail = fifo_avail.get();
                if avail == 0 {
                    0x3E02 | STATUS_RX_EMPTY
                } else {
                    0x3E02 | ((avail.min(31) as u32) << STATUS_RX_COUNT_SHIFT)
                }
            },
            || {
                let avail = fifo_avail.get();
                assert!(avail > 0, "RX FIFO underflow!");
                fifo_avail.set(avail - 1);
                let c = cursor.get();
                cursor.set(c + 1);
                expected[c]
            },
        )
        .expect("incremental silicon drain");
        assert_eq!(&out[..], &expected[..]);
        assert_eq!(fifo_avail.get(), 0);

        // 2. Defensive fallback: RX_EMPTY == 0 while RX_COUNT == 0 drains 1 byte safely.
        let mut single = [0u8; 3];
        let mut idx = 0u8;
        drain_rx_fifo_with(
            &mut single,
            10,
            || 0x3E02, // RX_EMPTY=0, RX_COUNT=0
            || {
                idx += 1;
                0xA0 + idx
            },
        )
        .expect("fallback 1-byte drain");
        assert_eq!(single, [0xA1, 0xA2, 0xA3]);

        // 3. Timeout when RX_EMPTY remains stuck high.
        let mut stuck = [0u8; 4];
        let mut polls = 0u32;
        let err = drain_rx_fifo_with(
            &mut stuck,
            16,
            || {
                polls += 1;
                0x3E02 | STATUS_RX_EMPTY
            },
            || panic!("must not read RX_FIFO when RX_EMPTY is set"),
        )
        .unwrap_err();
        assert_eq!(err, StorageError::Timeout);
        assert_eq!(polls, 16);
    }

    #[test]
    fn last_loaded_page_cache_skips_same_page_and_invalidates_on_error() {
        let _guard = CACHE_TEST_LOCK.lock().unwrap();
        let nand = NandFlash::new();
        nand.invalidate_page_cache();
        assert_eq!(nand.cached_page(), None);

        let mut hw_loads: Vec<u32> = Vec::new();

        // First access to page 128 -> miss, loads page 128.
        ensure_page_loaded_with(128, |p| {
            hw_loads.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(hw_loads, vec![128]);
        assert_eq!(nand.cached_page(), Some(128));

        // Consecutive reads of slices within page 128 -> cache hit, ZERO extra 0x13 loads!
        for _ in 0..8 {
            ensure_page_loaded_with(128, |p| {
                hw_loads.push(p);
                Ok(())
            })
            .unwrap();
        }
        assert_eq!(hw_loads, vec![128]);

        // Switch to page 129 -> miss, loads page 129.
        ensure_page_loaded_with(129, |p| {
            hw_loads.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(hw_loads, vec![128, 129]);
        assert_eq!(nand.cached_page(), Some(129));

        // Failed 0x13 load of page 130 -> must invalidate cache so page 129 is NOT treated as hot!
        let err = ensure_page_loaded_with(130, |p| {
            hw_loads.push(p);
            Err(StorageError::Timeout)
        })
        .unwrap_err();
        assert_eq!(err, StorageError::Timeout);
        assert_eq!(nand.cached_page(), None);

        // Next read of page 129 must reload from flash array.
        ensure_page_loaded_with(129, |p| {
            hw_loads.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(hw_loads, vec![128, 129, 130, 129]);
        assert_eq!(nand.cached_page(), Some(129));

        // Explicit invalidation (reset / program / erase path) forces reload.
        nand.invalidate_page_cache();
        assert_eq!(nand.cached_page(), None);
        ensure_page_loaded_with(129, |p| {
            hw_loads.push(p);
            Ok(())
        })
        .unwrap();
        assert_eq!(hw_loads, vec![128, 129, 130, 129, 129]);

        nand.invalidate_page_cache();
    }
}
