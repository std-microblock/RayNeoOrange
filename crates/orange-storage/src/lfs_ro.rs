//! Pure-Rust `no_std` Read-Only LittleFS v2 (`2.0` / `2.1`) filesystem reader.
//!
//! Designed for reading fonts (`nand_font`), UI/firmware resources (`nand_resource_a`/`b`),
//! and data partitions (`nand_data`) directly from BEST1700 SPI NAND with zero heap allocation
//! and small stack footprint (~2–4 KiB).
//!
//! Supports the complete LittleFS v2 on-disk read path:
//! - Metadata pair revision selection with modular 32-bit revision comparison (`lfs_scmp`)
//! - Exact LittleFS CRC-32 (`0xEDB8_8320`, initial `0xFFFF_FFFF`, no final inversion) commit
//!   verification and power-loss rollback of truncated/corrupted trailing commits
//! - XOR-chained big-endian 32-bit tags including multi-tag padding commits (`prog_size > 1022`),
//!   LittleFS v2.1 `FCRC` (`0x5FF`) tags, parity-flipped `CRC` (`0x500`/`0x501`) tags,
//!   `SPLICE` (`CREATE` `0x401` / `DELETE` `0x4FF`), tag-level deletions (`size == 0x3FF`),
//!   `HARDTAIL` (`0x601`) continuation chains, and `SOFTTAIL` (`0x600`) boundaries
//! - Inline files (`LFS_TYPE_INLINESTRUCT`) and arbitrary multi-block CTZ skip-list files
//!   (`LFS_TYPE_CTZSTRUCT`) with `O(log N)` random-access block lookup

use crate::bbt::{BbtPartition, NandBbt};
use crate::guard::{FlashMode, ReadOnly, StorageError};
use crate::nand::{BLOCK_SIZE_BYTES, NandFlash, PAGE_SIZE, PAGES_PER_BLOCK};

// ============================================================================
// Block Reader Trait & SPI NAND Partition Bridge
// ============================================================================

/// Read-only block-device abstraction consumed by [`LfsVolume`].
pub trait NandBlockReader {
    /// Erase/filesystem block size in bytes (e.g. `131072` for 128 KiB SPI NAND blocks).
    fn block_size(&self) -> usize;

    /// Total number of addressable logical blocks in the partition.
    fn block_count(&self) -> u32;

    /// Read `buf.len()` bytes starting at byte offset `off` inside logical block `block`.
    fn read(&self, block: u32, off: usize, buf: &mut [u8]) -> Result<(), StorageError>;
}

/// Bridges [`NandFlash`] + [`NandBbt`] into a [`NandBlockReader`] for a single NAND partition
/// (128 KiB logical blocks mapped through `nand_map`, read page-by-page via `read_page`).
pub struct NandPartitionReader<'a, M: FlashMode = ReadOnly> {
    nand: &'a NandFlash<M>,
    bbt: &'a NandBbt,
    partition: BbtPartition,
}

impl<'a, M: FlashMode> NandPartitionReader<'a, M> {
    /// Create a block reader for `partition` backed by `nand` and bad-block table `bbt`.
    #[inline]
    pub const fn new(
        nand: &'a NandFlash<M>,
        bbt: &'a NandBbt,
        partition: BbtPartition,
    ) -> Self {
        Self {
            nand,
            bbt,
            partition,
        }
    }

    /// Convenience constructor for the `nand_font` partition (160 × 128 KiB blocks).
    #[inline]
    pub const fn font(nand: &'a NandFlash<M>, bbt: &'a NandBbt) -> Self {
        Self::new(nand, bbt, BbtPartition::Font)
    }

    /// Convenience constructor for the `nand_data` partition (539 × 128 KiB blocks).
    #[inline]
    pub const fn data(nand: &'a NandFlash<M>, bbt: &'a NandBbt) -> Self {
        Self::new(nand, bbt, BbtPartition::Data)
    }

    /// Return the partition targeted by this reader.
    #[inline]
    pub const fn partition(&self) -> BbtPartition {
        self.partition
    }
}

impl<M: FlashMode> NandBlockReader for NandPartitionReader<'_, M> {
    #[inline]
    fn block_size(&self) -> usize {
        BLOCK_SIZE_BYTES as usize
    }

    #[inline]
    fn block_count(&self) -> u32 {
        self.bbt.block_count(self.partition)
    }

    fn read(&self, block: u32, off: usize, buf: &mut [u8]) -> Result<(), StorageError> {
        let end = off.checked_add(buf.len()).ok_or(StorageError::OutOfBounds)?;
        if end > BLOCK_SIZE_BYTES as usize {
            return Err(StorageError::OutOfBounds);
        }
        let phys_block = self.bbt.map_block(self.partition, block)?;
        if buf.is_empty() {
            return Ok(());
        }

        let base_page = phys_block * PAGES_PER_BLOCK;
        let mut page_buf = [0u8; PAGE_SIZE];
        let mut cur_off = off;
        let mut dst_pos = 0usize;

        while dst_pos < buf.len() {
            let page_in_block = (cur_off / PAGE_SIZE) as u32;
            let in_page_off = cur_off % PAGE_SIZE;
            let take = (PAGE_SIZE - in_page_off).min(buf.len() - dst_pos);
            self.nand.read_page(base_page + page_in_block, &mut page_buf)?;
            buf[dst_pos..dst_pos + take]
                .copy_from_slice(&page_buf[in_page_off..in_page_off + take]);
            cur_off += take;
            dst_pos += take;
        }
        Ok(())
    }
}

// ============================================================================
// LittleFS v2 On-Disk Constants & CRC-32 (`lfs_crc`)
// ============================================================================

const LFS_SUPERBLOCK_MAGIC: &[u8; 8] = b"littlefs";
const LFS_VERSION_MAJOR: u32 = 2;

const LFS_TYPE_NAME_MASK: u16 = 0x700;
const LFS_TYPE_NAME: u16 = 0x000;
const LFS_TYPE_REG: u16 = 0x001;
const LFS_TYPE_DIR: u16 = 0x002;
const LFS_TYPE_SUPERBLOCK: u16 = 0x0FF;

const LFS_TYPE_STRUCT: u16 = 0x200;
const LFS_TYPE_DIRSTRUCT: u16 = 0x200;
const LFS_TYPE_INLINESTRUCT: u16 = 0x201;
const LFS_TYPE_CTZSTRUCT: u16 = 0x202;

const LFS_TYPE_SPLICE: u16 = 0x400;

const LFS_TYPE_CRC_MASK: u16 = 0x7FE;
const LFS_TYPE_CRC: u16 = 0x500; // 0x500 (even) or 0x501 (odd parity); excludes 0x5FF (FCRC)

const LFS_TYPE_TAIL: u16 = 0x600;
const LFS_TYPE_HARDTAIL: u16 = 0x601;

const LFS_TAG_DELETE_SIZE: usize = 0x3FF;
const LFS_BLOCK_NULL: u32 = 0xFFFF_FFFF;

const CURSOR_CACHE_SIZE: usize = 2048;
const MAX_LIST_SLOTS: usize = 128;

/// LittleFS CRC-32 nibble table (poly `0xEDB8_8320`, matching `lfs_util.c::lfs_crc`).
const LFS_CRC_RTABLE: [u32; 16] = [
    0x0000_0000, 0x1DB7_1064, 0x3B6E_20C8, 0x26D9_30AC,
    0x76DC_4190, 0x6B6B_51F4, 0x4DB2_6158, 0x5005_713C,
    0xEDB8_8320, 0xF00F_9344, 0xD6D6_A3E8, 0xCB61_B38C,
    0x9B64_C2B0, 0x86D3_D2D4, 0xA00A_E278, 0xBDBDF21C,
];

