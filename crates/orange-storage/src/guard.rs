//! Compile-time type-state write safety and hardwired partition protection guards.
//!
//! RayNeo iO smart glasses have no easily accessible wired unbrick port.
//! Therefore, flash write capabilities are **impossible by default** via Rust's type system:
//!
//! - [`ReadOnly`] is the default mode parameter on [`crate::NorFlash`] and [`crate::NandFlash`].
//!   In this mode, erase and program methods do not exist at compile time.
//! - [`RescueWritable`] can ONLY be created via the explicit `unsafe` function
//!   [`unlock_rescue_writes`].
//! - Even when [`RescueWritable`] is unlocked, hardwired runtime guards **unconditionally
//!   refuse** any write/erase touching critical NOR partitions (`BL`, `ota_b`, `ota`, `factory`)
//!   or protected NAND system partitions (`nand_map`, `nand_ota`, `nand_spare`).

use orange_pac::mem;

mod private {
    pub trait Sealed {}
    impl Sealed for super::ReadOnly {}
    impl Sealed for super::RescueWritable {}
}

/// Sealed marker trait for flash access modes ([`ReadOnly`] or [`RescueWritable`]).
pub trait FlashMode: private::Sealed {}

/// Default read-only access mode for all normal and Trial firmware images.
///
/// Flash drivers parameterized by `ReadOnly` only expose probe and read methods;
/// erase and program methods are absent at compile time.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct ReadOnly;

impl FlashMode for ReadOnly {}

/// Capability token granting access to erase/program methods on non-protected regions.
///
/// This type intentionally has a private unit field and does not implement `Copy` or `Clone`,
/// so write authority cannot be forged or silently duplicated.
#[derive(Debug)]
pub struct RescueWritable {
    _priv: (),
}

impl FlashMode for RescueWritable {}

/// Unlock rescue flash write operations by producing a [`RescueWritable`] capability token.
///
/// # Safety
///
/// RayNeo iO has **no easy wired unbrick port**. Writing malformed data to NOR or NAND flash
/// can render the glasses unbootable or corrupt the rollback path.
///
/// The caller MUST guarantee:
/// 1. This is NOT called during an unverified Trial boot unless executing an explicitly
///    audited confirmation or rollback transition.
/// 2. Any caller writing to `ap` (`0x190000..0xB80000`) or `ota_flag` (`0x188000..0x190000`)
///    maintains power-loss safety (validates digests before writing and commits boot magics last).
/// 3. Even with this token, hardwired guards in [`check_nor_write_range`] and
///    [`check_nand_write_pages`] continue to unconditionally reject writes to `BL`,
///    `ota_b`/`ota`, `factory`, `nand_map`, `nand_ota`, and `nand_spare`.
#[inline]
pub unsafe fn unlock_rescue_writes() -> RescueWritable {
    RescueWritable { _priv: () }
}

/// Errors returned by NOR and NAND storage operations.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum StorageError {
    /// Erase or program targeted a hardware-protected region (`BL`, `ota_b`, `ota`, `factory`,
    /// `nand_map`, `nand_ota`, or `nand_spare`).
    WriteProtectedRegion { offset: u32, len: u32 },
    /// Byte offset, length, page index, or block index exceeds physical device capacity.
    OutOfBounds,
    /// Offset or length does not satisfy sector, page, or word alignment requirements.
    Unaligned,
    /// Flash controller timed out waiting for idle, FIFO readiness, or write-in-progress completion.
    Timeout,
    /// Hardware reported an erase or program failure flag (e.g. SPI NAND `E_FAIL` / `P_FAIL`).
    DeviceFault,
    /// Post-program readback did not match the requested payload.
    VerifyFailed,
    /// Invalid or unsupported filesystem / metadata format (e.g. bad superblock or corrupt table).
    InvalidFormat,
    /// Metadata or record CRC checksum validation failed.
    CrcMismatch,
    /// Requested file or directory entry was not found.
    NotFound,
    /// Target path resolved to a directory where a regular file was expected.
    IsDirectory,
}

