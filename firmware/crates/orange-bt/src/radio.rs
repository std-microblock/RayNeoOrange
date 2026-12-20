//! Bluetooth radio core bring-up and firmware loader for BEST1700 (`0x6840_0000`).
//!
//! On real BEST1700 silicon (RayNeo iO), the AP enables the BT analog bus mux,
//! antenna switch pins, BT power domain (`0x4008_5030`), clocks and resets,
//! copies the 625,364-byte BT controller program into BT RAM at `0x6840_0000`
//! (seen by the radio core at `0x6040_0000`), writes the radio CPU boot vector
//! (`SP = 0x6800_C258`, `PC = 0x6048_6FBD`) at `0x6800_C180`, releases the BT
//! CPU reset, selects the AP HCI mailbox route (`0x6800_4090 = 1`), and powers
//! the PMU VUSB radio supply (`0x000C |= 0x7C00`).
//!
//! When built with `target/bt_radio.bin` (or `ORANGE_BT_RADIO_BIN`) present and
//! matching 625,364 bytes, `build.rs` sets `cfg(has_bt_radio_blob)` and places
//! the blob into `.bt_radio` in flash. All register writes are also safe under
//! Renode's `best1700-ap.repl` platform model.

use orange_hal::ispi;
use orange_hal::time::delay_ms;
use orange_pac::{mem, modify32, read8, read32, write8, write32};

/// Start address in BT RAM where vendor BT radio firmware is uploaded.
pub const RADIO_LOAD_ADDR: u32 = mem::BT_RADIO_LOAD_ADDR;

/// Maximum firmware region size (`0x6840_0000..0x6880_0000` = 4 MiB).
pub const MAX_RADIO_IMAGE_SIZE: usize = 0x0040_0000;

/// Exact byte length of the compile-time embedded BEST1700 BT radio core program
/// (`613_996` B for Stock `1.0.8.13` / `1.0.7.x`, `625_364` B for Stock `1.0.4.12`).
#[cfg(bt_radio_10813)]
pub const BT_RADIO_BLOB_LEN: usize = 613_996;
#[cfg(not(bt_radio_10813))]
pub const BT_RADIO_BLOB_LEN: usize = 625_364;

/// Default fallback BT radio core initial vector table address (`1.0.4.12`).
pub const BT_RADIO_VECTOR_ADDR: u32 = 0x6800_C180;

/// Default fallback BT radio core initial stack pointer (`1.0.4.12`).
pub const BT_RADIO_STACK_PTR: u32 = 0x6800_C258;

/// Default fallback BT radio core entry point (`1.0.4.12`).
pub const BT_RADIO_ENTRY_ADDR: u32 = 0x6048_6FBD;

/// Coexistence shared block in AON RAM (cleared to 32 zero bytes on startup).
pub const BT_COEX_BLOCK_ADDR: u32 = 0x23C1_FFE0;

/// Byte length of the coexistence block at [`BT_COEX_BLOCK_ADDR`].
pub const BT_COEX_BLOCK_LEN: usize = 32;

/// Shared mailbox interrupt route selector (`1` = route HCI IRQs to AP).
pub const BT_HCI_ROUTE_FLAG_ADDR: u32 = 0x6800_4090;

// Hardware register addresses for BEST1700 BT radio bring-up (docs/hw/bt.md §2)
const IOMUX_ANA_BUS_MUX: u32 = 0x4008_6048;
const IOMUX_ANT_PINMUX: u32 = 0x4008_600C;
const IOMUX_ANT_PULL_UP: u32 = 0x4008_6064;
const IOMUX_ANT_PULL_DN: u32 = 0x4008_606C;
const AON_ANT_CTRL: u32 = 0x23C1_9000;
const GPIO0_OUT_SET: u32 = 0x4008_1000;
const GPIO0_DIR_SET: u32 = 0x4008_1004;

const PSC_BT_PWR_CFG: u32 = 0x4008_5030;
const PSC_BT_PWR_GATE: u32 = 0x4008_5004;
const PSC_RAM_RET_0: u32 = 0x4008_5168;
const PSC_RAM_RET_1: u32 = 0x4008_5174;

