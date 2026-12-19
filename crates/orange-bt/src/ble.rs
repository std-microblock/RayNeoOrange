//! High-level BLE controller initialization, advertising, GATT host loop, and RNLink dispatch.
//!
//! Performs the BEST1700 HCI & BLE bring-up sequence:
//! 1. Optional real-silicon radio core bring-up (`radio::start_real_silicon_radio_with_blob`)
//!    when compiled with `has_bt_radio_blob` (or passed an explicit 625,364-byte blob)
//! 2. `HCI_RESET` (`0x0C03`)
//! 3. `HCI_READ_LOCAL_VERSION` (`0x1001`) — parses HCI/LMP version and manufacturer ID (`0x02D9` Bestechnic)
//! 4. `HCI_BES_CONTROLLER_AWAKE` (`0xFC77`) — vendor controller wake
//! 5. Buffer size query (`0x1005` / `0x2002`) — adapts outgoing L2CAP/ACL fragmentation size
//! 6. Event masks (`0x0C01` + `0x2001`) — enables LE Connection Complete & Disconnection events
//! 7. Address setup (`0xFC72` public + `0x2005` static random) from read-only factory NOR record
//!    (`0x30FF_C000` / `0x30FF_E000`) or virtual fallback `02:00:00:4E:52:01`
//! 8. BLE advertising (`0x2006` Adv Params, `0x2008` Adv Data with Flags + `0xB81D` + `"RayNeoOrange"`,
//!    `0x2009` Scan Response, `0x200A` Adv Enable) — gracefully degrades to
//!    [`BtState::ControllerReady`] with `ble_advertising = false` against Renode's offline HCI stub.

use embassy_futures::select::select;
use embassy_time::{Duration, Instant, Timer};
use heapless::Deque;
#[cfg(not(all(test, not(target_arch = "arm"))))]
use orange_hal::log_println;

#[cfg(all(test, not(target_arch = "arm")))]
macro_rules! log_println {
    () => {};
    ($($arg:tt)*) => {{
        let _ = core::format_args!($($arg)*);
    }};
}

use crate::gatt::{
    self, ATT_MAX_MTU, ATT_MIN_MTU, ATT_OP_HANDLE_VALUE_NTF, GattServer, HANDLE_RNLINK_NOTIFY_VAL,
    L2CAP_CID_ATT, L2CAP_CID_SMP, L2capReassembler, MAX_L2CAP_BUF,
};
use crate::hci::{
    BtError, BtTransport, H4Packet, H4PacketType, MAX_H4_PACKET_SIZE, count_completed_acl_packets,
};
use crate::link_service::{BleAppEvent, DiagProvider, LinkService, MAX_LINK_REPLY_BYTES};
use crate::radio::{self, RadioMode};
use crate::rnlink;

// Standard & Vendor HCI Opcodes
pub const HCI_SET_EVENT_MASK: u16 = 0x0C01;
pub const HCI_RESET: u16 = 0x0C03;
pub const HCI_READ_LOCAL_VERSION: u16 = 0x1001;
pub const HCI_READ_BUFFER_SIZE: u16 = 0x1005;
pub const HCI_LE_SET_EVENT_MASK: u16 = 0x2001;
pub const HCI_LE_READ_BUFFER_SIZE: u16 = 0x2002;
pub const HCI_LE_SET_RANDOM_ADDRESS: u16 = 0x2005;
pub const HCI_LE_SET_ADVERTISING_PARAMETERS: u16 = 0x2006;
pub const HCI_LE_SET_ADVERTISING_DATA: u16 = 0x2008;
pub const HCI_LE_SET_SCAN_RESPONSE_DATA: u16 = 0x2009;
pub const HCI_LE_SET_ADVERTISING_ENABLE: u16 = 0x200A;
pub const HCI_LE_REMOTE_CONN_PARAM_REQ_REPLY: u16 = 0x2020;
pub const HCI_BES_SET_BD_ADDR: u16 = 0xFC72;
pub const HCI_BES_CONTROLLER_AWAKE: u16 = 0xFC77;

// Standard HCI Event Codes
pub const EVT_DISCONNECTION_COMPLETE: u8 = 0x05;
pub const EVT_NUMBER_OF_COMPLETED_PACKETS: u8 = 0x13;
pub const EVT_LE_META: u8 = 0x3E;
pub const LE_SUBEVT_CONNECTION_COMPLETE: u8 = 0x01;
pub const LE_SUBEVT_REMOTE_CONN_PARAM_REQ: u8 = 0x06;
pub const LE_SUBEVT_DATA_LENGTH_CHANGE: u8 = 0x07;
pub const LE_SUBEVT_ENHANCED_CONNECTION_COMPLETE: u8 = 0x0A;
pub const LE_SUBEVT_ENHANCED_CONNECTION_COMPLETE_V2: u8 = 0x29;

// Standard HCI Status Codes
pub const HCI_STATUS_SUCCESS: u8 = 0x00;
pub const HCI_STATUS_UNKNOWN_COMMAND: u8 = 0x01;
pub const HCI_STATUS_COMMAND_DISALLOWED: u8 = 0x0C;
pub const HCI_STATUS_UNSUPPORTED_FEATURE: u8 = 0x11;

/// Bluetooth SIG Company Identifier for Bestechnic (Shanghai) Co., Ltd.
pub const MANUFACTURER_BESTECHNIC: u16 = 0x02D9;

/// Default BLE advertised device name for RayNeoOrange OS.
pub const DEFAULT_DEVICE_NAME: &str = "RayNeoOrange";

/// RNLink 16-bit BLE GATT service UUID advertised in `ADV_IND`.
pub const RNLINK_SERVICE_UUID_16: u16 = 0xB81D;

/// Virtual fallback MAC address in MSB-first display order (`02:00:00:4E:52:01`).
pub const VIRTUAL_MAC_DISPLAY: [u8; 6] = [0x02, 0x00, 0x00, 0x4E, 0x52, 0x01];

/// Virtual fallback MAC address in HCI little-endian wire order (`02:00:00:4E:52:01`).
pub const VIRTUAL_MAC_LE: [u8; 6] = [0x01, 0x52, 0x4E, 0x00, 0x00, 0x02];

const CMD_TIMEOUT: Duration = Duration::from_millis(1_000);
const ACL_CREDIT_TIMEOUT: Duration = Duration::from_millis(1_000);
const DEFAULT_ACL_DATA_LEN: usize = 251;
const RE_ADV_MAX_ATTEMPTS: u8 = 3;
const RE_ADV_RETRY_DELAY: Duration = Duration::from_millis(100);

/// Lifecycle state of the Bluetooth controller.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtState {
    Uninitialized,
    ControllerReady,
    Advertising,
    Connected,
}