/// Hardwired write-protected NOR byte ranges `[start, end)`.
///
/// These ranges are refused even when [`RescueWritable`] is unlocked and remain at identical
/// offsets across both pre-1.0.8 legacy layouts (`1.0.4.12`–`1.0.7.22`) and `1.0.8.13` (ROM OTA6):
/// - `BL`: `0x0000_0000..0x0004_0000` (256 KiB first-stage bootloader)
/// - `ota_b` + `ota`: `0x0004_0000..0x0018_0000` (1280 KiB dual BOOT2 recovery slots)
/// - `factory`: `0x00FF_8000..0x0100_0000` (32 KiB tail: misc/bootinfo + factory calibration/MACs)
pub const PROTECTED_NOR_RANGES: [(u32, u32, &str); 3] = [
    (0x0000_0000, 0x0004_0000, "BL"),
    (0x0004_0000, 0x0018_0000, "ota_b/ota"),
    (0x00FF_8000, 0x0100_0000, "factory"),
];

/// Start offset of the `ap` partition in NOR (`0x0019_0000`, identical on legacy and `1.0.8.13`).
pub const AP_PARTITION_START: u32 = 0x0019_0000;
/// Exclusive upper bound of the legacy `ap` partition (`0x00B8_0000`).
///
/// Any AP-only OTA image ending at or below `0x00B8_0000` fits safely on **both**
/// pre-1.0.8 legacy layouts (`ap` ends at `0x00B8_0000`) and `1.0.8.13` ROM OTA6 layouts
/// (`ap` expanded to `0x00D5_0000`) without touching `rn_log`, `data`, `apc1`, or `hifi`.
pub const AP_UNIVERSAL_SAFE_END: u32 = 0x00B8_0000;
/// Maximum AP image size in bytes that is guaranteed safe across both legacy and `1.0.8.13` NOR layouts.
pub const AP_UNIVERSAL_MAX_SIZE: u32 = AP_UNIVERSAL_SAFE_END - AP_PARTITION_START;

/// Returns `true` if a candidate AP image of `image_size_bytes` starting at `0x0019_0000`
/// fits safely below `0x00B8_0000` (valid on BOTH legacy `< 1.0.8` and `1.0.8.13` layouts)
/// and does not overlap any hardwired protected NOR partition.
#[inline]
pub const fn is_ap_image_size_safe(image_size_bytes: u32) -> bool {
    if image_size_bytes == 0 || image_size_bytes > AP_UNIVERSAL_MAX_SIZE {
        return false;
    }
    !is_nor_range_protected(AP_PARTITION_START, image_size_bytes)
}

/// Returns the exclusive NOR byte offset reached by the currently linked AP image.
///
/// On Cortex-M (`target_arch = "arm"`), derives the exact FLASH load end from the linker
/// script symbols `__sidata + (__edata - __sdata) - NOR_XIP_BASE`.
#[inline]
pub fn current_ap_image_end_offset() -> u32 {
    #[cfg(target_arch = "arm")]
    {
        unsafe extern "C" {
            static __sidata: u8;
            static __sdata: u8;
            static __edata: u8;
        }
        let sidata = &raw const __sidata as u32;
        let sdata = &raw const __sdata as u32;
        let edata = &raw const __edata as u32;
        let data_len = edata.saturating_sub(sdata);
        let flash_end = sidata.saturating_add(data_len);
        flash_end.saturating_sub(mem::NOR_XIP_BASE)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        AP_PARTITION_START
    }
}

/// Returns the byte length of the currently linked AP image in NOR flash.
#[inline]
pub fn current_ap_image_size_bytes() -> u32 {
    current_ap_image_end_offset().saturating_sub(AP_PARTITION_START)
}