/// Incremental LittleFS CRC-32 (`lfs_crc`: seed `0xFFFF_FFFF`, NO final XOR).
#[inline]
pub fn lfs_crc(mut crc: u32, data: &[u8]) -> u32 {
    for &b in data {
        crc = (crc >> 4) ^ LFS_CRC_RTABLE[((crc ^ (b as u32)) & 0xF) as usize];
        crc = (crc >> 4) ^ LFS_CRC_RTABLE[((crc ^ ((b >> 4) as u32)) & 0xF) as usize];
    }
    crc
}

// ============================================================================
// Streaming Page-Buffered Metadata Block Cursor
// ============================================================================

struct BlockCursor<'a, R: NandBlockReader> {
    reader: &'a R,
    block: u32,
    block_size: usize,
    buf: [u8; CURSOR_CACHE_SIZE],
    cached_off: usize,
    cached_len: usize,
}

impl<'a, R: NandBlockReader> BlockCursor<'a, R> {
    #[inline]
    fn new(reader: &'a R, block: u32, block_size: usize) -> Self {
        Self {
            reader,
            block,
            block_size,
            buf: [0u8; CURSOR_CACHE_SIZE],
            cached_off: 0,
            cached_len: 0,
        }
    }

    fn ensure_chunk(&mut self, off: usize) -> Result<(), StorageError> {
        if off >= self.block_size {
            return Err(StorageError::OutOfBounds);
        }
        if self.cached_len != 0 && off >= self.cached_off && off < self.cached_off + self.cached_len
        {
            return Ok(());
        }
        let aligned = (off / CURSOR_CACHE_SIZE) * CURSOR_CACHE_SIZE;
        let len = CURSOR_CACHE_SIZE.min(self.block_size - aligned);
        self.reader.read(self.block, aligned, &mut self.buf[..len])?;
        self.cached_off = aligned;
        self.cached_len = len;
        Ok(())
    }

    fn read_exact(&mut self, mut off: usize, out: &mut [u8]) -> Result<(), StorageError> {
        let mut dst = 0usize;
        while dst < out.len() {
            self.ensure_chunk(off)?;
            let rel = off - self.cached_off;
            let take = (self.cached_len - rel).min(out.len() - dst);
            out[dst..dst + take].copy_from_slice(&self.buf[rel..rel + take]);
            off += take;
            dst += take;
        }
        Ok(())
    }

    fn crc_range(
        &mut self,
        mut crc: u32,
        mut off: usize,
        mut len: usize,
    ) -> Result<u32, StorageError> {
        while len > 0 {
            self.ensure_chunk(off)?;
            let rel = off - self.cached_off;
            let take = (self.cached_len - rel).min(len);
            crc = lfs_crc(crc, &self.buf[rel..rel + take]);
            off += take;
            len -= take;
        }
        Ok(crc)
    }

    fn eq_bytes(&mut self, mut off: usize, expected: &[u8]) -> Result<bool, StorageError> {
        let mut pos = 0usize;
        while pos < expected.len() {
            self.ensure_chunk(off)?;
            let rel = off - self.cached_off;
            let take = (self.cached_len - rel).min(expected.len() - pos);
            if self.buf[rel..rel + take] != expected[pos..pos + take] {
                return Ok(false);
            }
            off += take;
            pos += take;
        }
        Ok(true)
    }
}

// ============================================================================
// Metadata Pair Scanning & Tag Decoding
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct MetaBlockScan {
    block: u32,
    rev: u32,
    valid_end: usize,
}

#[derive(Debug, Clone, Copy)]
enum RawStruct {
    Inline { block: u32, data_off: u32, size: u32 },
    Ctz { head: u32, size: u32 },
    Dir { pair: [u32; 2] },
}

#[derive(Debug, Clone, Copy)]
struct DecodedTag {
    type3: u16,
    id: u16,
    is_delete: bool,
    dsize: usize,
    next_ptag: u32,
}

#[inline]
fn decode_tag(raw_be: u32, ptag: u32) -> Option<DecodedTag> {
    let tag = raw_be ^ ptag;
    if (tag & 0x8000_0000) != 0 {
        return None;
    }
    let type3 = ((tag >> 20) & 0x7FF) as u16;
    let id = ((tag >> 10) & 0x3FF) as u16;
    let raw_size = (tag & 0x3FF) as usize;
    let is_delete = raw_size == LFS_TAG_DELETE_SIZE;
    let dsize = if is_delete { 0 } else { raw_size };
    let next_ptag = if (type3 & LFS_TYPE_CRC_MASK) == LFS_TYPE_CRC {
        tag ^ (((type3 & 1) as u32) << 31)
    } else {
        tag
    };
    Some(DecodedTag {
        type3,
        id,
        is_delete,
        dsize,
        next_ptag,
    })
}

/// Pass 1: verify all CRC-delimited commits in one metadata block and return `(rev, valid_end)`.
fn scan_metadata_block<R: NandBlockReader>(
    reader: &R,
    block: u32,
    block_size: usize,
) -> Result<Option<MetaBlockScan>, StorageError> {
    let mut cursor = BlockCursor::new(reader, block, block_size);
    let mut rev_bytes = [0u8; 4];
    cursor.read_exact(0, &mut rev_bytes)?;
    let rev = u32::from_le_bytes(rev_bytes);

    let mut crc = lfs_crc(0xFFFF_FFFF, &rev_bytes);
    let mut ptag = 0xFFFF_FFFFu32;
    let mut off = 4usize;
    let mut valid_end = 0usize;

    while off + 4 <= block_size {
        let mut raw_bytes = [0u8; 4];
        cursor.read_exact(off, &mut raw_bytes)?;
        let raw_be = u32::from_be_bytes(raw_bytes);
        let Some(dt) = decode_tag(raw_be, ptag) else {
            break;
        };
        let payload_off = off + 4;
        let Some(next_off) = payload_off.checked_add(dt.dsize) else {
            break;
        };
        if next_off > block_size {
            break;
        }

        crc = lfs_crc(crc, &raw_bytes);

        if (dt.type3 & LFS_TYPE_CRC_MASK) == LFS_TYPE_CRC {
            if dt.is_delete || dt.dsize < 4 {
                break;
            }
            let mut crc_word = [0u8; 4];
            cursor.read_exact(payload_off, &mut crc_word)?;
            crc = lfs_crc(crc, &crc_word);
            if crc != 0 {
                // Incomplete or corrupted trailing commit: keep previous valid_end.
                break;
            }
            valid_end = next_off;
            crc = 0xFFFF_FFFF;
        } else if dt.dsize > 0 {
            crc = cursor.crc_range(crc, payload_off, dt.dsize)?;
        }

        ptag = dt.next_ptag;
        off = next_off;
    }

    if valid_end == 0 {
        Ok(None)
    } else {
        Ok(Some(MetaBlockScan {
            block,
            rev,
            valid_end,
        }))
    }
}