/// Controller identity and BLE capability info returned by [`BtController::init`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ControllerInfo {
    /// Bluetooth Core Spec HCI version (e.g. `12` = Bluetooth 5.3).
    pub hci_version: u8,
    /// Vendor HCI revision / subversion (e.g. `0x3481`).
    pub hci_revision: u16,
    /// LMP / Link Layer version (e.g. `12` = Bluetooth 5.3).
    pub lmp_version: u8,
    /// Bluetooth SIG company identifier (e.g. `0x02D9` = Bestechnic).
    pub manufacturer: u16,
    /// LMP / Link Layer subversion (e.g. `0x0001`).
    pub lmp_subversion: u16,
    /// `true` if live BLE advertising (`0xB81D` + `"RayNeoOrange"`) was accepted by the radio,
    /// `false` when running against an offline stub controller.
    pub ble_advertising: bool,
    /// Number of Stock `1.0.8.13` vendor RF/modem HCI commands accepted (`0x00` status).
    pub vendor_hci_ok: u8,
    /// Total vendor RF/modem HCI commands sent during bring-up.
    pub vendor_hci_total: u8,
}

/// High-level inbound raw H4 event yielded by [`BtController::poll_event`].
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug)]
pub enum BtEvent {
    /// An LE peer connected with the given 12-bit connection handle.
    Connected { handle: u16 },
    /// The peer disconnected with the given HCI reason code.
    Disconnected { handle: u16, reason: u8 },
    /// Inbound HCI ACL data packet (L2CAP / ATT / GATT traffic).
    AclData(H4Packet),
    /// Any other inbound HCI event packet.
    HciEvent(H4Packet),
}

/// High-level Bluetooth / BLE peripheral controller built on [`BtTransport`],
/// [`GattServer`], and [`LinkService`].
pub struct BtController {
    transport: BtTransport,
    state: BtState,
    info: Option<ControllerInfo>,
    radio_mode: RadioMode,
    conn_handle: Option<u16>,
    adv_capable: bool,
    identity_mac_display: [u8; 6],
    hw_acl_data_len: usize,
    acl_data_len: usize,
    acl_max_pkts: u16,
    acl_in_flight: u16,
    conn_disconnect_seq: u32,
    l2cap: L2capReassembler,
    gatt: GattServer,
    link: LinkService,
    pending_events: Deque<BleAppEvent, 4>,
}

impl BtController {
    /// Wrap an initialized [`BtTransport`] in a new controller instance.
    pub fn new(transport: BtTransport) -> Self {
        Self {
            transport,
            state: BtState::Uninitialized,
            info: None,
            radio_mode: RadioMode::VirtualController,
            conn_handle: None,
            adv_capable: false,
            identity_mac_display: VIRTUAL_MAC_DISPLAY,
            hw_acl_data_len: DEFAULT_ACL_DATA_LEN,
            acl_data_len: DEFAULT_ACL_DATA_LEN,
            acl_max_pkts: 8,
            acl_in_flight: 0,
            conn_disconnect_seq: 0,
            l2cap: L2capReassembler::new(),
            gatt: GattServer::new(DEFAULT_DEVICE_NAME, VIRTUAL_MAC_DISPLAY),
            link: LinkService::new(DEFAULT_DEVICE_NAME, VIRTUAL_MAC_DISPLAY),
            pending_events: Deque::new(),
        }
    }

    /// Initialize the underlying hardware [`BtTransport`] and construct a controller.
    pub fn from_hardware() -> Self {
        Self::new(BtTransport::init())
    }

    /// Run the full HCI & BLE bring-up sequence.
    ///
    /// When compiled with `cfg(has_bt_radio_blob)` (`target/bt_radio.bin` present),
    /// automatically executes [`radio::start_real_silicon_radio_with_blob`] first,
    /// then performs HCI reset, version check, vendor wake, event masks, MAC setup,
    /// and BLE advertising (`0xB81D` + `"RayNeoOrange"`).
    pub async fn init(&mut self) -> Result<ControllerInfo, BtError> {
        self.init_with_firmware(radio::embedded_radio_blob()).await
    }

    /// Optionally bring up the BEST1700 BT radio core with `radio_blob`, then run
    /// the full HCI initialization and BLE advertising setup.
    pub async fn init_with_firmware(
        &mut self,
        radio_blob: Option<&[u8]>,
    ) -> Result<ControllerInfo, BtError> {
        // 0. Real-silicon radio core, RF transceiver, and digital modem bring-up
        let (vendor_hci_ok, vendor_hci_total) = if let Some(blob) = radio_blob {
            self.radio_mode = radio::start_real_silicon_radio_with_blob(blob)?;
            self.transport.rearm_mailbox();
            // Send Stock 1.0.8.13 `btdrv_hciprocess` vendor HCI calibration & TX power tables
            // BEFORE host `HCI_RESET`, matching Stock `btdrv_start_bt` (`0x10469326`).
            let (ok_cnt, tot_cnt) = crate::rf_init::send_vendor_hci_init(&mut self.transport).await?;
            log_println!("[BT] vendor RF HCI init: {}/{} accepted", ok_cnt, tot_cnt);
            (ok_cnt, tot_cnt)
        } else {
            self.radio_mode = RadioMode::VirtualController;
            (0, 0)
        };

        // Resolve device MAC from read-only factory NOR record (or virtual fallback)
        let (classic_le, le_le, display_mac) = match radio::read_factory_bt_addresses() {
            Some(fac) => (fac.classic_le, fac.le_le, fac.le_display()),
            None => (VIRTUAL_MAC_LE, VIRTUAL_MAC_LE, VIRTUAL_MAC_DISPLAY),
        };
        self.identity_mac_display = display_mac;
        self.gatt.set_identity_mac(display_mac);
        self.link.set_identity_mac(display_mac);

        // 1. HCI Reset (0x0C03)
        let reset_evt = self
            .transport
            .send_cmd_wait_event(HCI_RESET, &[], CMD_TIMEOUT)
            .await?;
        expect_status(&reset_evt, HCI_RESET)?;

        // 2. Read Local Version Information (0x1001)
        let ver_evt = self
            .transport
            .send_cmd_wait_event(HCI_READ_LOCAL_VERSION, &[], CMD_TIMEOUT)
            .await?;
        let ver_params = ver_evt
            .command_complete_params(HCI_READ_LOCAL_VERSION)
            .ok_or(BtError::MalformedEvent)?;
        if ver_params.len() < 9 {
            return Err(BtError::MalformedEvent);
        }
        if ver_params[0] != HCI_STATUS_SUCCESS {
            return Err(BtError::HciStatus {
                opcode: HCI_READ_LOCAL_VERSION,
                status: ver_params[0],
            });
        }
        let hci_version = ver_params[1];
        let hci_revision = u16::from_le_bytes([ver_params[2], ver_params[3]]);
        let lmp_version = ver_params[4];
        let manufacturer = u16::from_le_bytes([ver_params[5], ver_params[6]]);
        let lmp_subversion = u16::from_le_bytes([ver_params[7], ver_params[8]]);

        // 3. Vendor Controller Awake (0xFC77) — byte 0 = 0x00 inhibits BTC deep sleep
        const WAKE_PARAMS: [u8; 8] = [0x00, 0x01, 0xD0, 0x07, 0x32, 0x00, 0x00, 0x00];
        let wake_evt = self
            .transport
            .send_cmd_wait_event(HCI_BES_CONTROLLER_AWAKE, &WAKE_PARAMS, CMD_TIMEOUT)
            .await?;
        let wake_status = extract_status(&wake_evt, HCI_BES_CONTROLLER_AWAKE)?;
        if wake_status != HCI_STATUS_SUCCESS && !is_unsupported_le(wake_status) {
            return Err(BtError::HciStatus {
                opcode: HCI_BES_CONTROLLER_AWAKE,
                status: wake_status,
            });
        }

        // 4. Query controller ACL buffer sizes (0x1005 & 0x2002) for safe L2CAP fragmentation
        self.query_buffer_sizes().await?;

        // 5. Set Event Mask (0x0C01) & LE Set Event Mask (0x2001) so LE Connection Complete fires
        const EVT_MASK: [u8; 8] = [0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0xFF, 0x3F];
        let _ = self.send_optional_cmd(HCI_SET_EVENT_MASK, &EVT_MASK).await?;

        const LE_EVT_MASK: [u8; 8] = [0xFF, 0x0B, 0x00, 0x00, 0x00, 0x00, 0x00, 0x00];
        let _ = self
            .send_optional_cmd(HCI_LE_SET_EVENT_MASK, &LE_EVT_MASK)
            .await?;

        // 6. Configure Public BD_ADDR (BES vendor 0xFC72) & Static Random Address (0x2005)
        let mut bes_le = [0u8; 7];
        bes_le[0] = 0x01; // selector 1 = LE public address
        bes_le[1..7].copy_from_slice(&le_le);
        let _ = self.send_optional_cmd(HCI_BES_SET_BD_ADDR, &bes_le).await?;

        let mut bes_classic = [0u8; 7];
        bes_classic[0] = 0x00; // selector 0 = Classic public address
        bes_classic[1..7].copy_from_slice(&classic_le);
        let _ = self
            .send_optional_cmd(HCI_BES_SET_BD_ADDR, &bes_classic)
            .await?;

        let mut random_addr = le_le;
        random_addr[5] |= 0xC0; // Static random address requires two MSBs = 11
        let _ = self
            .send_optional_cmd(HCI_LE_SET_RANDOM_ADDRESS, &random_addr)
            .await?;

        self.state = BtState::ControllerReady;
        self.acl_in_flight = 0;
        let _ = self.transport.take_acl_completed();
        self.conn_disconnect_seq = self.transport.disconnect_event_seq();

        // 7. Configure and enable BLE advertising (gracefully tolerate offline stub 0x01)
        let ble_advertising = self.start_advertising(DEFAULT_DEVICE_NAME).await?;
        self.adv_capable = ble_advertising;

        let info = ControllerInfo {
            hci_version,
            hci_revision,
            lmp_version,
            manufacturer,
            lmp_subversion,
            ble_advertising,
            vendor_hci_ok,
            vendor_hci_total,
        };
        self.info = Some(info);
        log_println!(
            "[BT] HCI ready | ver={} rev=0x{:04X} mfg=0x{:04X} | acl={}B | blob={} | ble_adv={}",
            info.hci_version,
            info.hci_revision,
            info.manufacturer,
            self.acl_data_len,
            radio::has_embedded_radio_blob(),
            info.ble_advertising
        );
        Ok(info)
    }

