//! Read-only Factory Calibration V2 parser (`0x30FF_C000`, backup `0x30FF_E000`).
//!
//! Matches Bestechnic V2 factory BT data (`factory_section_bt_open` / `nvrec_dev_data_open`)
//! and `emulator/scripts/boot-ap.py::virtual_factory_record`:
//! - Record size: `0x2000` (8 KiB)
//! - `+0x000`: Magic + version `0x0002_BA80` (`u32` LE: `NVREC_DEV_MAGIC = 0xBA80`, `ver = 2`)
//! - `+0x12C`: BT section byte length `bt_len` (`0x264` = 612 B in stock / virtual record)
//! - `+0x130`: Standard IEEE 802.3 CRC32 (`zlib.crc32`) over `[0x134 .. 0x134 + bt_len]`
//! - `+0x13C`: BT Classic device name (NUL-terminated string, up to 248 bytes)
//! - `+0x238..0x23E`: BT Classic MAC address (6 bytes, LE wire order)
//! - `+0x240..0x246`: BLE MAC address (6 bytes, LE wire order)
//! - `+0x254`: BLE advertising name (NUL-terminated string, optional)

use core::fmt::Write;
use heapless::String;
use orange_pac::{mem, read8, read32};

/// Expected header magic + version word at `+0x00` (`(2 << 16) | 0xBA80`).
pub const FACTORY_V2_MAGIC: u32 = 0x0002_BA80;
/// Size of one factory calibration record copy (8 KiB).
pub const FACTORY_RECORD_SIZE: u32 = 0x2000;

pub const OFF_MAGIC: u32 = 0x000;
pub const OFF_BT_LEN: u32 = 0x12C;
pub const OFF_BT_CRC: u32 = 0x130;
pub const OFF_BT_DATA: u32 = 0x134;
pub const OFF_BT_NAME: u32 = 0x13C;
pub const OFF_BT_MAC: u32 = 0x238;
pub const OFF_BLE_MAC: u32 = 0x240;
pub const OFF_BLE_NAME: u32 = 0x254;

/// Minimum `bt_len` needed to cover through the end of the BLE MAC (`0x246 - 0x134`).
const MIN_BT_DATA_LEN: u32 = 0x246 - OFF_BT_DATA;
/// Maximum `bt_len` before the secondary calibration block at `+0x800`.
const MAX_BT_DATA_LEN: u32 = 0x800 - OFF_BT_DATA;

/// Standard IEEE 802.3 CRC-32 (`zlib.crc32`) nibble lookup table computed at compile time.
const CRC32_NIBBLE_TABLE: [u32; 16] = make_crc32_nibble_table();

const fn make_crc32_nibble_table() -> [u32; 16] {
    let mut table = [0u32; 16];
    let mut i = 0u32;
    while i < 16 {
        let mut c = i;
        let mut bit = 0;
        while bit < 4 {
            c = if (c & 1) != 0 {
                (c >> 1) ^ 0xEDB8_8320
            } else {
                c >> 1
            };
            bit += 1;
        }
        table[i as usize] = c;
        i += 1;
    }
    table
}

/// Incremental IEEE 802.3 CRC-32 hasher (identical to Python `zlib.crc32`).
#[derive(Debug, Clone, Copy)]
pub struct Crc32 {
    state: u32,
}

impl Default for Crc32 {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl Crc32 {
    #[inline]
    pub const fn new() -> Self {
        Self { state: 0xFFFF_FFFF }
    }

    #[inline]
    pub fn update_byte(&mut self, byte: u8) {
        self.state ^= byte as u32;
        self.state = (self.state >> 4) ^ CRC32_NIBBLE_TABLE[(self.state & 0x0F) as usize];
        self.state = (self.state >> 4) ^ CRC32_NIBBLE_TABLE[(self.state & 0x0F) as usize];
    }

    #[inline]
    pub fn update(&mut self, data: &[u8]) {
        for &b in data {
            self.update_byte(b);
        }
    }

    #[inline]
    pub const fn finalize(self) -> u32 {
        !self.state
    }
}

/// Compute standard IEEE 802.3 CRC-32 (`zlib.crc32`) over a byte slice.
#[inline]
pub fn crc32(data: &[u8]) -> u32 {
    let mut h = Crc32::new();
    h.update(data);
    h.finalize()
}

/// Validated Bluetooth identity parsed from the read-only V2 factory calibration record.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FactoryIdentity {
    /// BT Classic device name (`+0x13C`, NUL-terminated).
    pub bt_name: String<64>,
    /// BLE device name (`+0x254`, NUL-terminated; empty if not populated).
    pub ble_name: String<32>,
    /// BT Classic MAC address (`+0x238..0x23E`, raw little-endian wire order).
    pub bt_mac: [u8; 6],
    /// BLE MAC address (`+0x240..0x246`, raw little-endian wire order).
    pub ble_mac: [u8; 6],
    /// Verified IEEE CRC-32 stored at `+0x130`.
    pub crc32: u32,
    /// `true` if loaded from backup copy (`0x30FF_E000`) instead of primary (`0x30FF_C000`).
    pub from_backup: bool,
}

impl FactoryIdentity {
    /// Format the BT Classic MAC in canonical MSB-first colon-separated hex (`XX:XX:XX:XX:XX:XX`).
    pub fn format_bt_mac(&self) -> String<17> {
        format_mac_le(&self.bt_mac)
    }

    /// Format the BLE MAC in canonical MSB-first colon-separated hex (`XX:XX:XX:XX:XX:XX`).
    pub fn format_ble_mac(&self) -> String<17> {
        format_mac_le(&self.ble_mac)
    }
}

fn format_mac_le(mac: &[u8; 6]) -> String<17> {
    let mut s = String::<17>::new();
    let _ = write!(
        s,
        "{:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
        mac[5], mac[4], mac[3], mac[2], mac[1], mac[0]
    );
    s
}