const AON_CMU_CLK_EN_0: u32 = 0x4008_0004;
const AON_CMU_BT_CLK_0: u32 = 0x4008_0018;
const AON_CMU_BT_CLK_1: u32 = 0x4008_001C;
const AON_CMU_RAM_RET_24: u32 = 0x4008_0024;
const AON_CMU_RAM_RET_28: u32 = 0x4008_0028;
const AON_CMU_RAM_RET_2C: u32 = 0x4008_002C;
const AON_CMU_RAM_RET_30: u32 = 0x4008_0030;
const AON_CMU_BT_MEM_CFG: u32 = 0x4008_0098;
const AON_CMU_CLK_EN_A0: u32 = 0x4008_00A0;
const AON_CMU_RAM_RET_B0: u32 = 0x4008_00B0;
const AON_CMU_RST_CLR: u32 = 0x4008_00CC;
const AON_CMU_RAM_RET_E8: u32 = 0x4008_00E8;
const AON_CMU_BTC_START_ADDR: u32 = 0x4008_0168;
const AON_CMU_CLK_EN_180: u32 = 0x4008_0180;
const AON_CMU_RST_CLR_194: u32 = 0x4008_0194;

const SYS_CMU_CLK_EN_0: u32 = 0x4000_0000;
const SYS_CMU_RST_CLR_0: u32 = 0x4000_0038;

const BT_CMU_CLK_MODE: u32 = 0x6E03_0008;
const BT_CMU_OSC_CFG: u32 = 0x6E03_002C;
const BT_CMU_PCM_CLK: u32 = 0x6E03_00A8;

const BT_DBG_ACCESS_0: u32 = 0x6E10_2000;
const BT_DBG_ACCESS_1: u32 = 0x6E10_2004;

// PMU type-6/7 VUSB & RF radio supply registers (slave 0)
const PMU_REG_VUSB_EN: u16 = 0x000C;
const PMU_REG_RF_CTRL: u16 = 0x006B;
const PMU_REG_VUSB_LDO_TRIM: u16 = 0x0073;
const PMU_REG_VUSB_ACT: u16 = 0x008A;
const PMU_REG_VUSB_LP: u16 = 0x008B;

/// Static uncached NOR partition carrying `bt_radio.bin` (`0x30B5_0000..0x30BF_0000`, 640 KiB)
/// so Fast Rust BLE OTA updates only rewrite the compact `~160 KiB` Rust OS image.
///
/// Header (16 bytes at `0x30B5_0000`):
/// - `+0x00`: magic `0x4452_5442` (`"BTRD"`)
/// - `+0x04`: `blob_len` (`613_996` for 1.0.8.13 or `625_364` for 1.0.4.12)
/// - `+0x08`: IEEE 802.3 CRC-32 of `blob[0..blob_len]`
/// - `+0x0C`: reserved (`0`)
pub const BTRD_PARTITION_UNCACHED: u32 = 0x30B5_0000;
pub const BTRD_MAGIC: u32 = 0x4452_5442; // "BTRD"
const BTRD_HEADER_LEN: u32 = 16;

// Compile-time embedded BT radio core program placed into flash section `.bt_radio`.
#[cfg(has_bt_radio_blob)]
#[unsafe(link_section = ".bt_radio")]
#[used]
static BT_RADIO_BLOB: [u8; BT_RADIO_BLOB_LEN] = *include_bytes!(env!("ORANGE_BT_RADIO_PATH"));

#[inline]
fn has_valid_btrd_header() -> Option<(u32, u32)> {
    #[cfg(target_arch = "arm")]
    unsafe {
        let magic = read32(BTRD_PARTITION_UNCACHED);
        if magic != BTRD_MAGIC {
            return None;
        }
        let len = read32(BTRD_PARTITION_UNCACHED + 4);
        if len != 613_996 && len != 625_364 {
            return None;
        }
        let expected_crc = read32(BTRD_PARTITION_UNCACHED + 8);
        Some((len, expected_crc))
    }
    #[cfg(not(target_arch = "arm"))]
    {
        None
    }
}

/// Validate and return the static `BTRD` BT radio firmware blob mapped in uncached NOR
/// (`0x30B5_0010..`), verifying magic, supported length, and IEEE 802.3 CRC-32.
pub fn external_btrd_radio_blob() -> Option<&'static [u8]> {
    let (len, expected_crc) = has_valid_btrd_header()?;
    let slice = unsafe {
        core::slice::from_raw_parts(
            (BTRD_PARTITION_UNCACHED + BTRD_HEADER_LEN) as *const u8,
            len as usize,
        )
    };
    if crc32_ieee(slice) == expected_crc {
        Some(slice)
    } else {
        None
    }
}

