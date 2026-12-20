//! BEST1700 AP SPI NOR Flash driver (`0x4019_0000`) & 16 MiB uncached window (`0x3000_0000`).
//!
//! Hardware model verified against `BesFlashController.cs` (`BesNorController`) and `tiny_ap.c`:
//! - Controller MMIO base: `0x4019_0000`
//! - Uncached linear view: `0x3000_0000 .. 0x3100_0000` (16 MiB = two interleaved 8 MiB dies)
//! - Expected JEDEC ID (`0x9F`): `[0xC8, 0x60, 0x17]` (Renode) or `[0xC8, 0x63, 0x17]` (silicon)
//! - Dual-chip interleaved flag: register `+0x204` bit 19 (`1 << 19`)
//!   - Single-chip: 4 KiB sector (`0x20`), 256 B page (`0x02`), 1 byte/reply byte on `0x9F`/`0x05`
//!   - Dual-chip: 8 KiB sector (`0x20`), 512 B page (`0x02`), nibble-interleaved 2 bytes/reply byte
//!
//! Write safety:
//! - Default type is [`NorFlash<ReadOnly>`]; erase/program methods exist ONLY on
//!   [`NorFlash<RescueWritable>`] and still unconditionally refuse `BL`, `ota_b`, `ota`, and `factory`.
//! - Low-level NOR controller command primitives are placed in `.data.nor_ram` (DTCM RAM)
//!   and invoked inside a critical section so XIP fetches from NOR cannot collide on real hardware.

use core::marker::PhantomData;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{Ordering, compiler_fence};

use orange_pac::{base, mem};

use crate::guard::{self, FlashMode, ReadOnly, RescueWritable, StorageError};

// Controller register offsets (from `orange_pac::base::NOR_CTRL` = 0x4019_0000)
const REG_CMD: u32 = 0x00;
const REG_CONFIG: u32 = 0x04;
const REG_TX_FIFO: u32 = 0x08;
const REG_STATUS: u32 = 0x0C;
const REG_RX_FIFO: u32 = 0x10;
const REG_FIFO_CLR: u32 = 0x18;
const REG_HIGH_ADDR: u32 = 0x30;
const REG_HOLD: u32 = 0x34;
const REG_DUAL_CFG: u32 = 0x204;

// Register bitfields
const STATUS_BUSY: u32 = 1 << 0;
const STATUS_RX_EMPTY: u32 = 1 << 3;
const STATUS_TX_FREE_SHIFT: u32 = 9;
const STATUS_TX_FREE_MASK: u32 = 0x1F;

const CONFIG_EXT_CMD: u32 = 1 << 0;
const CONFIG_CONT_MODE_MASK: u32 = 0xFF0;
const CONFIG_COUNT_SHIFT: u32 = 12;
const CONFIG_COUNT_MASK: u32 = 0x1FFF;
const CONFIG_CONT_READ_EN: u32 = 1 << 25;

const CMD_EXT_RX_EN: u32 = 1 << 8;
const CMD_EXT_COUNT_SHIFT: u32 = 13;

const FIFO_CLR_RX: u32 = 1 << 0;
const FIFO_CLR_TX: u32 = 1 << 1;

const HOLD_XIP_PAUSE: u32 = 1 << 8;
const DUAL_CHIP_EN: u32 = 1 << 19;
const DUAL_CMD_BOTH: u32 = 1 << 21;

// Standard SPI NOR opcodes
const OP_WREN: u8 = 0x06;
const OP_RDSR1: u8 = 0x05;
const OP_RDID: u8 = 0x9F;
const OP_PP: u8 = 0x02;
const OP_SE_4K: u8 = 0x20;
const OP_QUAD_IO_READ: u8 = 0xEB;

const SPIN_TIMEOUT: u32 = 2_000_000;

/// Single-die sector size in bytes (4 KiB).
pub const SINGLE_SECTOR_SIZE: u32 = 4096;
/// Dual-chip interleaved sector size in bytes (8 KiB).
pub const DUAL_SECTOR_SIZE: u32 = 8192;
/// Single-die page program size in bytes (256 B).
pub const SINGLE_PAGE_SIZE: u32 = 256;
/// Dual-chip interleaved page program size in bytes (512 B).
pub const DUAL_PAGE_SIZE: u32 = 512;
/// Installed BES boot-structure magic committed at offset `0x0000` of bootable partitions (`ap`, `apc1`).
pub const BES_BOOT_MAGIC: u32 = 0xBE57_EC1C;
/// NOR byte offset of `apc1` in pre-1.0.8 legacy layouts (`1.0.4.12`–`1.0.7.22`).
pub const APC1_OFFSET_LEGACY: u32 = 0x00C1_0000;
/// NOR byte offset of `apc1` in `1.0.8.13` (ROM OTA6) layout (`hifi.bin` moved to NAND).
pub const APC1_OFFSET_108: u32 = 0x00DE_0000;
/// Uncached NOR address of `apc1` magic word in pre-1.0.8 legacy layouts (`0x30C1_0000`).
pub const APC1_UNCACHED_LEGACY: u32 = mem::NOR_UNCACHED_BASE + APC1_OFFSET_LEGACY;
/// Uncached NOR address of `apc1` magic word in `1.0.8.13` (ROM OTA6) layout (`0x30DE_0000`).
pub const APC1_UNCACHED_108: u32 = mem::NOR_UNCACHED_BASE + APC1_OFFSET_108;