    async fn query_buffer_sizes(&mut self) -> Result<(), BtError> {
        let mut br_len = 0usize;
        let mut br_pkts = 0u16;
        if let Ok(evt) = self
            .transport
            .send_cmd_wait_event(HCI_READ_BUFFER_SIZE, &[], CMD_TIMEOUT)
            .await
            && let Some(p) = evt.command_complete_params(HCI_READ_BUFFER_SIZE)
            && p.len() >= 8
            && p[0] == HCI_STATUS_SUCCESS
        {
            br_len = u16::from_le_bytes([p[1], p[2]]) as usize;
            br_pkts = u16::from_le_bytes([p[4], p[5]]);
        }

        if let Ok(evt) = self
            .transport
            .send_cmd_wait_event(HCI_LE_READ_BUFFER_SIZE, &[], CMD_TIMEOUT)
            .await
            && let Some(p) = evt.command_complete_params(HCI_LE_READ_BUFFER_SIZE)
            && p.len() >= 4
            && p[0] == HCI_STATUS_SUCCESS
        {
            let le_len = u16::from_le_bytes([p[1], p[2]]) as usize;
            let le_pkts = p[3] as u16;
            if le_len > 0 && le_pkts > 0 {
                let clamped = le_len.clamp(27, MAX_H4_PACKET_SIZE - 5);
                self.hw_acl_data_len = clamped;
                self.acl_data_len = clamped;
                self.acl_max_pkts = le_pkts;
                return Ok(());
            }
        }

        if br_len > 0 && br_pkts > 0 {
            let clamped = br_len.clamp(27, MAX_H4_PACKET_SIZE - 5);
            self.hw_acl_data_len = clamped;
            self.acl_data_len = clamped;
            self.acl_max_pkts = br_pkts;
        }
        Ok(())
    }

    async fn send_optional_cmd(&mut self, opcode: u16, params: &[u8]) -> Result<bool, BtError> {
        let evt = self
            .transport
            .send_cmd_wait_event(opcode, params, CMD_TIMEOUT)
            .await?;
        let status = extract_status(&evt, opcode)?;
        if status == HCI_STATUS_SUCCESS {
            Ok(true)
        } else if is_unsupported_le(status) {
            Ok(false)
        } else {
            // Non-fatal vendor/optional mismatch is logged but does not abort bring-up.
            log_println!("[BT] optional cmd 0x{:04X} status=0x{:02X}", opcode, status);
            Ok(false)
        }
    }