/// Returns `true` when a BT radio core blob is available (either compile-time embedded in
/// `.bt_radio` or present in the static `BTRD` NOR partition at `0x30B5_0000`).
#[inline]
pub fn has_embedded_radio_blob() -> bool {
    cfg!(has_bt_radio_blob) || has_valid_btrd_header().is_some()
}

/// Returns the active BT radio core firmware slice (preferring compile-time `.bt_radio`,
/// then falling back to the CRC-32-verified static `BTRD` partition at `0x30B5_0000`).
#[inline]
pub fn embedded_radio_blob() -> Option<&'static [u8]> {
    #[cfg(has_bt_radio_blob)]
    {
        Some(&BT_RADIO_BLOB)
    }
    #[cfg(not(has_bt_radio_blob))]
    {
        external_btrd_radio_blob()
    }
}

/// Resulting radio controller mode after [`RadioFirmwareLoader::load`] or
/// [`start_real_silicon_radio`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioMode {
    /// No firmware blob supplied; using an already-running controller or
    /// Renode's virtual `BesBluetooth` HCI controller.
    VirtualController,
    /// Vendor BT radio firmware blob uploaded to `0x6840_0000`.
    LoadedFirmware {
        /// Number of bytes written to BT RAM.
        bytes: usize,
        /// IEEE 802.3 CRC-32 of the uploaded image.
        crc32: u32,
    },
}

/// Errors that can occur when uploading BT radio firmware to BT RAM.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RadioError {
    /// Provided firmware slice was empty.
    EmptyImage,
    /// Provided firmware slice exceeds [`MAX_RADIO_IMAGE_SIZE`].
    ImageTooLarge { len: usize, max: usize },
    /// Readback verification mismatch at the given byte offset.
    VerifyMismatch { offset: usize },
}

/// Factory Bluetooth MAC addresses and optional crystal trim parsed read-only from NOR.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FactoryBtAddresses {
    /// BT Classic BD_ADDR in HCI little-endian wire order.
    pub classic_le: [u8; 6],
    /// BLE BD_ADDR in HCI little-endian wire order.
    pub le_le: [u8; 6],
    /// Optional 9-bit crystal capacitor trim word (if non-zero in factory record).
    pub xtal_trim: Option<u16>,
    /// `true` if loaded from backup copy at `0x30FF_E000`.
    pub from_backup: bool,
}

impl FactoryBtAddresses {
    /// Convert the BLE MAC address to human-readable MSB-first display order.
    #[inline]
    pub const fn le_display(&self) -> [u8; 6] {
        [
            self.le_le[5],
            self.le_le[4],
            self.le_le[3],
            self.le_le[2],
            self.le_le[1],
            self.le_le[0],
        ]
    }

    /// Convert the Classic MAC address to human-readable MSB-first display order.
    #[inline]
    pub const fn classic_display(&self) -> [u8; 6] {
        [
            self.classic_le[5],
            self.classic_le[4],
            self.classic_le[3],
            self.classic_le[2],
            self.classic_le[1],
            self.classic_le[0],
        ]
    }
}

/// Execute the BEST1700 real-silicon Bluetooth radio core startup sequence using
/// the compile-time embedded 625,364-byte `.bt_radio` blob.
///
/// If compiled without `has_bt_radio_blob`, returns `Ok(RadioMode::VirtualController)`
/// without disturbing the BT subsystem.
pub fn start_real_silicon_radio() -> Result<RadioMode, RadioError> {
    match embedded_radio_blob() {
        Some(blob) => start_real_silicon_radio_with_blob(blob),
        None => Ok(RadioMode::VirtualController),
    }
}