/// Detected 16 MiB AP SPI NOR partition layout on RayNeo iO glasses.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
#[allow(non_camel_case_types)]
pub enum NorLayout {
    /// Strix OS `1.0.4.12` – `1.0.7.22` legacy layout:
    /// `ap @ 0x190000 (0x9F0000)`, `apc1 @ 0xC10000`, `hifi @ 0xE10000`.
    LegacyPre108,
    /// Strix OS `1.0.8.13` (ROM OTA6) layout:
    /// `hifi.bin` moved to NAND (`/mnt/nand_resource/hifi.bin`), `ap` expanded to
    /// `0x190000..0xD50000` (`0xBC0000`), `rn_log @ 0xD50000`, `data @ 0xD80000`,
    /// and `apc1` relocated to `0xDE0000`.
    VenusOta6_108,
    /// Neither `0x30DE_0000` nor `0x30C1_0000` holds [`BES_BOOT_MAGIC`] (e.g. blank Renode flash
    /// running standalone AP without an `apc1` image loaded).
    Unknown,
}

impl NorLayout {
    /// Concise diagnostic label suitable for UART0 / RAM logs.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::LegacyPre108 => "legacy-pre108",
            Self::VenusOta6_108 => "venus-ota6-1.0.8.13",
            Self::Unknown => "unknown",
        }
    }

    /// Return the static NOR partition table matching this layout.
    ///
    /// For [`NorLayout::Unknown`], conservatively falls back to the legacy table (`ap` limit
    /// `0xB80000`), which is safe on all revisions.
    #[inline]
    pub const fn partition_table(self) -> &'static [NorPartition] {
        match self {
            Self::VenusOta6_108 => &NOR_PARTITIONS_108,
            Self::LegacyPre108 | Self::Unknown => &NOR_PARTITIONS,
        }
    }

    /// Expected NOR offset of `apc1` for this layout, if known.
    #[inline]
    pub const fn apc1_offset(self) -> Option<u32> {
        match self {
            Self::LegacyPre108 => Some(APC1_OFFSET_LEGACY),
            Self::VenusOta6_108 => Some(APC1_OFFSET_108),
            Self::Unknown => None,
        }
    }

    /// Size of the `ap` partition (starting at `0x0019_0000`) under this layout.
    #[inline]
    pub const fn ap_partition_size(self) -> u32 {
        match self {
            Self::VenusOta6_108 => 0x00BC_0000,
            Self::LegacyPre108 | Self::Unknown => 0x009F_0000,
        }
    }
}

/// Pure decoder for [`detect_nor_layout`] given the uncached 32-bit words at
/// `0x30DE_0000` (`apc1` in `1.0.8.13`) and `0x30C1_0000` (`apc1` in legacy `< 1.0.8`).
///
/// Checks `0x30DE_0000` first because an in-place OTA upgrade from `1.0.7.22` to `1.0.8.13`
/// flashes `apc1` at `0xDE0000` while an older `ap` image under `~10.5 MiB` may not erase
/// stale bytes at `0xC10000`.
#[inline]
pub const fn decode_nor_layout(apc1_108_magic: u32, apc1_legacy_magic: u32) -> NorLayout {
    if apc1_108_magic == BES_BOOT_MAGIC {
        NorLayout::VenusOta6_108
    } else if apc1_legacy_magic == BES_BOOT_MAGIC {
        NorLayout::LegacyPre108
    } else {
        NorLayout::Unknown
    }
}

/// Detect the active 16 MiB AP NOR partition layout by probing uncached `apc1` boot magic
/// (`0xBE57_EC1C`) at `0x30DE_0000` (`1.0.8.13` ROM OTA6) vs `0x30C1_0000` (legacy `1.0.4.12`–`1.0.7.22`).
#[inline]
pub fn detect_nor_layout() -> NorLayout {
    let word_108 = unsafe { read_volatile(APC1_UNCACHED_108 as *const u32) };
    let word_legacy = unsafe { read_volatile(APC1_UNCACHED_LEGACY as *const u32) };
    decode_nor_layout(word_108, word_legacy)
}

/// Descriptor for one partition in the 16 MiB BEST1700 AP NOR flash.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct NorPartition {
    pub name: &'static str,
    pub offset: u32,
    pub size: u32,
    pub write_protected: bool,
}

impl NorPartition {
    /// Exclusive end byte offset within the 16 MiB NOR address space.
    #[inline]
    pub const fn end(&self) -> u32 {
        self.offset + self.size
    }

    /// Uncached MMIO address (`0x3000_0000 + offset`) for direct linear reads.
    #[inline]
    pub const fn uncached_addr(&self) -> u32 {
        mem::NOR_UNCACHED_BASE + self.offset
    }

    /// Returns `true` if `offset` lies inside `[self.offset, self.end())`.
    #[inline]
    pub const fn contains(&self, offset: u32) -> bool {
        offset >= self.offset && offset < self.end()
    }
}

