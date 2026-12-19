//! BEST1700 hardware HCI H4 mailbox transport (`BesBluetooth`).
//!
//! Hardware protocol verified against `emulator/platform/BesBluetooth.cs` and
//! `best1700-ap.repl`:
//!
//! - Shared HCI descriptor table at `0x6800_4000` (`mem::BT_HCI_TABLE_ADDR`):
//!   - `Table + 0x00`: RX descriptor address written by BT controller
//!   - `Table + 0x04`: TX channel 0 list-head pointer (`head = *0x6800_4004; desc = *head`)
//!   - `Table + 0x0C`: TX channel 1 (AUX) list-head pointer
//! - Descriptor layout (16 bytes): `{ next: u32, reserved: u32, length: u32, data_ptr: u32 }`
//! - AP TX buffers placed in always-on RAM at the proven BEST1700 AP intersys
//!   addresses (`0x23C0_B248` head, `0x23C0_B158` 5-word descriptor, `0x23C0_6838`
//!   buffer), readable by both the real BT radio core and Renode's `BesBluetooth`
//!   without colliding with BT SRAM (`0x6800_0000..0x6880_0000`).
//! - Inbound RX descriptors are copied with byte loads from both BT SRAM
//!   (`0x6800_0000..0x6880_0000`, events) and BT Exchange RAM
//!   (`0x6D02_0000..0x6D03_C000`, LE/BR ACL packets).
//! - Doorbell MMIO at `0x4000_0140` (`base::BT_DOORBELL`):
//!   - `+0x00` (SET/STATUS): reads `control | pending`; writes OR `bits[15:8]` into `control`
//!     (`0x1000` = TX IRQ en, `0x2000` = AUX TX IRQ en, `0x0100` = RX IRQ en) and kicks
//!     channel 0 (`0x10`) or channel 1 (`0x20`).
//!   - `+0x04` (CLEAR): clears `control` bits in `bits[15:8]` and `pending[31:28]` via `bits[3:0]`
//!     (`1` clears TX ch0 done, `2` clears AUX TX ch1 done).
//! - RX acknowledge at `BT_CMU + 0x54` (`0x6E03_0054`): write bit 18 (`0x0004_0000`) to clear
//!   RX pending (`bit 24`) and allow the controller to publish the next queued H4 packet.
//! - NVIC interrupts: `BT_TX_DONE` (102), `BT_AUX_TX_DONE` (103), `BT_RX_READY` (104).

use core::sync::atomic::{AtomicU32, Ordering};
use embassy_futures::select::{Either, select};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::channel::Channel;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Instant, Timer};
use orange_pac::{base, irq, mem, nvic_enable, read8, read32, write8, write32};

use crate::radio::RadioError;

/// Maximum H4 packet length handled by the mailbox transport (bytes).
pub const MAX_H4_PACKET_SIZE: usize = 512;

/// Number of inbound H4 packets buffered between the RX ISR and async tasks.
pub const RX_QUEUE_DEPTH: usize = 24;

/// Number of asynchronous HCI control events (`LE_META` / `DISCONNECTION_COMPLETE`)
/// preserved when encountered while `send_cmd_wait_event()` is draining `RX_CHANNEL`.
const DEFERRED_EVENT_DEPTH: usize = 4;

/// Bit flag in [`LATCHED_DISCONNECT`] indicating a latched `(handle, reason)` pair:
/// `(1 << 24) | ((reason as u32) << 16) | (handle as u32)`.
const LATCHED_DISCONNECT_VALID: u32 = 1 << 24;

/// AP-owned TX list-head pointer in AON RAM (holds address of [`TX_DESC_ADDR`]).
pub const TX_HEAD_ADDR: u32 = 0x23C0_B248;

/// AP-owned TX descriptor in AON RAM (`{ next, type, length, data_ptr, in_use }`).
pub const TX_DESC_ADDR: u32 = 0x23C0_B158;

/// AP-owned TX H4 packet buffer in AON RAM ([`MAX_H4_PACKET_SIZE`] bytes).
pub const TX_BUF_ADDR: u32 = 0x23C0_6838;

const BT_RAM_END: u32 = mem::BT_RAM_BASE + 0x0080_0000;
const BT_EXCHANGE_RAM_END: u32 = mem::BT_EXCHANGE_RAM + 0x0001_C000;

// Doorbell register offsets (from base::BT_DOORBELL = 0x4000_0140)
const DOORBELL_SET: u32 = 0x00;
const DOORBELL_CLR: u32 = 0x04;

// Doorbell control & kick bits
const CTRL_RX_IRQ_EN: u32 = 0x0100;
const CTRL_TX_IRQ_EN: u32 = 0x1000;
const KICK_TX_CH0: u32 = 0x0010;

// Doorbell pending bits (in status read from DOORBELL_SET)
const PENDING_RX_BIT: u32 = 1 << 24;

// Doorbell clear bits (written to DOORBELL_CLR)
const CLR_TX_CH0: u32 = 1 << 0;
const CLR_AUX_TX_CH1: u32 = 1 << 1;

// BT_CMU RX acknowledge register (0x6E03_0054)
const BT_CMU_RX_ACK_OFFSET: u32 = 0x54;
const BT_CMU_RX_ACK_BIT: u32 = 1 << 18; // 0x0004_0000