    /// Configure BLE `ADV_IND` advertising with RNLink service UUID `0xB81D`,
    /// Complete Local Name `device_name`, and RayNeo Scan Response data, then enable advertising.
    ///
    /// Returns `Ok(true)` if accepted by the controller, or `Ok(false)` if the controller
    /// responds with `0x01` (Unknown HCI Command) / `0x11` (Unsupported Feature), as in
    /// Renode's offline HCI stub mode.
    pub async fn start_advertising(&mut self, device_name: &str) -> Result<bool, BtError> {
        self.gatt.set_device_name(device_name);
        self.link.set_device_name(device_name);

        // LE Set Advertising Parameters (0x2006) — 15 bytes:
        // Interval 30 ms..60 ms (0x0030..0x0060), ADV_IND (0x00), Public own/peer addr,
        // Channels 37|38|39 (0x07), Allow scan & connect from any (0x00).
        let adv_params: [u8; 15] = [
            0x30, 0x00, // Advertising_Interval_Min = 48 * 0.625 ms = 30 ms
            0x60, 0x00, // Advertising_Interval_Max = 96 * 0.625 ms = 60 ms
            0x00, // Advertising_Type = ADV_IND
            0x00, // Own_Address_Type = Public
            0x00, // Peer_Address_Type = Public
            0x00, 0x00, 0x00, 0x00, 0x00, 0x00, // Peer_Address
            0x07, // Advertising_Channel_Map = ch 37, 38, 39
            0x00, // Advertising_Filter_Policy = allow all
        ];
        let p_evt = self
            .transport
            .send_cmd_wait_event(HCI_LE_SET_ADVERTISING_PARAMETERS, &adv_params, CMD_TIMEOUT)
            .await?;
        let p_status = extract_status(&p_evt, HCI_LE_SET_ADVERTISING_PARAMETERS)?;
        if is_unsupported_le(p_status) {
            self.state = BtState::ControllerReady;
            return Ok(false);
        }
        if p_status != HCI_STATUS_SUCCESS {
            return Err(BtError::HciStatus {
                opcode: HCI_LE_SET_ADVERTISING_PARAMETERS,
                status: p_status,
            });
        }

        // LE Set Advertising Data (0x2008) — 32 bytes: [len, ad_bytes[31]]
        let adv_data = build_advertising_data(RNLINK_SERVICE_UUID_16, device_name);
        let d_evt = self
            .transport
            .send_cmd_wait_event(HCI_LE_SET_ADVERTISING_DATA, &adv_data, CMD_TIMEOUT)
            .await?;
        let d_status = extract_status(&d_evt, HCI_LE_SET_ADVERTISING_DATA)?;
        if is_unsupported_le(d_status) {
            self.state = BtState::ControllerReady;
            return Ok(false);
        }
        if d_status != HCI_STATUS_SUCCESS {
            return Err(BtError::HciStatus {
                opcode: HCI_LE_SET_ADVERTISING_DATA,
                status: d_status,
            });
        }

        // LE Set Scan Response Data (0x2009) — 32 bytes: RayNeo manufacturer metadata
        let scan_rsp = build_scan_response_data(self.identity_mac_display);
        let s_evt = self
            .transport
            .send_cmd_wait_event(HCI_LE_SET_SCAN_RESPONSE_DATA, &scan_rsp, CMD_TIMEOUT)
            .await?;
        let s_status = extract_status(&s_evt, HCI_LE_SET_SCAN_RESPONSE_DATA)?;
        if is_unsupported_le(s_status) {
            self.state = BtState::ControllerReady;
            return Ok(false);
        }
        if s_status != HCI_STATUS_SUCCESS {
            return Err(BtError::HciStatus {
                opcode: HCI_LE_SET_SCAN_RESPONSE_DATA,
                status: s_status,
            });
        }

        // LE Set Advertising Enable (0x200A) — 1 byte: 0x01 (Enable)
        let e_evt = self
            .transport
            .send_cmd_wait_event(HCI_LE_SET_ADVERTISING_ENABLE, &[0x01], CMD_TIMEOUT)
            .await?;
        let e_status = extract_status(&e_evt, HCI_LE_SET_ADVERTISING_ENABLE)?;
        if is_unsupported_le(e_status) {
            self.state = BtState::ControllerReady;
            return Ok(false);
        }
        if e_status != HCI_STATUS_SUCCESS {
            return Err(BtError::HciStatus {
                opcode: HCI_LE_SET_ADVERTISING_ENABLE,
                status: e_status,
            });
        }

        self.state = BtState::Advertising;
        Ok(true)
    }

    /// Disable BLE advertising (`0x200A`, param `[0x00]`).
    pub async fn stop_advertising(&mut self) -> Result<(), BtError> {
        let evt = self
            .transport
            .send_cmd_wait_event(HCI_LE_SET_ADVERTISING_ENABLE, &[0x00], CMD_TIMEOUT)
            .await?;
        let status = extract_status(&evt, HCI_LE_SET_ADVERTISING_ENABLE)?;
        if status == HCI_STATUS_SUCCESS || is_unsupported_le(status) {
            if self.state == BtState::Advertising {
                self.state = BtState::ControllerReady;
            }
            if let Some(info) = self.info.as_mut() {
                info.ble_advertising = false;
            }
            Ok(())
        } else {
            Err(BtError::HciStatus {
                opcode: HCI_LE_SET_ADVERTISING_ENABLE,
                status,
            })
        }
    }

    /// Await the next inbound H4 packet and update controller connection state.
    pub async fn poll_event(&mut self) -> BtEvent {
        let pkt = self.transport.recv_h4().await;
        self.process_inbound(pkt)
    }

    /// Non-blocking poll for an inbound H4 packet.
    pub fn try_poll_event(&mut self) -> Option<BtEvent> {
        let pkt = self.transport.try_recv_h4()?;
        Some(self.process_inbound(pkt))
    }

    /// Cancel-safely await the next raw inbound H4 packet from the controller RX queue.
    ///
    /// This method ONLY awaits `self.transport.recv_h4().await` — it performs zero
    /// HCI/mailbox TX and does not mutate controller state. Callers can safely race
    /// `bt.wait_rx_packet()` inside `embassy_futures::select` against outbound
    /// glasses->phone notification channels without risking mid-packet TX corruption.
    ///
    /// Pass the returned [`H4Packet`] directly into [`Self::handle_rx_packet`] (run to
    /// completion outside `select`), then drain any additional queued events via
    /// [`Self::pop_pending_event`].
    pub async fn wait_rx_packet(&mut self) -> H4Packet {
        self.transport.recv_h4().await
    }

    /// Pop the next queued [`BleAppEvent`] without waiting for another H4 packet.
    ///
    /// Callers using the cancel-safe [`Self::wait_rx_packet`] / [`Self::handle_rx_packet`]
    /// split should drain `pop_pending_event()` after each `handle_rx_packet` call so
    /// multiple RNLink frames coalesced in a single ATT write are delivered immediately.
    #[inline]
    pub fn pop_pending_event(&mut self) -> Option<BleAppEvent> {
        self.pending_events.pop_front()
    }