/// Execute the complete BEST1700 `btdrv_start_bt` register sequence (`docs/hw/bt.md` §2)
/// with an explicitly supplied BT controller binary blob.
///
/// Safe on both real BEST1700 silicon and Renode (`best1700-ap.repl`).
pub fn start_real_silicon_radio_with_blob(blob: &[u8]) -> Result<RadioMode, RadioError> {
    if blob.is_empty() {
        return Err(RadioError::EmptyImage);
    }

    unsafe {
        // Step 1: Permit the radio core to use the analog bus
        modify32(IOMUX_ANA_BUS_MUX, |v| v & !0x3000);

        // Step 2: Configure RF antenna switch pins (GPIO0 bit 22 high output)
        modify32(AON_ANT_CTRL, |v| v | 0x2);
        modify32(IOMUX_ANT_PINMUX, |v| v & !0x0F00_0000);
        modify32(IOMUX_ANT_PULL_UP, |v| v & !0x0040_0000);
        modify32(IOMUX_ANT_PULL_DN, |v| v & !0x0040_0000);
        write32(GPIO0_OUT_SET, 0x0040_0000);
        write32(GPIO0_DIR_SET, 0x0040_0000);

        // Step 3: Clear 32-byte Wi-Fi/BT coexistence block at 0x23C1_FFE0
        let mut off = 0u32;
        while off < BT_COEX_BLOCK_LEN as u32 {
            write32(BT_COEX_BLOCK_ADDR + off, 0);
            off += 4;
        }

        // Step 4: Keep BT/shared RAM banks retained in sleep without touching BTH/AP bits
        modify32(PSC_RAM_RET_1, |v| v | 0xFFFF);
        modify32(AON_CMU_RAM_RET_B0, |v| v | 0xFFFF);
        modify32(AON_CMU_RAM_RET_E8, |v| v | 0xFFFF);
        modify32(PSC_RAM_RET_0, |v| v | 0xFFFF);
        modify32(AON_CMU_RAM_RET_24, |v| v | 0xFFFF);
        modify32(AON_CMU_RAM_RET_2C, |v| v | 0xFFFF);
        // Touch active/sleep companion words read-modify-write preserving existing bits
        modify32(AON_CMU_RAM_RET_28, |v| v);
        modify32(AON_CMU_RAM_RET_30, |v| v);
        cortex_m::asm::dsb();

        // Step 5: Stepped BT power domain enable (0x4008_5030, key 0xCAFE_xxxx)
        write32(PSC_BT_PWR_CFG, 0xCAFE_03F7);
        cortex_m::asm::dsb();
        delay_ms(1);
        write32(PSC_BT_PWR_CFG, 0xCAFE_02F7);
        cortex_m::asm::dsb();
        delay_ms(1);
        write32(PSC_BT_PWR_CFG, 0xCAFE_02F3);
        cortex_m::asm::dsb();
        write32(PSC_BT_PWR_CFG, 0xCAFE_02F1);
        cortex_m::asm::dsb();
        write32(PSC_BT_PWR_CFG, 0xCAFE_02F0);
        cortex_m::asm::dsb();
        write32(PSC_BT_PWR_GATE, 0);
        cortex_m::asm::dsb();

        // Step 6: Enable BT subsystem clocks and release non-CPU resets
        write32(AON_CMU_CLK_EN_180, 0x10);
        write32(AON_CMU_CLK_EN_0, 0x100);
        write32(AON_CMU_CLK_EN_A0, 0x2000);
        write32(AON_CMU_RST_CLR_194, 0x10);
        write32(AON_CMU_RST_CLR, 0x8);
        write32(SYS_CMU_CLK_EN_0, 0x0080_0000);
        write32(SYS_CMU_RST_CLR_0, 0x0080_0000);
        cortex_m::asm::dsb();

        // Step 7: Configure BT radio clock unit
        modify32(BT_CMU_CLK_MODE, |v| v | 0x200);
        modify32(BT_CMU_OSC_CFG, |v| v | 0x1C0);
        modify32(AON_CMU_BT_CLK_1, |v| v | 0x0008_0000);
        modify32(AON_CMU_BT_CLK_0, |v| v | 0x0200_0000);
        cortex_m::asm::dsb();

        // Step 8: Assign BT SRAM banks to the radio core before copying the program
        modify32(AON_CMU_BT_MEM_CFG, |v| (v & !0xFFC) | 0x554);
        cortex_m::asm::dsb();
    }

    // Parse `{load, end, entry, sp}` from the validated 16-byte BEST1700 BT controller footer
    // (supporting both Stock `1.0.8.13` 613,996 B and `1.0.4.12` 625,364 B blobs).
    let (sp, entry, vec_addr) = parse_radio_boot_vector(blob);

    // Copy BT controller program to 0x6840_0000 + DSB + boundary check
    let mode = RadioFirmwareLoader::load(Some(blob))?;

    unsafe {
        // Step 9: Write {SP, Entry} reset vector at `vec_addr = (sp - 0x80) & !0x7F`
        // matching Stock `1.0.8.13` `hal_cmu_btc_start_cpu` (`0x0010492c`) and release BTC CPU.
        modify32(AON_CMU_BTC_START_ADDR, |v| (v & 0x7F) | vec_addr);
        write32(vec_addr, sp);
        write32(vec_addr + 4, entry | 1);
        cortex_m::asm::dsb();
        write32(AON_CMU_RST_CLR, 0x80);
        cortex_m::asm::dsb();
    }

    // Allow BTC radio core 100 ms to initialize its internal RAM & HCI transport
    delay_ms(100);

    unsafe {
        // Step 10: Enable debug access, select AP mailbox HCI route, enable PCM clock
        write32(BT_DBG_ACCESS_0, 1);
        write32(BT_DBG_ACCESS_1, 2);
        write8(BT_HCI_ROUTE_FLAG_ADDR, 1);
        modify32(BT_CMU_PCM_CLK, |v| v | 1);
        cortex_m::asm::dsb();
    }

    // Step 11: Bring up VUSB + RF supply on PMU type 6/7 (0x18Fx) and settle 2 ms
    enable_pmu_radio_supply();

    // Step 12: Initialize BES1700 2.4 GHz RF transceiver (ISPI SLAVE_RF=2) and digital modem
    // (`btdrv_rf_init` + `btdrv_digital_init` from Stock `1.0.8.13` `btdrv_start_bt`)
    let factory_xtal = read_factory_bt_addresses().and_then(|f| f.xtal_trim);
    crate::rf_init::run_rf_init(factory_xtal);
    crate::rf_init::run_digital_init();

    Ok(mode)
}