// Default TX doorbell completion timeout
const DEFAULT_TX_TIMEOUT: Duration = Duration::from_millis(500);

// Shared ISR <-> async synchronization primitives
static TX_DONE_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static AUX_TX_DONE_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static RX_CHANNEL: Channel<CriticalSectionRawMutex, H4Packet, RX_QUEUE_DEPTH> = Channel::new();
static DEFERRED_EVENTS: Channel<CriticalSectionRawMutex, H4Packet, DEFERRED_EVENT_DEPTH> =
    Channel::new();
static LATCHED_DISCONNECT: AtomicU32 = AtomicU32::new(0);
static DISCONNECT_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static ACL_COMPLETED_PKTS: AtomicU32 = AtomicU32::new(0);
static ACL_CREDIT_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static DISCONNECT_EVENT_SEQ: AtomicU32 = AtomicU32::new(0);

// Diagnostic counters
static STAT_TX_PACKETS: AtomicU32 = AtomicU32::new(0);
static STAT_RX_PACKETS: AtomicU32 = AtomicU32::new(0);
static STAT_RX_DROPPED: AtomicU32 = AtomicU32::new(0);

/// Bluetooth HCI H4 packet indicator byte.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum H4PacketType {
    Command = 0x01,
    Acl = 0x02,
    Sco = 0x03,
    Event = 0x04,
    Iso = 0x05,
}

impl H4PacketType {
    #[inline]
    pub const fn from_u8(b: u8) -> Option<Self> {
        match b {
            0x01 => Some(Self::Command),
            0x02 => Some(Self::Acl),
            0x03 => Some(Self::Sco),
            0x04 => Some(Self::Event),
            0x05 => Some(Self::Iso),
            _ => None,
        }
    }
}

/// Fixed-capacity HCI H4 packet buffer (`<= 512` bytes).
#[derive(Clone, Debug)]
pub struct H4Packet {
    pub data: [u8; MAX_H4_PACKET_SIZE],
    pub len: usize,
}

impl H4Packet {
    /// Construct an empty H4 packet.
    #[inline]
    pub const fn empty() -> Self {
        Self {
            data: [0u8; MAX_H4_PACKET_SIZE],
            len: 0,
        }
    }

    /// Construct an [`H4Packet`] from a byte slice (returns `None` if empty or `> 512` bytes).
    pub fn from_slice(bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() || bytes.len() > MAX_H4_PACKET_SIZE {
            return None;
        }
        let mut pkt = Self::empty();
        pkt.data[..bytes.len()].copy_from_slice(bytes);
        pkt.len = bytes.len();
        Some(pkt)
    }

    /// View the valid bytes of this H4 packet (including the leading H4 indicator byte).
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.data[..self.len]
    }

    /// Length in bytes of this packet.
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if the packet contains zero bytes.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Decode the leading H4 packet type indicator.
    #[inline]
    pub fn packet_type(&self) -> Option<H4PacketType> {
        self.as_slice().first().copied().and_then(H4PacketType::from_u8)
    }

    /// If this packet is an HCI Command Complete event (`0x04 0x0E ...`) for
    /// `expected_opcode`, returns the return-parameters slice (starting with `status` at index 0).
    pub fn command_complete_params(&self, expected_opcode: u16) -> Option<&[u8]> {
        let b = self.as_slice();
        if b.len() < 7 || b[0] != H4PacketType::Event as u8 || b[1] != 0x0E {
            return None;
        }
        let opcode = u16::from_le_bytes([b[4], b[5]]);
        if opcode != expected_opcode {
            return None;
        }
        Some(&b[6..])
    }

    /// If this packet is an HCI Command Status event (`0x04 0x0F ...`) for
    /// `expected_opcode`, returns the HCI status byte.
    pub fn command_status(&self, expected_opcode: u16) -> Option<u8> {
        let b = self.as_slice();
        if b.len() < 7 || b[0] != H4PacketType::Event as u8 || b[1] != 0x0F {
            return None;
        }
        let opcode = u16::from_le_bytes([b[5], b[6]]);
        if opcode != expected_opcode {
            return None;
        }
        Some(b[3])
    }
}

/// Errors returned by the Bluetooth transport and controller layers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BtError {
    /// H4 packet was empty, exceeded [`MAX_H4_PACKET_SIZE`], or had `> 255` command parameter bytes.
    InvalidPacket,
    /// Timed out waiting for `BT_TX_DONE` (NVIC 102) after kicking doorbell.
    TxTimeout,
    /// Timed out waiting for an expected HCI event.
    Timeout,
    /// Controller returned a non-zero HCI status code for the given command opcode.
    HciStatus { opcode: u16, status: u8 },
    /// Received HCI event had an unexpected or truncated payload.
    MalformedEvent,
    /// Radio firmware upload failed.
    RadioLoad(RadioError),
}

impl From<RadioError> for BtError {
    fn from(e: RadioError) -> Self {
        Self::RadioLoad(e)
    }
}

/// Snapshot of HCI mailbox transport counters.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct TransportStats {
    pub tx_packets: u32,
    pub rx_packets: u32,
    pub rx_dropped: u32,
}

/// Async driver for the BEST1700 HCI H4 mailbox transport.
pub struct BtTransport {
    _private: (),
}