fn decode_cstr_into<const N: usize>(bytes: &[u8]) -> String<N> {
    let mut end = 0usize;
    while end < bytes.len() && end < N {
        let b = bytes[end];
        if b == 0x00 || b == 0xFF {
            break;
        }
        end += 1;
    }
    let mut out = String::<N>::new();
    if let Ok(valid) = core::str::from_utf8(&bytes[..end]) {
        let _ = out.push_str(valid);
    } else {
        for &b in &bytes[..end] {
            if b.is_ascii_graphic() || b == b' ' {
                let _ = out.push(b as char);
            }
        }
    }
    out
}

/// Read and validate the factory BT/BLE identity from primary (`0x30FF_C000`),
/// falling back to backup (`0x30FF_E000`) if the primary sector is blank or corrupt.
///
/// Returns `None` cleanly when both sectors are blank (`0xFF`) or fail magic/CRC32 checks.
pub fn read_factory_identity() -> Option<FactoryIdentity> {
    read_factory_identity_at(mem::FACTORY_CALIB_BASE, false)
        .or_else(|| read_factory_identity_at(mem::FACTORY_CALIB_BACKUP, true))
}

/// Read and validate a V2 factory record directly from an uncached NOR base address
/// without allocating an 8 KiB stack buffer.
pub fn read_factory_identity_at(base_addr: u32, from_backup: bool) -> Option<FactoryIdentity> {
    let magic = unsafe { read32(base_addr + OFF_MAGIC) };
    if magic != FACTORY_V2_MAGIC {
        return None;
    }

    let bt_len = unsafe { read32(base_addr + OFF_BT_LEN) };
    if !(MIN_BT_DATA_LEN..=MAX_BT_DATA_LEN).contains(&bt_len) {
        return None;
    }

    let expected_crc = unsafe { read32(base_addr + OFF_BT_CRC) };
    let mut hasher = Crc32::new();
    let mut off = 0u32;
    while off < bt_len {
        let b = unsafe { read8(base_addr + OFF_BT_DATA + off) };
        hasher.update_byte(b);
        off += 1;
    }
    let actual_crc = hasher.finalize();
    if actual_crc != expected_crc {
        return None;
    }

    let mut bt_name_raw = [0u8; 64];
    for (i, slot) in bt_name_raw.iter_mut().enumerate() {
        *slot = unsafe { read8(base_addr + OFF_BT_NAME + i as u32) };
    }
    let bt_name = decode_cstr_into::<64>(&bt_name_raw);

    let mut bt_mac = [0u8; 6];
    for (i, slot) in bt_mac.iter_mut().enumerate() {
        *slot = unsafe { read8(base_addr + OFF_BT_MAC + i as u32) };
    }

    let mut ble_mac = [0u8; 6];
    for (i, slot) in ble_mac.iter_mut().enumerate() {
        *slot = unsafe { read8(base_addr + OFF_BLE_MAC + i as u32) };
    }

    let ble_name = if OFF_BT_DATA + bt_len >= OFF_BLE_NAME + 32 {
        let mut ble_name_raw = [0u8; 32];
        for (i, slot) in ble_name_raw.iter_mut().enumerate() {
            *slot = unsafe { read8(base_addr + OFF_BLE_NAME + i as u32) };
        }
        decode_cstr_into::<32>(&ble_name_raw)
    } else {
        String::new()
    };

    Some(FactoryIdentity {
        bt_name,
        ble_name,
        bt_mac,
        ble_mac,
        crc32: actual_crc,
        from_backup,
    })
}

/// Pure-slice parser for an in-memory V2 factory calibration record (at least `0x398` bytes).
pub fn parse_factory_record(record: &[u8], from_backup: bool) -> Option<FactoryIdentity> {
    if record.len() < (OFF_BT_DATA + MIN_BT_DATA_LEN) as usize {
        return None;
    }
    let magic = u32::from_le_bytes(record[0..4].try_into().ok()?);
    if magic != FACTORY_V2_MAGIC {
        return None;
    }
    let bt_len = u32::from_le_bytes(
        record[OFF_BT_LEN as usize..OFF_BT_LEN as usize + 4]
            .try_into()
            .ok()?,
    );
    if !(MIN_BT_DATA_LEN..=MAX_BT_DATA_LEN).contains(&bt_len) {
        return None;
    }
    let data_end = (OFF_BT_DATA + bt_len) as usize;
    if data_end > record.len() {
        return None;
    }
    let expected_crc = u32::from_le_bytes(
        record[OFF_BT_CRC as usize..OFF_BT_CRC as usize + 4]
            .try_into()
            .ok()?,
    );
    let actual_crc = crc32(&record[OFF_BT_DATA as usize..data_end]);
    if actual_crc != expected_crc {
        return None;
    }

    let bt_name = decode_cstr_into::<64>(&record[OFF_BT_NAME as usize..OFF_BT_NAME as usize + 64]);
    let bt_mac: [u8; 6] = record[OFF_BT_MAC as usize..OFF_BT_MAC as usize + 6]
        .try_into()
        .ok()?;
    let ble_mac: [u8; 6] = record[OFF_BLE_MAC as usize..OFF_BLE_MAC as usize + 6]
        .try_into()
        .ok()?;
    let ble_name = if data_end >= (OFF_BLE_NAME + 32) as usize {
        decode_cstr_into::<32>(&record[OFF_BLE_NAME as usize..OFF_BLE_NAME as usize + 32])
    } else {
        String::new()
    };

    Some(FactoryIdentity {
        bt_name,
        ble_name,
        bt_mac,
        ble_mac,
        crc32: actual_crc,
        from_backup,
    })
}
