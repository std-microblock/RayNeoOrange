//! System channel (`CHANNEL_SYSTEM = 0x0F`) binary messages.
//!
//! Wire envelope on RNLink `Business::System (0x0F)`:
//! ```text
//! [version: u8 = 0x01][msg_tag: u8][payload...]
//! ```
//!
//! Message tags:
//! - `0x01`: [`ClockSync`] (Phone -> Glasses, 10 bytes total)
//! - `0x02`: [`PhoneState`] (Phone -> Glasses, 6 bytes total)
//! - `0x03`: [`SettingsSync`] (Phone <-> Glasses, 9 or 10 bytes total; optional trailing `debug_hud`)
//! - `0x04`: [`HandoffCmd`] (Phone -> Glasses, 3 bytes total)
//! - `0x05`: [`GlassesStatus`] (Glasses -> Phone, 10 bytes total)

use crate::PROTOCOL_VERSION;
use crate::wire::{ProtoError, Reader, Writer};

/// RNLink business channel ID for system messages (`Business::System`).
pub const CHANNEL_SYSTEM: u8 = 0x0F;

/// Leading protocol magic / version byte on `CHANNEL_SYSTEM`.
pub const SYSTEM_PROTO_VERSION: u8 = PROTOCOL_VERSION;

/// `SystemMessage` wire tags.
pub const TAG_CLOCK_SYNC: u8 = 0x01;
pub const TAG_PHONE_STATE: u8 = 0x02;
pub const TAG_SETTINGS_SYNC: u8 = 0x03;
pub const TAG_HANDOFF_CMD: u8 = 0x04;
pub const TAG_GLASSES_STATUS: u8 = 0x05;

/// Wall-clock time synchronization from Phone to Glasses (`tag = 0x01`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct ClockSync {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,
}

/// Companion phone power / screen / link status (`tag = 0x02`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct PhoneState {
    pub battery_pct: u8,
    pub charging: bool,
    pub screen_on: bool,
    pub rssi_dbm: i8,
}

/// Head-gesture wake mode configured in companion settings.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum WakeMode {
    Off = 0,
    HeadUp = 1,
    HeadDown = 2,
}

impl WakeMode {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::Off),
            1 => Ok(Self::HeadUp),
            2 => Ok(Self::HeadDown),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}

/// Glasses display / UX / gesture settings synchronized between Phone and Glasses (`tag = 0x03`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SettingsSync {
    pub wake_mode: WakeMode,
    pub distance_preset: u8,
    pub brightness: u8,
    pub parallax_pct: u8,
    pub light_home: bool,
    pub tap_sensitivity: u8,
    pub wake_angle_deg: u8,
    /// Optional top-left real-time FPS / GPU / Atlas / IMU debug overlay toggle (wire byte 10).
    pub debug_hud: bool,
}

/// Cross-device continuity / handoff command from Phone to Glasses (`tag = 0x04`).
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum HandoffCmd {
    StartNav = 0,
    StartMusic = 1,
    StartReader = 2,
    WakeHome = 3,
    PauseByPhoneWake = 4,
    StopProjection = 5,
}

impl HandoffCmd {
    #[inline]
    pub const fn to_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Result<Self, ProtoError> {
        match v {
            0 => Ok(Self::StartNav),
            1 => Ok(Self::StartMusic),
            2 => Ok(Self::StartReader),
            3 => Ok(Self::WakeHome),
            4 => Ok(Self::PauseByPhoneWake),
            5 => Ok(Self::StopProjection),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}

/// Periodic live status report from Glasses to Phone (`tag = 0x05`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct GlassesStatus {
    pub screen_on: bool,
    pub active_app: u8,
    pub bat_left: u8,
    pub bat_right: u8,
    pub worn: bool,
    pub handoff_active: bool,
    pub fps_x10: u16,
}

/// Top-level message enum for [`CHANNEL_SYSTEM`] (`0x0F`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SystemMessage {
    ClockSync(ClockSync),
    PhoneState(PhoneState),
    SettingsSync(SettingsSync),
    HandoffCmd(HandoffCmd),
    GlassesStatus(GlassesStatus),
}

