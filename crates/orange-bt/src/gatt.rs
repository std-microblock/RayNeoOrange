//! Lightweight `no_std` BLE L2CAP + ATT/GATT Peripheral Server for RayNeo `0xB81D`.
//!
//! Operates directly over [`BtTransport`] HCI ACL (`H4 = 0x02`) packets on L2CAP
//! CID `0x0004` (ATT), with automatic ACL start/continuation reassembly on RX and
//! controller-MTU-aware ACL fragmentation on TX.
//!
//! Exposed GATT Attribute Table:
//! - `0x0001`: Primary Service GAP (`0x1800`)
//! - `0x0002` / `0x0003`: Device Name (`0x2A00`) = `"RayNeoOrange"`
//! - `0x0004`: Primary Service GATT (`0x1801`)
//! - `0x0010`: Primary Service RayNeo **`0xB81D`** (end handle `0x0017`)
//! - `0x0011` / `0x0012`: Write Characteristic (`EA8B70D5-2BD3-49AB-9C31-9C38B2C3C4F9`, Write / Write-No-Resp / Read)
//! - `0x0013` / `0x0014`: Notify Characteristic (`7DB3E235-3608-41F3-A03C-955FCBD2EA4B`, Notify)
//! - `0x0015`: CCCD (`0x2902`, enables notifications when client writes `0x0001`)
//! - `0x0016` / `0x0017`: Pairing Info Characteristic (`EA8B60C5-2BD3-49AB-9C31-9D38B1C5C5F9`, Read, 20 bytes)

use crate::hci::{BtError, BtTransport, H4PacketType, MAX_H4_PACKET_SIZE};
use crate::rnlink::{self, FrameDecoder};

/// L2CAP Fixed Channel ID for Attribute Protocol (ATT).
pub const L2CAP_CID_ATT: u16 = 0x0004;
/// L2CAP Fixed Channel ID for LE Signaling.
pub const L2CAP_CID_LE_SIGNALING: u16 = 0x0005;
/// L2CAP Fixed Channel ID for Security Manager Protocol (SMP).
pub const L2CAP_CID_SMP: u16 = 0x0006;

/// Minimum ATT MTU defined by Bluetooth Core Spec.
pub const ATT_MIN_MTU: u16 = 23;
/// Maximum ATT MTU advertised and supported by this server.
pub const ATT_MAX_MTU: u16 = 247;

// GATT Attribute Handles
pub const HANDLE_GAP_SVC: u16 = 0x0001;
pub const HANDLE_DEV_NAME_DECL: u16 = 0x0002;
pub const HANDLE_DEV_NAME_VAL: u16 = 0x0003;
pub const HANDLE_GATT_SVC: u16 = 0x0004;
pub const HANDLE_RNLINK_SVC: u16 = 0x0010;
pub const HANDLE_RNLINK_WRITE_DECL: u16 = 0x0011;
pub const HANDLE_RNLINK_WRITE_VAL: u16 = 0x0012;
pub const HANDLE_RNLINK_NOTIFY_DECL: u16 = 0x0013;
pub const HANDLE_RNLINK_NOTIFY_VAL: u16 = 0x0014;
pub const HANDLE_RNLINK_NOTIFY_CCCD: u16 = 0x0015;
pub const HANDLE_RNLINK_PAIR_DECL: u16 = 0x0016;
pub const HANDLE_RNLINK_PAIR_VAL: u16 = 0x0017;

// Standard 16-bit GATT / ATT UUIDs
const UUID_PRIMARY_SERVICE: u16 = 0x2800;
const UUID_SECONDARY_SERVICE: u16 = 0x2801;
const UUID_CHAR_DECL: u16 = 0x2803;
const UUID_CCCD: u16 = 0x2902;
const UUID_GAP_SERVICE: u16 = 0x1800;
const UUID_GATT_SERVICE: u16 = 0x1801;
const UUID_DEVICE_NAME: u16 = 0x2A00;
const UUID_RAYNEO_SERVICE: u16 = rnlink::SERVICE_UUID_16; // 0xB81D

// Characteristic properties
const PROP_READ: u8 = 0x02;
const PROP_WRITE_NO_RESP: u8 = 0x04;
const PROP_WRITE: u8 = 0x08;
const PROP_NOTIFY: u8 = 0x10;

