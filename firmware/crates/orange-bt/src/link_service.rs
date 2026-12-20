//! RNLink `0xB81D` application-layer protocol responder (`0x10` Guest Auth, `0xF3` Diagnostics, `0x09` OTA Preflight).
//!
//! Implements:
//! - **OpenRayneo Guest Registration (`Business::Control` = `0x10`)**:
//!   - `cmd 17` device info exchange (reports unbound identity matching GATT `0x0017`)
//!   - `cmd 24 -> cmd 25` SHA-256 mutual challenge/proof with the OpenRayneo guest salt
//! - **Diagnostic & Telemetry Service (`Business::Telemetry` = `0xF3`, `docs/hw/boot.md` §6)**:
//!   - `kind = 1`: BLE link statistics JSON
//!   - `kind = 3`: Boot / trial / analog status JSON
//!   - `kind = 4`: `{"from":F}` persistent RAM log chunk + metadata
//!   - `kind = 5`: Live board telemetry JSON (batteries, crown, page, IMU, display)
//!   - `kind = 6`: `{"end":1}` cleanly signals [`BleAppCommand::EndTrialAndRollback`]
//! - **OTA Read-Only Preflight (`Business::Ota` = `0x09`)**:
//!   - `kind = 1`: reports `{"OsVersion":"RayNeoOrange 0.1.0"}`
//!   - `kind = 2`: reports `{"BatteryLevel":<pct>}`
//!   - `kind = 3` / `4` / `11`: safely rejects writes during Trial mode with
//!     `{"Result":false,"Reason":"trial_read_only"}`

use core::fmt::Write;
use heapless::{String, Vec};
use orange_pac::{mem, read8, read32};

use crate::radio::has_embedded_radio_blob;
use crate::rnlink::{self, Business, Frame, TlvIter};

/// OpenRayneo documented guest-mode salt for unbound RNLink registration (`0x10` cmd 24/25).
const OPENRAYNEO_GUEST_SALT: [u8; 16] = [
    0x07, 0x12, 0xC8, 0xAD, 0x27, 0x74, 0x41, 0x95, 0xDE, 0x5F, 0xA1, 0xEA, 0x6D, 0x02, 0x5F, 0xB8,
];

/// Maximum encoded bytes in a single outbound RNLink reply frame produced by [`LinkService`].
pub const MAX_LINK_REPLY_BYTES: usize = 640;

/// Maximum binary chunk size returned per `0xF3` kind=4 RAM log request.
const RAM_LOG_CHUNK_MAX: usize = 256;

/// Persistent `orange-boot` record magic (`"ORGB"`).
const ORANGE_BOOT_MAGIC: u32 = 0x4F52_4742;

/// Diagnostic request kind handled on RNLink business `0xF3`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum DiagKind {
    /// `kind = 1`: BLE link metrics JSON.
    LinkReport,
    /// `kind = 3`: Boot / trial / analog status JSON.
    BootStatus,
    /// `kind = 4`: Persistent RAM log chunk starting at byte offset `from`.
    RamLog { from: u32 },
    /// `kind = 5`: Live board telemetry JSON (batteries, crown, page, IMU, display).
    LiveTelemetry,
    /// `kind = 6`: End-trial / rollback query (`{"end":...}`).
    EndTrial,
    /// `kind = 10`: Fast Rust BLE OTA begin (`{"size":N,"crc32":U,"sha256":"..."}`).
    FastOtaBegin,
    /// `kind = 11`: Fast Rust BLE OTA data chunk (`{"o":offset,"a":0|1}` + raw bytes).
    FastOtaData,
    /// `kind = 12`: Fast Rust BLE OTA verify & commit (`{"commit":1}`).
    FastOtaCommit,
}

/// High-level command emitted by the BLE RNLink service toward firmware control logic.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BleAppCommand {
    /// Phone companion sent `0xF3` `kind = 6` `{"end":1}` to cleanly end the trial
    /// and roll back to the previous firmware.
    EndTrialAndRollback,
    /// Phone companion completed Fast Rust BLE OTA upload & verification (`0xF3` kind=12).
    CommitFastOta { size: u32, crc32: u32 },
}

/// High-level application event surfaced by [`crate::BtController::poll_ble_step`].
#[allow(clippy::large_enum_variant)] // `no_std` crate without `alloc`; inline fixed-capacity buffer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum BleAppEvent {
    /// BLE link established on the given 12-bit HCI connection handle.
    Connected { handle: u16 },
    /// BLE link terminated with the given HCI disconnect reason.
    Disconnected { handle: u16, reason: u8 },
    /// Companion completed OpenRayneo guest authentication (`0x10` cmd 17 -> 24 -> 25).
    Registered { phone_id: [u8; 6] },
    /// A `0xF3` diagnostic/telemetry request was answered.
    DiagRequest(DiagKind),
    /// Companion requested an immediate, clean trial termination & rollback (`0xF3` kind=6 `{"end":1}`).
    EndTrialRequested,
    /// Companion completed Fast Rust BLE OTA transfer & RAM verification; ready to flash & reboot.
    FastOtaCommitReady { size: u32, crc32: u32 },
    /// Inbound RNLink message for another business channel (e.g. `0x0F`, `0x15`, `0xF0`, `0xF1`).
    AppMessage {
        business: Business,
        payload: Vec<u8, 512>,
    },
}