/// Confirms that our linked AP image resides within `[0x0019_0000, 0x00B8_0000]` and overlaps
/// none of [`PROTECTED_NOR_RANGES`], making AP-only OTA flashing safe on **both**
/// pre-1.0.8 legacy layouts (`1.0.4.12`–`1.0.7.22`) and `1.0.8.13` (ROM OTA6) layouts.
#[inline]
pub fn is_ap_only_ota_safe() -> bool {
    let end_off = current_ap_image_end_offset();
    if !(AP_PARTITION_START..=AP_UNIVERSAL_SAFE_END).contains(&end_off) {
        return false;
    }
    let len = end_off - AP_PARTITION_START;
    !is_nor_range_protected(AP_PARTITION_START, len)
}

/// Hardwired write-protected NAND page ranges `[start_page, end_page)`.
///
/// Refused even when [`RescueWritable`] is unlocked:
/// - `nand_map`: `0x0000..0x0040` (block 0 bad-block & partition map)
/// - `nand_ota`: `0x3C40..0x6040` (known-good stock rollback backup used by BOOT2)
/// - `nand_spare`: `0xFB00..0x10000` (reserved bad-block replacement pool)
pub const PROTECTED_NAND_PAGE_RANGES: [(u32, u32, &str); 3] = [
    (0x0000, 0x0040, "nand_map"),
    (0x3C40, 0x6040, "nand_ota"),
    (0xFB00, 0x1_0000, "nand_spare"),
];

/// Returns `true` if the NOR byte range `[offset, offset + len)` overlaps any
/// hardwired write-protected partition (`BL`, `ota_b`/`ota`, `factory`) or overflows.
#[inline]
pub const fn is_nor_range_protected(offset: u32, len: u32) -> bool {
    let Some(end) = offset.checked_add(len) else {
        return true;
    };
    let mut i = 0;
    while i < PROTECTED_NOR_RANGES.len() {
        let (p_start, p_end, _) = PROTECTED_NOR_RANGES[i];
        let overlaps = if len == 0 {
            offset >= p_start && offset < p_end
        } else {
            offset < p_end && end > p_start
        };
        if overlaps {
            return true;
        }
        i += 1;
    }
    false
}

/// Validates that a NOR write/erase range `[offset, offset + len)` is within the
/// 16 MiB NOR chip and does not touch any hardwired protected partition.
#[inline]
pub const fn check_nor_write_range(offset: u32, len: u32) -> Result<(), StorageError> {
    let Some(end) = offset.checked_add(len) else {
        return Err(StorageError::OutOfBounds);
    };
    if end > mem::NOR_SIZE {
        return Err(StorageError::OutOfBounds);
    }
    if is_nor_range_protected(offset, len) {
        return Err(StorageError::WriteProtectedRegion { offset, len });
    }
    Ok(())
}

/// Returns `true` if the given NAND page index belongs to a protected system partition.
#[inline]
pub const fn is_nand_page_protected(page: u32) -> bool {
    let mut i = 0;
    while i < PROTECTED_NAND_PAGE_RANGES.len() {
        let (p_start, p_end, _) = PROTECTED_NAND_PAGE_RANGES[i];
        if page >= p_start && page < p_end {
            return true;
        }
        i += 1;
    }
    false
}

/// Validates that a NAND page range `[start_page, start_page + page_count)` is within
/// the 65,536-page (128 MiB) device and does not overlap any protected NAND partition.
#[inline]
pub const fn check_nand_write_pages(start_page: u32, page_count: u32) -> Result<(), StorageError> {
    const TOTAL_PAGES: u32 = 65_536;
    let Some(end_page) = start_page.checked_add(page_count) else {
        return Err(StorageError::OutOfBounds);
    };
    if end_page > TOTAL_PAGES {
        return Err(StorageError::OutOfBounds);
    }
    let mut i = 0;
    while i < PROTECTED_NAND_PAGE_RANGES.len() {
        let (p_start, p_end, _) = PROTECTED_NAND_PAGE_RANGES[i];
        let overlaps = if page_count == 0 {
            start_page >= p_start && start_page < p_end
        } else {
            start_page < p_end && end_page > p_start
        };
        if overlaps {
            return Err(StorageError::WriteProtectedRegion {
                offset: start_page,
                len: page_count,
            });
        }
        i += 1;
    }
    Ok(())
}