/// Complete 12-partition pre-1.0.8 (`1.0.4.12`–`1.0.7.22`) BEST1700 AP NOR flash table
/// (16 MiB total, contiguous `0x000000..0x1000000`).
pub const NOR_PARTITIONS: [NorPartition; 12] = [
    NorPartition { name: "BL",       offset: 0x0000_0000, size: 0x0004_0000, write_protected: true  },
    NorPartition { name: "ota_b",    offset: 0x0004_0000, size: 0x000A_0000, write_protected: true  },
    NorPartition { name: "ota",      offset: 0x000E_0000, size: 0x000A_0000, write_protected: true  },
    NorPartition { name: "ota_info", offset: 0x0018_0000, size: 0x0000_8000, write_protected: false },
    NorPartition { name: "ota_flag", offset: 0x0018_8000, size: 0x0000_8000, write_protected: false },
    NorPartition { name: "ap",       offset: 0x0019_0000, size: 0x009F_0000, write_protected: false },
    NorPartition { name: "rn_log",   offset: 0x00B8_0000, size: 0x0003_0000, write_protected: false },
    NorPartition { name: "data",     offset: 0x00BB_0000, size: 0x0006_0000, write_protected: false },
    NorPartition { name: "apc1",     offset: 0x00C1_0000, size: 0x0020_0000, write_protected: false },
    NorPartition { name: "hifi",     offset: 0x00E1_0000, size: 0x001C_0000, write_protected: false },
    NorPartition { name: "misc",     offset: 0x00FD_0000, size: 0x0002_8000, write_protected: false },
    NorPartition { name: "factory",  offset: 0x00FF_8000, size: 0x0000_8000, write_protected: true  },
];

/// Complete 11-partition Strix OS `1.0.8.13` (ROM OTA6) BEST1700 AP NOR flash table
/// (16 MiB total, contiguous `0x000000..0x1000000`, verified from `1.0.8.13` `nuttx_ota.bin`).
///
/// Key differences vs [`NOR_PARTITIONS`]:
/// - `hifi.bin` moved out of NOR onto SPI NAND (`/mnt/nand_resource/hifi.bin`).
/// - `ap` expanded by `+0x1D_0000` (`0x0019_0000..0x00D5_0000`, 11.75 MiB).
/// - `rn_log` shifted to `0x00D5_0000`, `data` to `0x00D8_0000`, and `apc1` to `0x00DE_0000`.
/// - `BL`, `ota_b`, `ota`, `ota_info`, `ota_flag`, `ap` start (`0x190000`), and `factory`
///   (`0xFF8000..0x1000000`) remain at the exact same offsets.
pub const NOR_PARTITIONS_108: [NorPartition; 11] = [
    NorPartition { name: "BL",       offset: 0x0000_0000, size: 0x0004_0000, write_protected: true  },
    NorPartition { name: "ota_b",    offset: 0x0004_0000, size: 0x000A_0000, write_protected: true  },
    NorPartition { name: "ota",      offset: 0x000E_0000, size: 0x000A_0000, write_protected: true  },
    NorPartition { name: "ota_info", offset: 0x0018_0000, size: 0x0000_8000, write_protected: false },
    NorPartition { name: "ota_flag", offset: 0x0018_8000, size: 0x0000_8000, write_protected: false },
    NorPartition { name: "ap",       offset: 0x0019_0000, size: 0x00BC_0000, write_protected: false },
    NorPartition { name: "rn_log",   offset: 0x00D5_0000, size: 0x0003_0000, write_protected: false },
    NorPartition { name: "data",     offset: 0x00D8_0000, size: 0x0006_0000, write_protected: false },
    NorPartition { name: "apc1",     offset: 0x00DE_0000, size: 0x0020_0000, write_protected: false },
    NorPartition { name: "misc",     offset: 0x00FE_0000, size: 0x0001_8000, write_protected: false },
    NorPartition { name: "factory",  offset: 0x00FF_8000, size: 0x0000_8000, write_protected: true  },
];

// Compile-time contiguity and shared-offset invariants for both NOR partition tables.
const _: () = {
    const fn check_contiguous(table: &[NorPartition]) {
        let mut cursor = 0u32;
        let mut i = 0usize;
        while i < table.len() {
            assert!(table[i].offset == cursor, "NOR partition table has gap or overlap");
            assert!(table[i].size > 0, "NOR partition has zero size");
            cursor += table[i].size;
            i += 1;
        }
        assert!(cursor == mem::NOR_SIZE, "NOR partition table does not span full 16 MiB");
    }
    check_contiguous(&NOR_PARTITIONS);
    check_contiguous(&NOR_PARTITIONS_108);
    // Shared immutable offsets across legacy (<1.0.8) and 1.0.8.13 (ROM OTA6):
    assert!(NOR_PARTITIONS[0].offset == NOR_PARTITIONS_108[0].offset); // BL @ 0x000000
    assert!(NOR_PARTITIONS[1].offset == NOR_PARTITIONS_108[1].offset); // ota_b @ 0x040000
    assert!(NOR_PARTITIONS[2].offset == NOR_PARTITIONS_108[2].offset); // ota @ 0x0E0000
    assert!(NOR_PARTITIONS[3].offset == NOR_PARTITIONS_108[3].offset); // ota_info @ 0x180000
    assert!(NOR_PARTITIONS[4].offset == NOR_PARTITIONS_108[4].offset); // ota_flag @ 0x188000
    assert!(NOR_PARTITIONS[5].offset == NOR_PARTITIONS_108[5].offset); // ap start @ 0x190000
    assert!(NOR_PARTITIONS[11].offset == NOR_PARTITIONS_108[10].offset); // factory @ 0xFF8000
    assert!(NOR_PARTITIONS[8].offset == APC1_OFFSET_LEGACY);
    assert!(NOR_PARTITIONS_108[8].offset == APC1_OFFSET_108);
};

