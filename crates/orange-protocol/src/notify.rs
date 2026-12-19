//! Phone notification channel (`CHANNEL_NOTIFY = 0x15`) binary messages.
//!
//! Wire envelope on RNLink `Business::Notification (0x15)`:
//! ```text
//! [version: u8 = 0x01][msg_tag: u8][payload...]
//! ```
//!
//! Message tags:
//! - `0x01`: [`NotificationToast`] (max 181 bytes)
//! - `0x02`: [`NotificationDismiss`] (6 bytes)

use heapless::String;

use crate::PROTOCOL_VERSION;
use crate::wire::{ProtoError, Reader, Writer};

/// RNLink business channel ID for phone notifications (`Business::Notification`).
pub const CHANNEL_NOTIFY: u8 = 0x15;

/// `NotifyMessage` wire tags.
pub const TAG_TOAST: u8 = 0x01;
pub const TAG_DISMISS: u8 = 0x02;

/// Source app category used to select the toast icon and accent color on glasses.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyAppKind {
    Generic = 0,
    WeChat = 1,
    Lark = 2,
    Sms = 3,
    Calendar = 4,
    PhoneCall = 5,
    Navigation = 6,
    Music = 7,
}

impl NotifyAppKind {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Generic),
            1 => Ok(Self::WeChat),
            2 => Ok(Self::Lark),
            3 => Ok(Self::Sms),
            4 => Ok(Self::Calendar),
            5 => Ok(Self::PhoneCall),
            6 => Ok(Self::Navigation),
            7 => Ok(Self::Music),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}

/// Incoming phone notification banner (`tag = 0x01`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NotificationToast {
    pub id: u32,
    pub app: NotifyAppKind,
    pub ttl_ms: u16,
    pub sender: String<40>,
    pub preview: String<128>,
}

/// Dismiss an active notification banner by ID (`tag = 0x02`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct NotificationDismiss {
    pub id: u32,
}

/// Top-level message enum for [`CHANNEL_NOTIFY`] (`0x15`).
#[allow(clippy::large_enum_variant)] // `no_std` crate without `alloc`; inline fixed-capacity buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum NotifyMessage {
    Toast(NotificationToast),
    Dismiss(NotificationDismiss),
}

impl NotifyMessage {
    /// Encode this message into `out`, returning total bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let mut w = Writer::new(out);
        w.write_u8(PROTOCOL_VERSION)?;
        match self {
            Self::Toast(m) => {
                w.write_u8(TAG_TOAST)?;
                w.write_u32(m.id)?;
                w.write_u8(m.app.to_u8())?;
                w.write_u16(m.ttl_ms)?;
                w.write_str(&m.sender)?;
                w.write_str(&m.preview)?;
            }
            Self::Dismiss(m) => {
                w.write_u8(TAG_DISMISS)?;
                w.write_u32(m.id)?;
            }
        }
        Ok(w.pos())
    }

    /// Decode a [`NotifyMessage`] from an RNLink `0x15` payload slice.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut r = Reader::new(buf);
        let ver = r.read_u8()?;
        if ver != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        let tag = r.read_u8()?;
        match tag {
            TAG_TOAST => Ok(Self::Toast(NotificationToast {
                id: r.read_u32()?,
                app: NotifyAppKind::from_u8(r.read_u8()?)?,
                ttl_ms: r.read_u16()?,
                sender: r.read_str()?,
                preview: r.read_str()?,
            })),
            TAG_DISMISS => Ok(Self::Dismiss(NotificationDismiss { id: r.read_u32()? })),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}