// ATT Opcodes
const ATT_OP_ERROR_RSP: u8 = 0x01;
const ATT_OP_EXCHANGE_MTU_REQ: u8 = 0x02;
const ATT_OP_EXCHANGE_MTU_RSP: u8 = 0x03;
const ATT_OP_FIND_INFO_REQ: u8 = 0x04;
const ATT_OP_FIND_INFO_RSP: u8 = 0x05;
const ATT_OP_FIND_BY_TYPE_VALUE_REQ: u8 = 0x06;
const ATT_OP_FIND_BY_TYPE_VALUE_RSP: u8 = 0x07;
const ATT_OP_READ_BY_TYPE_REQ: u8 = 0x08;
const ATT_OP_READ_BY_TYPE_RSP: u8 = 0x09;
const ATT_OP_READ_REQ: u8 = 0x0A;
const ATT_OP_READ_RSP: u8 = 0x0B;
const ATT_OP_READ_BLOB_REQ: u8 = 0x0C;
const ATT_OP_READ_BLOB_RSP: u8 = 0x0D;
const ATT_OP_READ_BY_GROUP_TYPE_REQ: u8 = 0x10;
const ATT_OP_READ_BY_GROUP_TYPE_RSP: u8 = 0x11;
const ATT_OP_WRITE_REQ: u8 = 0x12;
const ATT_OP_WRITE_RSP: u8 = 0x13;
pub(crate) const ATT_OP_HANDLE_VALUE_NTF: u8 = 0x1B;
const ATT_OP_HANDLE_VALUE_CFM: u8 = 0x1D;
const ATT_OP_WRITE_CMD: u8 = 0x52;

// ATT Error Codes
const ATT_ERR_INVALID_HANDLE: u8 = 0x01;
const ATT_ERR_READ_NOT_PERMITTED: u8 = 0x02;
const ATT_ERR_WRITE_NOT_PERMITTED: u8 = 0x03;
const ATT_ERR_INVALID_PDU: u8 = 0x04;
const ATT_ERR_REQUEST_NOT_SUPPORTED: u8 = 0x06;
const ATT_ERR_INVALID_OFFSET: u8 = 0x07;
const ATT_ERR_ATTRIBUTE_NOT_FOUND: u8 = 0x0A;
const ATT_ERR_INVALID_ATTR_VALUE_LEN: u8 = 0x0D;
const ATT_ERR_UNSUPPORTED_GROUP_TYPE: u8 = 0x10;

/// Pairing info characteristic UUID (`EA8B60C5-2BD3-49AB-9C31-9D38B1C5C5F9`, big-endian).
pub const CHAR_PAIRING_INFO_UUID: [u8; 16] = [
    0xEA, 0x8B, 0x60, 0xC5, 0x2B, 0xD3, 0x49, 0xAB, 0x9C, 0x31, 0x9D, 0x38, 0xB1, 0xC5, 0xC5, 0xF9,
];

const fn reverse_uuid128(be: [u8; 16]) -> [u8; 16] {
    [
        be[15], be[14], be[13], be[12], be[11], be[10], be[9], be[8], be[7], be[6], be[5], be[4],
        be[3], be[2], be[1], be[0],
    ]
}

// 128-bit UUIDs in Bluetooth ATT little-endian wire byte order
const CHAR_WRITE_UUID_LE: [u8; 16] = reverse_uuid128(rnlink::CHAR_WRITE_UUID);
const CHAR_NOTIFY_UUID_LE: [u8; 16] = reverse_uuid128(rnlink::CHAR_NOTIFY_UUID);
const CHAR_PAIRING_UUID_LE: [u8; 16] = reverse_uuid128(CHAR_PAIRING_INFO_UUID);

const DEFAULT_WRITE_READBACK: &[u8] = b"Hello RAYNEO!";

/// All handles exposed in the GATT attribute table, in strictly ascending order.
const ALL_HANDLES: [u16; 12] = [
    HANDLE_GAP_SVC,
    HANDLE_DEV_NAME_DECL,
    HANDLE_DEV_NAME_VAL,
    HANDLE_GATT_SVC,
    HANDLE_RNLINK_SVC,
    HANDLE_RNLINK_WRITE_DECL,
    HANDLE_RNLINK_WRITE_VAL,
    HANDLE_RNLINK_NOTIFY_DECL,
    HANDLE_RNLINK_NOTIFY_VAL,
    HANDLE_RNLINK_NOTIFY_CCCD,
    HANDLE_RNLINK_PAIR_DECL,
    HANDLE_RNLINK_PAIR_VAL,
];

/// Primary service definitions `(start_handle, end_group_handle, uuid16)`.
const PRIMARY_SERVICES: [(u16, u16, u16); 3] = [
    (HANDLE_GAP_SVC, HANDLE_DEV_NAME_VAL, UUID_GAP_SERVICE),
    (HANDLE_GATT_SVC, HANDLE_GATT_SVC, UUID_GATT_SERVICE),
    (
        HANDLE_RNLINK_SVC,
        HANDLE_RNLINK_PAIR_VAL,
        UUID_RAYNEO_SERVICE,
    ),
];

#[derive(Clone, Copy, PartialEq, Eq)]
enum AttrUuid {
    Uuid16(u16),
    Uuid128([u8; 16]),
}

impl AttrUuid {
    fn from_att_bytes(bytes: &[u8]) -> Option<Self> {
        match bytes.len() {
            2 => Some(Self::Uuid16(u16::from_le_bytes([bytes[0], bytes[1]]))),
            16 => {
                let mut arr = [0u8; 16];
                arr.copy_from_slice(bytes);
                Some(Self::Uuid128(arr))
            }
            _ => None,
        }
    }

    fn matches(self, other: Self) -> bool {
        self == other
    }
}