/// Extract `(sp, entry, vec_addr)` from a BEST1700 `bt_controller.bin` 16-byte footer,
/// falling back to the `1.0.4.12` defaults if a synthetic/unit-test blob is provided.
fn parse_radio_boot_vector(blob: &[u8]) -> (u32, u32, u32) {
    if blob.len() >= 16 {
        let off = blob.len() - 16;
        let load = u32::from_le_bytes([blob[off], blob[off + 1], blob[off + 2], blob[off + 3]]);
        let end = u32::from_le_bytes([
            blob[off + 4],
            blob[off + 5],
            blob[off + 6],
            blob[off + 7],
        ]);
        let entry = u32::from_le_bytes([
            blob[off + 8],
            blob[off + 9],
            blob[off + 10],
            blob[off + 11],
        ]);
        let sp = u32::from_le_bytes([
            blob[off + 12],
            blob[off + 13],
            blob[off + 14],
            blob[off + 15],
        ]);
        if load == RADIO_LOAD_ADDR
            && end == RADIO_LOAD_ADDR.wrapping_add(blob.len() as u32)
            && (sp & 0xFF00_0000) == 0x6800_0000
            && (entry & 0xFF00_0000) == 0x6000_0000
        {
            let vec_addr = sp.wrapping_sub(0x80) & !0x7F;
            return (sp, entry | 1, vec_addr);
        }
    }
    (BT_RADIO_STACK_PTR, BT_RADIO_ENTRY_ADDR, BT_RADIO_VECTOR_ADDR)
}

/// Configure and enable VUSB radio power on PMU type 6 (`0x18Fx`), preserving chip fuse trim.
fn enable_pmu_radio_supply() {
    let pmu_id = ispi::read_pmu_id();
    if (pmu_id & 0xFFF0) != 0x18F0 {
        return;
    }

    // On real silicon after BOOT2, PMU 0x8A/0x8B hold 0x170 + fuse_corr (range 0x151..=0x18F).
    // Step up by +0x40 in increments of 10 to reach the stock radio supply (0x1B0 + fuse_corr)
    // before enabling the VUSB switch in PMU 0x000C. Under Renode (regs default to 0),
    // the range check skips stepping cleanly.
    let v8a_raw = ispi::read_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_ACT);
    let v8b_raw = ispi::read_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_LP);
    let v8a = v8a_raw & 0x01FF;
    let v8b = v8b_raw & 0x01FF;
    if (0x0151..=0x018F).contains(&v8a) && v8a == v8b {
        let target = v8a + 0x40;
        let mut cur = v8a;
        while cur < target {
            cur = (cur + 10).min(target);
            ispi::write_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_ACT, (v8a_raw & !0x01FF) | cur);
            ispi::write_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_LP, (v8b_raw & !0x01FF) | cur);
            let r73 = ispi::read_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_LDO_TRIM);
            let new73 = (r73 & !(0x01FF << 5)) | ((cur & 0x01FF) << 5);
            ispi::write_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_LDO_TRIM, new73);
        }
    }

    let r0c = ispi::read_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_EN);
    ispi::write_reg(ispi::SLAVE_PMU, PMU_REG_VUSB_EN, r0c | 0x7C00);
    // Stock `1.0.8.13` `0x0011279e`: enable PMU RF rail control bits [9:8] on PMU types 6/7.
    let r6b = ispi::read_reg(ispi::SLAVE_PMU, PMU_REG_RF_CTRL);
    ispi::write_reg(ispi::SLAVE_PMU, PMU_REG_RF_CTRL, r6b | 0x0300);
    delay_ms(2);
}