/// Type-state guarded driver for the BEST1700 AP SPI NOR controller (`0x4019_0000`).
///
/// Defaults to [`ReadOnly`], making flash erases and writes unrepresentable unless
/// explicitly unlocked with [`RescueWritable`].
pub struct NorFlash<Mode: FlashMode = ReadOnly> {
    _mode: PhantomData<Mode>,
}

impl Default for NorFlash<ReadOnly> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl NorFlash<ReadOnly> {
    /// Create a read-only AP NOR driver handle (safe for all normal and Trial boots).
    #[inline]
    pub const fn new() -> Self {
        Self { _mode: PhantomData }
    }

    /// Return the active AP NOR partition table detected on this unit
    /// ([`NOR_PARTITIONS_108`] on `1.0.8.13` ROM OTA6, [`NOR_PARTITIONS`] on legacy `< 1.0.8`
    /// or unknown layouts).
    #[inline]
    pub fn active_partition_table() -> &'static [NorPartition] {
        detect_nor_layout().partition_table()
    }

    /// Upgrade this handle to [`RescueWritable`] mode using an explicit capability token.
    #[inline]
    pub const fn into_rescue(self, _token: RescueWritable) -> NorFlash<RescueWritable> {
        NorFlash { _mode: PhantomData }
    }
}

impl NorFlash<RescueWritable> {
    /// Construct a rescue-writable AP NOR handle directly from a [`RescueWritable`] token.
    #[inline]
    pub const fn new_rescue(_token: RescueWritable) -> Self {
        Self { _mode: PhantomData }
    }

    /// Relinquish write privileges and downgrade back to [`ReadOnly`].
    #[inline]
    pub const fn into_read_only(self) -> NorFlash<ReadOnly> {
        NorFlash { _mode: PhantomData }
    }
}

// ============================================================================
// Read & Probe Operations (Available in ALL Modes: ReadOnly & RescueWritable)
// ============================================================================