/// Complete reassembled L2CAP PDU header returned by [`L2capReassembler::push_acl`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ReassembledPdu {
    pub conn_handle: u16,
    pub cid: u16,
    pub len: usize,
}

/// Reassembles fragmented Controller-to-Host HCI ACL (`H4 = 0x02`) packets into
/// complete L2CAP PDUs (supporting both `PB = 2` from real silicon and `PB = 0`
/// from RootCanal, plus `PB = 1` continuations).
pub struct L2capReassembler {
    active: bool,
    conn_handle: u16,
    cid: u16,
    expected_len: usize,
    received: usize,
    buf: [u8; 520],
}

impl L2capReassembler {
    pub const fn new() -> Self {
        Self {
            active: false,
            conn_handle: 0,
            cid: 0,
            expected_len: 0,
            received: 0,
            buf: [0u8; 520],
        }
    }

    pub fn reset(&mut self) {
        self.active = false;
        self.conn_handle = 0;
        self.cid = 0;
        self.expected_len = 0;
        self.received = 0;
    }

    /// Borrow the reassembled payload bytes after [`Self::push_acl`] returns `Some`.
    #[inline]
    pub fn payload(&self, pdu: ReassembledPdu) -> &[u8] {
        &self.buf[..pdu.len]
    }

    /// Feed a raw H4 ACL packet (`h4[0] == 0x02`). Returns `Some(ReassembledPdu)` once
    /// all bytes of the L2CAP PDU have arrived.
    pub fn push_acl(&mut self, h4: &[u8]) -> Option<ReassembledPdu> {
        if h4.len() < 5 || h4[0] != H4PacketType::Acl as u8 {
            return None;
        }
        let hdr = u16::from_le_bytes([h4[1], h4[2]]);
        let conn_handle = hdr & 0x0FFF;
        let pb_flag = (hdr >> 12) & 0x03;
        let acl_len = u16::from_le_bytes([h4[3], h4[4]]) as usize;
        if 5 + acl_len > h4.len() {
            return None;
        }
        let acl_payload = &h4[5..5 + acl_len];

        match pb_flag {
            // Start of L2CAP PDU (BTC real silicon emits PB=2; RootCanal can emit PB=0)
            0 | 2 => {
                if acl_payload.len() < 4 {
                    self.reset();
                    return None;
                }
                let expected = u16::from_le_bytes([acl_payload[0], acl_payload[1]]) as usize;
                let cid = u16::from_le_bytes([acl_payload[2], acl_payload[3]]);
                let body = &acl_payload[4..];
                if expected == 0 || expected > self.buf.len() || body.len() > expected {
                    self.reset();
                    return None;
                }
                self.conn_handle = conn_handle;
                self.cid = cid;
                self.expected_len = expected;
                self.buf[..body.len()].copy_from_slice(body);
                self.received = body.len();
                self.active = true;
            }
            // Continuation fragment
            1 => {
                if !self.active || self.conn_handle != conn_handle {
                    return None;
                }
                let copy_len = acl_payload.len().min(self.expected_len - self.received);
                self.buf[self.received..self.received + copy_len]
                    .copy_from_slice(&acl_payload[..copy_len]);
                self.received += copy_len;
            }
            _ => return None,
        }

        if self.active && self.received >= self.expected_len {
            let done = ReassembledPdu {
                conn_handle: self.conn_handle,
                cid: self.cid,
                len: self.expected_len,
            };
            self.active = false;
            Some(done)
        } else {
            None
        }
    }
}

impl Default for L2capReassembler {
    fn default() -> Self {
        Self::new()
    }
}

/// Outcome of processing one inbound ATT PDU via [`GattServer::handle_att_pdu`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GattAction {
    /// Number of ATT response bytes written into `resp_out` (0 if no ATT response is required).
    pub response_len: usize,
    /// `true` if the client updated the negotiated ATT MTU.
    pub mtu_updated: bool,
    /// `true` if the client toggled the Notify CCCD (`0x0015`).
    pub cccd_updated: bool,
    /// `true` if inbound bytes were written to the RNLink Write characteristic (`0x0012`)
    /// and fed into [`GattServer::rx_decoder_mut`].
    pub rnlink_rx_ready: bool,
}

impl GattAction {
    const NONE: Self = Self {
        response_len: 0,
        mtu_updated: false,
        cccd_updated: false,
        rnlink_rx_ready: false,
    };
}

/// Stateful ATT/GATT Peripheral Server for the RayNeo `0xB81D` RNLink service.
pub struct GattServer {
    mtu: u16,
    cccd: u16,
    device_name: [u8; 24],
    device_name_len: usize,
    /// 6-byte device identity MAC in MSB-first display order (exposed via Pairing Info `0x0017`).
    identity_mac_display: [u8; 6],
    rx_decoder: FrameDecoder<1024>,
}