/// Read-only parser for BEST1700 factory BT/BLE addresses in uncached NOR
/// (`0x30FF_C000` primary, `0x30FF_E000` backup).
///
/// Supports both v1 (`0x0001_BA80`) and v2 (`0x0002_BA80`) records with full
/// IEEE 802.3 CRC-32 validation; never writes to flash.
pub fn read_factory_bt_addresses() -> Option<FactoryBtAddresses> {
    parse_factory_sector(mem::FACTORY_CALIB_BASE, false)
        .or_else(|| parse_factory_sector(mem::FACTORY_CALIB_BACKUP, true))
}

fn parse_factory_sector(base_addr: u32, from_backup: bool) -> Option<FactoryBtAddresses> {
    let hdr = unsafe { read32(base_addr) };
    let magic = (hdr & 0xFFFF) as u16;
    let ver = (hdr >> 16) as u16;
    if magic != 0xBA80 {
        return None;
    }

    let (classic_off, le_off, xtal_off) = match ver {
        1 => {
            let expected_crc = unsafe { read32(base_addr + 0x004) };
            let actual_crc = crc32_mmio(base_addr + 0x008, 0x120);
            if actual_crc != expected_crc {
                return None;
            }
            (0x10Cu32, 0x114u32, 0x124u32)
        }
        2 => {
            let bt_len = unsafe { read32(base_addr + 0x12C) };
            if bt_len == 0 || bt_len > 0x264 || (0x134 + bt_len) > 0x1000 {
                return None;
            }
            if (0x134 + bt_len) < 0x246 {
                return None;
            }
            let expected_crc = unsafe { read32(base_addr + 0x130) };
            let actual_crc = crc32_mmio(base_addr + 0x134, bt_len);
            if actual_crc != expected_crc {
                return None;
            }
            (0x238u32, 0x240u32, 0x250u32)
        }
        _ => return None,
    };

    let mut classic_le = [0u8; 6];
    let mut le_le = [0u8; 6];
    for i in 0..6 {
        classic_le[i] = unsafe { read8(base_addr + classic_off + i as u32) };
        le_le[i] = unsafe { read8(base_addr + le_off + i as u32) };
    }

    // If LE address is blank/zero while classic is valid, derive LE from classic.
    if is_blank_mac(&le_le) && !is_blank_mac(&classic_le) {
        le_le = classic_le;
    }
    if is_blank_mac(&classic_le) && !is_blank_mac(&le_le) {
        classic_le = le_le;
    }
    if is_blank_mac(&le_le) {
        return None;
    }

    let raw_xtal = unsafe {
        let lo = read8(base_addr + xtal_off) as u16;
        let hi = read8(base_addr + xtal_off + 1) as u16;
        lo | (hi << 8)
    };
    let xtal_trim = if raw_xtal != 0 && raw_xtal != 0xFFFF {
        Some(raw_xtal & 0x01FF)
    } else {
        None
    };

    Some(FactoryBtAddresses {
        classic_le,
        le_le,
        xtal_trim,
        from_backup,
    })
}

#[inline]
fn is_blank_mac(mac: &[u8; 6]) -> bool {
    *mac == [0x00; 6] || *mac == [0xFF; 6]
}

fn crc32_mmio(base_addr: u32, len: u32) -> u32 {
    let mut crc = 0xFFFF_FFFFu32;
    let mut off = 0u32;
    while off < len {
        let byte = unsafe { read8(base_addr + off) };
        crc ^= byte as u32;
        for _ in 0..8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
        }
        off += 1;
    }
    !crc
}

