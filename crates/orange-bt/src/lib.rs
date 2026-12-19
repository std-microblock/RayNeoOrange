#![no_std]
//! BEST1700 HCI H4 mailbox transport, BT radio core bring-up, `no_std` BLE GATT/ATT
//! server (`0xB81D`), OpenRayneo guest authentication, diagnostics (`0xF3`), and
//! read-only OTA preflight (`0x09`).

pub mod ble;
pub mod gatt;
pub mod hci;
pub mod link_service;
pub mod radio;
pub mod rf_init;
pub mod rnlink;

pub use ble::{
    BtController, BtEvent, BtState, ControllerInfo, DEFAULT_DEVICE_NAME, RNLINK_SERVICE_UUID_16,
    build_advertising_data, build_scan_response_data,
};
pub use gatt::{
    ATT_MAX_MTU, ATT_MIN_MTU, GattAction, GattServer, L2CAP_CID_ATT, L2capReassembler, send_notify,
};
pub use hci::{BtError, BtTransport, H4Packet, H4PacketType, MAX_H4_PACKET_SIZE, TransportStats};
pub use link_service::{
    BleAppCommand, BleAppEvent, DefaultDiagProvider, DiagKind, DiagProvider, LinkOutcome,
    LinkService, Sha256, sha256,
};
pub use radio::{
    BT_RADIO_BLOB_LEN, FactoryBtAddresses, RadioError, RadioFirmwareLoader, RadioMode,
    embedded_radio_blob, has_embedded_radio_blob, read_factory_bt_addresses,
    start_real_silicon_radio, start_real_silicon_radio_with_blob,
};

#[cfg(test)]
extern crate std;

#[cfg(all(test, not(target_arch = "arm")))]
mod host_test_shims {
    use core::task::Waker;

    // `orange-hal` exports Cortex-M SysTick IRQ handlers that reference `critical-section`
    // and `embassy-executor-timer-queue`. Provide no-op host test shims so
    // `cargo test -p orange-bt --target x86_64-pc-windows-msvc` links without a Cortex-M runtime.
    #[unsafe(no_mangle)]
    pub extern "C" fn _critical_section_1_0_acquire() {}

    #[unsafe(no_mangle)]
    pub extern "C" fn _critical_section_1_0_release() {}

    #[unsafe(no_mangle)]
    pub fn __embassy_time_queue_item_from_waker(_waker: &Waker) -> *mut () {
        core::ptr::null_mut()
    }
}
