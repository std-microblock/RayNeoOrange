//! BEST1700 SPI NAND `nand_map` Bad Block Table (BBT) loader (Block 0, pages `0..64`).
//!
//! Layout verified against stock StrixOS `1.0.4.12..1.0.8.13`:
//! - Block 0 (`nand_map`) holds 32 rolling slots of 2 pages (4 KiB) each (`pages 0..64`).
//! - Valid record header:
//!   - `+0x00`: `magic == 0x4E41_4E44` (`u32` LE)
//!   - `+0x04`: `version == 2` (`u32` LE)
//!   - `+0x08`: `seq` (`u32` LE; highest valid sequence number wins)
//! - Logical-to-physical `u16` block remapping tables inside each 4 KiB slot:
//!   - `nand_font`:       160 entries @ `+0x128` (default physical blocks `1..161`)
//!   - `nand_resource_a`:  80 entries @ `+0x268` (default physical blocks `161..241`)
//!   - `nand_resource_b`:  80 entries @ `+0x428` (default physical blocks `385..465`)
//!   - `nand_data`:       539 entries @ `+0x4C8` (default physical blocks `465..1004`;
//!     crosses the 2 KiB page boundary at `+0x800` through `+0x8FE`)
//! - When Block 0 is blank (`0xFF`) or contains no valid record (e.g. Renode), falls back
//!   cleanly to identity mapping (`phys_block = part_start_block + logical_block`).

use crate::guard::{FlashMode, StorageError};
use crate::nand::{NandFlash, PAGE_SIZE, PAGES_PER_BLOCK, TOTAL_BLOCKS};

/// Magic word at slot `+0x00` (`0x4E41_4E44`).
pub const BBT_MAGIC: u32 = 0x4E41_4E44;
/// Supported BBT format version at slot `+0x04`.
pub const BBT_VERSION: u32 = 2;
/// Number of 4 KiB record slots inside Block 0 (`64 pages / 2 pages`).
pub const BBT_SLOT_COUNT: u32 = PAGES_PER_BLOCK / BBT_PAGES_PER_SLOT;
/// Number of 2 KiB NAND pages per BBT slot.
pub const BBT_PAGES_PER_SLOT: u32 = 2;
/// Byte size of one BBT slot (4 KiB).
pub const BBT_SLOT_SIZE: usize = PAGE_SIZE * (BBT_PAGES_PER_SLOT as usize);

/// First physical block of `nand_font` (`start_page 0x0040 / 64`).
pub const NAND_FONT_START_BLOCK: u16 = 1;
/// Logical block count of `nand_font` (`0x2800 / 64`).
pub const NAND_FONT_BLOCKS: usize = 160;
/// Byte offset of `nand_font` `u16` map inside a 4 KiB BBT slot.
pub const NAND_FONT_MAP_OFFSET: usize = 0x128;

/// First physical block of `nand_resource_a` (`start_page 0x2840 / 64`).
pub const NAND_RESOURCE_A_START_BLOCK: u16 = 161;
/// Logical block count of `nand_resource_a` (`0x1400 / 64`).
pub const NAND_RESOURCE_A_BLOCKS: usize = 80;
/// Byte offset of `nand_resource_a` `u16` map inside a 4 KiB BBT slot.
pub const NAND_RESOURCE_A_MAP_OFFSET: usize = 0x268;

/// First physical block of `nand_resource_b` (`start_page 0x6040 / 64`).
pub const NAND_RESOURCE_B_START_BLOCK: u16 = 385;
/// Logical block count of `nand_resource_b` (`0x1400 / 64`).
pub const NAND_RESOURCE_B_BLOCKS: usize = 80;
/// Byte offset of `nand_resource_b` `u16` map inside a 4 KiB BBT slot.
pub const NAND_RESOURCE_B_MAP_OFFSET: usize = 0x428;

/// First physical block of `nand_data` (`start_page 0x7440 / 64`).
pub const NAND_DATA_START_BLOCK: u16 = 465;
/// Logical block count of `nand_data` (`0x86C0 / 64`).
pub const NAND_DATA_BLOCKS: usize = 539;
/// Byte offset of `nand_data` `u16` map inside a 4 KiB BBT slot.
pub const NAND_DATA_MAP_OFFSET: usize = 0x4C8;