/// Select the newer valid metadata block in `pair` using LittleFS modular 32-bit comparison.
fn select_metadata_pair<R: NandBlockReader>(
    reader: &R,
    pair: [u32; 2],
    block_size: usize,
    block_count: u32,
) -> Result<MetaBlockScan, StorageError> {
    if pair[0] >= block_count || pair[1] >= block_count {
        return Err(StorageError::InvalidFormat);
    }
    let s0 = scan_metadata_block(reader, pair[0], block_size)?;
    let s1 = scan_metadata_block(reader, pair[1], block_size)?;

    match (s0, s1) {
        (Some(a), Some(b)) => {
            let cmp = a.rev.wrapping_sub(b.rev) as i32;
            if cmp > 0 || (cmp == 0 && a.valid_end >= b.valid_end) {
                Ok(a)
            } else {
                Ok(b)
            }
        }
        (Some(a), None) => Ok(a),
        (None, Some(b)) => Ok(b),
        (None, None) => Err(StorageError::InvalidFormat),
    }
}

// ============================================================================
// Public File Handle & Read-Only Volume
// ============================================================================

/// Backing storage descriptor for an opened LittleFS v2 regular file.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LfsFileStorage {
    /// Small file stored directly inside a metadata block's `LFS_TYPE_INLINESTRUCT` payload.
    Inline { block: u32, data_off: u32 },
    /// Multi-block file stored as a LittleFS v2 CTZ reverse skip-list starting at `head`.
    Ctz { head: u32 },
}

/// Lightweight handle to an opened file in an [`LfsVolume`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LfsFile {
    /// Logical byte length of the file.
    pub size: u32,
    /// Storage location (inline metadata payload or CTZ skip-list head block).
    pub storage: LfsFileStorage,
}

impl LfsFile {
    /// Logical byte size of this file.
    #[inline]
    pub const fn size(&self) -> u32 {
        self.size
    }

    /// Returns `true` if the file payload is stored inline inside a metadata block.
    #[inline]
    pub const fn is_inline(&self) -> bool {
        matches!(self.storage, LfsFileStorage::Inline { .. })
    }
}

/// Pure-Rust `no_std` Read-Only LittleFS v2 volume.
#[derive(Debug)]
pub struct LfsVolume<R: NandBlockReader> {
    reader: R,
    disk_version: u32,
    block_size: usize,
    block_count: u32,
    name_max: u32,
    file_max: u32,
    attr_max: u32,
    root_rev: u32,
    root_active_block: u32,
}

impl<R: NandBlockReader> LfsVolume<R> {
    /// Mount and validate a LittleFS v2 volume by inspecting the root metadata pair `(0, 1)`.
    pub fn mount(reader: R) -> Result<Self, StorageError> {
        let block_size = reader.block_size();
        let dev_blocks = reader.block_count();
        if block_size < 64 || dev_blocks < 2 {
            return Err(StorageError::InvalidFormat);
        }

        let root = select_metadata_pair(&reader, [0, 1], block_size, dev_blocks)?;
        let mut cursor = BlockCursor::new(&reader, root.block, block_size);

        let mut sb_magic_ok = false;
        let mut sb_raw: Option<[u8; 24]> = None;

        let mut off = 4usize;
        let mut ptag = 0xFFFF_FFFFu32;
        while off + 4 <= root.valid_end {
            let mut raw_bytes = [0u8; 4];
            cursor.read_exact(off, &mut raw_bytes)?;
            let Some(dt) = decode_tag(u32::from_be_bytes(raw_bytes), ptag) else {
                break;
            };
            let payload_off = off + 4;
            let next_off = payload_off + dt.dsize;
            if next_off > root.valid_end {
                break;
            }

            if dt.id == 0 {
                if dt.type3 == LFS_TYPE_SUPERBLOCK
                    && !dt.is_delete
                    && dt.dsize == LFS_SUPERBLOCK_MAGIC.len()
                    && cursor.eq_bytes(payload_off, LFS_SUPERBLOCK_MAGIC)?
                {
                    sb_magic_ok = true;
                } else if dt.type3 == LFS_TYPE_INLINESTRUCT && !dt.is_delete && dt.dsize >= 24 {
                    let mut buf = [0u8; 24];
                    cursor.read_exact(payload_off, &mut buf)?;
                    sb_raw = Some(buf);
                }
            }

            ptag = dt.next_ptag;
            off = next_off;
        }

        let sb = match (sb_magic_ok, sb_raw) {
            (true, Some(sb)) => sb,
            _ => return Err(StorageError::InvalidFormat),
        };

        let disk_version = u32::from_le_bytes([sb[0], sb[1], sb[2], sb[3]]);
        let sb_block_size = u32::from_le_bytes([sb[4], sb[5], sb[6], sb[7]]);
        let sb_block_count = u32::from_le_bytes([sb[8], sb[9], sb[10], sb[11]]);
        let name_max = u32::from_le_bytes([sb[12], sb[13], sb[14], sb[15]]);
        let file_max = u32::from_le_bytes([sb[16], sb[17], sb[18], sb[19]]);
        let attr_max = u32::from_le_bytes([sb[20], sb[21], sb[22], sb[23]]);

        if (disk_version >> 16) != LFS_VERSION_MAJOR {
            return Err(StorageError::InvalidFormat);
        }
        if sb_block_size as usize != block_size {
            return Err(StorageError::InvalidFormat);
        }
        if sb_block_count < 2 || sb_block_count > dev_blocks {
            return Err(StorageError::InvalidFormat);
        }

        Ok(Self {
            reader,
            disk_version,
            block_size,
            block_count: sb_block_count,
            name_max,
            file_max,
            attr_max,
            root_rev: root.rev,
            root_active_block: root.block,
        })
    }

    /// Borrow the underlying [`NandBlockReader`].
    #[inline]
    pub const fn reader(&self) -> &R {
        &self.reader
    }

    /// Consume the volume and return the underlying [`NandBlockReader`].
    #[inline]
    pub fn into_inner(self) -> R {
        self.reader
    }

    /// LittleFS on-disk version word (e.g. `0x0002_0000` for v2.0, `0x0002_0001` for v2.1).
    #[inline]
    pub const fn disk_version(&self) -> u32 {
        self.disk_version
    }

    /// Filesystem block size in bytes.
    #[inline]
    pub const fn block_size(&self) -> usize {
        self.block_size
    }

    /// Number of blocks declared by the superblock.
    #[inline]
    pub const fn block_count(&self) -> u32 {
        self.block_count
    }

    /// Superblock `name_max` limit.
    #[inline]
    pub const fn name_max(&self) -> u32 {
        self.name_max
    }

    /// Superblock `file_max` limit.
    #[inline]
    pub const fn file_max(&self) -> u32 {
        self.file_max
    }

    /// Superblock `attr_max` limit.
    #[inline]
    pub const fn attr_max(&self) -> u32 {
        self.attr_max
    }

    /// Revision count of the active root metadata block.
    #[inline]
    pub const fn root_rev(&self) -> u32 {
        self.root_rev
    }

    /// Active block index (`0` or `1`) selected for the root metadata pair.
    #[inline]
    pub const fn root_active_block(&self) -> u32 {
        self.root_active_block
    }