impl GattServer {
    /// Create a new GATT server with default name `"RayNeoOrange"` and virtual MAC `02:00:00:4E:52:01`.
    pub fn new(device_name: &str, identity_mac_display: [u8; 6]) -> Self {
        let mut s = Self {
            mtu: ATT_MIN_MTU,
            cccd: 0,
            device_name: [0u8; 24],
            device_name_len: 0,
            identity_mac_display,
            rx_decoder: FrameDecoder::new(),
        };
        s.set_device_name(device_name);
        s
    }

    /// Update the GAP Device Name (`0x2A00`, handle `0x0003`).
    pub fn set_device_name(&mut self, name: &str) {
        let bytes = name.as_bytes();
        let len = bytes.len().min(self.device_name.len());
        self.device_name[..len].copy_from_slice(&bytes[..len]);
        self.device_name_len = len;
    }

    /// Update the 6-byte display-order identity MAC exposed on Pairing Info (`0x0017`).
    #[inline]
    pub fn set_identity_mac(&mut self, mac_display: [u8; 6]) {
        self.identity_mac_display = mac_display;
    }

    /// Current 6-byte display-order identity MAC.
    #[inline]
    pub const fn identity_mac(&self) -> [u8; 6] {
        self.identity_mac_display
    }

    /// Reset per-connection ATT state (MTU back to 23, CCCD cleared, RNLink decoder cleared).
    pub fn reset_connection(&mut self) {
        self.mtu = ATT_MIN_MTU;
        self.cccd = 0;
        self.rx_decoder.reset();
    }

    /// Currently negotiated ATT MTU (`23..=247`).
    #[inline]
    pub const fn mtu(&self) -> u16 {
        self.mtu
    }

    /// Returns `true` when the client has subscribed to notifications via CCCD (`0x0015`).
    #[inline]
    pub const fn notifications_enabled(&self) -> bool {
        (self.cccd & 0x0001) != 0
    }

    /// Mutable access to the internal 1 KiB streaming RNLink frame decoder.
    #[inline]
    pub fn rx_decoder_mut(&mut self) -> &mut FrameDecoder<1024> {
        &mut self.rx_decoder
    }

    /// Process an inbound ATT PDU (from L2CAP CID `0x0004`) and optionally write the
    /// ATT response PDU into `resp_out` (must be at least [`ATT_MAX_MTU`] bytes).
    pub fn handle_att_pdu(&mut self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.is_empty() || resp_out.len() < ATT_MIN_MTU as usize {
            return GattAction::NONE;
        }
        let op = pdu[0];
        match op {
            ATT_OP_EXCHANGE_MTU_REQ => self.handle_exchange_mtu(pdu, resp_out),
            ATT_OP_FIND_INFO_REQ => self.handle_find_info(pdu, resp_out),
            ATT_OP_FIND_BY_TYPE_VALUE_REQ => self.handle_find_by_type_value(pdu, resp_out),
            ATT_OP_READ_BY_TYPE_REQ => self.handle_read_by_type(pdu, resp_out),
            ATT_OP_READ_REQ => self.handle_read(pdu, resp_out),
            ATT_OP_READ_BLOB_REQ => self.handle_read_blob(pdu, resp_out),
            ATT_OP_READ_BY_GROUP_TYPE_REQ => self.handle_read_by_group_type(pdu, resp_out),
            ATT_OP_WRITE_REQ => self.handle_write(pdu, false, resp_out),
            ATT_OP_WRITE_CMD => self.handle_write(pdu, true, resp_out),
            ATT_OP_HANDLE_VALUE_CFM => GattAction::NONE,
            _ => {
                // Commands have bit 6 set (0x40) and must not elicit an Error Response.
                if (op & 0x40) != 0 {
                    GattAction::NONE
                } else {
                    GattAction {
                        response_len: write_att_error(
                            resp_out,
                            op,
                            0x0000,
                            ATT_ERR_REQUEST_NOT_SUPPORTED,
                        ),
                        ..GattAction::NONE
                    }
                }
            }
        }
    }

    fn handle_exchange_mtu(&mut self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() != 3 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let client_mtu = u16::from_le_bytes([pdu[1], pdu[2]]);
        self.mtu = client_mtu.clamp(ATT_MIN_MTU, ATT_MAX_MTU);
        let server_mtu = ATT_MAX_MTU.to_le_bytes();
        resp_out[0] = ATT_OP_EXCHANGE_MTU_RSP;
        resp_out[1] = server_mtu[0];
        resp_out[2] = server_mtu[1];
        GattAction {
            response_len: 3,
            mtu_updated: true,
            ..GattAction::NONE
        }
    }

