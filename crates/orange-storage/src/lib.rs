#![no_std]
//! Storage & recovery safety subsystem for RayNeoOrange OS on BEST1700 / RayNeo iO.
//!
//! Architecture:
//! - [`guard`]: Compile-time type-state write safety (`ReadOnly` default vs `unsafe` `RescueWritable`)
//!   plus hardwired protection of `BL`, `ota_b`/`ota`, `factory`, `nand_map`, `nand_ota`, `nand_spare`.
//! - [`nor`]: 16 MiB AP SPI NOR controller (`0x4019_0000`) with dual-chip support, uncached reader
//!   (`0x3000_0000`), and full 12-partition BEST1700 table.
//! - [`nand`]: 128 MiB SPI NAND controller (`0x4019_8000`) with `0x13` + `0x03` page reads and
//!   7-partition layout.
//! - [`otav`]: BOOT2 `OTAV` validation block (`0x3018_8000`), `ota_info` slot reader (`0x3018_0000`),
//!   and zero-write `request_safe_rollback()`.
//! - [`factory`]: Read-only V2 factory calibration parser (`0x30FF_C000` / backup `0x30FF_E000`)
//!   with IEEE CRC-32 validation.

pub mod factory;
pub mod guard;
pub mod nand;
pub mod nor;
pub mod otav;

pub use factory::{FactoryIdentity, read_factory_identity};
pub use guard::{
    AP_PARTITION_START, AP_UNIVERSAL_MAX_SIZE, AP_UNIVERSAL_SAFE_END, FlashMode, ReadOnly,
    RescueWritable, StorageError, current_ap_image_end_offset, current_ap_image_size_bytes,
    is_ap_image_size_safe, is_ap_only_ota_safe, unlock_rescue_writes,
};
pub use nand::{NAND_PARTITIONS, NandFlash, NandPartition};
pub use nor::{
    NOR_PARTITIONS, NOR_PARTITIONS_108, NorFlash, NorLayout, NorPartition, decode_nor_layout,
    detect_nor_layout,
};
pub use otav::{
    Boot2Slot, NandResourceSlot, OtaValidationBlock, OtaValidationState, read_boot2_slot,
    read_validation_block, request_safe_rollback,
};

/// Read-only boot-time storage and recovery health snapshot produced by [`audit_storage`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct StorageSummary {
    /// 3-byte AP NOR JEDEC ID (`[0xC8, 0x60, 0x17]` in Renode, `[0xC8, 0x63, 0x17]` on some units).
    pub nor_jedec_id: [u8; 3],
    /// Whether the AP NOR controller is in dual-chip interleaved mode (`+0x204` bit 19).
    pub nor_dual_chip: bool,
    /// Detected 16 MiB AP NOR partition layout (`LegacyPre108`, `VenusOta6_108`, or `Unknown`).
    pub nor_layout: NorLayout,
    /// Boot magic word at start of `ap` partition (`0x3019_0000`, `0xBE57_EC1C` when installed).
    pub ap_boot_magic: u32,
    /// 3-byte SPI NAND JEDEC ID (expected `[0xC8, 0x81, 0xC8]`).
    pub nand_jedec_id: [u8; 3],
    /// Active BOOT2 recovery slot (`ota_info[4]` at `0x3018_0004`).
    pub boot2_slot: Boot2Slot,
    /// Parsed `OTAV` validation block (`0x3018_8000`).
    pub otav: OtaValidationBlock,
    /// Validated V2 factory BT/BLE identity (`0x30FF_C000` / `0x30FF_E000`), if present.
    pub factory: Option<FactoryIdentity>,
}

impl StorageSummary {
    /// Returns `true` if the probed AP NOR JEDEC ID is a recognized 8 MiB/die GigaDevice part.
    #[inline]
    pub const fn nor_ok(&self) -> bool {
        self.nor_jedec_id[0] == 0xC8 && self.nor_jedec_id[2] == 0x17
    }

    /// Returns `true` if the probed SPI NAND JEDEC ID matches GigaDevice `C8 81 C8` (128 MiB).
    #[inline]
    pub const fn nand_ok(&self) -> bool {
        self.nand_jedec_id[0] == nand::EXPECTED_JEDEC_ID[0]
            && self.nand_jedec_id[1] == nand::EXPECTED_JEDEC_ID[1]
            && self.nand_jedec_id[2] == nand::EXPECTED_JEDEC_ID[2]
    }

    /// Returns `true` if the system is currently running an unconfirmed Trial boot (`OTAV PEND`).
    #[inline]
    pub const fn is_trial(&self) -> bool {
        self.otav.is_trial()
    }

    /// Emit a structured single-pass diagnostic summary over UART0 / persistent RAM log.
    pub fn log_report(&self) {
        orange_hal::log_println!(
            "[STOR] NOR ID={:02X} {:02X} {:02X} dual={} layout={} ap_magic=0x{:08X} ap_ota_safe={} | NAND ID={:02X} {:02X} {:02X} ({} MiB)",
            self.nor_jedec_id[0],
            self.nor_jedec_id[1],
            self.nor_jedec_id[2],
            self.nor_dual_chip,
            self.nor_layout.as_str(),
            self.ap_boot_magic,
            guard::is_ap_only_ota_safe(),
            self.nand_jedec_id[0],
            self.nand_jedec_id[1],
            self.nand_jedec_id[2],
            nand::TOTAL_SIZE_BYTES / (1024 * 1024),
        );
        orange_hal::log_println!(
            "[OTAV] state={} attempts={} rbk_cnt={} boot2={} nand_res={}",
            self.otav.state_str(),
            self.otav.boot_attempts,
            self.otav.rollback_counter,
            self.boot2_slot.as_str(),
            self.otav.nand_resource_slot().as_str(),
        );
        if let Some(ref fac) = self.factory {
            let bt_mac = fac.format_bt_mac();
            let ble_mac = fac.format_ble_mac();
            orange_hal::log_println!(
                "[FACT] name='{}' bt={} ble={} crc=0x{:08X} backup={}",
                fac.bt_name.as_str(),
                bt_mac.as_str(),
                ble_mac.as_str(),
                fac.crc32,
                fac.from_backup,
            );
        } else {
            orange_hal::log_println!("[FACT] <blank or invalid V2 factory record>");
        }
    }
}

/// Perform a completely read-only boot audit of NOR, NAND, OTAV validation state, and factory data.
pub fn audit_storage() -> StorageSummary {
    let nor = NorFlash::new();
    let nand = NandFlash::new();

    let nor_dual_chip = nor.is_dual_chip();
    let nor_jedec_id = nor.probe_jedec_id();
    let nor_layout = nor::detect_nor_layout();
    let ap_boot_magic = nor.ap_boot_magic();
    // On real BES1700 silicon at BOOT2 handoff (CMU+0x60 != 0), SPI NAND controller (0x4019_8000)
    // is clock-gated / held in reset; touching 0x4019_800C without enabling NAND CMU clocks stalls
    // the AHB bus. Keep Renode probing intact while avoiding an unclocked bus stall on silicon.
    let nand_jedec_id = if unsafe { orange_pac::read32(orange_pac::base::CMU + 0x060) } == 0 {
        nand.probe_jedec_id()
    } else {
        [0, 0, 0]
    };
    let boot2_slot = otav::read_boot2_slot();
    let otav_block = otav::read_validation_block();
    let factory_id = factory::read_factory_identity();

    StorageSummary {
        nor_jedec_id,
        nor_dual_chip,
        nor_layout,
        ap_boot_magic,
        nand_jedec_id,
        boot2_slot,
        otav: otav_block,
        factory: factory_id,
    }
}