    /// Process an already-received [`H4Packet`] to completion without cancellation.
    ///
    /// Drives connection/disconnection lifecycle (including auto re-advertising on
    /// disconnect), LE connection parameter negotiation, L2CAP reassembly, ATT/GATT
    /// server responses, `0x10` OpenRayneo guest authentication, `0x09` OTA preflight,
    /// `0xF3` diagnostics & Fast Rust OTA, and `0x0F`/`0x15`/`0xF0`/`0xF1` application
    /// message passthrough, returning the next ready [`BleAppEvent`] (if any).
    pub async fn handle_rx_packet<D: DiagProvider>(
        &mut self,
        pkt: H4Packet,
        diag: &mut D,
    ) -> Option<BleAppEvent> {
        self.sync_acl_credits();

        match self.process_inbound(pkt) {
            BtEvent::Connected { handle } => {
                self.l2cap.reset();
                self.gatt.reset_connection();
                self.link.reset_session();
                self.acl_in_flight = 0;
                self.acl_data_len = self.hw_acl_data_len;
                let _ = self.transport.take_acl_completed();
                self.conn_disconnect_seq = self.transport.disconnect_event_seq();
                self.pending_events.clear();
                log_println!("[BT] LE connected | handle=0x{:04X}", handle);
                Some(BleAppEvent::Connected { handle })
            }
            BtEvent::Disconnected { handle, reason } => {
                self.l2cap.reset();
                self.gatt.reset_connection();
                self.link.reset_session();
                self.acl_in_flight = 0;
                self.acl_data_len = self.hw_acl_data_len;
                let _ = self.transport.take_acl_completed();
                log_println!(
                    "[BT] LE disconnected | handle=0x{:04X} reason=0x{:02X}",
                    handle,
                    reason
                );
                if self.adv_capable {
                    self.resume_advertising_after_disconnect().await;
                }
                self.pending_events.clear();
                Some(BleAppEvent::Disconnected { handle, reason })
            }
            BtEvent::AclData(pkt) => self.handle_acl_packet(&pkt, diag).await,
            BtEvent::HciEvent(pkt) => {
                let bytes = pkt.as_slice();
                // Reply to LE Remote Connection Parameter Request (subevent 0x06) with 0x2020 so
                // Android CONNECTION_PRIORITY_HIGH succeeds instead of hitting 40s LL timeout 0x22!
                if bytes.len() >= 14
                    && bytes[1] == EVT_LE_META
                    && bytes[3] == LE_SUBEVT_REMOTE_CONN_PARAM_REQ
                {
                    let mut reply = [0u8; 14];
                    reply[..10].copy_from_slice(&bytes[4..14]);
                    // Fire-and-forget `send_cmd` (NOT `send_cmd_wait_event`!): waiting synchronously
                    // on RX_CHANNEL would drop concurrent inbound ATT/ACL packets during service discovery!
                    let _ = self
                        .transport
                        .send_cmd(HCI_LE_REMOTE_CONN_PARAM_REQ_REPLY, &reply)
                        .await;
                    let int_min = u16::from_le_bytes([bytes[6], bytes[7]]);
                    let int_max = u16::from_le_bytes([bytes[8], bytes[9]]);
                    log_println!(
                        "[BT] accepted LE conn params interval={}..{} (*1.25ms)",
                        int_min,
                        int_max
                    );
                }
                self.pending_events.pop_front()
            }
        }
    }

    /// Drive one step of the full BLE Peripheral stack (HCI events, L2CAP reassembly,
    /// ATT/GATT server responses, OpenRayneo guest authentication, `0xF3` diagnostics,
    /// `0x09` read-only OTA preflight, and auto re-advertising after disconnect).
    ///
    /// Returns `Some(BleAppEvent)` when a connection lifecycle change, guest registration,
    /// diagnostic query, trial-end request, or application RNLink message occurs; returns
    /// `None` for purely internal protocol traffic (ATT discovery, MTU exchange, ACL fragments).
    ///
    /// Note: For racing inbound BLE packets against an outbound glasses->phone notification
    /// channel inside `embassy_futures::select`, use the cancel-safe split
    /// [`Self::wait_rx_packet`] -> [`Self::handle_rx_packet`] -> [`Self::pop_pending_event`].
    pub async fn poll_ble_step(
        &mut self,
        responder: &mut impl DiagProvider,
    ) -> Option<BleAppEvent> {
        if let Some(ev) = self.pop_pending_event() {
            return Some(ev);
        }

        let pkt = self.wait_rx_packet().await;
        self.handle_rx_packet(pkt, responder).await
    }

    async fn resume_advertising_after_disconnect(&mut self) {
        // Re-run full advertising setup on disconnect so BES1700 silicon always resumes ADV,
        // retrying transient 0x0C (Command Disallowed) / TxTimeout / Timeout up to 3 attempts.
        for attempt in 1..=RE_ADV_MAX_ATTEMPTS {
            match self.start_advertising(DEFAULT_DEVICE_NAME).await {
                Ok(true) => {
                    self.state = BtState::Advertising;
                    if let Some(info) = self.info.as_mut() {
                        info.ble_advertising = true;
                    }
                    if attempt > 1 {
                        log_println!(
                            "[BT] BLE re-advertising resumed (attempt {}/{})",
                            attempt,
                            RE_ADV_MAX_ATTEMPTS
                        );
                    } else {
                        log_println!("[BT] BLE re-advertising resumed");
                    }
                    return;
                }
                Ok(false) => {
                    if let Some(info) = self.info.as_mut() {
                        info.ble_advertising = false;
                    }
                    log_println!(
                        "[BT] BLE re-advertising unsupported by controller (attempt {}/{})",
                        attempt,
                        RE_ADV_MAX_ATTEMPTS
                    );
                    return;
                }
                Err(err) => {
                    let retryable = is_transient_adv_error(err);
                    log_println!(
                        "[BT] BLE re-advertising failed (attempt {}/{}): {:?}",
                        attempt,
                        RE_ADV_MAX_ATTEMPTS,
                        err
                    );
                    if !retryable || attempt == RE_ADV_MAX_ATTEMPTS {
                        if let Some(info) = self.info.as_mut() {
                            info.ble_advertising = false;
                        }
                        log_println!("[BT] BLE re-advertising aborted: {:?}", err);
                        return;
                    }
                    Timer::after(RE_ADV_RETRY_DELAY).await;
                }
            }
        }
    }

    async fn handle_acl_packet(
        &mut self,
        pkt: &H4Packet,
        responder: &mut impl DiagProvider,
    ) -> Option<BleAppEvent> {
        let Some(pdu) = self.l2cap.push_acl(pkt.as_slice()) else {
            return self.pending_events.pop_front();
        };

        match pdu.cid {
            L2CAP_CID_ATT => {
                let (action, att_resp) = {
                    let mut resp = [0u8; ATT_MAX_MTU as usize];
                    let payload = self.l2cap.payload(pdu);
                    let action = self.gatt.handle_att_pdu(payload, &mut resp);
                    (action, resp)
                };

                if action.response_len > 0 {
                    let _ = self
                        .send_l2cap_pdu(
                            pdu.conn_handle,
                            L2CAP_CID_ATT,
                            &att_resp[..action.response_len],
                        )
                        .await;
                }
                if action.mtu_updated {
                    log_println!("[BT] ATT MTU -> {}", self.gatt.mtu());
                }
                if action.cccd_updated {
                    log_println!("[BT] ATT CCCD -> notify={}", self.gatt.notifications_enabled());
                }
                if action.rnlink_rx_ready {
                    self.drain_rnlink_frames(pdu.conn_handle, responder).await;
                }
                self.pending_events.pop_front()
            }
            L2CAP_CID_SMP => {
                // Reject new pairing requests cleanly ("Pairing Not Supported", reason 0x05).
                let is_pairing_req = self.l2cap.payload(pdu).first().copied() == Some(0x01);
                if is_pairing_req {
                    let _ = self
                        .send_l2cap_pdu(pdu.conn_handle, L2CAP_CID_SMP, &[0x05, 0x05])
                        .await;
                }
                self.pending_events.pop_front()
            }
            _ => self.pending_events.pop_front(),
        }
    }