    /// Open a regular file by name (root filename such as `"SourceHanSansCN_Regular.ttf"`,
    /// or slash-separated path such as `".simulator/wear-0"`).
    pub fn open(&self, filename: &str) -> Result<LfsFile, StorageError> {
        let mut dir_pair = [0u32, 1u32];
        let mut parts = filename.split('/').filter(|s| !s.is_empty()).peekable();
        if parts.peek().is_none() {
            return Err(StorageError::NotFound);
        }

        while let Some(component) = parts.next() {
            let is_last = parts.peek().is_none();
            let (kind, raw_struct) = self.lookup_in_dir(dir_pair, component)?;

            if is_last {
                if kind == LFS_TYPE_DIR {
                    return Err(StorageError::IsDirectory);
                }
                return match raw_struct {
                    Some(RawStruct::Inline {
                        block,
                        data_off,
                        size,
                    }) => Ok(LfsFile {
                        size,
                        storage: LfsFileStorage::Inline { block, data_off },
                    }),
                    Some(RawStruct::Ctz { head, size }) => {
                        if size > 0 && head >= self.block_count {
                            return Err(StorageError::InvalidFormat);
                        }
                        Ok(LfsFile {
                            size,
                            storage: LfsFileStorage::Ctz { head },
                        })
                    }
                    None => Ok(LfsFile {
                        size: 0,
                        storage: LfsFileStorage::Inline {
                            block: 0,
                            data_off: 0,
                        },
                    }),
                    Some(RawStruct::Dir { .. }) => Err(StorageError::IsDirectory),
                };
            } else {
                if kind != LFS_TYPE_DIR {
                    return Err(StorageError::NotFound);
                }
                match raw_struct {
                    Some(RawStruct::Dir { pair }) => dir_pair = pair,
                    _ => return Err(StorageError::InvalidFormat),
                }
            }
        }

        Err(StorageError::NotFound)
    }

    /// Read bytes from `file` starting at byte `offset` into `out`.
    ///
    /// Returns the number of bytes actually read (`0` if `offset >= file.size` or `out` is empty).
    /// Supports arbitrary random-access offsets and cross-block reads across CTZ skip-list chains.
    pub fn read_at(
        &self,
        file: &LfsFile,
        offset: u32,
        out: &mut [u8],
    ) -> Result<usize, StorageError> {
        if offset >= file.size || out.is_empty() {
            return Ok(0);
        }
        let avail_total = (file.size - offset) as usize;
        let to_read = out.len().min(avail_total);

        match file.storage {
            LfsFileStorage::Inline { block, data_off } => {
                let start = (data_off as usize)
                    .checked_add(offset as usize)
                    .ok_or(StorageError::OutOfBounds)?;
                self.reader.read(block, start, &mut out[..to_read])?;
                Ok(to_read)
            }
            LfsFileStorage::Ctz { head } => {
                let (head_idx, _) = ctz_index(self.block_size, file.size - 1);
                let mut pos = offset;
                let mut written = 0usize;

                while written < to_read {
                    let (target_idx, raw_off) = ctz_index(self.block_size, pos);
                    if raw_off >= self.block_size {
                        return Err(StorageError::InvalidFormat);
                    }
                    let blk = self.ctz_find(head, head_idx, target_idx)?;
                    let take = (self.block_size - raw_off).min(to_read - written);
                    self.reader
                        .read(blk, raw_off, &mut out[written..written + take])?;
                    written += take;
                    pos = pos.checked_add(take as u32).ok_or(StorageError::OutOfBounds)?;
                }
                Ok(written)
            }
        }
    }

    /// Enumerate all live entries in the root directory, invoking `f(name, size)` for each entry
    /// (regular files report byte size; subdirectories report `0`).
    pub fn list_root(&self, f: impl FnMut(&str, u32)) {
        let _ = self.try_list_dir_pair([0, 1], f);
    }

    /// Fallible enumeration of all live entries in a directory given by path (`""` or `"/"` for root).
    pub fn list_dir(
        &self,
        path: &str,
        f: impl FnMut(&str, u32),
    ) -> Result<(), StorageError> {
        let mut dir_pair = [0u32, 1u32];
        for component in path.split('/').filter(|s| !s.is_empty()) {
            let (kind, raw_struct) = self.lookup_in_dir(dir_pair, component)?;
            if kind != LFS_TYPE_DIR {
                return Err(StorageError::NotFound);
            }
            match raw_struct {
                Some(RawStruct::Dir { pair }) => dir_pair = pair,
                _ => return Err(StorageError::InvalidFormat),
            }
        }
        self.try_list_dir_pair(dir_pair, f)
    }

    // ------------------------------------------------------------------------
    // Internal Directory & CTZ Helpers
    // ------------------------------------------------------------------------

    fn lookup_in_dir(
        &self,
        start_pair: [u32; 2],
        target_name: &str,
    ) -> Result<(u16, Option<RawStruct>), StorageError> {
        let target_bytes = target_name.as_bytes();
        let mut cur_pair = start_pair;

        for _ in 0..self.block_count {
            let scan =
                select_metadata_pair(&self.reader, cur_pair, self.block_size, self.block_count)?;
            let mut cursor = BlockCursor::new(&self.reader, scan.block, self.block_size);

            let mut best_id: Option<u16> = None;
            let mut best_kind: u16 = 0;
            let mut best_struct: Option<RawStruct> = None;
            let mut tail: Option<(bool, [u32; 2])> = None;

            let mut off = 4usize;
            let mut ptag = 0xFFFF_FFFFu32;

            while off + 4 <= scan.valid_end {
                let mut raw_bytes = [0u8; 4];
                cursor.read_exact(off, &mut raw_bytes)?;
                let Some(dt) = decode_tag(u32::from_be_bytes(raw_bytes), ptag) else {
                    break;
                };
                let payload_off = off + 4;
                let next_off = payload_off + dt.dsize;
                if next_off > scan.valid_end {
                    break;
                }

                let type1 = dt.type3 & LFS_TYPE_NAME_MASK;
                match type1 {
                    LFS_TYPE_SPLICE => {
                        let delta = (dt.type3 & 0xFF) as i8 as i32;
                        if let Some(cur) = best_id {
                            let cur_i = cur as i32;
                            let tid_i = dt.id as i32;
                            if delta < 0 {
                                let del_end = tid_i - delta;
                                if cur_i >= tid_i && cur_i < del_end {
                                    best_id = None;
                                    best_kind = 0;
                                    best_struct = None;
                                } else if cur_i >= del_end {
                                    best_id = Some((cur_i + delta) as u16);
                                }
                            } else if delta > 0 && cur_i >= tid_i {
                                best_id = Some((cur_i + delta) as u16);
                            }
                        }
                    }
                    LFS_TYPE_NAME => {
                        if dt.type3 == LFS_TYPE_REG || dt.type3 == LFS_TYPE_DIR {
                            if dt.is_delete {
                                if best_id == Some(dt.id) {
                                    best_id = None;
                                    best_kind = 0;
                                    best_struct = None;
                                }
                            } else if dt.dsize == target_bytes.len()
                                && cursor.eq_bytes(payload_off, target_bytes)?
                            {
                                if best_id != Some(dt.id) {
                                    best_struct = None;
                                }
                                best_id = Some(dt.id);
                                best_kind = dt.type3;
                            } else if best_id == Some(dt.id) {
                                best_id = None;
                                best_kind = 0;
                                best_struct = None;
                            }
                        }
                    }
                    LFS_TYPE_STRUCT => {
                        if best_id == Some(dt.id) {
                            if dt.is_delete {
                                best_struct = None;
                            } else {
                                best_struct = decode_struct_tag(
                                    &mut cursor,
                                    scan.block,
                                    dt.type3,
                                    payload_off,
                                    dt.dsize,
                                )?;
                            }
                        }
                    }
                    LFS_TYPE_TAIL if dt.id == 0x3FF => {
                        if dt.is_delete {
                            tail = None;
                        } else if dt.dsize == 8 {
                            let mut tbuf = [0u8; 8];
                            cursor.read_exact(payload_off, &mut tbuf)?;
                            let p0 = u32::from_le_bytes([tbuf[0], tbuf[1], tbuf[2], tbuf[3]]);
                            let p1 = u32::from_le_bytes([tbuf[4], tbuf[5], tbuf[6], tbuf[7]]);
                            if p0 == LFS_BLOCK_NULL && p1 == LFS_BLOCK_NULL {
                                tail = None;
                            } else {
                                tail = Some((dt.type3 == LFS_TYPE_HARDTAIL, [p0, p1]));
                            }
                        }
                    }
                    _ => {}
                }

                ptag = dt.next_ptag;
                off = next_off;
            }

            if best_id.is_some() {
                return Ok((best_kind, best_struct));
            }

            // Continue along HARDTAIL (0x601) only; SOFTTAIL (0x600) points to a different dir.
            match tail {
                Some((true, next_pair)) => cur_pair = next_pair,
                _ => return Err(StorageError::NotFound),
            }
        }

        Err(StorageError::InvalidFormat)
    }