    fn handle_read_by_group_type(&self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() != 7 && pdu.len() != 21 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let start = u16::from_le_bytes([pdu[1], pdu[2]]);
        let end = u16::from_le_bytes([pdu[3], pdu[4]]);
        if start == 0 || start > end {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_INVALID_HANDLE),
                ..GattAction::NONE
            };
        }
        let Some(uuid) = AttrUuid::from_att_bytes(&pdu[5..]) else {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        };

        if uuid == AttrUuid::Uuid16(UUID_SECONDARY_SERVICE) {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_ATTRIBUTE_NOT_FOUND),
                ..GattAction::NONE
            };
        }
        if uuid != AttrUuid::Uuid16(UUID_PRIMARY_SERVICE) {
            return GattAction {
                response_len: write_att_error(
                    resp_out,
                    pdu[0],
                    start,
                    ATT_ERR_UNSUPPORTED_GROUP_TYPE,
                ),
                ..GattAction::NONE
            };
        }

        let max_len = (self.mtu as usize).min(resp_out.len());
        let entry_len = 6usize; // start(2) + end(2) + uuid16(2)
        let mut pos = 2usize;
        for &(svc_start, svc_end, svc_uuid) in &PRIMARY_SERVICES {
            if svc_start < start || svc_start > end {
                continue;
            }
            if pos + entry_len > max_len {
                break;
            }
            resp_out[pos..pos + 2].copy_from_slice(&svc_start.to_le_bytes());
            resp_out[pos + 2..pos + 4].copy_from_slice(&svc_end.to_le_bytes());
            resp_out[pos + 4..pos + 6].copy_from_slice(&svc_uuid.to_le_bytes());
            pos += entry_len;
        }

        if pos == 2 {
            GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_ATTRIBUTE_NOT_FOUND),
                ..GattAction::NONE
            }
        } else {
            resp_out[0] = ATT_OP_READ_BY_GROUP_TYPE_RSP;
            resp_out[1] = entry_len as u8;
            GattAction {
                response_len: pos,
                ..GattAction::NONE
            }
        }
    }

    fn handle_find_by_type_value(&self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() < 7 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let start = u16::from_le_bytes([pdu[1], pdu[2]]);
        let end = u16::from_le_bytes([pdu[3], pdu[4]]);
        let attr_type = u16::from_le_bytes([pdu[5], pdu[6]]);
        let target_val = &pdu[7..];
        if start == 0 || start > end {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_INVALID_HANDLE),
                ..GattAction::NONE
            };
        }

        let max_len = (self.mtu as usize).min(resp_out.len());
        let mut pos = 1usize;
        if attr_type == UUID_PRIMARY_SERVICE && target_val.len() == 2 {
            let want_uuid = u16::from_le_bytes([target_val[0], target_val[1]]);
            for &(svc_start, svc_end, svc_uuid) in &PRIMARY_SERVICES {
                if svc_start < start || svc_start > end || svc_uuid != want_uuid {
                    continue;
                }
                if pos + 4 > max_len {
                    break;
                }
                resp_out[pos..pos + 2].copy_from_slice(&svc_start.to_le_bytes());
                resp_out[pos + 2..pos + 4].copy_from_slice(&svc_end.to_le_bytes());
                pos += 4;
            }
        }

        if pos == 1 {
            GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_ATTRIBUTE_NOT_FOUND),
                ..GattAction::NONE
            }
        } else {
            resp_out[0] = ATT_OP_FIND_BY_TYPE_VALUE_RSP;
            GattAction {
                response_len: pos,
                ..GattAction::NONE
            }
        }
    }

    fn handle_read_by_type(&self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() != 7 && pdu.len() != 21 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let start = u16::from_le_bytes([pdu[1], pdu[2]]);
        let end = u16::from_le_bytes([pdu[3], pdu[4]]);
        if start == 0 || start > end {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_INVALID_HANDLE),
                ..GattAction::NONE
            };
        }
        let Some(target_uuid) = AttrUuid::from_att_bytes(&pdu[5..]) else {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        };

        let max_len = (self.mtu as usize).min(resp_out.len());
        let max_val_len = max_len.saturating_sub(4).min(253);
        let mut first_entry_len: Option<usize> = None;
        let mut pos = 2usize;
        let mut val_buf = [0u8; 32];

        for &handle in &ALL_HANDLES {
            if handle < start {
                continue;
            }
            if handle > end {
                break;
            }
            let Some(attr_uuid) = self.attr_uuid(handle) else {
                continue;
            };
            if !attr_uuid.matches(target_uuid) {
                continue;
            }
            let Some(raw_len) = self.read_attr_value(handle, &mut val_buf) else {
                if first_entry_len.is_none() {
                    return GattAction {
                        response_len: write_att_error(
                            resp_out,
                            pdu[0],
                            handle,
                            ATT_ERR_READ_NOT_PERMITTED,
                        ),
                        ..GattAction::NONE
                    };
                }
                break;
            };

            let copy_len = raw_len.min(max_val_len);
            let entry_len = 2 + copy_len;
            match first_entry_len {
                None => first_entry_len = Some(entry_len),
                Some(expected) if expected != entry_len => break,
                _ => {}
            }
            if pos + entry_len > max_len {
                break;
            }
            resp_out[pos..pos + 2].copy_from_slice(&handle.to_le_bytes());
            resp_out[pos + 2..pos + 2 + copy_len].copy_from_slice(&val_buf[..copy_len]);
            pos += entry_len;
        }

        if let Some(entry_len) = first_entry_len {
            resp_out[0] = ATT_OP_READ_BY_TYPE_RSP;
            resp_out[1] = entry_len as u8;
            GattAction {
                response_len: pos,
                ..GattAction::NONE
            }
        } else {
            GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_ATTRIBUTE_NOT_FOUND),
                ..GattAction::NONE
            }
        }
    }

    fn handle_find_info(&self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() != 5 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let start = u16::from_le_bytes([pdu[1], pdu[2]]);
        let end = u16::from_le_bytes([pdu[3], pdu[4]]);
        if start == 0 || start > end {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_INVALID_HANDLE),
                ..GattAction::NONE
            };
        }

        let max_len = (self.mtu as usize).min(resp_out.len());
        let mut format: Option<u8> = None;
        let mut pos = 2usize;

        for &handle in &ALL_HANDLES {
            if handle < start {
                continue;
            }
            if handle > end {
                break;
            }
            let Some(uuid) = self.attr_uuid(handle) else {
                continue;
            };
            let (entry_fmt, entry_len) = match uuid {
                AttrUuid::Uuid16(_) => (0x01u8, 4usize),
                AttrUuid::Uuid128(_) => (0x02u8, 18usize),
            };
            match format {
                None => format = Some(entry_fmt),
                Some(f) if f != entry_fmt => break,
                _ => {}
            }
            if pos + entry_len > max_len {
                break;
            }
            resp_out[pos..pos + 2].copy_from_slice(&handle.to_le_bytes());
            match uuid {
                AttrUuid::Uuid16(u) => resp_out[pos + 2..pos + 4].copy_from_slice(&u.to_le_bytes()),
                AttrUuid::Uuid128(u) => resp_out[pos + 2..pos + 18].copy_from_slice(&u),
            }
            pos += entry_len;
        }

        if let Some(fmt) = format {
            resp_out[0] = ATT_OP_FIND_INFO_RSP;
            resp_out[1] = fmt;
            GattAction {
                response_len: pos,
                ..GattAction::NONE
            }
        } else {
            GattAction {
                response_len: write_att_error(resp_out, pdu[0], start, ATT_ERR_ATTRIBUTE_NOT_FOUND),
                ..GattAction::NONE
            }
        }
    }

    fn handle_read(&self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() != 3 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let handle = u16::from_le_bytes([pdu[1], pdu[2]]);
        if self.attr_uuid(handle).is_none() {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], handle, ATT_ERR_INVALID_HANDLE),
                ..GattAction::NONE
            };
        }
        let mut val_buf = [0u8; 32];
        let Some(val_len) = self.read_attr_value(handle, &mut val_buf) else {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], handle, ATT_ERR_READ_NOT_PERMITTED),
                ..GattAction::NONE
            };
        };
        let max_copy = (self.mtu as usize).min(resp_out.len()).saturating_sub(1);
        let copy_len = val_len.min(max_copy);
        resp_out[0] = ATT_OP_READ_RSP;
        resp_out[1..1 + copy_len].copy_from_slice(&val_buf[..copy_len]);
        GattAction {
            response_len: 1 + copy_len,
            ..GattAction::NONE
        }
    }

    fn handle_read_blob(&self, pdu: &[u8], resp_out: &mut [u8]) -> GattAction {
        if pdu.len() != 5 {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let handle = u16::from_le_bytes([pdu[1], pdu[2]]);
        let offset = u16::from_le_bytes([pdu[3], pdu[4]]) as usize;
        if self.attr_uuid(handle).is_none() {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], handle, ATT_ERR_INVALID_HANDLE),
                ..GattAction::NONE
            };
        }
        let mut val_buf = [0u8; 32];
        let Some(val_len) = self.read_attr_value(handle, &mut val_buf) else {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], handle, ATT_ERR_READ_NOT_PERMITTED),
                ..GattAction::NONE
            };
        };
        if offset > val_len {
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], handle, ATT_ERR_INVALID_OFFSET),
                ..GattAction::NONE
            };
        }
        let rem = &val_buf[offset..val_len];
        let max_copy = (self.mtu as usize).min(resp_out.len()).saturating_sub(1);
        let copy_len = rem.len().min(max_copy);
        resp_out[0] = ATT_OP_READ_BLOB_RSP;
        resp_out[1..1 + copy_len].copy_from_slice(&rem[..copy_len]);
        GattAction {
            response_len: 1 + copy_len,
            ..GattAction::NONE
        }
    }

    fn handle_write(&mut self, pdu: &[u8], is_cmd: bool, resp_out: &mut [u8]) -> GattAction {
        if pdu.len() < 3 {
            if is_cmd {
                return GattAction::NONE;
            }
            return GattAction {
                response_len: write_att_error(resp_out, pdu[0], 0, ATT_ERR_INVALID_PDU),
                ..GattAction::NONE
            };
        }
        let handle = u16::from_le_bytes([pdu[1], pdu[2]]);
        let data = &pdu[3..];

        match handle {
            HANDLE_RNLINK_NOTIFY_CCCD => {
                if data.len() != 2 {
                    if is_cmd {
                        return GattAction::NONE;
                    }
                    return GattAction {
                        response_len: write_att_error(
                            resp_out,
                            pdu[0],
                            handle,
                            ATT_ERR_INVALID_ATTR_VALUE_LEN,
                        ),
                        ..GattAction::NONE
                    };
                }
                self.cccd = u16::from_le_bytes([data[0], data[1]]);
                let response_len = if is_cmd {
                    0
                } else {
                    resp_out[0] = ATT_OP_WRITE_RSP;
                    1
                };
                GattAction {
                    response_len,
                    cccd_updated: true,
                    ..GattAction::NONE
                }
            }
            HANDLE_RNLINK_WRITE_VAL => {
                if !data.is_empty() && self.rx_decoder.push(data).is_err() {
                    // Recover from stale partial frame by resetting and storing the fresh chunk.
                    self.rx_decoder.reset();
                    let _ = self.rx_decoder.push(data);
                }
                let response_len = if is_cmd {
                    0
                } else {
                    resp_out[0] = ATT_OP_WRITE_RSP;
                    1
                };
                GattAction {
                    response_len,
                    rnlink_rx_ready: !data.is_empty(),
                    ..GattAction::NONE
                }
            }
            _ => {
                if is_cmd {
                    GattAction::NONE
                } else {
                    let err = if self.attr_uuid(handle).is_some() {
                        ATT_ERR_WRITE_NOT_PERMITTED
                    } else {
                        ATT_ERR_INVALID_HANDLE
                    };
                    GattAction {
                        response_len: write_att_error(resp_out, pdu[0], handle, err),
                        ..GattAction::NONE
                    }
                }
            }
        }
    }

    fn attr_uuid(&self, handle: u16) -> Option<AttrUuid> {
        match handle {
            HANDLE_GAP_SVC | HANDLE_GATT_SVC | HANDLE_RNLINK_SVC => {
                Some(AttrUuid::Uuid16(UUID_PRIMARY_SERVICE))
            }
            HANDLE_DEV_NAME_DECL
            | HANDLE_RNLINK_WRITE_DECL
            | HANDLE_RNLINK_NOTIFY_DECL
            | HANDLE_RNLINK_PAIR_DECL => Some(AttrUuid::Uuid16(UUID_CHAR_DECL)),
            HANDLE_DEV_NAME_VAL => Some(AttrUuid::Uuid16(UUID_DEVICE_NAME)),
            HANDLE_RNLINK_WRITE_VAL => Some(AttrUuid::Uuid128(CHAR_WRITE_UUID_LE)),
            HANDLE_RNLINK_NOTIFY_VAL => Some(AttrUuid::Uuid128(CHAR_NOTIFY_UUID_LE)),
            HANDLE_RNLINK_NOTIFY_CCCD => Some(AttrUuid::Uuid16(UUID_CCCD)),
            HANDLE_RNLINK_PAIR_VAL => Some(AttrUuid::Uuid128(CHAR_PAIRING_UUID_LE)),
            _ => None,
        }
    }

    fn read_attr_value(&self, handle: u16, out: &mut [u8; 32]) -> Option<usize> {
        match handle {
            HANDLE_GAP_SVC => {
                out[..2].copy_from_slice(&UUID_GAP_SERVICE.to_le_bytes());
                Some(2)
            }
            HANDLE_DEV_NAME_DECL => {
                out[0] = PROP_READ;
                out[1..3].copy_from_slice(&HANDLE_DEV_NAME_VAL.to_le_bytes());
                out[3..5].copy_from_slice(&UUID_DEVICE_NAME.to_le_bytes());
                Some(5)
            }
            HANDLE_DEV_NAME_VAL => {
                out[..self.device_name_len]
                    .copy_from_slice(&self.device_name[..self.device_name_len]);
                Some(self.device_name_len)
            }
            HANDLE_GATT_SVC => {
                out[..2].copy_from_slice(&UUID_GATT_SERVICE.to_le_bytes());
                Some(2)
            }
            HANDLE_RNLINK_SVC => {
                out[..2].copy_from_slice(&UUID_RAYNEO_SERVICE.to_le_bytes());
                Some(2)
            }
            HANDLE_RNLINK_WRITE_DECL => {
                out[0] = PROP_READ | PROP_WRITE_NO_RESP | PROP_WRITE;
                out[1..3].copy_from_slice(&HANDLE_RNLINK_WRITE_VAL.to_le_bytes());
                out[3..19].copy_from_slice(&CHAR_WRITE_UUID_LE);
                Some(19)
            }
            HANDLE_RNLINK_WRITE_VAL => {
                let len = DEFAULT_WRITE_READBACK.len();
                out[..len].copy_from_slice(DEFAULT_WRITE_READBACK);
                Some(len)
            }
            HANDLE_RNLINK_NOTIFY_DECL => {
                out[0] = PROP_NOTIFY;
                out[1..3].copy_from_slice(&HANDLE_RNLINK_NOTIFY_VAL.to_le_bytes());
                out[3..19].copy_from_slice(&CHAR_NOTIFY_UUID_LE);
                Some(19)
            }
            HANDLE_RNLINK_NOTIFY_VAL => None, // Notify-only characteristic
            HANDLE_RNLINK_NOTIFY_CCCD => {
                out[..2].copy_from_slice(&self.cccd.to_le_bytes());
                Some(2)
            }
            HANDLE_RNLINK_PAIR_DECL => {
                out[0] = PROP_READ;
                out[1..3].copy_from_slice(&HANDLE_RNLINK_PAIR_VAL.to_le_bytes());
                out[3..19].copy_from_slice(&CHAR_PAIRING_UUID_LE);
                Some(19)
            }
            HANDLE_RNLINK_PAIR_VAL => {
                // 20-byte RayNeo Pairing Info: [display_mac(6), state=0 (unbound), zeros(13)]
                out[..20].fill(0);
                out[..6].copy_from_slice(&self.identity_mac_display);
                Some(20)
            }
            _ => None,
        }
    }
}