impl<M: FlashMode> NorFlash<M> {
    /// Returns the static 12-entry BEST1700 AP NOR partition table.
    #[inline]
    pub const fn partition_table() -> &'static [NorPartition; 12] {
        &NOR_PARTITIONS
    }

    /// Look up the partition containing a NOR byte offset.
    pub const fn find_partition(offset: u32) -> Option<&'static NorPartition> {
        let mut i = 0;
        while i < NOR_PARTITIONS.len() {
            if NOR_PARTITIONS[i].contains(offset) {
                return Some(&NOR_PARTITIONS[i]);
            }
            i += 1;
        }
        None
    }

    /// Look up a partition by exact name (e.g. `"ap"`, `"ota_flag"`, `"factory"`) in the
    /// legacy 12-partition table.
    pub fn partition_by_name(name: &str) -> Option<&'static NorPartition> {
        NOR_PARTITIONS.iter().find(|p| p.name == name)
    }

    /// Detect the active NOR partition layout (`LegacyPre108`, `VenusOta6_108`, or `Unknown`).
    #[inline]
    pub fn layout(&self) -> NorLayout {
        detect_nor_layout()
    }

    /// Return the active NOR partition table matching the detected layout on this unit.
    #[inline]
    pub fn active_partitions(&self) -> &'static [NorPartition] {
        self.layout().partition_table()
    }

    /// Look up the partition containing `offset` using the live detected NOR layout.
    pub fn find_active_partition(&self, offset: u32) -> Option<&'static NorPartition> {
        self.active_partitions().iter().find(|p| p.contains(offset))
    }

    /// Look up a partition by exact name using the live detected NOR layout.
    pub fn active_partition_by_name(&self, name: &str) -> Option<&'static NorPartition> {
        self.active_partitions().iter().find(|p| p.name == name)
    }

    /// Returns `true` if the NOR controller currently has dual-chip interleaved mode
    /// enabled (`0x4019_0204` bit 19).
    #[inline]
    pub fn is_dual_chip(&self) -> bool {
        unsafe { (read_volatile((base::NOR_CTRL + REG_DUAL_CFG) as *const u32) & DUAL_CHIP_EN) != 0 }
    }

    /// Current effective sector erase size (`8192` in dual-chip mode, `4096` in single-chip mode).
    #[inline]
    pub fn sector_size(&self) -> u32 {
        if self.is_dual_chip() {
            DUAL_SECTOR_SIZE
        } else {
            SINGLE_SECTOR_SIZE
        }
    }

    /// Current effective page program size (`512` in dual-chip mode, `256` in single-chip mode).
    #[inline]
    pub fn page_size(&self) -> u32 {
        if self.is_dual_chip() {
            DUAL_PAGE_SIZE
        } else {
            SINGLE_PAGE_SIZE
        }
    }

    /// Probe the 3-byte JEDEC ID (`cmd 0x9F`) via `0x4019_0000`.
    ///
    /// Automatically detects dual-chip mode (`+0x204` bit 19):
    /// - Single-chip: reads 3 bytes directly (`[0xC8, 0x60, 0x17]` in Renode).
    /// - Dual-chip: reads 6 nibble-interleaved bytes and reconstructs die 0's 3-byte JEDEC ID.
    pub fn probe_jedec_id(&self) -> [u8; 3] {
        self.probe_jedec_id_dies().0
    }

    /// Probe the JEDEC ID of die 0 and, when dual-chip mode (`+0x204` bit 19) is active, die 1.
    pub fn probe_jedec_id_dies(&self) -> ([u8; 3], Option<[u8; 3]>) {
        let dual = self.is_dual_chip();
        #[cfg(target_arch = "arm")]
        let raw = orange_boot::mpu::with_nor_ctrl_writable(|| unsafe { nor_ram_probe_jedec(dual) });
        #[cfg(not(target_arch = "arm"))]
        let raw = unsafe { nor_ram_probe_jedec(dual) };
        if dual {
            let die0 = [
                (raw[0] & 0xF0) | (raw[1] >> 4),
                (raw[2] & 0xF0) | (raw[3] >> 4),
                (raw[4] & 0xF0) | (raw[5] >> 4),
            ];
            let die1 = [
                ((raw[0] & 0x0F) << 4) | (raw[1] & 0x0F),
                ((raw[2] & 0x0F) << 4) | (raw[3] & 0x0F),
                ((raw[4] & 0x0F) << 4) | (raw[5] & 0x0F),
            ];
            (die0, Some(die1))
        } else {
            ([raw[0], raw[1], raw[2]], None)
        }
    }

    /// Read bytes directly from the uncached NOR window (`0x3000_0000 + offset`).
    pub fn read_uncached(&self, offset: u32, buf: &mut [u8]) -> Result<(), StorageError> {
        let len = u32::try_from(buf.len()).map_err(|_| StorageError::OutOfBounds)?;
        let end = offset.checked_add(len).ok_or(StorageError::OutOfBounds)?;
        if end > mem::NOR_SIZE {
            return Err(StorageError::OutOfBounds);
        }

        let mut cur_off = offset;
        let mut idx = 0usize;
        let total = buf.len();

        // Leading bytes until 4-byte aligned
        while idx < total && (cur_off & 3) != 0 {
            buf[idx] = unsafe { read_volatile((mem::NOR_UNCACHED_BASE + cur_off) as *const u8) };
            cur_off += 1;
            idx += 1;
        }
        // Aligned 32-bit word transfers
        while idx + 4 <= total {
            let word = unsafe { read_volatile((mem::NOR_UNCACHED_BASE + cur_off) as *const u32) };
            let bytes = word.to_le_bytes();
            buf[idx] = bytes[0];
            buf[idx + 1] = bytes[1];
            buf[idx + 2] = bytes[2];
            buf[idx + 3] = bytes[3];
            cur_off += 4;
            idx += 4;
        }
        // Trailing bytes
        while idx < total {
            buf[idx] = unsafe { read_volatile((mem::NOR_UNCACHED_BASE + cur_off) as *const u8) };
            cur_off += 1;
            idx += 1;
        }

        Ok(())
    }

    /// Read one 32-bit little-endian word from the uncached NOR window (`0x3000_0000 + offset`).
    pub fn read_u32_uncached(&self, offset: u32) -> Result<u32, StorageError> {
        if (offset & 3) != 0 {
            return Err(StorageError::Unaligned);
        }
        let end = offset.checked_add(4).ok_or(StorageError::OutOfBounds)?;
        if end > mem::NOR_SIZE {
            return Err(StorageError::OutOfBounds);
        }
        Ok(unsafe { read_volatile((mem::NOR_UNCACHED_BASE + offset) as *const u32) })
    }

    /// Read the first 32-bit boot magic word of the `ap` partition (`0x3019_0000`).
    #[inline]
    pub fn ap_boot_magic(&self) -> u32 {
        unsafe { read_volatile(mem::AP_UNCACHED_BASE as *const u32) }
    }
}

// ============================================================================
// Rescue-Only Write Operations (ONLY on NorFlash<RescueWritable>)
// ============================================================================

impl NorFlash<RescueWritable> {
    /// Erase one NOR sector (`4096` B in single-chip mode, `8192` B in dual-chip mode).
    ///
    /// Unconditionally refuses `BL` (`0x000000..0x040000`), `ota_b`/`ota` (`0x040000..0x180000`),
    /// and `factory` (`0xFF8000..0x1000000`).
    pub fn erase_sector(&mut self, offset: u32) -> Result<(), StorageError> {
        let dual = self.is_dual_chip();
        let sector_size = if dual { DUAL_SECTOR_SIZE } else { SINGLE_SECTOR_SIZE };
        if !offset.is_multiple_of(sector_size) {
            return Err(StorageError::Unaligned);
        }
        guard::check_nor_write_range(offset, sector_size)?;

        #[cfg(target_arch = "arm")]
        let ok = {
            orange_boot::watchdog_feed();
            let ok = orange_boot::mpu::with_nor_ctrl_writable(|| unsafe {
                nor_ram_erase_sector(offset, dual)
            });
            orange_boot::watchdog_feed();
            ok
        };
        #[cfg(not(target_arch = "arm"))]
        let ok = unsafe { nor_ram_erase_sector(offset, dual) };

        if ok { Ok(()) } else { Err(StorageError::Timeout) }
    }

