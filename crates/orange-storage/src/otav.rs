//! RayNeo iO BOOT2 / Recovery `OTAV` validation block (`0x3018_8000`) & `ota_info` (`0x3018_0000`).
//!
//! Layout verified against `recovery-run/flashimage.py`, `recovery-run/chain.py`,
//! `scripts/boot-ap.py`, and `recovery-run/tiny_ap.c`:
//! - `ota_info` (`0x3018_0000`):
//!   - `+0x00`: `ota_info[0]`
//!   - `+0x04`: `ota_info[4]` (`0x5A5A_5A5A` = BOOT2 Slot B `0x0E0000`, else Slot A `0x040000`)
//! - `ota_flag` (`0x3018_8000`):
//!   - `+0x20`: magic `0x4F54_4156` (`"OTAV"`)
//!   - `+0x24`: state (`0x5045_4E44` `"PEND"`, `0x5242_4B21` `"RBK!"`, `0x4144_4F50` `"ADOP"`,
//!     `0xFFFF_FFFF` Idle/Confirmed)
//!   - `+0x28`: `rollback_counter`
//!   - `+0x2C`: `orig_ota_info_0`
//!   - `+0x30`: `orig_ota_info_4`
//!   - `+0x34`: `target_ota_info_4`
//!   - `+0x38`: `boot_attempts` (incremented by BOOT2 on each Trial boot)
//!   - `+0x40`: `nand_slot_tag`
//!   - `+0x44`: `nand_slot_selector` (`0x5A5A_5A5A` = NAND Resource Slot B, else Slot A)

use orange_pac::{mem, read32};

use crate::guard::{RescueWritable, StorageError};
use crate::nor::NorFlash;

/// `OTAV` header magic at `0x3018_8020` (`"OTAV"`).
pub const OTAV_MAGIC: u32 = 0x4F54_4156;
/// State word `"PEND"` (`0x5045_4E44`): Trial boot in progress.
pub const STATE_PEND: u32 = 0x5045_4E44;
/// State word `"RBK!"` (`0x5242_4B21`): Rollback explicitly requested.
pub const STATE_RBK: u32 = 0x5242_4B21;
/// State word `"ADOP"` (`0x4144_4F50`): Firmware adopted.
pub const STATE_ADOP: u32 = 0x4144_4F50;
/// State word `0xFFFF_FFFF`: Confirmed / Idle (when `magic == OTAV_MAGIC`).
pub const STATE_IDLE: u32 = 0xFFFF_FFFF;
/// Active Slot B selector value (`0x5A5A_5A5A`) shared by `ota_info[4]` and OTAV `+0x44`.
pub const SLOT_B_SELECTOR: u32 = 0x5A5A_5A5A;

// Byte offsets inside `ota_flag` (`0x3018_8000`)
pub const OFF_MAGIC: u32 = 0x20;
pub const OFF_STATE: u32 = 0x24;
pub const OFF_ROLLBACK_COUNTER: u32 = 0x28;
pub const OFF_ORIG_OTA_INFO_0: u32 = 0x2C;
pub const OFF_ORIG_OTA_INFO_4: u32 = 0x30;
pub const OFF_TARGET_OTA_INFO_4: u32 = 0x34;
pub const OFF_BOOT_ATTEMPTS: u32 = 0x38;
pub const OFF_NAND_SLOT_TAG: u32 = 0x40;
pub const OFF_NAND_SLOT_SELECTOR: u32 = 0x44;

/// Decoded state of the BOOT2 `OTAV` validation block.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OtaValidationState {
    /// `"PEND"` (`0x5045_4E44`): Running in Trial mode; unconfirmed reset rolls back.
    TrialPending,
    /// `"RBK!"` (`0x5242_4B21`): Explicit rollback requested; BOOT2 restores backup on next boot.
    RollbackRequested,
    /// `"ADOP"` (`0x4144_4F50`): Candidate firmware adopted by BOOT2.
    Adopted,
    /// `0xFFFF_FFFF` with valid `"OTAV"` magic: Confirmed and idle.
    ConfirmedIdle,
    /// Missing `"OTAV"` magic or unrecognized state word.
    BlankOrUnknown,
}

impl OtaValidationState {
    /// Short 4-character diagnostic label matching emulator logs.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::TrialPending => "PEND",
            Self::RollbackRequested => "RBK!",
            Self::Adopted => "ADOP",
            Self::ConfirmedIdle => "IDLE",
            Self::BlankOrUnknown => "NONE",
        }
    }
}