#[inline]
fn write_att_error(out: &mut [u8], req_opcode: u8, handle: u16, error_code: u8) -> usize {
    let h = handle.to_le_bytes();
    out[0] = ATT_OP_ERROR_RSP;
    out[1] = req_opcode;
    out[2] = h[0];
    out[3] = h[1];
    out[4] = error_code;
    5
}

/// Maximum encoded L2CAP PDU bytes (`4-byte L2CAP header + ATT_MAX_MTU`).
pub(crate) const MAX_L2CAP_BUF: usize = 4 + ATT_MAX_MTU as usize;

/// Encode an L2CAP payload (`pdu`) with its 4-byte L2CAP header (`len`, `cid`) into `out`.
pub(crate) fn encode_l2cap_pdu(
    cid: u16,
    pdu: &[u8],
    out: &mut [u8; MAX_L2CAP_BUF],
) -> Result<usize, BtError> {
    let total_len = 4 + pdu.len();
    if pdu.is_empty() || total_len > MAX_L2CAP_BUF {
        return Err(BtError::InvalidPacket);
    }
    let len_le = (pdu.len() as u16).to_le_bytes();
    let cid_le = cid.to_le_bytes();
    out[0] = len_le[0];
    out[1] = len_le[1];
    out[2] = cid_le[0];
    out[3] = cid_le[1];
    out[4..total_len].copy_from_slice(pdu);
    Ok(total_len)
}