    /// Program up to one NOR page (`256` B single-chip, `512` B dual-chip) without crossing
    /// a page boundary.
    ///
    /// Copies `data` to a DTCM stack buffer before entering NOR command mode so callers may
    /// safely pass slices backed by FLASH `.rodata`. Unconditionally refuses `BL`, `ota_b`/`ota`,
    /// and `factory`.
    pub fn program_page(&mut self, offset: u32, data: &[u8]) -> Result<(), StorageError> {
        let dual = self.is_dual_chip();
        let page_size = if dual { DUAL_PAGE_SIZE } else { SINGLE_PAGE_SIZE };
        let len = u32::try_from(data.len()).map_err(|_| StorageError::OutOfBounds)?;
        guard::check_nor_write_range(offset, len)?;
        if data.is_empty() {
            return Ok(());
        }
        let page_off = offset % page_size;
        if page_off.checked_add(len).is_none_or(|end| end > page_size) {
            return Err(StorageError::Unaligned);
        }

        // Copy payload into DTCM stack RAM so NOR XIP is never read while programming.
        let mut ram_buf = [0xFFu8; DUAL_PAGE_SIZE as usize];
        ram_buf[..data.len()].copy_from_slice(data);

        #[cfg(target_arch = "arm")]
        let ok = {
            orange_boot::watchdog_feed();
            let ok = orange_boot::mpu::with_nor_ctrl_writable(|| unsafe {
                nor_ram_program_page(offset, ram_buf.as_ptr(), len, dual)
            });
            orange_boot::watchdog_feed();
            ok
        };
        #[cfg(not(target_arch = "arm"))]
        let ok = unsafe { nor_ram_program_page(offset, ram_buf.as_ptr(), len, dual) };

        if ok { Ok(()) } else { Err(StorageError::Timeout) }
    }

    /// Erase one full sector, program it page-by-page, and verify every byte via uncached readback.
    pub fn erase_and_program_sector(
        &mut self,
        offset: u32,
        sector_data: &[u8],
    ) -> Result<(), StorageError> {
        let sector_size = self.sector_size();
        let page_size = self.page_size();
        if sector_data.len() != sector_size as usize {
            return Err(StorageError::Unaligned);
        }
        self.erase_sector(offset)?;

        let mut pos = 0u32;
        while pos < sector_size {
            let start = pos as usize;
            let end = (pos + page_size) as usize;
            self.program_page(offset + pos, &sector_data[start..end])?;
            pos += page_size;
        }

        // Readback verification against uncached NOR
        let mut verify_chunk = [0u8; 64];
        let mut vpos = 0u32;
        while vpos < sector_size {
            self.read_uncached(offset + vpos, &mut verify_chunk)?;
            let start = vpos as usize;
            if verify_chunk != sector_data[start..start + 64] {
                return Err(StorageError::VerifyFailed);
            }
            vpos += 64;
        }
        Ok(())
    }
}

// ============================================================================
// DTCM-Resident Low-Level NOR Controller Primitives
// ============================================================================
// Placed in `.data.nor_ram` (copied into DTCM by `orange-boot` before `orange_main`)
// so no instruction fetches hit NOR XIP while the controller is in command mode.

#[inline(always)]
unsafe fn reg_r32(off: u32) -> u32 {
    unsafe { read_volatile((base::NOR_CTRL + off) as *const u32) }
}

#[inline(always)]
unsafe fn reg_w32(off: u32, val: u32) {
    unsafe { write_volatile((base::NOR_CTRL + off) as *mut u32, val) }
}

#[inline(always)]
unsafe fn reg_r8(off: u32) -> u8 {
    unsafe { read_volatile((base::NOR_CTRL + off) as *const u8) }
}

#[inline(always)]
unsafe fn reg_w8(off: u32, val: u8) {
    unsafe { write_volatile((base::NOR_CTRL + off) as *mut u8, val) }
}

#[inline(always)]
unsafe fn ram_wait_idle() -> bool {
    let mut spins = 0u32;
    while unsafe { (reg_r32(REG_STATUS) & STATUS_BUSY) != 0 } {
        spins += 1;
        if spins >= SPIN_TIMEOUT {
            return false;
        }
    }
    true
}

#[inline(always)]
unsafe fn ram_barrier() {
    compiler_fence(Ordering::SeqCst);
    #[cfg(target_arch = "arm")]
    unsafe {
        core::arch::asm!("dsb sy", "isb", options(nostack, preserves_flags));
    }
}