    async fn drain_rnlink_frames(
        &mut self,
        conn_handle: u16,
        responder: &mut impl DiagProvider,
    ) {
        let mut ack_buf = [0u8; 16];
        let mut reply_buf = [0u8; MAX_LINK_REPLY_BYTES];

        for _ in 0..8 {
            let step = {
                let mut payload_buf = [0u8; 512];
                match self.gatt.rx_decoder_mut().next_frame(&mut payload_buf) {
                    Ok(Some(frame)) => {
                        let out = self.link.handle_frame(
                            &frame,
                            self.gatt.mtu(),
                            responder,
                            &mut ack_buf,
                            &mut reply_buf,
                        );
                        Some((out.ack_len, out.reply_len, out.event))
                    }
                    Ok(None) => None,
                    Err(rnlink::RnLinkError::BufferTooSmall) => {
                        log_println!("[BT] dropped oversized RNLink frame (>512B payload)");
                        continue;
                    }
                    Err(_) => continue,
                }
            };

            let Some((ack_len, reply_len, app_ev)) = step else {
                break;
            };

            if self.gatt.notifications_enabled() {
                if ack_len > 0 {
                    let _ = self.send_notify(conn_handle, &ack_buf[..ack_len]).await;
                }
                if reply_len > 0 {
                    let _ = self.send_notify(conn_handle, &reply_buf[..reply_len]).await;
                }
            }

            if let Some(ev) = app_ev {
                if self.pending_events.is_full() && ev.as_command().is_some() {
                    let _ = self.pending_events.pop_front();
                }
                let _ = self.pending_events.push_back(ev);
            }
        }
    }

    #[inline]
    fn sync_acl_credits(&mut self) {
        let completed = self.transport.take_acl_completed();
        if completed > 0 {
            self.acl_in_flight = self.acl_in_flight.saturating_sub(completed);
        }
    }

    #[inline]
    fn is_active_link_disconnected(&self, conn_handle: u16) -> bool {
        self.conn_handle == Some(conn_handle)
            && self.transport.disconnect_event_seq() != self.conn_disconnect_seq
    }

    async fn wait_for_acl_credit(&mut self, conn_handle: u16) -> Result<(), BtError> {
        let limit = self.acl_max_pkts.max(1);
        if self.is_active_link_disconnected(conn_handle) {
            return Err(BtError::InvalidPacket);
        }
        self.sync_acl_credits();
        if self.acl_in_flight < limit {
            return Ok(());
        }

        let deadline = Instant::now() + ACL_CREDIT_TIMEOUT;
        loop {
            if self.is_active_link_disconnected(conn_handle) {
                return Err(BtError::InvalidPacket);
            }
            self.sync_acl_credits();
            if self.acl_in_flight < limit {
                return Ok(());
            }
            let now = Instant::now();
            if now >= deadline {
                log_println!(
                    "[BT] ACL credit timeout (in_flight={} max={})",
                    self.acl_in_flight,
                    limit
                );
                return Err(BtError::TxTimeout);
            }
            // Reset signal BEFORE re-checking atomic counters to close the ISR wakeup race.
            self.transport.reset_acl_credit_signal();
            if self.is_active_link_disconnected(conn_handle) {
                return Err(BtError::InvalidPacket);
            }
            self.sync_acl_credits();
            if self.acl_in_flight < limit {
                return Ok(());
            }
            let remaining = deadline - now;
            let _ = select(
                self.transport.wait_acl_credit_signal(),
                Timer::after(remaining),
            )
            .await;
        }
    }

    async fn send_acl_fragment(
        &mut self,
        conn_handle: u16,
        pb_flag: u8,
        payload: &[u8],
    ) -> Result<(), BtError> {
        self.wait_for_acl_credit(conn_handle).await?;
        self.transport
            .send_acl(conn_handle, pb_flag, payload)
            .await?;
        self.acl_in_flight = self.acl_in_flight.saturating_add(1);
        self.sync_acl_credits();
        Ok(())
    }

    async fn send_l2cap_pdu(
        &mut self,
        conn_handle: u16,
        cid: u16,
        pdu: &[u8],
    ) -> Result<(), BtError> {
        let mut l2cap = [0u8; MAX_L2CAP_BUF];
        let total_len = gatt::encode_l2cap_pdu(cid, pdu, &mut l2cap)?;

        let frag_max = self.acl_data_len.clamp(27, MAX_H4_PACKET_SIZE - 5);
        let mut offset = 0usize;
        let mut first = true;
        while offset < total_len {
            let end = (offset + frag_max).min(total_len);
            let pb_flag = if first { 0 } else { 1 };
            self.send_acl_fragment(conn_handle, pb_flag, &l2cap[offset..end])
                .await?;
            offset = end;
            first = false;
        }
        Ok(())
    }