impl BtTransport {
    /// Initialize the BEST1700 BT mailbox registers, clear stale IRQ state,
    /// enable NVIC lines 102/103/104, and enable TX + RX doorbell IRQs (`0x1100`).
    pub fn init() -> Self {
        unsafe {
            // Clear any stale TX/AUX pending bits without touching control
            write32(base::BT_DOORBELL + DOORBELL_CLR, CLR_TX_CH0 | CLR_AUX_TX_CH1);

            // Reset TX head pointers in shared table & BT RAM
            write32(TX_HEAD_ADDR, 0);
            write32(mem::BT_HCI_TABLE_ADDR + 4, 0);
            write32(mem::BT_HCI_TABLE_ADDR + 12, 0);
            cortex_m::asm::dsb();
        }

        // Drain any stale buffered packets from a previous session
        while RX_CHANNEL.try_receive().is_ok() {}
        while DEFERRED_EVENTS.try_receive().is_ok() {}
        LATCHED_DISCONNECT.store(0, Ordering::Release);
        DISCONNECT_SIGNAL.reset();
        TX_DONE_SIGNAL.reset();
        AUX_TX_DONE_SIGNAL.reset();
        ACL_COMPLETED_PKTS.store(0, Ordering::Release);
        ACL_CREDIT_SIGNAL.reset();
        DISCONNECT_EVENT_SEQ.store(0, Ordering::Release);

        // Enable NVIC interrupt lines for BT mailbox
        nvic_enable(irq::BT_TX_DONE, 0x60);
        nvic_enable(irq::BT_AUX_TX_DONE, 0x60);
        nvic_enable(irq::BT_RX_READY, 0x60);

        // Enable TX + RX doorbell interrupts (0x1100) at 0x4000_0140
        unsafe {
            write32(base::BT_DOORBELL + DOORBELL_SET, CTRL_TX_IRQ_EN | CTRL_RX_IRQ_EN);
            cortex_m::asm::dsb();
        }

        Self { _private: () }
    }

    /// Re-arm the shared HCI mailbox pointers and doorbell IRQ masks (called after
    /// real-silicon radio bring-up powers up the BT domain).
    pub fn rearm_mailbox(&mut self) {
        unsafe {
            write32(base::BT_DOORBELL + DOORBELL_CLR, CLR_TX_CH0 | CLR_AUX_TX_CH1);
            write32(TX_HEAD_ADDR, 0);
            write32(TX_DESC_ADDR + 16, 0);
            write32(mem::BT_HCI_TABLE_ADDR + 4, 0);
            write32(mem::BT_HCI_TABLE_ADDR + 12, 0);
            write32(base::BT_DOORBELL + DOORBELL_SET, CTRL_TX_IRQ_EN | CTRL_RX_IRQ_EN);
            cortex_m::asm::dsb();
        }
        while RX_CHANNEL.try_receive().is_ok() {}
        while DEFERRED_EVENTS.try_receive().is_ok() {}
        LATCHED_DISCONNECT.store(0, Ordering::Release);
        DISCONNECT_SIGNAL.reset();
        TX_DONE_SIGNAL.reset();
        AUX_TX_DONE_SIGNAL.reset();
        ACL_COMPLETED_PKTS.store(0, Ordering::Release);
        ACL_CREDIT_SIGNAL.reset();
        DISCONNECT_EVENT_SEQ.store(0, Ordering::Release);
    }

    /// Transmit a raw H4 packet over TX channel 0 and await `BT_TX_DONE`.
    pub async fn send_h4(&mut self, pkt: &[u8]) -> Result<(), BtError> {
        if pkt.is_empty() || pkt.len() > MAX_H4_PACKET_SIZE {
            return Err(BtError::InvalidPacket);
        }

        // 1. Copy H4 bytes into BT-accessible AON TX buffer
        for (i, &b) in pkt.iter().enumerate() {
            unsafe {
                write8(TX_BUF_ADDR.wrapping_add(i as u32), b);
            }
        }

        // 2. Populate single-element TX descriptor `{ next: 0, type: 0 (HCI), length, data_ptr, in_use: 1 }`
        unsafe {
            write32(TX_DESC_ADDR, 0);
            write32(TX_DESC_ADDR + 4, 0);
            write32(TX_DESC_ADDR + 8, pkt.len() as u32);
            write32(TX_DESC_ADDR + 12, TX_BUF_ADDR);
            write32(TX_DESC_ADDR + 16, 1);

            // 3. Publish double-indirected TX list head: Table[ch0_tx] -> TX_HEAD_ADDR -> TX_DESC_ADDR
            write32(TX_HEAD_ADDR, TX_DESC_ADDR);
            write32(mem::BT_HCI_TABLE_ADDR + 4, TX_HEAD_ADDR);
            cortex_m::asm::dsb();
        }

        // 4. Arm TX completion signal BEFORE ringing doorbell (handles synchronous Renode completion)
        TX_DONE_SIGNAL.reset();
        unsafe {
            write32(
                base::BT_DOORBELL + DOORBELL_SET,
                CTRL_TX_IRQ_EN | CTRL_RX_IRQ_EN | KICK_TX_CH0,
            );
            let _ = read32(base::BT_DOORBELL + DOORBELL_SET);
            cortex_m::asm::dsb();
        }

        // 5. Wait for TX_DONE ISR with safety timeout
        let wait_res = select(TX_DONE_SIGNAL.wait(), Timer::after(DEFAULT_TX_TIMEOUT)).await;

        // Clear head pointer and in-use flag so a stray kick cannot re-submit this descriptor
        unsafe {
            write32(TX_HEAD_ADDR, 0);
            write32(TX_DESC_ADDR + 16, 0);
            cortex_m::asm::dsb();
        }

        match wait_res {
            Either::First(()) => {
                STAT_TX_PACKETS.fetch_add(1, Ordering::Relaxed);
                Ok(())
            }
            Either::Second(()) => Err(BtError::TxTimeout),
        }
    }