    fn try_list_dir_pair(
        &self,
        start_pair: [u32; 2],
        mut f: impl FnMut(&str, u32),
    ) -> Result<(), StorageError> {
        #[derive(Clone, Copy, Default)]
        struct DirSlot {
            name_off: u32,
            size: u32,
            name_len: u16,
            kind: u16,
        }

        let mut cur_pair = start_pair;
        let mut name_buf = [0u8; 256];

        for _ in 0..self.block_count {
            let scan =
                select_metadata_pair(&self.reader, cur_pair, self.block_size, self.block_count)?;
            let mut cursor = BlockCursor::new(&self.reader, scan.block, self.block_size);

            let mut slots = [DirSlot::default(); MAX_LIST_SLOTS];
            let mut tail: Option<(bool, [u32; 2])> = None;

            let mut off = 4usize;
            let mut ptag = 0xFFFF_FFFFu32;

            while off + 4 <= scan.valid_end {
                let mut raw_bytes = [0u8; 4];
                cursor.read_exact(off, &mut raw_bytes)?;
                let Some(dt) = decode_tag(u32::from_be_bytes(raw_bytes), ptag) else {
                    break;
                };
                let payload_off = off + 4;
                let next_off = payload_off + dt.dsize;
                if next_off > scan.valid_end {
                    break;
                }

                let type1 = dt.type3 & LFS_TYPE_NAME_MASK;
                let idx = dt.id as usize;

                match type1 {
                    LFS_TYPE_SPLICE => {
                        let delta = (dt.type3 & 0xFF) as i8 as i32;
                        if delta > 0 {
                            let shift = delta as usize;
                            if idx < MAX_LIST_SLOTS {
                                for i in (idx..MAX_LIST_SLOTS).rev() {
                                    if i + shift < MAX_LIST_SLOTS {
                                        slots[i + shift] = slots[i];
                                    }
                                }
                                let clear_end = (idx + shift).min(MAX_LIST_SLOTS);
                                for slot in &mut slots[idx..clear_end] {
                                    *slot = DirSlot::default();
                                }
                            }
                        } else if delta < 0 {
                            let del = (-delta) as usize;
                            if idx < MAX_LIST_SLOTS {
                                for i in idx..MAX_LIST_SLOTS {
                                    slots[i] = if i + del < MAX_LIST_SLOTS {
                                        slots[i + del]
                                    } else {
                                        DirSlot::default()
                                    };
                                }
                            }
                        }
                    }
                    LFS_TYPE_NAME => {
                        if idx < MAX_LIST_SLOTS {
                            if dt.is_delete {
                                slots[idx] = DirSlot::default();
                            } else if dt.type3 == LFS_TYPE_REG || dt.type3 == LFS_TYPE_DIR {
                                slots[idx].kind = dt.type3;
                                slots[idx].name_off = payload_off as u32;
                                slots[idx].name_len = dt.dsize as u16;
                            } else {
                                slots[idx] = DirSlot::default();
                            }
                        }
                    }
                    LFS_TYPE_STRUCT => {
                        if idx < MAX_LIST_SLOTS {
                            if dt.is_delete {
                                slots[idx].size = 0;
                            } else if let Some(st) = decode_struct_tag(
                                &mut cursor,
                                scan.block,
                                dt.type3,
                                payload_off,
                                dt.dsize,
                            )? {
                                slots[idx].size = match st {
                                    RawStruct::Inline { size, .. } => size,
                                    RawStruct::Ctz { size, .. } => size,
                                    RawStruct::Dir { .. } => 0,
                                };
                            }
                        }
                    }
                    LFS_TYPE_TAIL if dt.id == 0x3FF => {
                        if dt.is_delete {
                            tail = None;
                        } else if dt.dsize == 8 {
                            let mut tbuf = [0u8; 8];
                            cursor.read_exact(payload_off, &mut tbuf)?;
                            let p0 = u32::from_le_bytes([tbuf[0], tbuf[1], tbuf[2], tbuf[3]]);
                            let p1 = u32::from_le_bytes([tbuf[4], tbuf[5], tbuf[6], tbuf[7]]);
                            if p0 == LFS_BLOCK_NULL && p1 == LFS_BLOCK_NULL {
                                tail = None;
                            } else {
                                tail = Some((dt.type3 == LFS_TYPE_HARDTAIL, [p0, p1]));
                            }
                        }
                    }
                    _ => {}
                }

                ptag = dt.next_ptag;
                off = next_off;
            }

            for slot in &slots {
                if slot.kind == LFS_TYPE_REG || slot.kind == LFS_TYPE_DIR {
                    let len = (slot.name_len as usize).min(name_buf.len());
                    cursor.read_exact(slot.name_off as usize, &mut name_buf[..len])?;
                    if let Ok(name) = core::str::from_utf8(&name_buf[..len]) {
                        f(name, slot.size);
                    }
                }
            }

            match tail {
                Some((true, next_pair)) => cur_pair = next_pair,
                _ => return Ok(()),
            }
        }

        Err(StorageError::InvalidFormat)
    }

    /// Traverse the CTZ skip-list backward from `(head_block, head_idx)` down to `target_idx`
    /// in `O(log N)` pointer reads.
    fn ctz_find(
        &self,
        head_block: u32,
        head_idx: u32,
        target_idx: u32,
    ) -> Result<u32, StorageError> {
        if target_idx > head_idx || head_block >= self.block_count {
            return Err(StorageError::InvalidFormat);
        }
        let mut cur_blk = head_block;
        let mut cur_idx = head_idx;

        while cur_idx > target_idx {
            let diff = cur_idx - target_idx;
            // Pointer count in block `cur_idx` is `cur_idx.trailing_zeros() + 1` (indices `0..=ctz`).
            let max_skip = cur_idx.trailing_zeros();
            let want_skip = 31 - diff.leading_zeros();
            let skip = max_skip.min(want_skip);
            let ptr_off = (skip as usize) * 4;
            if ptr_off + 4 > self.block_size {
                return Err(StorageError::InvalidFormat);
            }
            let mut ptr_bytes = [0u8; 4];
            self.reader.read(cur_blk, ptr_off, &mut ptr_bytes)?;
            let next_blk = u32::from_le_bytes(ptr_bytes);
            if next_blk >= self.block_count {
                return Err(StorageError::InvalidFormat);
            }
            cur_blk = next_blk;
            cur_idx -= 1u32 << skip;
        }
        Ok(cur_blk)
    }
}