impl BleAppEvent {
    /// Map this event to a [`BleAppCommand`] if it represents an actionable control command.
    #[inline]
    pub const fn as_command(&self) -> Option<BleAppCommand> {
        match self {
            Self::EndTrialRequested => Some(BleAppCommand::EndTrialAndRollback),
            Self::FastOtaCommitReady { size, crc32 } => Some(BleAppCommand::CommitFastOta {
                size: *size,
                crc32: *crc32,
            }),
            _ => None,
        }
    }
}

/// Board telemetry & diagnostic data provider consumed by [`LinkService`] and
/// [`crate::BtController::poll_ble_step`].
pub trait DiagProvider {
    /// Firmware version reported in `0x09` OTA preflight `kind = 1`.
    fn os_version(&self) -> &str {
        "RayNeoOrange 0.1.0"
    }

    /// Current battery percentage (`0..=100`) reported in `0x09` OTA preflight `kind = 2`.
    fn battery_level_pct(&self) -> u8 {
        100
    }

    /// Whether `0xF3` `kind = 6` `{"end":1}` should trigger [`BleAppCommand::EndTrialAndRollback`].
    fn can_end_trial(&self) -> bool {
        true
    }

    /// Write JSON boot/trial/analog status for `0xF3` `kind = 3` into `out`.
    fn write_boot_status_json(&mut self, out: &mut String<384>);

    /// Read up to `buf.len()` bytes of persistent RAM log starting at `from`.
    /// Returns `(bytes_written, more_available)`.
    fn read_ram_log_chunk(&mut self, from: u32, buf: &mut [u8]) -> (usize, bool);

    /// Write JSON live board telemetry (batteries, crown, page, IMU, display)
    /// for `0xF3` `kind = 5` into `out`.
    fn write_telemetry_json(&mut self, out: &mut String<384>);

    /// Handle `0xF3` `kind = 10` Fast Rust BLE OTA Begin (`size`, `crc32`, `sha256`).
    /// Writes reply JSON into `out`.
    fn fast_ota_begin(&mut self, _size: u32, _crc32: u32, _sha256: &[u8; 32], out: &mut String<160>) {
        let _ = out.push_str("{\"ok\":0,\"err\":\"unsupported\"}");
    }

    /// Handle `0xF3` `kind = 11` Fast Rust BLE OTA binary data chunk.
    /// Returns `true` if a JSON status reply was written into `out` and should be transmitted.
    fn fast_ota_data(
        &mut self,
        _offset: u32,
        _data: &[u8],
        _want_ack: bool,
        out: &mut String<128>,
    ) -> bool {
        let _ = out.push_str("{\"ok\":0,\"err\":\"unsupported\"}");
        true
    }

    /// Handle `0xF3` `kind = 12` Fast Rust BLE OTA verify & commit.
    /// Returns `Some((size, crc32))` if verified and ready to flash in ITCM + reboot.
    fn fast_ota_commit(&mut self, out: &mut String<160>) -> Option<(u32, u32)> {
        let _ = out.push_str("{\"ok\":0,\"err\":\"unsupported\"}");
        None
    }
}

/// Ready-to-use default [`DiagProvider`] that reads persistent boot metadata directly
/// from `0x202E_0000` and RAM log bytes from `0x202E_2000`.
#[derive(Clone, Copy, Debug, Default)]
pub struct DefaultDiagProvider {
    pub battery_pct: u8,
    pub trial_mode: bool,
}

impl DefaultDiagProvider {
    pub const fn new(battery_pct: u8, trial_mode: bool) -> Self {
        Self {
            battery_pct,
            trial_mode,
        }
    }
}

impl DiagProvider for DefaultDiagProvider {
    fn battery_level_pct(&self) -> u8 {
        if self.battery_pct == 0 {
            100
        } else {
            self.battery_pct
        }
    }

    fn can_end_trial(&self) -> bool {
        self.trial_mode
    }