    /// Transmit raw bytes as ATT Handle Value Notification(s) (`0x1B` on handle `0x0014`),
    /// chunked to `MTU - 3` bytes, fragmented across HCI ACL packets, and paced by
    /// controller ACL buffer credits (`acl_in_flight` / `acl_max_pkts`).
    pub async fn send_notify(
        &mut self,
        conn_handle: u16,
        payload: &[u8],
    ) -> Result<(), BtError> {
        if payload.is_empty() {
            return Ok(());
        }
        let effective_mtu = self.gatt.mtu().clamp(ATT_MIN_MTU, ATT_MAX_MTU) as usize;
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
            self.send_l2cap_pdu(conn_handle, L2CAP_CID_ATT, &att_buf[..3 + chunk.len()])
                .await?;
            offset = end;
        }
        Ok(())
    }

    /// Encode and send an RNLink data frame over the active BLE notification channel.
    pub async fn send_rnlink_frame(
        &mut self,
        business: rnlink::Business,
        ack_required: bool,
        payload: &[u8],
    ) -> Result<(), BtError> {
        let Some(conn_handle) = self.conn_handle else {
            return Err(BtError::InvalidPacket);
        };
        if !self.gatt.notifications_enabled() {
            return Ok(());
        }
        let mut frame_buf = [0u8; MAX_LINK_REPLY_BYTES];
        let seq = self.link.next_sequence();
        let len = rnlink::encode_data_frame(seq, business, ack_required, payload, &mut frame_buf)
            .map_err(|_| BtError::InvalidPacket)?;
        self.send_notify(conn_handle, &frame_buf[..len]).await
    }

    /// Current controller lifecycle state.
    #[inline]
    pub const fn state(&self) -> BtState {
        self.state
    }

    /// Cached [`ControllerInfo`] populated by [`BtController::init`].
    #[inline]
    pub const fn info(&self) -> Option<ControllerInfo> {
        self.info
    }

    /// Radio firmware mode used during initialization.
    #[inline]
    pub const fn radio_mode(&self) -> RadioMode {
        self.radio_mode
    }

    /// Active LE connection handle when in [`BtState::Connected`].
    #[inline]
    pub const fn connection_handle(&self) -> Option<u16> {
        self.conn_handle
    }

    /// Currently negotiated ATT MTU (`23..=247`).
    #[inline]
    pub const fn gatt_mtu(&self) -> u16 {
        self.gatt.mtu()
    }

    /// Returns `true` when an LE link is active and the peer has enabled RNLink GATT
    /// notifications (`0x0015` CCCD bit 0).
    #[inline]
    pub const fn is_notifications_enabled(&self) -> bool {
        self.conn_handle.is_some() && self.gatt.notifications_enabled()
    }

    /// Alias for [`Self::is_notifications_enabled`] kept for backwards compatibility.
    #[inline]
    pub const fn is_notify_enabled(&self) -> bool {
        self.is_notifications_enabled()
    }

    /// Returns `true` when an LE link is active and the peer has completed OpenRayneo
    /// guest authentication (`0x10` cmd 17 -> 24 -> 25).
    #[inline]
    pub const fn is_registered(&self) -> bool {
        self.conn_handle.is_some() && self.link.is_registered()
    }

    /// Number of Host-to-Controller HCI ACL packets currently in flight awaiting
    /// `Number_Of_Completed_Packets` (`0x13`).
    #[inline]
    pub fn acl_in_flight(&self) -> u16 {
        self.acl_in_flight
            .saturating_sub(self.transport.pending_acl_completed())
    }

    /// Maximum concurrent Host-to-Controller HCI ACL packets supported by the controller.
    #[inline]
    pub const fn acl_max_pkts(&self) -> u16 {
        self.acl_max_pkts
    }

    /// Device identity MAC in MSB-first display order (factory NOR or `02:00:00:4E:52:01`).
    #[inline]
    pub const fn identity_mac(&self) -> [u8; 6] {
        self.identity_mac_display
    }

    /// Maximum controller HCI ACL payload bytes per fragment.
    #[inline]
    pub const fn acl_data_len(&self) -> usize {
        self.acl_data_len
    }

    /// Controller hardware HCI ACL buffer size discovered during init (`LE_READ_BUFFER_SIZE`).
    #[inline]
    pub const fn hw_acl_data_len(&self) -> usize {
        self.hw_acl_data_len
    }

    /// Borrow the underlying [`BtTransport`].
    #[inline]
    pub const fn transport(&self) -> &BtTransport {
        &self.transport
    }

    /// Mutably borrow the underlying [`BtTransport`] for raw HCI / ACL traffic.
    #[inline]
    pub fn transport_mut(&mut self) -> &mut BtTransport {
        &mut self.transport
    }

    fn process_inbound(&mut self, pkt: H4Packet) -> BtEvent {
        let bytes = pkt.as_slice();
        match pkt.packet_type() {
            Some(H4PacketType::Acl) => BtEvent::AclData(pkt),
            Some(H4PacketType::Event) if bytes.len() >= 3 => {
                let evt_code = bytes[1];
                if evt_code == EVT_LE_META && bytes.len() >= 7 {
                    let subevent = bytes[3];
                    let status = bytes[4];
                    if (subevent == LE_SUBEVT_CONNECTION_COMPLETE
                        || subevent == LE_SUBEVT_ENHANCED_CONNECTION_COMPLETE
                        || subevent == LE_SUBEVT_ENHANCED_CONNECTION_COMPLETE_V2)
                        && status == HCI_STATUS_SUCCESS
                    {
                        let handle = u16::from_le_bytes([bytes[5], bytes[6]]) & 0x0FFF;
                        self.conn_handle = Some(handle);
                        self.state = BtState::Connected;
                        self.acl_data_len = self.hw_acl_data_len;
                        return BtEvent::Connected { handle };
                    } else if subevent == LE_SUBEVT_DATA_LENGTH_CHANGE && bytes.len() >= 10 {
                        let tx_octets = u16::from_le_bytes([bytes[6], bytes[7]]) as usize;
                        if tx_octets >= 27 {
                            self.acl_data_len = tx_octets
                                .min(self.hw_acl_data_len)
                                .min(MAX_H4_PACKET_SIZE - 5);
                        }
                    }
                } else if evt_code == EVT_DISCONNECTION_COMPLETE && bytes.len() >= 7 {
                    let status = bytes[3];
                    if status == HCI_STATUS_SUCCESS {
                        let handle = u16::from_le_bytes([bytes[4], bytes[5]]) & 0x0FFF;
                        let reason = bytes[6];
                        if self.conn_handle == Some(handle) {
                            self.conn_handle = None;
                            self.state = BtState::ControllerReady;
                            self.acl_data_len = self.hw_acl_data_len;
                        }
                        return BtEvent::Disconnected { handle, reason };
                    }
                } else if evt_code == EVT_NUMBER_OF_COMPLETED_PACKETS && bytes.len() >= 4 {
                    let completed = count_completed_acl_packets(bytes).min(u16::MAX as u32) as u16;
                    self.acl_in_flight = self.acl_in_flight.saturating_sub(completed);
                }
                BtEvent::HciEvent(pkt)
            }
            _ => BtEvent::HciEvent(pkt),
        }
    }
}

/// Build the 32-byte parameter payload for `HCI_LE_SET_ADVERTISING_DATA` (`0x2008`):
/// `[total_len, Flags(0x06), Complete 16-bit Service UUID, Complete Local Name, 0...]`.
pub fn build_advertising_data(service_uuid_16: u16, device_name: &str) -> [u8; 32] {
    let mut out = [0u8; 32];
    let mut pos = 1usize; // byte 0 is Advertising_Data_Length

    // 1. Flags: LE General Discoverable | BR/EDR Not Supported (3 bytes)
    out[pos] = 0x02;
    out[pos + 1] = 0x01;
    out[pos + 2] = 0x06;
    pos += 3;

    // 2. Complete List of 16-bit Service Class UUIDs (4 bytes)
    let uuid_le = service_uuid_16.to_le_bytes();
    out[pos] = 0x03;
    out[pos + 1] = 0x03;
    out[pos + 2] = uuid_le[0];
    out[pos + 3] = uuid_le[1];
    pos += 4;

    // 3. Complete (or Shortened if > remaining space) Local Name
    let remaining_for_name = 32usize.saturating_sub(pos + 2);
    let name_bytes = device_name.as_bytes();
    let copy_len = name_bytes.len().min(remaining_for_name);
    if copy_len > 0 {
        out[pos] = (copy_len + 1) as u8;
        out[pos + 1] = if copy_len == name_bytes.len() {
            0x09 // Complete Local Name
        } else {
            0x08 // Shortened Local Name
        };
        out[pos + 2..pos + 2 + copy_len].copy_from_slice(&name_bytes[..copy_len]);
        pos += 2 + copy_len;
    }

    out[0] = (pos - 1) as u8;
    out
}

/// Build the 32-byte parameter payload for `HCI_LE_SET_SCAN_RESPONSE_DATA` (`0x2009`),
/// exposing the RayNeo manufacturer-specific advertisement (`0x5716`) for companion discovery.
pub fn build_scan_response_data(identity_mac_display: [u8; 6]) -> [u8; 32] {
    let mut out = [0u8; 32];
    out[0] = 20; // Scan_Response_Data_Length
    out[1] = 0x13; // AD element length (19 bytes)
    out[2] = 0xFF; // Manufacturer Specific Data
    out[3] = 0x16; // Company ID 0x5716 (little-endian)
    out[4] = 0x57;
    out[5] = 0x06; // RayNeo iO model identifier
    out[6..12].copy_from_slice(&identity_mac_display);
    out[12] = 0x11; // Color | 0x10
    out[13] = 0x10; // State: unbound, new companions allowed
    // bytes 14..20: zero phone_id (unbound), byte 20: lens flag 0
    out
}