/// Active BOOT2 recovery slot selected by `ota_info[4]` at `0x3018_0004`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Boot2Slot {
    /// First recovery slot (`ota_b` at `0x040000..0x0E0000`, default when `ota_info[4] != 0x5A5A_5A5A`).
    SlotA,
    /// Second recovery slot (`ota` at `0x0E0000..0x180000`, active when `ota_info[4] == 0x5A5A_5A5A`).
    SlotB,
}

impl Boot2Slot {
    /// NOR byte offset of this BOOT2 slot.
    #[inline]
    pub const fn nor_offset(self) -> u32 {
        match self {
            Self::SlotA => 0x0004_0000,
            Self::SlotB => 0x000E_0000,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SlotA => "A",
            Self::SlotB => "B",
        }
    }
}

/// Active NAND resource partition slot (`nand_resource_a` vs `nand_resource_b`)
/// selected by `OTAV +0x44`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum NandResourceSlot {
    /// `nand_resource_a` (NAND pages `0x2840..0x3C40`).
    SlotA,
    /// `nand_resource_b` (NAND pages `0x6040..0x7440`, when `OTAV +0x44 == 0x5A5A_5A5A`).
    SlotB,
}

impl NandResourceSlot {
    /// Starting NAND page index for this resource slot.
    #[inline]
    pub const fn start_page(self) -> u32 {
        match self {
            Self::SlotA => 0x2840,
            Self::SlotB => 0x6040,
        }
    }

    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::SlotA => "A",
            Self::SlotB => "B",
        }
    }
}

/// Parsed snapshot of the RayNeo iO `OTAV` validation block (`0x3018_8000`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct OtaValidationBlock {
    /// `+0x20`: Raw magic word (expected [`OTAV_MAGIC`] = `0x4F54_4156`).
    pub magic: u32,
    /// `+0x24`: Raw state word.
    pub raw_state: u32,
    /// Decoded validation state.
    pub state: OtaValidationState,
    /// `+0x28`: Rollback counter.
    pub rollback_counter: u32,
    /// `+0x2C`: Saved pre-OTA `ota_info[0]`.
    pub orig_ota_info_0: u32,
    /// `+0x30`: Saved pre-OTA `ota_info[4]`.
    pub orig_ota_info_4: u32,
    /// `+0x34`: Target post-OTA `ota_info[4]`.
    pub target_ota_info_4: u32,
    /// `+0x38`: Boot attempts counter maintained by BOOT2.
    pub boot_attempts: u32,
    /// `+0x40`: NAND resource slot marker / tag word.
    pub nand_slot_tag: u32,
    /// `+0x44`: Raw NAND resource active selector (`0x5A5A_5A5A` = Slot B, else Slot A).
    pub nand_slot_selector: u32,
}

impl OtaValidationBlock {
    /// Returns `true` if `+0x20` holds the `"OTAV"` magic (`0x4F54_4156`).
    #[inline]
    pub const fn has_valid_magic(&self) -> bool {
        self.magic == OTAV_MAGIC
    }

    /// Returns `true` if the firmware is currently running an unconfirmed Trial boot (`PEND`).
    #[inline]
    pub const fn is_trial(&self) -> bool {
        matches!(self.state, OtaValidationState::TrialPending)
    }

    /// Active NAND resource partition slot derived from `+0x44`.
    #[inline]
    pub const fn nand_resource_slot(&self) -> NandResourceSlot {
        if self.nand_slot_selector == SLOT_B_SELECTOR {
            NandResourceSlot::SlotB
        } else {
            NandResourceSlot::SlotA
        }
    }

    /// Short string label for `self.state`.
    #[inline]
    pub const fn state_str(&self) -> &'static str {
        self.state.as_str()
    }
}

/// Decode `OtaValidationState` from raw `(magic, raw_state)` words.
#[inline]
pub const fn decode_state(magic: u32, raw_state: u32) -> OtaValidationState {
    if magic != OTAV_MAGIC {
        return OtaValidationState::BlankOrUnknown;
    }
    match raw_state {
        STATE_PEND => OtaValidationState::TrialPending,
        STATE_RBK => OtaValidationState::RollbackRequested,
        STATE_ADOP => OtaValidationState::Adopted,
        STATE_IDLE => OtaValidationState::ConfirmedIdle,
        _ => OtaValidationState::BlankOrUnknown,
    }
}