    fn write_boot_status_json(&mut self, out: &mut String<384>) {
        let magic = unsafe { read32(mem::BOOT_RECORD_ADDR) };
        if magic == ORANGE_BOOT_MAGIC {
            let boot_count = unsafe { read32(mem::BOOT_RECORD_ADDR + 4) };
            let stage = unsafe { read32(mem::BOOT_RECORD_ADDR + 8) };
            let reason = unsafe { read32(mem::BOOT_RECORD_ADDR + 12) };
            let chip_id = unsafe { read32(mem::BOOT_RECORD_ADDR + 32) };
            let pmu_id = unsafe { read32(mem::BOOT_RECORD_ADDR + 36) };
            let _ = write!(
                out,
                "{{\"os\":\"{}\",\"profile\":\"{}\",\"bootCount\":{},\"stage\":{},\"reason\":{},\"chipId\":{},\"pmuId\":{},\"btBlob\":{}}}",
                self.os_version(),
                if self.trial_mode { "TRIAL" } else { "STAY" },
                boot_count,
                stage,
                reason,
                chip_id,
                pmu_id,
                if has_embedded_radio_blob() { 1 } else { 0 }
            );
        } else {
            let _ = write!(
                out,
                "{{\"os\":\"{}\",\"profile\":\"{}\",\"btBlob\":{}}}",
                self.os_version(),
                if self.trial_mode { "TRIAL" } else { "STAY" },
                if has_embedded_radio_blob() { 1 } else { 0 }
            );
        }
    }

    fn read_ram_log_chunk(&mut self, from: u32, buf: &mut [u8]) -> (usize, bool) {
        let total = mem::RAM_LOG_SIZE;
        let start = from as usize;
        if start >= total || buf.is_empty() {
            return (0, false);
        }
        // Scan up to the first NUL/0xFF or remaining RAM log window.
        let max_n = buf.len().min(total - start);
        let mut count = 0usize;
        while count < max_n {
            let b = unsafe { read8(mem::RAM_LOG_ADDR + (start + count) as u32) };
            if b == 0x00 || b == 0xFF {
                break;
            }
            buf[count] = b;
            count += 1;
        }
        let more = count == max_n && (start + count) < total;
        (count, more)
    }

    fn write_telemetry_json(&mut self, out: &mut String<384>) {
        let up_ms = orange_hal::time::now_ms();
        let _ = write!(
            out,
            "{{\"uptimeMs\":{},\"batteryPct\":{},\"trial\":{}}}",
            up_ms,
            self.battery_level_pct(),
            if self.trial_mode { 1 } else { 0 }
        );
    }
}

/// Encoded outbound frames and event resulting from one inbound RNLink frame.
pub struct LinkOutcome {
    /// Optional `0x55AA` RNLink ACK frame bytes to transmit first.
    pub ack_len: usize,
    /// Optional `0xAA55` RNLink response frame bytes to transmit after ACK.
    pub reply_len: usize,
    /// Optional control command (`BleAppCommand::EndTrialAndRollback`).
    pub command: Option<BleAppCommand>,
    /// Optional high-level application event for firmware tasks.
    pub event: Option<BleAppEvent>,
}

/// RNLink session state machine (guest auth, sequence numbering, diagnostics & OTA preflight).
pub struct LinkService {
    identity_mac: [u8; 6],
    device_name: [u8; 24],
    device_name_len: usize,
    phone_id: Option<[u8; 6]>,
    registered: bool,
    tx_seq: u16,
    challenge_nonce: u32,
}

impl LinkService {
    pub fn new(device_name: &str, identity_mac: [u8; 6]) -> Self {
        let mut s = Self {
            identity_mac,
            device_name: [0u8; 24],
            device_name_len: 0,
            phone_id: None,
            registered: false,
            tx_seq: 0,
            challenge_nonce: 0x524E_0001,
        };
        s.set_device_name(device_name);
        s
    }

    pub fn set_device_name(&mut self, name: &str) {
        let bytes = name.as_bytes();
        let len = bytes.len().min(self.device_name.len());
        self.device_name[..len].copy_from_slice(&bytes[..len]);
        self.device_name_len = len;
    }

    #[inline]
    pub fn set_identity_mac(&mut self, identity_mac: [u8; 6]) {
        self.identity_mac = identity_mac;
    }

    /// Reset per-connection authentication state on disconnect.
    pub fn reset_session(&mut self) {
        self.phone_id = None;
        self.registered = false;
    }

    #[inline]
    pub const fn is_registered(&self) -> bool {
        self.registered
    }

    #[inline]
    pub const fn phone_id(&self) -> Option<[u8; 6]> {
        self.phone_id
    }

    #[inline]
    pub fn next_sequence(&mut self) -> u16 {
        self.tx_seq = self.tx_seq.wrapping_add(1);
        self.tx_seq
    }