impl SystemMessage {
    /// Encode this message into `out`, returning total bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let mut w = Writer::new(out);
        w.write_u8(SYSTEM_PROTO_VERSION)?;
        match self {
            Self::ClockSync(m) => {
                w.write_u8(TAG_CLOCK_SYNC)?;
                w.write_u16(m.year)?;
                w.write_u8(m.month)?;
                w.write_u8(m.day)?;
                w.write_u8(m.weekday)?;
                w.write_u8(m.hour)?;
                w.write_u8(m.minute)?;
                w.write_u8(m.second)?;
            }
            Self::PhoneState(m) => {
                w.write_u8(TAG_PHONE_STATE)?;
                w.write_u8(m.battery_pct)?;
                w.write_bool(m.charging)?;
                w.write_bool(m.screen_on)?;
                w.write_i8(m.rssi_dbm)?;
            }
            Self::SettingsSync(m) => {
                w.write_u8(TAG_SETTINGS_SYNC)?;
                w.write_u8(m.wake_mode.to_u8())?;
                w.write_u8(m.distance_preset)?;
                w.write_u8(m.brightness)?;
                w.write_u8(m.parallax_pct)?;
                w.write_bool(m.light_home)?;
                w.write_u8(m.tap_sensitivity)?;
                w.write_u8(m.wake_angle_deg)?;
                w.write_bool(m.debug_hud)?;
            }
            Self::HandoffCmd(cmd) => {
                w.write_u8(TAG_HANDOFF_CMD)?;
                w.write_u8(cmd.to_u8())?;
            }
            Self::GlassesStatus(m) => {
                w.write_u8(TAG_GLASSES_STATUS)?;
                w.write_bool(m.screen_on)?;
                w.write_u8(m.active_app)?;
                w.write_u8(m.bat_left)?;
                w.write_u8(m.bat_right)?;
                w.write_bool(m.worn)?;
                w.write_bool(m.handoff_active)?;
                w.write_u16(m.fps_x10)?;
            }
        }
        Ok(w.pos())
    }

    /// Decode a [`SystemMessage`] from an RNLink `0x0F` payload slice.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut r = Reader::new(buf);
        let ver = r.read_u8()?;
        if ver != SYSTEM_PROTO_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        let tag = r.read_u8()?;
        match tag {
            TAG_CLOCK_SYNC => Ok(Self::ClockSync(ClockSync {
                year: r.read_u16()?,
                month: r.read_u8()?,
                day: r.read_u8()?,
                weekday: r.read_u8()?,
                hour: r.read_u8()?,
                minute: r.read_u8()?,
                second: r.read_u8()?,
            })),
            TAG_PHONE_STATE => Ok(Self::PhoneState(PhoneState {
                battery_pct: r.read_u8()?,
                charging: r.read_bool()?,
                screen_on: r.read_bool()?,
                rssi_dbm: r.read_i8()?,
            })),
            TAG_SETTINGS_SYNC => {
                let wake_mode = WakeMode::from_u8(r.read_u8()?)?;
                let distance_preset = r.read_u8()?;
                let brightness = r.read_u8()?;
                let parallax_pct = r.read_u8()?;
                let light_home = r.read_bool()?;
                let tap_sensitivity = r.read_u8()?;
                let wake_angle_deg = r.read_u8()?;
                let debug_hud = match r.read_bool() {
                    Ok(v) => v,
                    Err(ProtoError::UnexpectedEof) => false,
                    Err(e) => return Err(e),
                };
                Ok(Self::SettingsSync(SettingsSync {
                    wake_mode,
                    distance_preset,
                    brightness,
                    parallax_pct,
                    light_home,
                    tap_sensitivity,
                    wake_angle_deg,
                    debug_hud,
                }))
            }
            TAG_HANDOFF_CMD => Ok(Self::HandoffCmd(HandoffCmd::from_u8(r.read_u8()?)?)),
            TAG_GLASSES_STATUS => Ok(Self::GlassesStatus(GlassesStatus {
                screen_on: r.read_bool()?,
                active_app: r.read_u8()?,
                bat_left: r.read_u8()?,
                bat_right: r.read_u8()?,
                worn: r.read_bool()?,
                handoff_active: r.read_bool()?,
                fps_x10: r.read_u16()?,
            })),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}