#[inline]
const fn is_unsupported_le(status: u8) -> bool {
    status == HCI_STATUS_UNKNOWN_COMMAND || status == HCI_STATUS_UNSUPPORTED_FEATURE
}

#[inline]
const fn is_transient_adv_error(err: BtError) -> bool {
    matches!(
        err,
        BtError::TxTimeout
            | BtError::Timeout
            | BtError::HciStatus {
                status: HCI_STATUS_COMMAND_DISALLOWED,
                ..
            }
    )
}

fn extract_status(pkt: &H4Packet, opcode: u16) -> Result<u8, BtError> {
    if let Some(params) = pkt.command_complete_params(opcode) {
        return params.first().copied().ok_or(BtError::MalformedEvent);
    }
    if let Some(status) = pkt.command_status(opcode) {
        return Ok(status);
    }
    Err(BtError::MalformedEvent)
}

fn expect_status(pkt: &H4Packet, opcode: u16) -> Result<(), BtError> {
    let status = extract_status(pkt, opcode)?;
    if status == HCI_STATUS_SUCCESS {
        Ok(())
    } else {
        Err(BtError::HciStatus { opcode, status })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::hci::with_test_lock;
    use crate::link_service::DiagKind;
    use embassy_futures::block_on;
    use heapless::String;

    struct DummyDiag;

    impl DiagProvider for DummyDiag {
        fn write_boot_status_json(&mut self, _out: &mut String<384>) {}
        fn read_ram_log_chunk(&mut self, _from: u32, _buf: &mut [u8]) -> (usize, bool) {
            (0, false)
        }
        fn write_telemetry_json(&mut self, _out: &mut String<384>) {}
    }

    fn make_conn_complete(handle: u16) -> H4Packet {
        let h = handle.to_le_bytes();
        H4Packet::from_slice(&[
            H4PacketType::Event as u8,
            EVT_LE_META,
            0x13,
            LE_SUBEVT_CONNECTION_COMPLETE,
            HCI_STATUS_SUCCESS,
            h[0],
            h[1],
            0x01,
            0x00,
            0x11,
            0x22,
            0x33,
            0x44,
            0x55,
            0x66,
            0x06,
            0x00,
            0x00,
            0x00,
            0xC8,
            0x00,
            0x00,
        ])
        .expect("valid conn complete")
    }

    fn make_data_length_change(handle: u16, tx_octets: u16) -> H4Packet {
        let h = handle.to_le_bytes();
        let tx = tx_octets.to_le_bytes();
        H4Packet::from_slice(&[
            H4PacketType::Event as u8,
            EVT_LE_META,
            0x0B,
            LE_SUBEVT_DATA_LENGTH_CHANGE,
            h[0],
            h[1],
            tx[0],
            tx[1],
            0x48,
            0x08,
            tx[0],
            tx[1],
            0x48,
            0x08,
        ])
        .expect("valid data length change")
    }

    fn make_disconnect(handle: u16, reason: u8) -> H4Packet {
        let h = handle.to_le_bytes();
        H4Packet::from_slice(&[
            H4PacketType::Event as u8,
            EVT_DISCONNECTION_COMPLETE,
            0x04,
            HCI_STATUS_SUCCESS,
            h[0],
            h[1],
            reason,
        ])
        .expect("valid disconnect")
    }

    #[test]
    fn data_length_change_clamped_to_hw_buffer_and_reset_on_lifecycle() {
        with_test_lock(|| {
            let mut bt = BtController::new(BtTransport::new_for_test());
            bt.hw_acl_data_len = 128;
            bt.acl_data_len = 128;

            let ev = bt.process_inbound(make_conn_complete(0x0040));
            assert!(matches!(ev, BtEvent::Connected { handle: 0x0040 }));
            assert_eq!(bt.acl_data_len(), 128);

            // Peer proposes 251 octets, but hardware buffer is 128 -> must clamp to 128.
            let _ = bt.process_inbound(make_data_length_change(0x0040, 251));
            assert_eq!(bt.acl_data_len(), 128);

            // Peer negotiates smaller 64 octets -> accepted.
            let _ = bt.process_inbound(make_data_length_change(0x0040, 64));
            assert_eq!(bt.acl_data_len(), 64);

            // Disconnect resets acl_data_len back to hw_acl_data_len.
            let disc = bt.process_inbound(make_disconnect(0x0040, 0x13));
            assert!(matches!(
                disc,
                BtEvent::Disconnected {
                    handle: 0x0040,
                    reason: 0x13
                }
            ));
            assert_eq!(bt.acl_data_len(), 128);

            // Lower again and verify new connect also resets back to hw_acl_data_len.
            let _ = bt.process_inbound(make_data_length_change(0x0040, 48));
            assert_eq!(bt.acl_data_len(), 48);
            let _ = bt.process_inbound(make_conn_complete(0x0041));
            assert_eq!(bt.acl_data_len(), 128);
        });
    }

    #[test]
    fn lifecycle_events_clear_stale_pending_events() {
        with_test_lock(|| {
            let mut bt = BtController::new(BtTransport::new_for_test());
            bt.adv_capable = false;
            let mut diag = DummyDiag;

            // Fill pending_events to full 4-element capacity before Connect.
            for _ in 0..4 {
                bt.pending_events
                    .push_back(BleAppEvent::DiagRequest(DiagKind::LinkReport))
                    .expect("push stale event");
            }
            assert!(bt.pending_events.is_full());

            let ev = block_on(bt.handle_rx_packet(make_conn_complete(0x0040), &mut diag));
            assert_eq!(ev, Some(BleAppEvent::Connected { handle: 0x0040 }));
            assert_eq!(bt.pop_pending_event(), None);

            // Fill pending_events to full 4-element capacity before Disconnect.
            for _ in 0..4 {
                bt.pending_events
                    .push_back(BleAppEvent::DiagRequest(DiagKind::LiveTelemetry))
                    .expect("push stale event");
            }
            assert!(bt.pending_events.is_full());

            let ev = block_on(bt.handle_rx_packet(make_disconnect(0x0040, 0x08), &mut diag));
            assert_eq!(
                ev,
                Some(BleAppEvent::Disconnected {
                    handle: 0x0040,
                    reason: 0x08
                })
            );
            assert_eq!(bt.pop_pending_event(), None);
        });
    }

    #[test]
    fn transient_adv_error_classification() {
        assert!(is_transient_adv_error(BtError::TxTimeout));
        assert!(is_transient_adv_error(BtError::Timeout));
        assert!(is_transient_adv_error(BtError::HciStatus {
            opcode: HCI_LE_SET_ADVERTISING_ENABLE,
            status: HCI_STATUS_COMMAND_DISALLOWED,
        }));
        assert!(!is_transient_adv_error(BtError::InvalidPacket));
        assert!(!is_transient_adv_error(BtError::MalformedEvent));
        assert!(!is_transient_adv_error(BtError::HciStatus {
            opcode: HCI_LE_SET_ADVERTISING_ENABLE,
            status: 0x12,
        }));
    }
}