    /// Process a single decoded RNLink frame, writing any required ACK frame into
    /// `ack_out` (>= 16 B) and any reply frame into `reply_out` (`MAX_LINK_REPLY_BYTES`).
    pub fn handle_frame(
        &mut self,
        frame: &Frame<'_>,
        mtu: u16,
        provider: &mut impl DiagProvider,
        ack_out: &mut [u8; 16],
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> LinkOutcome {
        if frame.is_ack {
            return LinkOutcome {
                ack_len: 0,
                reply_len: 0,
                command: None,
                event: None,
            };
        }

        let ack_len = if frame.ack_required() {
            rnlink::encode_ack_frame(frame.sequence, frame.business, ack_out).unwrap_or(0)
        } else {
            0
        };

        let (reply_len, command, event) = match frame.business {
            Business::Control => {
                let (rlen, ev) = self.handle_control(frame.payload, provider, reply_out);
                (rlen, None, ev)
            }
            Business::Telemetry => self.handle_telemetry(frame.payload, mtu, provider, reply_out),
            Business::Ota => {
                let (rlen, ev) = self.handle_ota(frame.payload, provider, reply_out);
                (rlen, None, ev)
            }
            other => (0, None, Some(make_app_message(other, frame.payload))),
        };

        LinkOutcome {
            ack_len,
            reply_len,
            command,
            event,
        }
    }

    fn handle_control(
        &mut self,
        payload: &[u8],
        provider: &impl DiagProvider,
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> (usize, Option<BleAppEvent>) {
        for item in TlvIter::new(payload) {
            let Ok((cmd, body)) = item else {
                break;
            };
            match cmd {
                // Command 17: Phone <-> Glasses device info exchange (OpenRayneo guest mode)
                17 => {
                    for sub in TlvIter::new(body) {
                        if let Ok((17, val)) = sub
                            && val.len() == 6
                        {
                            let mut pid = [0u8; 6];
                            pid.copy_from_slice(val);
                            self.phone_id = Some(pid);
                        }
                    }
                    let reply_len = self.encode_cmd17_reply(provider, reply_out);
                    return (reply_len, None);
                }
                // Command 24 -> Command 25: Mutual SHA-256 guest challenge/response
                24 => {
                    let mut client_challenge: Option<&[u8]> = None;
                    let mut client_proof: Option<&[u8]> = None;
                    for (tag, val) in TlvIter::new(body).flatten() {
                        match tag {
                            16 => client_challenge = Some(val),
                            17 => client_proof = Some(val),
                            _ => {}
                        }
                    }

                    let (Some(phone_id), Some(chal), Some(proof)) =
                        (self.phone_id, client_challenge, client_proof)
                    else {
                        return (0, None);
                    };
                    if chal.len() != 4 || proof.len() != 32 {
                        return (0, None);
                    }

                    let expected = compute_guest_proof(chal, &phone_id, &self.identity_mac);
                    if !ct_eq_32(&expected, proof) {
                        return (0, None);
                    }

                    self.registered = true;
                    let peer_chal = self.next_challenge();
                    let peer_proof =
                        compute_guest_proof(&peer_chal, &phone_id, &self.identity_mac);
                    let reply_len =
                        self.encode_cmd25_reply(&peer_chal, &peer_proof, reply_out);
                    return (reply_len, Some(BleAppEvent::Registered { phone_id }));
                }
                _ => {}
            }
        }
        (0, None)
    }

    fn encode_cmd17_reply(
        &mut self,
        provider: &impl DiagProvider,
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> usize {
        let mut inner = [0u8; 160];
        let mut pos = 0usize;

        // Tag 16: protocol version 1
        if let Ok(n) = rnlink::encode_tlv(16, &[0x01], &mut inner[pos..]) {
            pos += n;
        }
        // Tag 17: 6-byte device identity MAC (must match GATT Pairing Info `0x0017` bytes 0..6)
        if let Ok(n) = rnlink::encode_tlv(17, &self.identity_mac, &mut inner[pos..]) {
            pos += n;
        }
        // Tag 18: device name
        if let Ok(n) = rnlink::encode_tlv(
            18,
            &self.device_name[..self.device_name_len],
            &mut inner[pos..],
        ) {
            pos += n;
        }
        // Tag 19: unbound guest-capable state (omitting tags 25 & 26 confirms guest mode)
        if let Ok(n) = rnlink::encode_tlv(19, &[0x01], &mut inner[pos..]) {
            pos += n;
        }
        // Tag 20: firmware version
        if let Ok(n) = rnlink::encode_tlv(20, provider.os_version().as_bytes(), &mut inner[pos..]) {
            pos += n;
        }
        // Tag 22: model name
        if let Ok(n) = rnlink::encode_tlv(22, b"RayNeoOrange", &mut inner[pos..]) {
            pos += n;
        }

        let mut outer = [0u8; 176];
        let Ok(outer_len) = rnlink::encode_tlv(17, &inner[..pos], &mut outer) else {
            return 0;
        };
        let seq = self.next_sequence();
        rnlink::encode_data_frame(seq, Business::Control, false, &outer[..outer_len], reply_out)
            .unwrap_or(0)
    }

    fn encode_cmd25_reply(
        &mut self,
        peer_challenge: &[u8; 4],
        peer_proof: &[u8; 32],
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> usize {
        let mut inner = [0u8; 64];
        let mut pos = 0usize;
        if let Ok(n) = rnlink::encode_tlv(16, peer_challenge, &mut inner[pos..]) {
            pos += n;
        }
        if let Ok(n) = rnlink::encode_tlv(17, peer_proof, &mut inner[pos..]) {
            pos += n;
        }
        let mut outer = [0u8; 80];
        let Ok(outer_len) = rnlink::encode_tlv(25, &inner[..pos], &mut outer) else {
            return 0;
        };
        let seq = self.next_sequence();
        rnlink::encode_data_frame(seq, Business::Control, false, &outer[..outer_len], reply_out)
            .unwrap_or(0)
    }

    fn handle_telemetry(
        &mut self,
        payload: &[u8],
        mtu: u16,
        provider: &mut impl DiagProvider,
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> (usize, Option<BleAppCommand>, Option<BleAppEvent>) {
        let Ok(env) = rnlink::decode_envelope(payload) else {
            return (0, None, Some(make_app_message(Business::Telemetry, payload)));
        };

        match env.kind {
            1 => {
                let mut json = String::<192>::new();
                let _ = write!(
                    json,
                    "{{\"mtu\":{},\"registered\":{},\"txSeq\":{},\"btBlob\":{}}}",
                    mtu,
                    if self.registered { 1 } else { 0 },
                    self.tx_seq,
                    if has_embedded_radio_blob() { 1 } else { 0 }
                );
                let len = self.encode_envelope_reply(
                    Business::Telemetry,
                    1,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                (len, None, Some(BleAppEvent::DiagRequest(DiagKind::LinkReport)))
            }
            3 => {
                let mut json = String::<384>::new();
                provider.write_boot_status_json(&mut json);
                if json.is_empty() {
                    let _ = json.push_str("{}");
                }
                let len = self.encode_envelope_reply(
                    Business::Telemetry,
                    3,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                (len, None, Some(BleAppEvent::DiagRequest(DiagKind::BootStatus)))
            }
            4 => {
                let from = extract_json_u32(env.meta_json, "from").unwrap_or(0);
                let mut chunk = [0u8; RAM_LOG_CHUNK_MAX];
                let (size, more) = provider.read_ram_log_chunk(from, &mut chunk);
                let mut meta = String::<96>::new();
                let _ = write!(
                    meta,
                    "{{\"from\":{},\"size\":{},\"more\":{}}}",
                    from,
                    size,
                    if more { 1 } else { 0 }
                );
                let len = self.encode_envelope_reply(
                    Business::Telemetry,
                    4,
                    meta.as_bytes(),
                    &chunk[..size],
                    reply_out,
                );
                (
                    len,
                    None,
                    Some(BleAppEvent::DiagRequest(DiagKind::RamLog { from })),
                )
            }
            5 => {
                let mut json = String::<384>::new();
                provider.write_telemetry_json(&mut json);
                if json.is_empty() {
                    let _ = json.push_str("{}");
                }
                let len = self.encode_envelope_reply(
                    Business::Telemetry,
                    5,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                (
                    len,
                    None,
                    Some(BleAppEvent::DiagRequest(DiagKind::LiveTelemetry)),
                )
            }
            6 => {
                let want_end = extract_json_u32(env.meta_json, "end").unwrap_or(0) == 1;
                if want_end && provider.can_end_trial() {
                    let len = self.encode_envelope_reply(
                        Business::Telemetry,
                        6,
                        b"{\"end\":1}",
                        &[],
                        reply_out,
                    );
                    (
                        len,
                        Some(BleAppCommand::EndTrialAndRollback),
                        Some(BleAppEvent::EndTrialRequested),
                    )
                } else {
                    let len = self.encode_envelope_reply(
                        Business::Telemetry,
                        6,
                        b"{\"end\":0}",
                        &[],
                        reply_out,
                    );
                    (len, None, Some(BleAppEvent::DiagRequest(DiagKind::EndTrial)))
                }
            }
            10 => {
                let mut json = String::<160>::new();
                match (
                    extract_json_u32(env.meta_json, "size"),
                    extract_json_u32(env.meta_json, "crc32"),
                    extract_json_hex32(env.meta_json, "sha256"),
                ) {
                    (Some(size), Some(crc32), Some(sha256)) => {
                        provider.fast_ota_begin(size, crc32, &sha256, &mut json);
                    }
                    _ => {
                        let _ = json.push_str("{\"ok\":0,\"err\":\"bad_params\"}");
                    }
                }
                let len = self.encode_envelope_reply(
                    Business::Telemetry,
                    10,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                (
                    len,
                    None,
                    Some(BleAppEvent::DiagRequest(DiagKind::FastOtaBegin)),
                )
            }
            11 => {
                let offset = extract_json_u32(env.meta_json, "o").unwrap_or(u32::MAX);
                let want_ack = extract_json_u32(env.meta_json, "a").unwrap_or(0) != 0;
                let mut json = String::<128>::new();
                let should_reply =
                    provider.fast_ota_data(offset, env.binary, want_ack, &mut json);
                let len = if should_reply {
                    self.encode_envelope_reply(
                        Business::Telemetry,
                        11,
                        json.as_bytes(),
                        &[],
                        reply_out,
                    )
                } else {
                    0
                };
                // Suppress per-chunk DiagRequest event churn to keep BLE transfer pipeline at max speed.
                (len, None, None)
            }
            12 => {
                let mut json = String::<160>::new();
                let want_commit = extract_json_u32(env.meta_json, "commit").unwrap_or(0) == 1;
                let ready = if want_commit {
                    provider.fast_ota_commit(&mut json)
                } else {
                    let _ = json.push_str("{\"ok\":0,\"err\":\"missing_commit\"}");
                    None
                };
                let len = self.encode_envelope_reply(
                    Business::Telemetry,
                    12,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                if let Some((size, crc32)) = ready {
                    (
                        len,
                        Some(BleAppCommand::CommitFastOta { size, crc32 }),
                        Some(BleAppEvent::FastOtaCommitReady { size, crc32 }),
                    )
                } else {
                    (
                        len,
                        None,
                        Some(BleAppEvent::DiagRequest(DiagKind::FastOtaCommit)),
                    )
                }
            }
            _ => (0, None, Some(make_app_message(Business::Telemetry, payload))),
        }
    }

    fn handle_ota(
        &mut self,
        payload: &[u8],
        provider: &impl DiagProvider,
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> (usize, Option<BleAppEvent>) {
        let Ok(env) = rnlink::decode_envelope(payload) else {
            return (0, Some(make_app_message(Business::Ota, payload)));
        };

        match env.kind {
            // Version query -> {"OsVersion":"RayNeoOrange 0.1.0"}
            1 => {
                let mut json = String::<96>::new();
                let _ = write!(json, "{{\"OsVersion\":\"{}\"}}", provider.os_version());
                let len = self.encode_envelope_reply(
                    Business::Ota,
                    1,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                (len, None)
            }
            // Battery preflight -> {"BatteryLevel":<pct>}
            2 => {
                let mut json = String::<64>::new();
                let _ = write!(json, "{{\"BatteryLevel\":{}}}", provider.battery_level_pct());
                let len = self.encode_envelope_reply(
                    Business::Ota,
                    2,
                    json.as_bytes(),
                    &[],
                    reply_out,
                );
                (len, None)
            }
            // Storage / mode / idle checks -> safely refuse writes during Trial mode
            3 | 4 | 11 => {
                let len = self.encode_envelope_reply(
                    Business::Ota,
                    env.kind,
                    b"{\"Result\":false,\"Reason\":\"trial_read_only\"}",
                    &[],
                    reply_out,
                );
                (len, None)
            }
            _ => (0, Some(make_app_message(Business::Ota, payload))),
        }
    }

    fn encode_envelope_reply(
        &mut self,
        business: Business,
        kind: u32,
        meta_json: &[u8],
        binary: &[u8],
        reply_out: &mut [u8; MAX_LINK_REPLY_BYTES],
    ) -> usize {
        let mut env_buf = [0u8; MAX_LINK_REPLY_BYTES - rnlink::FRAME_OVERHEAD];
        let Ok(env_len) = rnlink::encode_envelope(kind, meta_json, binary, &mut env_buf) else {
            return 0;
        };
        let seq = self.next_sequence();
        rnlink::encode_data_frame(seq, business, false, &env_buf[..env_len], reply_out).unwrap_or(0)
    }

    fn next_challenge(&mut self) -> [u8; 4] {
        self.challenge_nonce = self.challenge_nonce.wrapping_add(0x9E37_79B9);
        let ticks = orange_hal::time::read_fast_ticks_6mhz();
        let mixed = (ticks as u32) ^ ((ticks >> 32) as u32).rotate_left(13) ^ self.challenge_nonce;
        mixed.to_be_bytes()
    }
}

fn make_app_message(business: Business, payload: &[u8]) -> BleAppEvent {
    let mut vec = Vec::<u8, 512>::new();
    let copy_len = payload.len().min(vec.capacity());
    let _ = vec.extend_from_slice(&payload[..copy_len]);
    BleAppEvent::AppMessage {
        business,
        payload: vec,
    }
}

/// Compute `SHA-256(challenge || phone_id || identity_mac || OPENRAYNEO_GUEST_SALT)`.
fn compute_guest_proof(challenge: &[u8], phone_id: &[u8; 6], identity_mac: &[u8; 6]) -> [u8; 32] {
    let mut hasher = Sha256::new();
    hasher.update(challenge);
    hasher.update(phone_id);
    hasher.update(identity_mac);
    hasher.update(&OPENRAYNEO_GUEST_SALT);
    hasher.finalize()
}

/// Constant-time 32-byte digest comparison.
#[inline]
fn ct_eq_32(expected: &[u8; 32], actual: &[u8]) -> bool {
    if actual.len() != 32 {
        return false;
    }
    let mut diff = 0u8;
    for i in 0..32 {
        diff |= expected[i] ^ actual[i];
    }
    diff == 0
}

/// Extract an unsigned integer field `"<key>": <digits>` from a JSON byte slice.
pub fn extract_json_u32(json: &[u8], key: &str) -> Option<u32> {
    let key_bytes = key.as_bytes();
    if key_bytes.is_empty() || json.len() < key_bytes.len() + 3 {
        return None;
    }

    let mut i = 0usize;
    while i + key_bytes.len() + 2 <= json.len() {
        if json[i] == b'"'
            && &json[i + 1..i + 1 + key_bytes.len()] == key_bytes
            && json[i + 1 + key_bytes.len()] == b'"'
        {
            let mut j = i + 2 + key_bytes.len();
            while j < json.len() && json[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < json.len() && json[j] == b':' {
                j += 1;
                while j < json.len() && json[j].is_ascii_whitespace() {
                    j += 1;
                }
                let start = j;
                let mut val = 0u32;
                while j < json.len() && json[j].is_ascii_digit() {
                    let digit = (json[j] - b'0') as u32;
                    val = val.checked_mul(10)?.checked_add(digit)?;
                    j += 1;
                }
                if j > start {
                    return Some(val);
                }
            }
        }
        i += 1;
    }
    None
}

/// Extract a 64-character hexadecimal string field `"<key>": "<64 hex chars>"` as `[u8; 32]`.
pub fn extract_json_hex32(json: &[u8], key: &str) -> Option<[u8; 32]> {
    let key_bytes = key.as_bytes();
    if key_bytes.is_empty() || json.len() < key_bytes.len() + 68 {
        return None;
    }
    let mut i = 0usize;
    while i + key_bytes.len() + 2 <= json.len() {
        if json[i] == b'"'
            && &json[i + 1..i + 1 + key_bytes.len()] == key_bytes
            && json[i + 1 + key_bytes.len()] == b'"'
        {
            let mut j = i + 2 + key_bytes.len();
            while j < json.len() && json[j].is_ascii_whitespace() {
                j += 1;
            }
            if j < json.len() && json[j] == b':' {
                j += 1;
                while j < json.len() && json[j].is_ascii_whitespace() {
                    j += 1;
                }
                if j + 66 <= json.len() && json[j] == b'"' && json[j + 65] == b'"' {
                    let hex = &json[j + 1..j + 65];
                    let mut out = [0u8; 32];
                    for (idx, dst) in out.iter_mut().enumerate() {
                        let hi = hex_nibble(hex[idx * 2])?;
                        let lo = hex_nibble(hex[idx * 2 + 1])?;
                        *dst = (hi << 4) | lo;
                    }
                    return Some(out);
                }
            }
        }
        i += 1;
    }
    None
}

#[inline]
const fn hex_nibble(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

// ============================================================================
// Pure `no_std` FIPS 180-4 SHA-256
// ============================================================================

const SHA256_K: [u32; 64] = [
    0x428a2f98, 0x71374491, 0xb5c0fbcf, 0xe9b5dba5, 0x3956c25b, 0x59f111f1, 0x923f82a4, 0xab1c5ed5,
    0xd807aa98, 0x12835b01, 0x243185be, 0x550c7dc3, 0x72be5d74, 0x80deb1fe, 0x9bdc06a7, 0xc19bf174,
    0xe49b69c1, 0xefbe4786, 0x0fc19dc6, 0x240ca1cc, 0x2de92c6f, 0x4a7484aa, 0x5cb0a9dc, 0x76f988da,
    0x983e5152, 0xa831c66d, 0xb00327c8, 0xbf597fc7, 0xc6e00bf3, 0xd5a79147, 0x06ca6351, 0x14292967,
    0x27b70a85, 0x2e1b2138, 0x4d2c6dfc, 0x53380d13, 0x650a7354, 0x766a0abb, 0x81c2c92e, 0x92722c85,
    0xa2bfe8a1, 0xa81a664b, 0xc24b8b70, 0xc76c51a3, 0xd192e819, 0xd6990624, 0xf40e3585, 0x106aa070,
    0x19a4c116, 0x1e376c08, 0x2748774c, 0x34b0bcb5, 0x391c0cb3, 0x4ed8aa4a, 0x5b9cca4f, 0x682e6ff3,
    0x748f82ee, 0x78a5636f, 0x84c87814, 0x8cc70208, 0x90befffa, 0xa4506ceb, 0xbef9a3f7, 0xc67178f2,
];

/// Streaming `no_std` FIPS 180-4 SHA-256 hasher.
pub struct Sha256 {
    state: [u32; 8],
    block: [u8; 64],
    block_len: usize,
    total_bytes: u64,
}

impl Sha256 {
    pub const fn new() -> Self {
        Self {
            state: [
                0x6a09e667, 0xbb67ae85, 0x3c6ef372, 0xa54ff53a, 0x510e527f, 0x9b05688c, 0x1f83d9ab,
                0x5be0cd19,
            ],
            block: [0u8; 64],
            block_len: 0,
            total_bytes: 0,
        }
    }

    pub fn update(&mut self, mut data: &[u8]) {
        self.total_bytes = self.total_bytes.wrapping_add(data.len() as u64);
        if self.block_len > 0 {
            let take = (64 - self.block_len).min(data.len());
            self.block[self.block_len..self.block_len + take].copy_from_slice(&data[..take]);
            self.block_len += take;
            data = &data[take..];
            if self.block_len == 64 {
                let blk = self.block;
                compress(&mut self.state, &blk);
                self.block_len = 0;
            }
        }
        while data.len() >= 64 {
            let mut blk = [0u8; 64];
            blk.copy_from_slice(&data[..64]);
            compress(&mut self.state, &blk);
            data = &data[64..];
        }
        if !data.is_empty() {
            self.block[..data.len()].copy_from_slice(data);
            self.block_len = data.len();
        }
    }

    pub fn finalize(mut self) -> [u8; 32] {
        let total_bits = self.total_bytes.wrapping_mul(8);
        self.block[self.block_len] = 0x80;
        self.block_len += 1;

        if self.block_len > 56 {
            self.block[self.block_len..64].fill(0);
            let blk = self.block;
            compress(&mut self.state, &blk);
            self.block_len = 0;
        }
        self.block[self.block_len..56].fill(0);
        self.block[56..64].copy_from_slice(&total_bits.to_be_bytes());
        let blk = self.block;
        compress(&mut self.state, &blk);

        let mut out = [0u8; 32];
        for (i, word) in self.state.iter().enumerate() {
            out[i * 4..i * 4 + 4].copy_from_slice(&word.to_be_bytes());
        }
        out
    }
}

impl Default for Sha256 {
    fn default() -> Self {
        Self::new()
    }
}

fn compress(state: &mut [u32; 8], block: &[u8; 64]) {
    let mut w = [0u32; 64];
    for i in 0..16 {
        w[i] = u32::from_be_bytes([
            block[i * 4],
            block[i * 4 + 1],
            block[i * 4 + 2],
            block[i * 4 + 3],
        ]);
    }
    for i in 16..64 {
        let s0 = w[i - 15].rotate_right(7) ^ w[i - 15].rotate_right(18) ^ (w[i - 15] >> 3);
        let s1 = w[i - 2].rotate_right(17) ^ w[i - 2].rotate_right(19) ^ (w[i - 2] >> 10);
        w[i] = w[i - 16]
            .wrapping_add(s0)
            .wrapping_add(w[i - 7])
            .wrapping_add(s1);
    }

    let [mut a, mut b, mut c, mut d, mut e, mut f, mut g, mut h] = *state;
    for i in 0..64 {
        let s1 = e.rotate_right(6) ^ e.rotate_right(11) ^ e.rotate_right(25);
        let ch = (e & f) ^ ((!e) & g);
        let temp1 = h
            .wrapping_add(s1)
            .wrapping_add(ch)
            .wrapping_add(SHA256_K[i])
            .wrapping_add(w[i]);
        let s0 = a.rotate_right(2) ^ a.rotate_right(13) ^ a.rotate_right(22);
        let maj = (a & b) ^ (a & c) ^ (b & c);
        let temp2 = s0.wrapping_add(maj);

        h = g;
        g = f;
        f = e;
        e = d.wrapping_add(temp1);
        d = c;
        c = b;
        b = a;
        a = temp1.wrapping_add(temp2);
    }

    state[0] = state[0].wrapping_add(a);
    state[1] = state[1].wrapping_add(b);
    state[2] = state[2].wrapping_add(c);
    state[3] = state[3].wrapping_add(d);
    state[4] = state[4].wrapping_add(e);
    state[5] = state[5].wrapping_add(f);
    state[6] = state[6].wrapping_add(g);
    state[7] = state[7].wrapping_add(h);
}

/// Compute a one-shot SHA-256 digest of `data`.
pub fn sha256(data: &[u8]) -> [u8; 32] {
    let mut h = Sha256::new();
    h.update(data);
    h.finalize()
}