// Compile-time offset sanity checks matching the 4 KiB slot layout.
const _: () = {
    assert!(NAND_FONT_MAP_OFFSET.is_multiple_of(2));
    assert!(NAND_RESOURCE_A_MAP_OFFSET.is_multiple_of(2));
    assert!(NAND_RESOURCE_B_MAP_OFFSET.is_multiple_of(2));
    assert!(NAND_DATA_MAP_OFFSET.is_multiple_of(2));
    assert!(NAND_FONT_MAP_OFFSET + NAND_FONT_BLOCKS * 2 <= PAGE_SIZE);
    assert!(NAND_DATA_MAP_OFFSET + NAND_DATA_BLOCKS * 2 <= BBT_SLOT_SIZE);
};

/// SPI NAND partitions mapped by [`NandBbt`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BbtPartition {
    /// `nand_font`: 160 × 128 KiB blocks (default physical blocks `1..161`).
    Font,
    /// `nand_resource_a`: 80 × 128 KiB blocks (default physical blocks `161..241`).
    ResourceA,
    /// `nand_resource_b`: 80 × 128 KiB blocks (default physical blocks `385..465`).
    ResourceB,
    /// `nand_data`: 539 × 128 KiB blocks (default physical blocks `465..1004`).
    Data,
}

impl BbtPartition {
    /// Default starting physical block index when using identity mapping.
    #[inline]
    pub const fn default_start_block(self) -> u16 {
        match self {
            Self::Font => NAND_FONT_START_BLOCK,
            Self::ResourceA => NAND_RESOURCE_A_START_BLOCK,
            Self::ResourceB => NAND_RESOURCE_B_START_BLOCK,
            Self::Data => NAND_DATA_START_BLOCK,
        }
    }

    /// Number of logical 128 KiB blocks in this partition.
    #[inline]
    pub const fn block_count(self) -> u32 {
        match self {
            Self::Font => NAND_FONT_BLOCKS as u32,
            Self::ResourceA => NAND_RESOURCE_A_BLOCKS as u32,
            Self::ResourceB => NAND_RESOURCE_B_BLOCKS as u32,
            Self::Data => NAND_DATA_BLOCKS as u32,
        }
    }
}

/// Loaded logical-to-physical block remapping table from `nand_map` (Block 0).
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NandBbt {
    /// `true` when loaded from a valid `nand_map` record in Block 0; `false` on identity fallback.
    pub from_flash: bool,
    /// Winning record sequence number (`0` when using identity fallback).
    pub seq: u32,
    /// Winning slot index in `0..32` (`0` when using identity fallback).
    pub slot: u8,
    /// Logical -> physical block map for `nand_font` (160 entries).
    pub font_map: [u16; NAND_FONT_BLOCKS],
    /// Logical -> physical block map for `nand_resource_a` (80 entries).
    pub resource_a_map: [u16; NAND_RESOURCE_A_BLOCKS],
    /// Logical -> physical block map for `nand_resource_b` (80 entries).
    pub resource_b_map: [u16; NAND_RESOURCE_B_BLOCKS],
    /// Logical -> physical block map for `nand_data` (539 entries).
    pub data_map: [u16; NAND_DATA_BLOCKS],
}

impl Default for NandBbt {
    fn default() -> Self {
        Self::identity()
    }
}

impl NandBbt {
    /// Construct an identity-mapped BBT (`phys_block = part_start_block + logical_block`).
    pub fn identity() -> Self {
        let mut bbt = Self {
            from_flash: false,
            seq: 0,
            slot: 0,
            font_map: [0u16; NAND_FONT_BLOCKS],
            resource_a_map: [0u16; NAND_RESOURCE_A_BLOCKS],
            resource_b_map: [0u16; NAND_RESOURCE_B_BLOCKS],
            data_map: [0u16; NAND_DATA_BLOCKS],
        };
        fill_identity(&mut bbt.font_map, NAND_FONT_START_BLOCK);
        fill_identity(&mut bbt.resource_a_map, NAND_RESOURCE_A_START_BLOCK);
        fill_identity(&mut bbt.resource_b_map, NAND_RESOURCE_B_START_BLOCK);
        fill_identity(&mut bbt.data_map, NAND_DATA_START_BLOCK);
        bbt
    }