    /// Encode and transmit a Host-to-Controller HCI ACL data packet (`H4 = 0x02`).
    ///
    /// - `conn_handle`: 12-bit LE connection handle
    /// - `pb_flag`: Packet Boundary flag (`0` = first non-auto-flushable L2CAP fragment,
    ///   `1` = continuing fragment)
    /// - `payload`: ACL data payload bytes (up to `MAX_H4_PACKET_SIZE - 5`)
    pub async fn send_acl(
        &mut self,
        conn_handle: u16,
        pb_flag: u8,
        payload: &[u8],
    ) -> Result<(), BtError> {
        let total = 5 + payload.len();
        if payload.is_empty() || total > MAX_H4_PACKET_SIZE {
            return Err(BtError::InvalidPacket);
        }
        let mut buf = [0u8; MAX_H4_PACKET_SIZE];
        let hdr = (conn_handle & 0x0FFF) | (((pb_flag & 0x03) as u16) << 12);
        let hdr_le = hdr.to_le_bytes();
        let len_le = (payload.len() as u16).to_le_bytes();
        buf[0] = H4PacketType::Acl as u8;
        buf[1] = hdr_le[0];
        buf[2] = hdr_le[1];
        buf[3] = len_le[0];
        buf[4] = len_le[1];
        buf[5..total].copy_from_slice(payload);
        self.send_h4(&buf[..total]).await
    }

    /// Receive the next inbound H4 packet from the deferred control-event queue,
    /// controller RX queue, or out-of-band disconnect latch.
    ///
    /// Cancel-safe: never drops a dequeued packet or clears the disconnect latch
    /// before an `.await` point; state is only consumed on the immediate return path.
    pub async fn recv_h4(&mut self) -> H4Packet {
        loop {
            if let Ok(pkt) = DEFERRED_EVENTS.try_receive() {
                return pkt;
            }
            if let Ok(pkt) = RX_CHANNEL.try_receive() {
                return pkt;
            }
            if let Some(pkt) = take_latched_disconnect() {
                return pkt;
            }
            match select(RX_CHANNEL.receive(), DISCONNECT_SIGNAL.wait()).await {
                Either::First(pkt) => return pkt,
                Either::Second(()) => {
                    if let Ok(pkt) = RX_CHANNEL.try_receive() {
                        return pkt;
                    }
                    if let Some(pkt) = take_latched_disconnect() {
                        return pkt;
                    }
                }
            }
        }
    }

    /// Non-blocking check for an already-queued inbound H4 packet or latched disconnect.
    #[inline]
    pub fn try_recv_h4(&mut self) -> Option<H4Packet> {
        if let Ok(pkt) = DEFERRED_EVENTS.try_receive() {
            return Some(pkt);
        }
        if let Ok(pkt) = RX_CHANNEL.try_receive() {
            return Some(pkt);
        }
        take_latched_disconnect()
    }

    /// Receive the next inbound H4 packet, timing out after `timeout`.
    pub async fn recv_h4_timeout(&mut self, timeout: Duration) -> Result<H4Packet, BtError> {
        match select(self.recv_h4(), Timer::after(timeout)).await {
            Either::First(pkt) => Ok(pkt),
            Either::Second(()) => Err(BtError::Timeout),
        }
    }

    /// Receive the next raw packet directly from `RX_CHANNEL` (bypassing deferred
    /// control events and the disconnect latch), used by [`Self::send_cmd_wait_event`].
    async fn recv_rx_channel_timeout(&mut self, timeout: Duration) -> Result<H4Packet, BtError> {
        match select(RX_CHANNEL.receive(), Timer::after(timeout)).await {
            Either::First(pkt) => Ok(pkt),
            Either::Second(()) => Err(BtError::Timeout),
        }
    }

    /// Encode and send an HCI Command H4 packet (`[0x01, opcode_lo, opcode_hi, param_len, params...]`).
    pub async fn send_cmd(&mut self, opcode: u16, params: &[u8]) -> Result<(), BtError> {
        if params.len() > 255 || 4 + params.len() > MAX_H4_PACKET_SIZE {
            return Err(BtError::InvalidPacket);
        }
        let mut buf = [0u8; 259];
        let op = opcode.to_le_bytes();
        buf[0] = H4PacketType::Command as u8;
        buf[1] = op[0];
        buf[2] = op[1];
        buf[3] = params.len() as u8;
        buf[4..4 + params.len()].copy_from_slice(params);
        self.send_h4(&buf[..4 + params.len()]).await
    }