#[inline(always)]
unsafe fn ram_wait_wip(dual: bool) -> bool {
    let rx_len: u32 = if dual { 2 } else { 1 };
    let mut polls = 0u32;
    while polls < SPIN_TIMEOUT {
        if !unsafe { ram_wait_idle() } {
            return false;
        }
        unsafe {
            reg_w32(REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
            let _ = ram_wait_idle();
            let cfg = reg_r32(REG_CONFIG);
            // EXT_CMD (bit 0 = 1): REG_CONFIG[24:12] is TX_LEN (0 for 0x05 RDSR1).
            let ext_cfg = (cfg & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT)) | CONFIG_EXT_CMD;
            reg_w32(REG_CONFIG, ext_cfg);
            reg_w32(
                REG_CMD,
                (OP_RDSR1 as u32) | CMD_EXT_RX_EN | (rx_len << CMD_EXT_COUNT_SHIFT),
            );
        }

        let mut b0 = 0u8;
        let mut b1 = 0u8;
        let mut i = 0u32;
        while i < rx_len {
            let mut rx_spins = 0u32;
            while unsafe { (reg_r32(REG_STATUS) & STATUS_RX_EMPTY) != 0 } {
                rx_spins += 1;
                if rx_spins >= SPIN_TIMEOUT {
                    unsafe {
                        let cfg = reg_r32(REG_CONFIG);
                        reg_w32(REG_CONFIG, cfg & !CONFIG_EXT_CMD);
                    }
                    return false;
                }
            }
            let byte = unsafe { reg_r32(REG_RX_FIFO) as u8 };
            if i == 0 {
                b0 = byte;
            } else {
                b1 = byte;
            }
            i += 1;
        }

        unsafe {
            let _ = ram_wait_idle();
            let cfg = reg_r32(REG_CONFIG);
            reg_w32(REG_CONFIG, cfg & !CONFIG_EXT_CMD);
        }

        let wip = if dual {
            let die0 = (b0 & 0xF0) | (b1 >> 4);
            let die1 = ((b0 & 0x0F) << 4) | (b1 & 0x0F);
            ((die0 | die1) & 0x01) != 0
        } else {
            (b0 & 0x01) != 0
        };
        if !wip {
            return true;
        }
        polls += 1;
    }
    false
}

#[inline(never)]
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.nor_ram"))]
unsafe fn nor_ram_probe_jedec(dual: bool) -> [u8; 6] {
    let mut out = [0u8; 6];
    let rx_len: u32 = if dual { 6 } else { 3 };

    let hold = unsafe { reg_r32(REG_HOLD) };
    let dual_reg = unsafe { reg_r32(REG_DUAL_CFG) };
    let cfg = unsafe { reg_r32(REG_CONFIG) };

    unsafe {
        reg_w32(REG_HOLD, hold | HOLD_XIP_PAUSE);
        let _ = ram_wait_idle();
        if dual {
            reg_w32(REG_DUAL_CFG, dual_reg | DUAL_CHIP_EN | DUAL_CMD_BOTH);
        }
        let _ = ram_exit_continuous_read(cfg);
        reg_w32(REG_FIFO_CLR, FIFO_CLR_RX | FIFO_CLR_TX);
        let _ = ram_wait_idle();
        // EXT_CMD (bit 0 = 1): REG_CONFIG[24:12] is TX_LEN (0 for 0x9F RDID).
        let ext_cfg =
            (reg_r32(REG_CONFIG) & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT)) | CONFIG_EXT_CMD;
        reg_w32(REG_CONFIG, ext_cfg);
        reg_w32(
            REG_CMD,
            (OP_RDID as u32) | CMD_EXT_RX_EN | (rx_len << CMD_EXT_COUNT_SHIFT),
        );

        let mut i = 0u32;
        let out_ptr = out.as_mut_ptr();
        while i < rx_len {
            let mut spins = 0u32;
            while (reg_r32(REG_STATUS) & STATUS_RX_EMPTY) != 0 {
                spins += 1;
                if spins >= SPIN_TIMEOUT {
                    break;
                }
            }
            *out_ptr.add(i as usize) = reg_r8(REG_RX_FIFO);
            i += 1;
        }
        let _ = ram_wait_idle();

        reg_w32(REG_DUAL_CFG, dual_reg);
        // Keep continuous-read bit 25 & mode byte cleared after exiting continuous read.
        reg_w32(
            REG_CONFIG,
            cfg & !(CONFIG_EXT_CMD | CONFIG_CONT_READ_EN | CONFIG_CONT_MODE_MASK),
        );
        reg_w32(REG_HOLD, hold);
        ram_barrier();
    }
    out
}

#[inline(always)]
unsafe fn ram_exit_continuous_read(saved_cfg: u32) -> bool {
    if (saved_cfg & CONFIG_CONT_READ_EN) == 0 {
        return true;
    }
    unsafe {
        reg_w32(REG_CONFIG, saved_cfg & !CONFIG_CONT_READ_EN);
        if !ram_wait_idle() {
            return false;
        }
        let no_mode = reg_r32(REG_CONFIG) & !CONFIG_CONT_MODE_MASK;
        reg_w32(REG_CONFIG, no_mode);
        if !ram_wait_idle() {
            return false;
        }
        reg_w32(REG_FIFO_CLR, FIFO_CLR_RX);
        if !ram_wait_idle() {
            return false;
        }
        let read_cfg = (reg_r32(REG_CONFIG) & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT) & !CONFIG_EXT_CMD)
            | (4u32 << CONFIG_COUNT_SHIFT);
        reg_w32(REG_CONFIG, read_cfg);
        reg_w32(REG_CMD, OP_QUAD_IO_READ as u32);
        if !ram_wait_idle() {
            return false;
        }
        reg_w32(REG_FIFO_CLR, FIFO_CLR_RX);
        ram_wait_idle()
    }
}