    /// Scan Block 0 (`pages 0..64`, 32 × 4 KiB slots) from `nand` and load the highest-`seq`
    /// valid `nand_map` v2 record. Falls back to [`Self::identity`] if Block 0 is blank or
    /// contains no valid record.
    pub fn load<M: FlashMode>(nand: &NandFlash<M>) -> Result<Self, StorageError> {
        Self::load_with(|page, buf| nand.read_page(page, buf))
    }

    /// Scan Block 0 (`pages 0..64`, 32 × 4 KiB slots) using a caller-supplied 2 KiB page reader
    /// (enables zero-hardware host unit tests and custom caching).
    pub fn load_with<F>(mut read_page: F) -> Result<Self, StorageError>
    where
        F: FnMut(u32, &mut [u8; PAGE_SIZE]) -> Result<(), StorageError>,
    {
        let mut page_buf = [0xFFu8; PAGE_SIZE];
        let mut best: Option<(u32, u32)> = None; // (slot_idx, seq)

        // Pass 1: inspect page 0 of each of the 32 slots to find the highest valid sequence number.
        for slot in 0..BBT_SLOT_COUNT {
            let page0 = slot * BBT_PAGES_PER_SLOT;
            read_page(page0, &mut page_buf)?;
            if let Some(seq) = parse_slot_header(&page_buf) {
                let replace = match best {
                    None => true,
                    Some((_, best_seq)) => seq > best_seq,
                };
                if replace {
                    best = Some((slot, seq));
                }
            }
        }

        let Some((win_slot, win_seq)) = best else {
            return Ok(Self::identity());
        };

        // Pass 2: read page 0 and page 1 of the winning slot using the same 2 KiB stack buffer.
        let mut bbt = Self::identity();
        bbt.from_flash = true;
        bbt.seq = win_seq;
        bbt.slot = win_slot as u8;

        let p0 = win_slot * BBT_PAGES_PER_SLOT;
        read_page(p0, &mut page_buf)?;
        extract_u16_table_from_page(&page_buf, 0, NAND_FONT_MAP_OFFSET, &mut bbt.font_map);
        extract_u16_table_from_page(
            &page_buf,
            0,
            NAND_RESOURCE_A_MAP_OFFSET,
            &mut bbt.resource_a_map,
        );
        extract_u16_table_from_page(
            &page_buf,
            0,
            NAND_RESOURCE_B_MAP_OFFSET,
            &mut bbt.resource_b_map,
        );
        extract_u16_table_from_page(&page_buf, 0, NAND_DATA_MAP_OFFSET, &mut bbt.data_map);

        read_page(p0 + 1, &mut page_buf)?;
        extract_u16_table_from_page(&page_buf, PAGE_SIZE, NAND_DATA_MAP_OFFSET, &mut bbt.data_map);

        Ok(bbt)
    }

    /// Translate a logical block index inside `partition` into its physical SPI NAND block index
    /// (`0..1024`), verifying bounds.
    pub fn map_block(&self, partition: BbtPartition, logical_block: u32) -> Result<u32, StorageError> {
        let table: &[u16] = match partition {
            BbtPartition::Font => &self.font_map,
            BbtPartition::ResourceA => &self.resource_a_map,
            BbtPartition::ResourceB => &self.resource_b_map,
            BbtPartition::Data => &self.data_map,
        };
        let idx = usize::try_from(logical_block).map_err(|_| StorageError::OutOfBounds)?;
        let phys = *table.get(idx).ok_or(StorageError::OutOfBounds)? as u32;
        if phys >= TOTAL_BLOCKS {
            return Err(StorageError::OutOfBounds);
        }
        Ok(phys)
    }

    /// Translate a logical `nand_font` block index (`0..160`) to a physical NAND block index.
    #[inline]
    pub fn font_block(&self, logical_block: u32) -> Result<u32, StorageError> {
        self.map_block(BbtPartition::Font, logical_block)
    }