/// Helper for uploading an optional vendor BT radio binary blob into BT RAM.
pub struct RadioFirmwareLoader;

impl RadioFirmwareLoader {
    /// Load an optional BT radio firmware image into `0x6840_0000`.
    ///
    /// - Passing `None` leaves BT RAM untouched and returns
    ///   `Ok(RadioMode::VirtualController)` (for Renode or pre-loaded BT ROM).
    /// - Passing `Some(blob)` copies the binary into `0x6840_0000` using
    ///   32-bit word writes followed by a data synchronization barrier (`DSB`),
    ///   and verifies boundary words.
    pub fn load(blob: Option<&[u8]>) -> Result<RadioMode, RadioError> {
        let Some(image) = blob else {
            return Ok(RadioMode::VirtualController);
        };
        Self::upload_bytes(image)?;

        // Quick boundary verification (first & last byte)
        let first = unsafe { read8(RADIO_LOAD_ADDR) };
        if first != image[0] {
            return Err(RadioError::VerifyMismatch { offset: 0 });
        }
        let last_off = image.len() - 1;
        let last = unsafe { read8(RADIO_LOAD_ADDR.wrapping_add(last_off as u32)) };
        if last != image[last_off] {
            return Err(RadioError::VerifyMismatch { offset: last_off });
        }

        Ok(RadioMode::LoadedFirmware {
            bytes: image.len(),
            crc32: crc32_ieee(image),
        })
    }

    /// Upload a BT radio firmware image into `0x6840_0000` and perform a full
    /// byte-for-byte readback check.
    pub fn load_and_verify(image: &[u8]) -> Result<RadioMode, RadioError> {
        Self::upload_bytes(image)?;
        for (offset, &expected) in image.iter().enumerate() {
            let actual = unsafe { read8(RADIO_LOAD_ADDR.wrapping_add(offset as u32)) };
            if actual != expected {
                return Err(RadioError::VerifyMismatch { offset });
            }
        }
        Ok(RadioMode::LoadedFirmware {
            bytes: image.len(),
            crc32: crc32_ieee(image),
        })
    }

    /// Check whether `0x6840_0000` currently holds a non-blank word.
    #[inline]
    pub fn is_image_present() -> bool {
        let w = unsafe { read32(RADIO_LOAD_ADDR) };
        w != 0 && w != 0xFFFF_FFFF
    }

    fn upload_bytes(image: &[u8]) -> Result<(), RadioError> {
        if image.is_empty() {
            return Err(RadioError::EmptyImage);
        }
        if image.len() > MAX_RADIO_IMAGE_SIZE {
            return Err(RadioError::ImageTooLarge {
                len: image.len(),
                max: MAX_RADIO_IMAGE_SIZE,
            });
        }

        let words = image.len() / 4;
        for i in 0..words {
            let off = i * 4;
            let word = u32::from_le_bytes([
                image[off],
                image[off + 1],
                image[off + 2],
                image[off + 3],
            ]);
            unsafe {
                write32(RADIO_LOAD_ADDR.wrapping_add(off as u32), word);
            }
        }
        for (i, &b) in image[words * 4..].iter().enumerate() {
            let off = words * 4 + i;
            unsafe {
                write8(RADIO_LOAD_ADDR.wrapping_add(off as u32), b);
            }
        }
        cortex_m::asm::dsb();
        Ok(())
    }
}

/// Standard IEEE 802.3 CRC-32 (`0xEDB88320` reflected polynomial, nibble-LUT accelerated).
pub fn crc32_ieee(data: &[u8]) -> u32 {
    const TAB: [u32; 16] = [
        0x0000_0000,
        0x1DB7_1064,
        0x3B6E_20C8,
        0x26D9_30AC,
        0x76DC_4190,
        0x6B6B_51F4,
        0x4DB2_6158,
        0x5005_713C,
        0xEDB8_8320,
        0xF00F_9344,
        0xD6D6_A3E8,
        0xCB61_B38C,
        0x9B64_C2B0,
        0x86D3_D2D4,
        0xA00A_E278,
        0xBDBD_F21C,
    ];
    let mut crc = 0xFFFF_FFFFu32;
    for &byte in data {
        crc ^= byte as u32;
        crc = (crc >> 4) ^ TAB[(crc & 0xF) as usize];
        crc = (crc >> 4) ^ TAB[(crc & 0xF) as usize];
    }
    !crc
}