#[inline(never)]
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.nor_ram"))]
unsafe fn nor_ram_erase_sector(offset: u32, dual: bool) -> bool {
    let hold = unsafe { reg_r32(REG_HOLD) };
    let dual_reg = unsafe { reg_r32(REG_DUAL_CFG) };
    let cfg = unsafe { reg_r32(REG_CONFIG) };

    unsafe {
        reg_w32(REG_HOLD, hold | HOLD_XIP_PAUSE);
        let mut res = ram_wait_idle();
        if res {
            if dual {
                reg_w32(REG_DUAL_CFG, dual_reg | DUAL_CHIP_EN | DUAL_CMD_BOTH);
            }
            res = ram_exit_continuous_read(cfg);
        }
        if res {
            reg_w32(REG_CONFIG, reg_r32(REG_CONFIG) & !CONFIG_EXT_CMD);
            reg_w32(REG_CMD, OP_WREN as u32);
            res = ram_wait_idle();
        }
        if res {
            reg_w32(REG_HIGH_ADDR, 0);
            reg_w32(REG_CMD, (OP_SE_4K as u32) | (offset << 8));
            res = ram_wait_wip(dual);
        }
        reg_w32(REG_DUAL_CFG, dual_reg);
        reg_w32(
            REG_CONFIG,
            cfg & !(CONFIG_EXT_CMD | CONFIG_CONT_READ_EN | CONFIG_CONT_MODE_MASK),
        );
        let _ = ram_wait_idle();
        reg_w32(REG_HOLD, hold);
        ram_barrier();
        res
    }
}

#[inline(never)]
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.nor_ram"))]
unsafe fn nor_ram_program_page(offset: u32, data_ptr: *const u8, len: u32, dual: bool) -> bool {
    let hold = unsafe { reg_r32(REG_HOLD) };
    let dual_reg = unsafe { reg_r32(REG_DUAL_CFG) };
    let cfg = unsafe { reg_r32(REG_CONFIG) };

    unsafe {
        reg_w32(REG_HOLD, hold | HOLD_XIP_PAUSE);
        let mut res = ram_wait_idle();
        if res {
            if dual {
                // Exit continuous read with both dies listening, then clear DUAL_CMD_BOTH for data split.
                reg_w32(REG_DUAL_CFG, dual_reg | DUAL_CHIP_EN | DUAL_CMD_BOTH);
            }
            res = ram_exit_continuous_read(cfg);
        }
        let mut i = 0u32;
        if res {
            if dual {
                reg_w32(REG_DUAL_CFG, (dual_reg | DUAL_CHIP_EN) & !DUAL_CMD_BOTH);
            }
            reg_w32(REG_FIFO_CLR, FIFO_CLR_TX);
            let _ = ram_wait_idle();
            let prog_cfg = (reg_r32(REG_CONFIG)
                & !(CONFIG_COUNT_MASK << CONFIG_COUNT_SHIFT)
                & !CONFIG_EXT_CMD)
                | ((len & CONFIG_COUNT_MASK) << CONFIG_COUNT_SHIFT);
            reg_w32(REG_CONFIG, prog_cfg);
            // Preload initial TX FIFO bytes before WREN/PP (matches BEST1700 silicon HAL order).
            let room = (reg_r32(REG_STATUS) >> STATUS_TX_FREE_SHIFT) & STATUS_TX_FREE_MASK;
            let pre = if room < len { room } else { len };
            while i < pre {
                reg_w8(REG_TX_FIFO, *data_ptr.add(i as usize));
                i += 1;
            }
            reg_w32(REG_CMD, OP_WREN as u32);
            res = ram_wait_idle();
        }
        if res {
            reg_w32(REG_HIGH_ADDR, 0);
            reg_w32(REG_CMD, (OP_PP as u32) | (offset << 8));
            while i < len {
                let mut spins = 0u32;
                while ((reg_r32(REG_STATUS) >> STATUS_TX_FREE_SHIFT) & STATUS_TX_FREE_MASK) == 0 {
                    spins += 1;
                    if spins >= SPIN_TIMEOUT {
                        res = false;
                        break;
                    }
                }
                if !res {
                    break;
                }
                reg_w8(REG_TX_FIFO, *data_ptr.add(i as usize));
                i += 1;
            }
        }
        if res {
            res = ram_wait_wip(dual);
        }
        reg_w32(REG_DUAL_CFG, dual_reg);
        reg_w32(
            REG_CONFIG,
            cfg & !(CONFIG_EXT_CMD | CONFIG_CONT_READ_EN | CONFIG_CONT_MODE_MASK),
        );
        let _ = ram_wait_idle();
        reg_w32(REG_HOLD, hold);
        ram_barrier();
        res
    }
}