    /// Send an HCI Command and wait up to `timeout` for its matching
    /// Command Complete (`0x0E`) or Command Status (`0x0F`) event.
    ///
    /// Preserves asynchronous link-lifecycle events (`DISCONNECTION_COMPLETE 0x05`
    /// and `LE_META 0x3E`) encountered while draining `RX_CHANNEL` so rapid
    /// disconnect/reconnect races never lose link transitions.
    pub async fn send_cmd_wait_event(
        &mut self,
        opcode: u16,
        params: &[u8],
        timeout: Duration,
    ) -> Result<H4Packet, BtError> {
        self.send_cmd(opcode, params).await?;
        let deadline = Instant::now() + timeout;
        loop {
            let now = Instant::now();
            if now >= deadline {
                return Err(BtError::Timeout);
            }
            let remaining = deadline - now;
            let pkt = self.recv_rx_channel_timeout(remaining).await?;
            if pkt.command_complete_params(opcode).is_some()
                || pkt.command_status(opcode).is_some()
            {
                return Ok(pkt);
            }
            preserve_unmatched_event(pkt);
        }
    }

    /// Read current raw doorbell register (`control | pending` at `0x4000_0140`).
    #[inline]
    pub fn doorbell_status(&self) -> u32 {
        unsafe { read32(base::BT_DOORBELL + DOORBELL_SET) }
    }

    /// Snapshot of packet counters.
    #[inline]
    pub fn stats(&self) -> TransportStats {
        TransportStats {
            tx_packets: STAT_TX_PACKETS.load(Ordering::Relaxed),
            rx_packets: STAT_RX_PACKETS.load(Ordering::Relaxed),
            rx_dropped: STAT_RX_DROPPED.load(Ordering::Relaxed),
        }
    }

    /// Atomically take and clear the completed ACL packet count accumulated by the RX ISR
    /// from `EVT_NUMBER_OF_COMPLETED_PACKETS` (`0x13`) events.
    #[inline]
    pub(crate) fn take_acl_completed(&self) -> u16 {
        ACL_COMPLETED_PKTS
            .swap(0, Ordering::AcqRel)
            .min(u16::MAX as u32) as u16
    }

    /// Non-destructively read pending completed ACL packet credits accumulated in the RX ISR.
    #[inline]
    pub(crate) fn pending_acl_completed(&self) -> u16 {
        ACL_COMPLETED_PKTS
            .load(Ordering::Acquire)
            .min(u16::MAX as u32) as u16
    }

    /// Reset the ACL credit wake signal before re-checking [`Self::take_acl_completed`].
    #[inline]
    pub(crate) fn reset_acl_credit_signal(&self) {
        ACL_CREDIT_SIGNAL.reset();
    }

    /// Wait until the RX ISR reports returned ACL buffer credits (`0x13`) or a disconnect (`0x05`).
    #[inline]
    pub(crate) async fn wait_acl_credit_signal(&self) {
        ACL_CREDIT_SIGNAL.wait().await;
    }

    /// Monotonic counter incremented by the RX ISR whenever a successful HCI Disconnection
    /// Complete event (`0x04 0x05 ... status=0x00`) is enqueued.
    #[inline]
    pub(crate) fn disconnect_event_seq(&self) -> u32 {
        DISCONNECT_EVENT_SEQ.load(Ordering::Acquire)
    }

    #[cfg(test)]
    pub(crate) fn new_for_test() -> Self {
        while RX_CHANNEL.try_receive().is_ok() {}
        while DEFERRED_EVENTS.try_receive().is_ok() {}
        LATCHED_DISCONNECT.store(0, Ordering::Release);
        DISCONNECT_SIGNAL.reset();
        TX_DONE_SIGNAL.reset();
        AUX_TX_DONE_SIGNAL.reset();
        ACL_COMPLETED_PKTS.store(0, Ordering::Release);
        ACL_CREDIT_SIGNAL.reset();
        DISCONNECT_EVENT_SEQ.store(0, Ordering::Release);
        STAT_TX_PACKETS.store(0, Ordering::Relaxed);
        STAT_RX_PACKETS.store(0, Ordering::Relaxed);
        STAT_RX_DROPPED.store(0, Ordering::Relaxed);
        Self { _private: () }
    }
}

#[inline]
const fn encode_latched_disconnect(handle: u16, reason: u8) -> u32 {
    LATCHED_DISCONNECT_VALID | ((reason as u32) << 16) | (handle as u32)
}

#[inline]
const fn decode_latched_disconnect(raw: u32) -> Option<(u16, u8)> {
    if (raw & LATCHED_DISCONNECT_VALID) == 0 {
        return None;
    }
    let handle = (raw & 0xFFFF) as u16;
    let reason = ((raw >> 16) & 0xFF) as u8;
    Some((handle, reason))
}

#[inline]
fn synthesize_disconnect_packet(handle: u16, reason: u8) -> H4Packet {
    let h = handle.to_le_bytes();
    let mut pkt = H4Packet::empty();
    pkt.data[0] = H4PacketType::Event as u8;
    pkt.data[1] = 0x05;
    pkt.data[2] = 0x04;
    pkt.data[3] = 0x00;
    pkt.data[4] = h[0];
    pkt.data[5] = h[1];
    pkt.data[6] = reason;
    pkt.len = 7;
    pkt
}

#[inline]
fn latch_disconnect(handle: u16, reason: u8) {
    LATCHED_DISCONNECT.store(encode_latched_disconnect(handle, reason), Ordering::Release);
    DISCONNECT_SIGNAL.signal(());
}