/// Construct an [`OtaValidationBlock`] from its 9 raw 32-bit fields.
#[inline]
#[allow(clippy::too_many_arguments)]
pub const fn parse_validation_words(
    magic: u32,
    raw_state: u32,
    rollback_counter: u32,
    orig_ota_info_0: u32,
    orig_ota_info_4: u32,
    target_ota_info_4: u32,
    boot_attempts: u32,
    nand_slot_tag: u32,
    nand_slot_selector: u32,
) -> OtaValidationBlock {
    OtaValidationBlock {
        magic,
        raw_state,
        state: decode_state(magic, raw_state),
        rollback_counter,
        orig_ota_info_0,
        orig_ota_info_4,
        target_ota_info_4,
        boot_attempts,
        nand_slot_tag,
        nand_slot_selector,
    }
}

/// Read and parse the live `OTAV` validation block from uncached NOR (`0x3018_8000`).
pub fn read_validation_block() -> OtaValidationBlock {
    let base = mem::OTA_FLAG_UNCACHED;
    unsafe {
        parse_validation_words(
            read32(base + OFF_MAGIC),
            read32(base + OFF_STATE),
            read32(base + OFF_ROLLBACK_COUNTER),
            read32(base + OFF_ORIG_OTA_INFO_0),
            read32(base + OFF_ORIG_OTA_INFO_4),
            read32(base + OFF_TARGET_OTA_INFO_4),
            read32(base + OFF_BOOT_ATTEMPTS),
            read32(base + OFF_NAND_SLOT_TAG),
            read32(base + OFF_NAND_SLOT_SELECTOR),
        )
    }
}

/// Read the raw `(ota_info[0], ota_info[4])` words from uncached NOR (`0x3018_0000`).
#[inline]
pub fn read_ota_info() -> (u32, u32) {
    unsafe {
        (
            read32(mem::OTA_INFO_UNCACHED),
            read32(mem::OTA_INFO_UNCACHED + 4),
        )
    }
}

/// Read the active BOOT2 recovery slot from `ota_info[4]` at `0x3018_0004`.
#[inline]
pub fn read_boot2_slot() -> Boot2Slot {
    let (_, info4) = read_ota_info();
    if info4 == SLOT_B_SELECTOR {
        Boot2Slot::SlotB
    } else {
        Boot2Slot::SlotA
    }
}

/// Safely request recovery / rollback without writing to NOR flash.
///
/// Logs the transition, cuts panel power, sets `AON_SW_BOOTMODE` recovery bits,
/// preserves RAM banks, and resets the BEST1700 SoC into BOOT2 recovery (`soc_reset(true)`).
pub fn request_safe_rollback() -> ! {
    #[cfg(target_arch = "arm")]
    {
        orange_hal::log_println!("[OTAV] Safe rollback requested -> entering BOOT2 recovery");
        orange_boot::soc_reset(true)
    }
    #[cfg(not(target_arch = "arm"))]
    {
        unreachable!("request_safe_rollback is only supported on BEST1700 ARM hardware")
    }
}

/// Rescue-only helper: rewrite the `ota_flag` sector (`0x188000`) with `OTAV` magic and a
/// new state word (`STATE_IDLE` to confirm Trial, or `STATE_RBK` to request rollback from a
/// confirmed image).
///
/// Requires an explicitly unlocked [`NorFlash<RescueWritable>`] and a caller-supplied scratch
/// buffer sized to `nor.sector_size()` (`4096` or `8192` bytes) to avoid hidden stack bloat.
pub fn write_otav_state_rescue(
    nor: &mut NorFlash<RescueWritable>,
    new_state: u32,
    sector_scratch: &mut [u8],
) -> Result<(), StorageError> {
    const OTA_FLAG_OFFSET: u32 = 0x0018_8000;
    let sector_size = nor.sector_size() as usize;
    if sector_scratch.len() < sector_size {
        return Err(StorageError::Unaligned);
    }
    let buf = &mut sector_scratch[..sector_size];
    nor.read_uncached(OTA_FLAG_OFFSET, buf)?;

    buf[OFF_MAGIC as usize..OFF_MAGIC as usize + 4].copy_from_slice(&OTAV_MAGIC.to_le_bytes());
    buf[OFF_STATE as usize..OFF_STATE as usize + 4].copy_from_slice(&new_state.to_le_bytes());

    nor.erase_and_program_sector(OTA_FLAG_OFFSET, buf)
}