fn decode_struct_tag<R: NandBlockReader>(
    cursor: &mut BlockCursor<'_, R>,
    block: u32,
    type3: u16,
    payload_off: usize,
    dsize: usize,
) -> Result<Option<RawStruct>, StorageError> {
    match type3 {
        LFS_TYPE_INLINESTRUCT => Ok(Some(RawStruct::Inline {
            block,
            data_off: payload_off as u32,
            size: dsize as u32,
        })),
        LFS_TYPE_CTZSTRUCT => {
            if dsize != 8 {
                return Err(StorageError::InvalidFormat);
            }
            let mut buf = [0u8; 8];
            cursor.read_exact(payload_off, &mut buf)?;
            let head = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let size = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
            Ok(Some(RawStruct::Ctz { head, size }))
        }
        LFS_TYPE_DIRSTRUCT => {
            if dsize != 8 {
                return Err(StorageError::InvalidFormat);
            }
            let mut buf = [0u8; 8];
            cursor.read_exact(payload_off, &mut buf)?;
            let p0 = u32::from_le_bytes([buf[0], buf[1], buf[2], buf[3]]);
            let p1 = u32::from_le_bytes([buf[4], buf[5], buf[6], buf[7]]);
            Ok(Some(RawStruct::Dir { pair: [p0, p1] }))
        }
        _ => Ok(None),
    }
}