fn take_latched_disconnect() -> Option<H4Packet> {
    critical_section::with(|_| {
        let raw = LATCHED_DISCONNECT.swap(0, Ordering::AcqRel);
        if let Some((handle, reason)) = decode_latched_disconnect(raw) {
            DISCONNECT_SIGNAL.reset();
            Some(synthesize_disconnect_packet(handle, reason))
        } else {
            None
        }
    })
}

/// Parse a successful HCI Disconnection Complete event (`0x04 0x05 <len> 0x00 <h_lo> <h_hi> <reason>`).
#[inline]
fn parse_disconnect_complete(bytes: &[u8]) -> Option<(u16, u8)> {
    if bytes.len() >= 7
        && bytes[0] == H4PacketType::Event as u8
        && bytes[1] == 0x05
        && bytes[3] == 0x00
    {
        let handle = u16::from_le_bytes([bytes[4], bytes[5]]);
        let reason = bytes[6];
        Some((handle, reason))
    } else {
        None
    }
}

/// Returns `true` if `bytes` is an HCI LE Meta Event (`0x04 0x3E ...`).
#[inline]
fn is_le_meta_event(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0] == H4PacketType::Event as u8 && bytes[1] == 0x3E
}

/// Preserve critical asynchronous link-lifecycle events (`DISCONNECTION_COMPLETE`
/// and `LE_META`) encountered while `send_cmd_wait_event()` is draining `RX_CHANNEL`.
fn preserve_unmatched_event(pkt: H4Packet) {
    let bytes = pkt.as_slice();
    if let Some((handle, reason)) = parse_disconnect_complete(bytes) {
        if DEFERRED_EVENTS.try_send(pkt).is_err() {
            latch_disconnect(handle, reason);
        }
    } else if is_le_meta_event(bytes) {
        if DEFERRED_EVENTS.try_send(pkt).is_err() {
            STAT_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
    } else if is_num_completed_packets_event(bytes) {
        let completed = count_completed_acl_packets(bytes);
        if completed > 0 {
            ACL_COMPLETED_PKTS.fetch_add(completed, Ordering::Release);
            ACL_CREDIT_SIGNAL.signal(());
        }
    }
}

/// Enqueue one H4 packet captured by the RX ISR into `RX_CHANNEL`, latching any
/// `DISCONNECTION_COMPLETE (0x05)` out-of-band if `RX_CHANNEL` is full.
fn enqueue_rx_packet(pkt: H4Packet) {
    if is_num_completed_packets_event(pkt.as_slice()) {
        let completed = count_completed_acl_packets(pkt.as_slice());
        if completed > 0 {
            ACL_COMPLETED_PKTS.fetch_add(completed, Ordering::Release);
            ACL_CREDIT_SIGNAL.signal(());
        }
        STAT_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
    } else {
        let disconnect_info = parse_disconnect_complete(pkt.as_slice());
        if RX_CHANNEL.try_send(pkt).is_ok() {
            STAT_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
        } else if let Some((handle, reason)) = disconnect_info {
            // Never drop DISCONNECTION_COMPLETE on a full RX_CHANNEL: latch
            // (handle, reason) so recv_h4()/wait_rx_packet() always delivers it.
            latch_disconnect(handle, reason);
            STAT_RX_PACKETS.fetch_add(1, Ordering::Relaxed);
        } else {
            STAT_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        if disconnect_info.is_some() {
            DISCONNECT_EVENT_SEQ.fetch_add(1, Ordering::Release);
            ACL_CREDIT_SIGNAL.signal(());
        }
    }
}

/// Returns `true` if `bytes` is an HCI `Number_Of_Completed_Packets` event (`0x04 0x13 ...`).
#[inline]
pub(crate) fn is_num_completed_packets_event(bytes: &[u8]) -> bool {
    bytes.len() >= 4 && bytes[0] == H4PacketType::Event as u8 && bytes[1] == 0x13
}

/// Sum `Num_Completed_Packets` across all handles in an HCI `0x13` event.
pub(crate) fn count_completed_acl_packets(bytes: &[u8]) -> u32 {
    if !is_num_completed_packets_event(bytes) {
        return 0;
    }
    let num_handles = bytes[3] as usize;
    let mut total = 0u32;
    for i in 0..num_handles {
        let base = 4 + i * 4;
        if base + 4 > bytes.len() {
            break;
        }
        let completed = u16::from_le_bytes([bytes[base + 2], bytes[base + 3]]) as u32;
        total = total.saturating_add(completed);
    }
    total
}

/// Check whether an inbound RX buffer pointer lies within BT SRAM or BT Exchange RAM.
#[inline]
const fn is_valid_rx_range(ptr: u32, len: usize) -> bool {
    let Some(end) = ptr.checked_add(len as u32) else {
        return false;
    };
    (ptr >= mem::BT_RAM_BASE && end <= BT_RAM_END)
        || (ptr >= mem::BT_EXCHANGE_RAM && end <= BT_EXCHANGE_RAM_END)
}

/// Drain one RX descriptor chain published at `mem::BT_HCI_TABLE_ADDR`.
unsafe fn drain_rx_descriptors() {
    let mut desc = unsafe { read32(mem::BT_HCI_TABLE_ADDR) };
    let mut visited = 0u32;
    while desc != 0 && visited < 64 {
        visited += 1;
        if !is_valid_rx_range(desc, 16) {
            STAT_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
            break;
        }
        let next = unsafe { read32(desc) };
        let length = unsafe { read32(desc.wrapping_add(8)) } as usize;
        let data_ptr = unsafe { read32(desc.wrapping_add(12)) };

        if length > 0 && is_valid_rx_range(data_ptr, length.min(MAX_H4_PACKET_SIZE)) {
            let copy_len = length.min(MAX_H4_PACKET_SIZE);
            let mut pkt = H4Packet::empty();
            pkt.len = copy_len;
            for i in 0..copy_len {
                pkt.data[i] = unsafe { read8(data_ptr.wrapping_add(i as u32)) };
            }
            enqueue_rx_packet(pkt);
        } else if length > 0 {
            STAT_RX_DROPPED.fetch_add(1, Ordering::Relaxed);
        }
        desc = next;
    }
}

/// NVIC 102 (`BT_TX_DONE`) ISR: clears channel 0 TX pending and wakes `send_h4`.
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_bt_tx_done() {
    unsafe {
        write32(base::BT_DOORBELL + DOORBELL_CLR, CLR_TX_CH0);
        cortex_m::asm::dmb();
        let _ = read32(base::BT_DOORBELL + DOORBELL_CLR);
        cortex_m::asm::dmb();
    }
    TX_DONE_SIGNAL.signal(());
}

/// NVIC 103 (`BT_AUX_TX_DONE`) ISR: clears channel 1 AUX TX pending.
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_bt_aux_tx_done() {
    unsafe {
        write32(base::BT_DOORBELL + DOORBELL_CLR, CLR_AUX_TX_CH1);
        cortex_m::asm::dmb();
        let _ = read32(base::BT_DOORBELL + DOORBELL_CLR);
        cortex_m::asm::dmb();
    }
    AUX_TX_DONE_SIGNAL.signal(());
}

/// NVIC 104 (`BT_RX_READY`) ISR: matches Stock `1.0.8.13` `hal_intersys_rx_irq_handler`
/// (`0x104939e8`) + `hal_intersys_rx_done` (`0x104939ac`) + `hal_intersys_local_irq_unmask`
/// (`0x104932d0`):
/// 1. Verify `PENDING_RX_BIT` (`1 << 24`) in `BT_DOORBELL`.
/// 2. Mask RX IRQ (`DOORBELL_CLR = 0x0100`).
/// 3. Drain the published RX descriptor chain exactly ONCE (no tight re-poll loop that
///    would re-read the same descriptor while the async `BT_CMU` ACK crosses clock domains).
/// 4. Acknowledge RX via `BT_CMU + 0x54` (`1 << 18`) and read back `BT_CMU + 0x54` to flush
///    the write across the asynchronous BT AHB bridge.
/// 5. Re-enable RX IRQ (`DOORBELL_SET = 0x0100`) so any subsequently queued packet fires a
///    clean NVIC 104 interrupt.
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_bt_rx_ready() {
    let status = unsafe { read32(base::BT_DOORBELL + DOORBELL_SET) };
    if (status & PENDING_RX_BIT) == 0 {
        return;
    }
    unsafe {
        write32(base::BT_DOORBELL + DOORBELL_CLR, CTRL_RX_IRQ_EN);
        cortex_m::asm::dmb();

        drain_rx_descriptors();

        write32(base::BT_CMU + BT_CMU_RX_ACK_OFFSET, BT_CMU_RX_ACK_BIT);
        cortex_m::asm::dmb();
        let _ = read32(base::BT_CMU + BT_CMU_RX_ACK_OFFSET);
        cortex_m::asm::dmb();

        write32(base::BT_DOORBELL + DOORBELL_SET, CTRL_RX_IRQ_EN);
        cortex_m::asm::dsb();
    }
}

#[cfg(test)]
pub(crate) fn with_test_lock<R>(f: impl FnOnce() -> R) -> R {
    static LOCK: std::sync::Mutex<()> = std::sync::Mutex::new(());
    let _guard = LOCK.lock().unwrap_or_else(|e| e.into_inner());
    f()
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::future::Future;
    use core::pin::pin;
    use core::task::{Context, Poll, Waker};
    use embassy_futures::block_on;

    fn make_acl_packet(tag: u8) -> H4Packet {
        H4Packet::from_slice(&[H4PacketType::Acl as u8, 0x40, 0x00, 0x01, 0x00, tag])
            .expect("valid acl packet")
    }

    fn make_disconnect_packet(handle: u16, reason: u8) -> H4Packet {
        let h = handle.to_le_bytes();
        H4Packet::from_slice(&[H4PacketType::Event as u8, 0x05, 0x04, 0x00, h[0], h[1], reason])
            .expect("valid disconnect packet")
    }

    fn make_le_conn_complete_packet(handle: u16) -> H4Packet {
        let h = handle.to_le_bytes();
        H4Packet::from_slice(&[
            H4PacketType::Event as u8,
            0x3E,
            0x13,
            0x01,
            0x00,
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
        .expect("valid le conn complete")
    }

    #[test]
    fn disconnect_latched_when_rx_channel_full_and_synthesized_in_order() {
        with_test_lock(|| {
            let mut transport = BtTransport::new_for_test();

            // Fill RX_CHANNEL completely with ACL packets (simulating Fast OTA burst).
            for i in 0..RX_QUEUE_DEPTH {
                enqueue_rx_packet(make_acl_packet(i as u8));
            }
            assert_eq!(transport.stats().rx_packets, RX_QUEUE_DEPTH as u32);
            assert_eq!(transport.stats().rx_dropped, 0);

            // Disconnect arrives while RX_CHANNEL is full: must be latched, NOT dropped.
            enqueue_rx_packet(make_disconnect_packet(0x0040, 0x08));
            assert_eq!(transport.disconnect_event_seq(), 1);
            assert_eq!(transport.stats().rx_dropped, 0);
            assert_ne!(LATCHED_DISCONNECT.load(Ordering::Acquire), 0);

            // A subsequent non-disconnect ACL packet while full is dropped without clobbering latch.
            enqueue_rx_packet(make_acl_packet(0xFF));
            assert_eq!(transport.stats().rx_dropped, 1);

            // Drain all 24 queued ACL packets in strict FIFO order.
            for i in 0..RX_QUEUE_DEPTH {
                let pkt = block_on(transport.recv_h4());
                assert_eq!(pkt.as_slice()[0], H4PacketType::Acl as u8);
                assert_eq!(pkt.as_slice()[5], i as u8);
            }

            // Very next recv_h4() synthesizes the exact 7-byte DISCONNECTION_COMPLETE packet.
            let disc = block_on(transport.recv_h4());
            assert_eq!(disc.as_slice(), &[0x04, 0x05, 0x04, 0x00, 0x40, 0x00, 0x08]);
            assert_eq!(LATCHED_DISCONNECT.load(Ordering::Acquire), 0);
            assert!(transport.try_recv_h4().is_none());
        });
    }

    #[test]
    fn recv_h4_cancel_safety_preserves_latched_disconnect() {
        with_test_lock(|| {
            let mut transport = BtTransport::new_for_test();
            let waker = Waker::noop();
            let mut cx = Context::from_waker(waker);

            {
                let mut fut = pin!(transport.recv_h4());
                assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));

                // ISR latches disconnect while recv_h4() is suspended, then outer select cancels it.
                latch_disconnect(0x0041, 0x13);
            }

            // Dropping the pending future must NOT clear the disconnect latch.
            assert_ne!(LATCHED_DISCONNECT.load(Ordering::Acquire), 0);
            let disc = block_on(transport.recv_h4());
            assert_eq!(disc.as_slice(), &[0x04, 0x05, 0x04, 0x00, 0x41, 0x00, 0x13]);
            assert_eq!(LATCHED_DISCONNECT.load(Ordering::Acquire), 0);
        });
    }

    #[test]
    fn recv_h4_wakes_from_disconnect_signal_while_pending() {
        with_test_lock(|| {
            let mut transport = BtTransport::new_for_test();
            let waker = Waker::noop();
            let mut cx = Context::from_waker(waker);

            let mut fut = pin!(transport.recv_h4());
            assert!(matches!(fut.as_mut().poll(&mut cx), Poll::Pending));

            latch_disconnect(0x0042, 0x16);

            match fut.as_mut().poll(&mut cx) {
                Poll::Ready(pkt) => {
                    assert_eq!(pkt.as_slice(), &[0x04, 0x05, 0x04, 0x00, 0x42, 0x00, 0x16]);
                }
                Poll::Pending => panic!("recv_h4 should wake immediately on DISCONNECT_SIGNAL"),
            }
            assert_eq!(LATCHED_DISCONNECT.load(Ordering::Acquire), 0);
        });
    }

    #[test]
    fn preserve_unmatched_events_keeps_le_meta_and_disconnect() {
        with_test_lock(|| {
            let mut transport = BtTransport::new_for_test();

            // Simulate non-matching events drained during send_cmd_wait_event.
            preserve_unmatched_event(make_acl_packet(0xAA)); // discarded
            preserve_unmatched_event(make_le_conn_complete_packet(0x0040));
            preserve_unmatched_event(make_disconnect_packet(0x0040, 0x08));

            let ev1 = block_on(transport.recv_h4());
            assert_eq!(ev1.as_slice()[1], 0x3E);
            assert_eq!(u16::from_le_bytes([ev1.as_slice()[5], ev1.as_slice()[6]]), 0x0040);

            let ev2 = block_on(transport.recv_h4());
            assert_eq!(ev2.as_slice(), &[0x04, 0x05, 0x04, 0x00, 0x40, 0x00, 0x08]);
            assert!(transport.try_recv_h4().is_none());

            // When DEFERRED_EVENTS is full, disconnect falls back to LATCHED_DISCONNECT.
            for h in 0..DEFERRED_EVENT_DEPTH {
                preserve_unmatched_event(make_le_conn_complete_packet(0x0050 + h as u16));
            }
            preserve_unmatched_event(make_disconnect_packet(0x0053, 0x13));

            for h in 0..DEFERRED_EVENT_DEPTH {
                let ev = block_on(transport.recv_h4());
                assert_eq!(ev.as_slice()[1], 0x3E);
                assert_eq!(
                    u16::from_le_bytes([ev.as_slice()[5], ev.as_slice()[6]]),
                    0x0050 + h as u16
                );
            }
            let latched = block_on(transport.recv_h4());
            assert_eq!(latched.as_slice(), &[0x04, 0x05, 0x04, 0x00, 0x53, 0x00, 0x13]);
        });
    }
}