/// Wrap an L2CAP payload (`pdu`) with its 4-byte L2CAP header (`len`, `cid`) and
/// transmit it over [`BtTransport`] as one or more HCI ACL (`0x02`) packets sized
/// to `max_acl_payload`.
pub async fn send_l2cap_pdu(
    transport: &mut BtTransport,
    conn_handle: u16,
    cid: u16,
    pdu: &[u8],
    max_acl_payload: usize,
) -> Result<(), BtError> {
    let mut l2cap = [0u8; MAX_L2CAP_BUF];
    let total_len = encode_l2cap_pdu(cid, pdu, &mut l2cap)?;

    let frag_max = max_acl_payload.clamp(27, MAX_H4_PACKET_SIZE - 5);
    let mut offset = 0usize;
    let mut first = true;
    while offset < total_len {
        let end = (offset + frag_max).min(total_len);
        let pb_flag = if first { 0 } else { 1 };
        transport
            .send_acl(conn_handle, pb_flag, &l2cap[offset..end])
            .await?;
        offset = end;
        first = false;
    }
    Ok(())
}

/// Send an arbitrary RNLink payload as one or more ATT Handle Value Notifications
/// (`0x1B` on handle `0x0014`), automatically chunked into `mtu - 3` byte ATT
/// notifications and fragmented across HCI ACL packets (`H4 = 0x02`).
pub async fn send_notify(
    transport: &mut BtTransport,
    conn_handle: u16,
    mtu: u16,
    max_acl_payload: usize,
    payload: &[u8],
) -> Result<(), BtError> {
    if payload.is_empty() {
        return Ok(());
    }
    let effective_mtu = mtu.clamp(ATT_MIN_MTU, ATT_MAX_MTU) as usize;
    let max_chunk = effective_mtu.saturating_sub(3).max(20);
    let handle_le = HANDLE_RNLINK_NOTIFY_VAL.to_le_bytes();

    let mut att_buf = [0u8; ATT_MAX_MTU as usize];
    att_buf[0] = ATT_OP_HANDLE_VALUE_NTF;
    att_buf[1] = handle_le[0];
    att_buf[2] = handle_le[1];

    let mut offset = 0usize;
    while offset < payload.len() {
        let end = (offset + max_chunk).min(payload.len());
        let chunk = &payload[offset..end];
        att_buf[3..3 + chunk.len()].copy_from_slice(chunk);
        send_l2cap_pdu(
            transport,
            conn_handle,
            L2CAP_CID_ATT,
            &att_buf[..3 + chunk.len()],
            max_acl_payload,
        )
        .await?;
        offset = end;
    }
    Ok(())
}