    /// Translate a logical `nand_data` block index (`0..539`) to a physical NAND block index.
    #[inline]
    pub fn data_block(&self, logical_block: u32) -> Result<u32, StorageError> {
        self.map_block(BbtPartition::Data, logical_block)
    }

    /// Number of logical 128 KiB blocks in `partition`.
    #[inline]
    pub const fn block_count(&self, partition: BbtPartition) -> u32 {
        partition.block_count()
    }
}

fn fill_identity(dst: &mut [u16], start_block: u16) {
    for (i, slot) in dst.iter_mut().enumerate() {
        *slot = start_block + (i as u16);
    }
}

#[inline]
fn parse_slot_header(page0: &[u8; PAGE_SIZE]) -> Option<u32> {
    let magic = u32::from_le_bytes([page0[0], page0[1], page0[2], page0[3]]);
    let version = u32::from_le_bytes([page0[4], page0[5], page0[6], page0[7]]);
    let seq = u32::from_le_bytes([page0[8], page0[9], page0[10], page0[11]]);
    if magic == BBT_MAGIC && version == BBT_VERSION && seq != u32::MAX {
        Some(seq)
    } else {
        None
    }
}

fn extract_u16_table_from_page(
    page: &[u8; PAGE_SIZE],
    page_base_off: usize,
    table_off: usize,
    out: &mut [u16],
) {
    debug_assert!(table_off.is_multiple_of(2));
    let page_end_off = page_base_off + PAGE_SIZE;
    for (i, slot) in out.iter_mut().enumerate() {
        let off = table_off + i * 2;
        if off >= page_base_off && off + 2 <= page_end_off {
            let rel = off - page_base_off;
            *slot = u16::from_le_bytes([page[rel], page[rel + 1]]);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn make_blank_block0() -> Vec<u8> {
        vec![0xFFu8; (PAGES_PER_BLOCK as usize) * PAGE_SIZE]
    }

    fn write_bbt_slot(
        block0: &mut [u8],
        slot: usize,
        magic: u32,
        version: u32,
        seq: u32,
        font_overrides: &[(usize, u16)],
        data_overrides: &[(usize, u16)],
    ) {
        let base = slot * BBT_SLOT_SIZE;
        let s = &mut block0[base..base + BBT_SLOT_SIZE];
        s.fill(0x00);
        s[0..4].copy_from_slice(&magic.to_le_bytes());
        s[4..8].copy_from_slice(&version.to_le_bytes());
        s[8..12].copy_from_slice(&seq.to_le_bytes());

        // Populate identity maps first
        for i in 0..NAND_FONT_BLOCKS {
            let off = NAND_FONT_MAP_OFFSET + i * 2;
            s[off..off + 2].copy_from_slice(&(NAND_FONT_START_BLOCK + i as u16).to_le_bytes());
        }
        for i in 0..NAND_RESOURCE_A_BLOCKS {
            let off = NAND_RESOURCE_A_MAP_OFFSET + i * 2;
            s[off..off + 2]
                .copy_from_slice(&(NAND_RESOURCE_A_START_BLOCK + i as u16).to_le_bytes());
        }
        for i in 0..NAND_RESOURCE_B_BLOCKS {
            let off = NAND_RESOURCE_B_MAP_OFFSET + i * 2;
            s[off..off + 2]
                .copy_from_slice(&(NAND_RESOURCE_B_START_BLOCK + i as u16).to_le_bytes());
        }
        for i in 0..NAND_DATA_BLOCKS {
            let off = NAND_DATA_MAP_OFFSET + i * 2;
            s[off..off + 2].copy_from_slice(&(NAND_DATA_START_BLOCK + i as u16).to_le_bytes());
        }

        for &(idx, phys) in font_overrides {
            let off = NAND_FONT_MAP_OFFSET + idx * 2;
            s[off..off + 2].copy_from_slice(&phys.to_le_bytes());
        }
        for &(idx, phys) in data_overrides {
            let off = NAND_DATA_MAP_OFFSET + idx * 2;
            s[off..off + 2].copy_from_slice(&phys.to_le_bytes());
        }
    }

    #[test]
    fn blank_block0_falls_back_to_identity() {
        let blk0 = make_blank_block0();
        let bbt = NandBbt::load_with(|page, out| {
            let start = (page as usize) * PAGE_SIZE;
            out.copy_from_slice(&blk0[start..start + PAGE_SIZE]);
            Ok(())
        })
        .unwrap();

        assert!(!bbt.from_flash);
        assert_eq!(bbt.seq, 0);
        assert_eq!(bbt.font_block(0).unwrap(), 1);
        assert_eq!(bbt.font_block(159).unwrap(), 160);
        assert_eq!(bbt.font_block(160), Err(StorageError::OutOfBounds));
        assert_eq!(bbt.map_block(BbtPartition::ResourceA, 0).unwrap(), 161);
        assert_eq!(bbt.map_block(BbtPartition::ResourceB, 79).unwrap(), 464);
        assert_eq!(bbt.data_block(0).unwrap(), 465);
        assert_eq!(bbt.data_block(538).unwrap(), 1003);
        assert_eq!(bbt.data_block(539), Err(StorageError::OutOfBounds));
    }

    #[test]
    fn highest_seq_wins_and_crosses_page_boundary() {
        let mut blk0 = make_blank_block0();
        // Slot 0: older seq 5
        write_bbt_slot(&mut blk0, 0, BBT_MAGIC, BBT_VERSION, 5, &[(3, 1005)], &[]);
        // Slot 7: wrong version (must be ignored even with high seq)
        write_bbt_slot(&mut blk0, 7, BBT_MAGIC, 1, 999, &[(3, 1010)], &[]);
        // Slot 12: winning seq 42, with remaps in font + data before and after 0x800 page split!
        // Note: data entry 411 is at 0x4C8 + 411*2 = 0x7FE (last u16 of page 0);
        //       data entry 412 is at 0x4C8 + 412*2 = 0x800 (first u16 of page 1);
        //       data entry 538 is at 0x4C8 + 538*2 = 0x8FC (last entry in page 1).
        write_bbt_slot(
            &mut blk0,
            12,
            BBT_MAGIC,
            BBT_VERSION,
            42,
            &[(0, 1004), (159, 1006)],
            &[(0, 1007), (411, 1008), (412, 1009), (538, 1011)],
        );
        // Slot 31: older seq 17
        write_bbt_slot(&mut blk0, 31, BBT_MAGIC, BBT_VERSION, 17, &[(0, 1012)], &[]);
        // Slot 30: erased seq (u32::MAX, must be ignored)
        write_bbt_slot(&mut blk0, 30, BBT_MAGIC, BBT_VERSION, u32::MAX, &[], &[]);

        let bbt = NandBbt::load_with(|page, out| {
            let start = (page as usize) * PAGE_SIZE;
            out.copy_from_slice(&blk0[start..start + PAGE_SIZE]);
            Ok(())
        })
        .unwrap();

        assert!(bbt.from_flash);
        assert_eq!(bbt.seq, 42);
        assert_eq!(bbt.slot, 12);
        assert_eq!(bbt.font_block(0).unwrap(), 1004);
        assert_eq!(bbt.font_block(1).unwrap(), 2);
        assert_eq!(bbt.font_block(159).unwrap(), 1006);
        assert_eq!(bbt.data_block(0).unwrap(), 1007);
        assert_eq!(bbt.data_block(411).unwrap(), 1008);
        assert_eq!(bbt.data_block(412).unwrap(), 1009);
        assert_eq!(bbt.data_block(538).unwrap(), 1011);
        assert_eq!(bbt.data_block(100).unwrap(), 465 + 100);
    }

    #[test]
    fn rejects_invalid_physical_block_in_map() {
        let mut blk0 = make_blank_block0();
        write_bbt_slot(&mut blk0, 0, BBT_MAGIC, BBT_VERSION, 0, &[(5, 0xFFFF)], &[]);
        let bbt = NandBbt::load_with(|page, out| {
            let start = (page as usize) * PAGE_SIZE;
            out.copy_from_slice(&blk0[start..start + PAGE_SIZE]);
            Ok(())
        })
        .unwrap();

        assert!(bbt.from_flash);
        assert_eq!(bbt.seq, 0);
        assert_eq!(bbt.font_block(5), Err(StorageError::OutOfBounds));
        assert_eq!(bbt.font_block(4).unwrap(), 5);
    }
}