/// Compute LittleFS v2 CTZ `(block_index, raw_byte_offset_inside_block)` for logical byte `off`.
///
/// Matches ARMmbed `lfs.c::lfs_ctz_index`: `raw_byte_offset_inside_block` already accounts for
/// the `4 * (ctz(index) + 1)` skip-list pointer bytes at the beginning of each block (`index > 0`).
#[inline]
pub const fn ctz_index(block_size: usize, off: u32) -> (u32, usize) {
    let size = off as u64;
    let b = (block_size as u64) - 8;
    let i0 = size / b;
    if i0 == 0 {
        return (0, off as usize);
    }
    let adj = 4 * (((i0 - 1) as u32).count_ones() as u64 + 2);
    let i = (size - adj) / b;
    let raw_off = size - b * i - 4 * ((i as u32).count_ones() as u64);
    (i as u32, raw_off as usize)
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::PathBuf;
    use std::process::Command;

    #[derive(Debug)]
    struct VecBlockReader {
        data: Vec<u8>,
        block_size: usize,
        block_count: u32,
    }

    impl VecBlockReader {
        fn new(data: Vec<u8>, block_size: usize) -> Self {
            assert_eq!(data.len() % block_size, 0);
            let block_count = (data.len() / block_size) as u32;
            Self {
                data,
                block_size,
                block_count,
            }
        }
    }

    impl NandBlockReader for VecBlockReader {
        fn block_size(&self) -> usize {
            self.block_size
        }

        fn block_count(&self) -> u32 {
            self.block_count
        }

        fn read(&self, block: u32, off: usize, buf: &mut [u8]) -> Result<(), StorageError> {
            if block >= self.block_count {
                return Err(StorageError::OutOfBounds);
            }
            let end = off.checked_add(buf.len()).ok_or(StorageError::OutOfBounds)?;
            if end > self.block_size {
                return Err(StorageError::OutOfBounds);
            }
            let base = (block as usize) * self.block_size + off;
            buf.copy_from_slice(&self.data[base..base + buf.len()]);
            Ok(())
        }
    }

    fn python_exe() -> PathBuf {
        PathBuf::from(r"D:\RayNeoOrange\emulator\.local\companion-win\Scripts\python.exe")
    }

    fn run_python_gen(script: &str, out_path: &std::path::Path) {
        let status = Command::new(python_exe())
            .arg("-c")
            .arg(script)
            .arg(out_path)
            .status()
            .expect("failed to launch companion-win python.exe");
        assert!(status.success(), "python LittleFS image generator failed");
    }

    #[test]
    fn ctz_index_exact_block_boundaries() {
        let bs = 131_072usize;
        assert_eq!(ctz_index(bs, 0), (0, 0));
        assert_eq!(ctz_index(bs, (bs - 1) as u32), (0, bs - 1));
        assert_eq!(ctz_index(bs, bs as u32), (1, 4));
        assert_eq!(ctz_index(bs, (2 * bs - 5) as u32), (1, bs - 1));
        assert_eq!(ctz_index(bs, (2 * bs - 4) as u32), (2, 8));
        assert_eq!(ctz_index(bs, (3 * bs - 13) as u32), (2, bs - 1));
        assert_eq!(ctz_index(bs, (3 * bs - 12) as u32), (3, 4));
        assert_eq!(ctz_index(bs, (4 * bs - 16) as u32), (4, 12));
    }

    #[test]
    fn real_fonts_lfs_byte_for_byte_and_random_access() {
        let font_dir = PathBuf::from(r"D:\RayNeoOrange\emulator\.local\fonts");
        let sh_path = font_dir.join("SourceHanSansCN_Regular.ttf");
        let roboto_path = font_dir.join("RobotoCondensed-Light.ttf");
        let orig_sh = std::fs::read(&sh_path).expect("read SourceHanSansCN_Regular.ttf");
        let orig_roboto = std::fs::read(&roboto_path).expect("read RobotoCondensed-Light.ttf");

        let tmp_img = std::env::temp_dir().join("orange_storage_test_fonts.lfs");
        let gen_script = r#"
import sys
from pathlib import Path
from littlefs import LittleFS

out = Path(sys.argv[1])
fonts = Path(r"D:\RayNeoOrange\emulator\.local\fonts")
fs = LittleFS(block_size=131072, block_count=160, read_size=8192, prog_size=2048,
              cache_size=8192, lookahead_size=32, mount=False)
fs.format()
fs.mount()
for name in ("SourceHanSansCN_Regular.ttf", "RobotoCondensed-Light.ttf"):
    with fs.open(name, "wb") as f:
        f.write((fonts / name).read_bytes())
with fs.open("manifest.txt", "wb") as f:
    f.write(b"RayNeoOrange-Fonts-v2")
fs.unmount()
out.write_bytes(fs.context.buffer)
"#;
        run_python_gen(gen_script, &tmp_img);
        let img = std::fs::read(&tmp_img).expect("read generated fonts.lfs");
        let _ = std::fs::remove_file(&tmp_img);

        assert_eq!(img.len(), 160 * 131_072);

        let vol = LfsVolume::mount(VecBlockReader::new(img, 131_072)).expect("mount fonts.lfs");
        assert_eq!(vol.block_size(), 131_072);
        assert_eq!(vol.block_count(), 160);
        assert_eq!(vol.disk_version() >> 16, 2);

        // Verify list_root
        let mut entries: Vec<(String, u32)> = Vec::new();
        vol.list_root(|name, size| entries.push((name.to_string(), size)));
        entries.sort_by(|a, b| a.0.cmp(&b.0));
        assert_eq!(
            entries,
            vec![
                ("RobotoCondensed-Light.ttf".to_string(), orig_roboto.len() as u32),
                ("SourceHanSansCN_Regular.ttf".to_string(), orig_sh.len() as u32),
                ("manifest.txt".to_string(), 21),
            ]
        );

        // Verify inline file
        let mf = vol.open("manifest.txt").expect("open manifest.txt");
        assert!(mf.is_inline());
        let mut mf_buf = [0u8; 64];
        let n = vol.read_at(&mf, 0, &mut mf_buf).unwrap();
        assert_eq!(&mf_buf[..n], b"RayNeoOrange-Fonts-v2");

        // Verify RobotoCondensed-Light.ttf full read
        let rob = vol.open("RobotoCondensed-Light.ttf").expect("open roboto");
        assert_eq!(rob.size() as usize, orig_roboto.len());
        let mut rob_buf = vec![0u8; orig_roboto.len()];
        let n = vol.read_at(&rob, 0, &mut rob_buf).unwrap();
        assert_eq!(n, orig_roboto.len());
        assert_eq!(rob_buf, orig_roboto);

        // Verify SourceHanSansCN_Regular.ttf (329,368 B -> spans 3 x 128 KiB CTZ blocks!)
        let sh = vol
            .open("SourceHanSansCN_Regular.ttf")
            .expect("open SourceHanSansCN_Regular.ttf");
        assert!(!sh.is_inline());
        assert_eq!(sh.size() as usize, orig_sh.len());

        // 1. Full byte-for-byte read in one shot
        let mut full_sh = vec![0u8; orig_sh.len()];
        let n = vol.read_at(&sh, 0, &mut full_sh).unwrap();
        assert_eq!(n, orig_sh.len());
        assert_eq!(full_sh, orig_sh, "full SourceHanSansCN_Regular.ttf mismatch");

        // 2. Random-access reads straddling every 128 KiB CTZ block boundary
        let probes: &[(usize, usize)] = &[
            (0, 16),
            (131_072 - 17, 64),          // straddles block 0 -> block 1
            (131_072, 32),               // exact start of block 1 (after 4-byte ptr)
            (2 * 131_072 - 4 - 29, 100), // straddles block 1 -> block 2 (after 8-byte ptrs)
            (2 * 131_072 - 4, 4096),     // exact start of block 2
            (orig_sh.len() - 500, 1024), // clipped at EOF
            (orig_sh.len(), 16),         // exact EOF -> 0 bytes
        ];
        for &(off, len) in probes {
            let mut got = vec![0u8; len];
            let read_n = vol.read_at(&sh, off as u32, &mut got).unwrap();
            let expect_end = (off + len).min(orig_sh.len());
            let expect_n = expect_end.saturating_sub(off);
            assert_eq!(read_n, expect_n, "read_n mismatch at off={off}");
            assert_eq!(
                &got[..read_n],
                &orig_sh[off..expect_end],
                "random-access mismatch at off={off} len={len}"
            );
        }

        assert_eq!(vol.open("does_not_exist.ttf"), Err(StorageError::NotFound));
    }

    #[test]
    fn hardtail_splits_deletes_subdirs_and_deep_ctz_skiplist() {
        let tmp_img = std::env::temp_dir().join("orange_storage_test_complex.lfs");
        let gen_script = r#"
import sys
from pathlib import Path
from littlefs import LittleFS

out = Path(sys.argv[1])
fs = LittleFS(block_size=512, block_count=96, read_size=16, prog_size=16,
              cache_size=64, lookahead_size=16, mount=False)
fs.format()
fs.mount()
fs.mkdir("sub")
with fs.open("sub/nested.txt", "wb") as f:
    f.write(b"nested-payload-ok")
# Create 18 files to force root HARDTAIL split, then delete some and overwrite one
for i in range(18):
    with fs.open(f"f_{i:02d}.txt", "wb") as f:
        f.write(f"val_{i:02d}".encode())
fs.remove("f_05.txt")
fs.remove("f_12.txt")
with fs.open("f_00.txt", "wb") as f:
    f.write(b"overwritten-inline-00")
# Deep CTZ file spanning ~36 blocks (512 B blocks -> exercises multi-hop O(log N) skips)
deep = bytes([(i * 73 + (i >> 7) * 19) & 0xFF for i in range(18000)])
with fs.open("deep_ctz.bin", "wb") as f:
    f.write(deep)
fs.unmount()
out.write_bytes(fs.context.buffer)
"#;
        run_python_gen(gen_script, &tmp_img);
        let img = std::fs::read(&tmp_img).expect("read complex.lfs");
        let _ = std::fs::remove_file(&tmp_img);

        let vol = LfsVolume::mount(VecBlockReader::new(img, 512)).expect("mount complex.lfs");

        // Verify overwritten file
        let f0 = vol.open("f_00.txt").unwrap();
        let mut buf = [0u8; 64];
        let n = vol.read_at(&f0, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"overwritten-inline-00");

        // Verify deleted files are absent
        assert_eq!(vol.open("f_05.txt"), Err(StorageError::NotFound));
        assert_eq!(vol.open("f_12.txt"), Err(StorageError::NotFound));

        // Verify files across HARDTAIL continuation pairs
        for i in 1..18 {
            if i == 5 || i == 12 {
                continue;
            }
            let name = format!("f_{i:02}.txt");
            let f = vol.open(&name).unwrap_or_else(|e| panic!("open {name}: {e:?}"));
            let n = vol.read_at(&f, 0, &mut buf).unwrap();
            assert_eq!(&buf[..n], format!("val_{i:02}").as_bytes());
        }

        // Verify subdirectory and IsDirectory error
        assert_eq!(vol.open("sub"), Err(StorageError::IsDirectory));
        let nested = vol.open("sub/nested.txt").unwrap();
        let n = vol.read_at(&nested, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"nested-payload-ok");

        // Verify 36-block deep CTZ file byte-for-byte + chunked random reads
        let expected_deep: Vec<u8> = (0..18000usize)
            .map(|i| ((i * 73 + (i >> 7) * 19) & 0xFF) as u8)
            .collect();
        let deep = vol.open("deep_ctz.bin").unwrap();
        assert_eq!(deep.size() as usize, expected_deep.len());
        let mut got = vec![0u8; expected_deep.len()];
        let n = vol.read_at(&deep, 0, &mut got).unwrap();
        assert_eq!(n, expected_deep.len());
        assert_eq!(got, expected_deep);

        // Verify list_root finds all surviving files across hardtails (not deleted ones)
        let mut listed: Vec<String> = Vec::new();
        vol.list_root(|name, _| listed.push(name.to_string()));
        assert!(listed.contains(&"f_00.txt".to_string()));
        assert!(listed.contains(&"f_17.txt".to_string()));
        assert!(listed.contains(&"deep_ctz.bin".to_string()));
        assert!(!listed.contains(&"f_05.txt".to_string()));
        assert!(!listed.contains(&"f_12.txt".to_string()));
    }

    #[test]
    fn rejects_blank_and_recovers_from_corrupt_trailing_commit() {
        // Completely blank image must fail cleanly
        let blank = vec![0xFFu8; 4 * 4096];
        assert_eq!(
            LfsVolume::mount(VecBlockReader::new(blank, 4096)).unwrap_err(),
            StorageError::InvalidFormat
        );

        // Corrupt the newer root block's trailing commit -> previous commits still work!
        let tmp_img = std::env::temp_dir().join("orange_storage_test_powerloss.lfs");
        let gen_script = r#"
import sys
from pathlib import Path
from littlefs import LittleFS

out = Path(sys.argv[1])
fs = LittleFS(block_size=4096, block_count=8, read_size=256, prog_size=256,
              cache_size=256, lookahead_size=16, mount=False)
fs.format()
fs.mount()
with fs.open("good.txt", "wb") as f:
    f.write(b"committed-ok")
with fs.open("torn.txt", "wb") as f:
    f.write(b"will-be-torn")
fs.unmount()
out.write_bytes(fs.context.buffer)
"#;
        run_python_gen(gen_script, &tmp_img);
        let mut img = std::fs::read(&tmp_img).expect("read powerloss.lfs");
        let _ = std::fs::remove_file(&tmp_img);

        // Find the last non-0xFF commit in block 1 (where torn.txt was committed) and corrupt its CRC
        let blk1 = &mut img[4096..8192];
        let mut last_non_ff = 4096;
        while last_non_ff > 0 && blk1[last_non_ff - 1] == 0xFF {
            last_non_ff -= 1;
        }
        // Flip a byte right inside the last commit's CRC
        blk1[last_non_ff - 1] ^= 0x55;

        let vol = LfsVolume::mount(VecBlockReader::new(img, 4096)).expect("mount after torn commit");
        let good = vol.open("good.txt").expect("good.txt must survive torn trailing commit");
        let mut buf = [0u8; 32];
        let n = vol.read_at(&good, 0, &mut buf).unwrap();
        assert_eq!(&buf[..n], b"committed-ok");
    }

    #[test]
    fn bbt_remapped_nand_font_and_v20_disk_version() {
        use crate::bbt::{
            BBT_MAGIC, BBT_SLOT_SIZE, BBT_VERSION, NAND_FONT_BLOCKS, NAND_FONT_MAP_OFFSET,
            NAND_FONT_START_BLOCK,
        };
        use std::collections::HashMap;

        let font_dir = PathBuf::from(r"D:\RayNeoOrange\emulator\.local\fonts");
        let orig_sh = std::fs::read(font_dir.join("SourceHanSansCN_Regular.ttf")).unwrap();

        let tmp_img = std::env::temp_dir().join("orange_storage_test_fonts_v20.lfs");
        let gen_script = r#"
import sys
from pathlib import Path
from littlefs import LittleFS

out = Path(sys.argv[1])
fonts = Path(r"D:\RayNeoOrange\emulator\.local\fonts")
fs = LittleFS(block_size=131072, block_count=160, read_size=8192, prog_size=2048,
              cache_size=8192, lookahead_size=32, disk_version=0x00020000, mount=False)
fs.format()
fs.mount()
with fs.open("SourceHanSansCN_Regular.ttf", "wb") as f:
    f.write((fonts / "SourceHanSansCN_Regular.ttf").read_bytes())
fs.unmount()
out.write_bytes(fs.context.buffer)
"#;
        run_python_gen(gen_script, &tmp_img);
        let img = std::fs::read(&tmp_img).unwrap();
        let _ = std::fs::remove_file(&tmp_img);

        // Build a mock page-addressed NAND with Block 0 BBT remapping logical blocks 0, 1, 2, 3, 4
        // into spare physical blocks 1004..=1008, while poisoning their original physical blocks!
        let mut pages: HashMap<u32, [u8; PAGE_SIZE]> = HashMap::new();
        let mut slot = [0u8; BBT_SLOT_SIZE];
        slot[0..4].copy_from_slice(&BBT_MAGIC.to_le_bytes());
        slot[4..8].copy_from_slice(&BBT_VERSION.to_le_bytes());
        slot[8..12].copy_from_slice(&7u32.to_le_bytes());
        let mut font_phys = [0u16; NAND_FONT_BLOCKS];
        for (i, p) in font_phys.iter_mut().enumerate() {
            let phys = match i {
                0 => 1004,
                1 => 1005,
                2 => 1006,
                3 => 1007,
                4 => 1008,
                _ => NAND_FONT_START_BLOCK + i as u16,
            };
            *p = phys;
            let off = NAND_FONT_MAP_OFFSET + i * 2;
            slot[off..off + 2].copy_from_slice(&phys.to_le_bytes());
        }
        // Write BBT into Block 0 slot 3 (pages 6, 7)
        let mut p6 = [0u8; PAGE_SIZE];
        p6.copy_from_slice(&slot[..PAGE_SIZE]);
        let mut p7 = [0u8; PAGE_SIZE];
        p7.copy_from_slice(&slot[PAGE_SIZE..]);
        pages.insert(6, p6);
        pages.insert(7, p7);

        // Place every non-blank page of fonts.lfs at its BBT-remapped physical NAND block
        for log_blk in 0..NAND_FONT_BLOCKS {
            let phys_blk = font_phys[log_blk] as u32;
            let blk_slice = &img[log_blk * 131_072..(log_blk + 1) * 131_072];
            for pg in 0..PAGES_PER_BLOCK {
                let ps = &blk_slice[(pg as usize) * PAGE_SIZE..(pg as usize + 1) * PAGE_SIZE];
                if ps.iter().any(|&b| b != 0xFF) {
                    let mut arr = [0u8; PAGE_SIZE];
                    arr.copy_from_slice(ps);
                    pages.insert(phys_blk * PAGES_PER_BLOCK + pg, arr);
                }
            }
        }

        let bbt = NandBbt::load_with(|page, out| {
            if let Some(data) = pages.get(&page) {
                out.copy_from_slice(data);
            } else {
                out.fill(0xFF);
            }
            Ok(())
        })
        .unwrap();
        assert!(bbt.from_flash);
        assert_eq!(bbt.seq, 7);
        assert_eq!(bbt.font_block(0).unwrap(), 1004);
        assert_eq!(bbt.font_block(1).unwrap(), 1005);

        struct MockBbtNandReader<'a> {
            pages: &'a HashMap<u32, [u8; PAGE_SIZE]>,
            bbt: &'a NandBbt,
        }
        impl NandBlockReader for MockBbtNandReader<'_> {
            fn block_size(&self) -> usize {
                BLOCK_SIZE_BYTES as usize
            }
            fn block_count(&self) -> u32 {
                self.bbt.block_count(BbtPartition::Font)
            }
            fn read(&self, block: u32, off: usize, buf: &mut [u8]) -> Result<(), StorageError> {
                let phys = self.bbt.map_block(BbtPartition::Font, block)?;
                let base_page = phys * PAGES_PER_BLOCK;
                let mut cur = off;
                let mut pos = 0;
                while pos < buf.len() {
                    let p = (cur / PAGE_SIZE) as u32;
                    let in_p = cur % PAGE_SIZE;
                    let take = (PAGE_SIZE - in_p).min(buf.len() - pos);
                    if let Some(data) = self.pages.get(&(base_page + p)) {
                        buf[pos..pos + take].copy_from_slice(&data[in_p..in_p + take]);
                    } else {
                        buf[pos..pos + take].fill(0xFF);
                    }
                    cur += take;
                    pos += take;
                }
                Ok(())
            }
        }

        let vol = LfsVolume::mount(MockBbtNandReader {
            pages: &pages,
            bbt: &bbt,
        })
        .expect("mount BBT-remapped v2.0 fonts.lfs");
        assert_eq!(vol.disk_version(), 0x0002_0000);
        let f = vol.open("SourceHanSansCN_Regular.ttf").unwrap();
        let mut out = vec![0u8; orig_sh.len()];
        let n = vol.read_at(&f, 0, &mut out).unwrap();
        assert_eq!(n, orig_sh.len());
        assert_eq!(out, orig_sh);
    }
}
