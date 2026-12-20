//! Compact, versioned, little-endian `no_std` binary wire protocol for
//! **RayNeoOrange OS <-> Android Companion** communication over RNLink `Business` channels.
//!
//! All packets are bounded to [`MAX_PAYLOAD_BYTES`] (`<= 480 B`) so every encoded message
//! comfortably fits within both the `512 B` RNLink inbound limit and the `630 B` outbound limit.
//!
//! # Common Wire Rules (Kotlin Mirror Reference)
//! - **Byte order**: Little-endian for all multi-byte primitives (`u16`, `i16`, `u32`, `i32`, IEEE-754 `f32`).
//! - **Booleans**: 1 byte (`0x00` = `false`, `0x01` = `true`; any other byte is `InvalidTag`).
//! - **Strings / byte slices**: `u16` LE byte length followed by raw UTF-8 / binary bytes (no NUL terminator).
//! - **Repeated lists** (`route`, `buildings`, `pois`, `syllables`): `u8` element count followed by tightly packed elements.
//! - **Protocol version byte**: Every payload starts with [`PROTOCOL_VERSION`] (`0x01`), cleanly distinguishing
//!   RayNeoOrange binary packets from legacy RNLink protobuf-lite envelopes (which begin with `0x08`).
//!
//! # Channel & Header Summary
//!
//! | RNLink `Business` Channel | Constant | Header |
//! |---|---|---|
//! | `0x0F` (`Business::System`) | [`CHANNEL_SYSTEM`] | `[0x01, msg_tag]` |
//! | `0x15` (`Business::Notification`) | [`CHANNEL_NOTIFY`] | `[0x01, msg_tag]` |
//! | `0xF1` (`Business::NativeAppData`) | [`CHANNEL_APP`] | `[0x01, app_tag, msg_tag]` |
//!
//! ## Sub-app tags on `CHANNEL_APP` (`0xF1`)
//! - [`APP_TAG_NAV`] = `0x01` (`nav::NavMessage`: `0x01` Summary, `0x02` VectorFrame, `0x03` Stop)
//! - [`APP_TAG_MUSIC`] = `0x02` (`music::MusicMessage`: `0x01` Meta, `0x02` LyricLine, `0x03` ClearLyrics, `0x04` Control, `0x05` StyleConfig)
//! - [`APP_TAG_READER`] = `0x03` (`reader::ReaderMessage`: `0x01` Meta, `0x02` Chunk, `0x03` Progress, `0x04` RequestChunk)

#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]

pub mod music;
pub mod nav;
pub mod notify;
pub mod reader;
pub mod system;
pub mod wire;

/// Protocol magic / version byte leading every `orange-protocol` payload.
pub const PROTOCOL_VERSION: u8 = 0x01;

/// Maximum wire payload length (bytes) guaranteed to fit inside RNLink inbound (512 B)
/// and outbound (630 B) framing limits with margin.
pub const MAX_PAYLOAD_BYTES: usize = 480;

/// RNLink `Business::NativeAppData` channel ID carrying multiplexed [`AppPayload`] messages.
pub const CHANNEL_APP: u8 = 0xF1;

pub use music::{
    APP_TAG_MUSIC, LyricSyllable, MAX_LYRIC_SYLLABLES, MusicControl, MusicLayoutMode,
    MusicLyricLine, MusicMessage, MusicMeta, MusicStyleConfig,
};
pub use nav::{
    APP_TAG_NAV, BuildingFootprint, MAX_BUILDINGS, MAX_POIS, MAX_ROUTE_POINTS, Maneuver,
    NavDisplayMode, NavMessage, NavSummary, NavVectorFrame, PoiLabel, RoutePoint,
};
pub use notify::{
    CHANNEL_NOTIFY, NOTIFY_ICON_16X16_BYTES, NotificationDismiss, NotificationToast, NotifyAppKind,
    NotifyMessage,
};
pub use reader::{APP_TAG_READER, BookMeta, BookTextChunk, ReaderMessage, ReaderProgress};
pub use system::{
    CHANNEL_SYSTEM, ClockSync, GlassesStatus, HandoffCmd, PhoneState, SYSTEM_PROTO_VERSION,
    SettingsSync, SystemMessage, WakeMode,
};
pub use wire::{ProtoError, Reader, Writer, str_trunc};

/// Unified dispatcher for RNLink `Business::NativeAppData` ([`CHANNEL_APP`] = `0xF1`).
///
/// Wire layout:
/// ```text
/// [version: u8 = 0x01][app_tag: u8][msg_tag: u8][payload...]
/// ```
#[allow(clippy::large_enum_variant)]
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AppPayload {
    /// `app_tag = 0x01` ([`APP_TAG_NAV`]).
    Nav(NavMessage),
    /// `app_tag = 0x02` ([`APP_TAG_MUSIC`]).
    Music(MusicMessage),
    /// `app_tag = 0x03` ([`APP_TAG_READER`]).
    Reader(ReaderMessage),
}

impl AppPayload {
    /// Returns the `app_tag` byte for this payload variant.
    #[inline]
    pub const fn app_tag(&self) -> u8 {
        match self {
            Self::Nav(_) => APP_TAG_NAV,
            Self::Music(_) => APP_TAG_MUSIC,
            Self::Reader(_) => APP_TAG_READER,
        }
    }

    /// Encode this `0xF1` payload into `out`, returning total bytes written.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let mut w = Writer::new(out);
        w.write_u8(PROTOCOL_VERSION)?;
        w.write_u8(self.app_tag())?;
        match self {
            Self::Nav(m) => m.encode_body(&mut w)?,
            Self::Music(m) => m.encode_body(&mut w)?,
            Self::Reader(m) => m.encode_body(&mut w)?,
        }
        Ok(w.pos())
    }

    /// Decode a `0xF1` RNLink payload slice into the corresponding sub-app message.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut r = Reader::new(buf);
        let ver = r.read_u8()?;
        if ver != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        let app_tag = r.read_u8()?;
        match app_tag {
            APP_TAG_NAV => Ok(Self::Nav(NavMessage::decode_body(&mut r)?)),
            APP_TAG_MUSIC => Ok(Self::Music(MusicMessage::decode_body(&mut r)?)),
            APP_TAG_READER => Ok(Self::Reader(ReaderMessage::decode_body(&mut r)?)),
            _ => Err(ProtoError::InvalidTag),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use heapless::{String, Vec};

    fn hs<const N: usize>(s: &str) -> String<N> {
        let mut out = String::new();
        out.push_str(s).expect("test string fits capacity");
        out
    }

    // -------------------------------------------------------------------------
    // wire.rs primitive & error tests
    // -------------------------------------------------------------------------

    #[test]
    fn wire_primitives_roundtrip_and_endianness() {
        let mut buf = [0u8; 64];
        let mut w = Writer::new(&mut buf);
        w.write_u8(0xAB).unwrap();
        w.write_i8(-42).unwrap();
        w.write_u16(0x1234).unwrap();
        w.write_i16(-12345).unwrap();
        w.write_u32(0xDEAD_BEEF).unwrap();
        w.write_i32(-987_654_321).unwrap();
        w.write_f32(-3.25_f32).unwrap();
        w.write_bool(false).unwrap();
        w.write_bool(true).unwrap();
        w.write_bytes(&[0x10, 0x20, 0x30]).unwrap();
        w.write_str("复兴中路").unwrap();
        let written = w.pos();

        // Check little-endian encoding of u16 (0x1234 -> 34 12) and u32 (0xDEADBEEF -> EF BE AD DE)
        assert_eq!(buf[0], 0xAB);
        assert_eq!(buf[1], (-42i8) as u8);
        assert_eq!(&buf[2..4], &[0x34, 0x12]);
        assert_eq!(&buf[6..10], &[0xEF, 0xBE, 0xAD, 0xDE]);

        let mut r = Reader::new(&buf[..written]);
        assert_eq!(r.read_u8().unwrap(), 0xAB);
        assert_eq!(r.read_i8().unwrap(), -42);
        assert_eq!(r.read_u16().unwrap(), 0x1234);
        assert_eq!(r.read_i16().unwrap(), -12345);
        assert_eq!(r.read_u32().unwrap(), 0xDEAD_BEEF);
        assert_eq!(r.read_i32().unwrap(), -987_654_321);
        assert_eq!(r.read_f32().unwrap().to_bits(), (-3.25_f32).to_bits());
        assert!(!r.read_bool().unwrap());
        assert!(r.read_bool().unwrap());
        assert_eq!(r.read_bytes().unwrap(), &[0x10, 0x20, 0x30]);
        let s: String<16> = r.read_str().unwrap();
        assert_eq!(s.as_str(), "复兴中路");
        assert!(r.is_empty());
        assert_eq!(r.read_u8(), Err(ProtoError::UnexpectedEof));
    }

    #[test]
    fn wire_error_conditions() {
        // BufferTooSmall on write
        let mut tiny = [0u8; 3];
        let mut w = Writer::new(&mut tiny);
        assert_eq!(w.write_u32(1), Err(ProtoError::BufferTooSmall));

        // InvalidTag on bool != 0/1
        let mut r = Reader::new(&[0x02]);
        assert_eq!(r.read_bool(), Err(ProtoError::InvalidTag));

        // InvalidUtf8 on string
        let bad_utf8 = [0x02, 0x00, 0xFF, 0xFE];
        let mut r = Reader::new(&bad_utf8);
        assert_eq!(r.read_str::<8>(), Err(ProtoError::InvalidUtf8));

        // BufferTooSmall when decoded string exceeds String<N> capacity
        let long_str = [0x05, 0x00, b'h', b'e', b'l', b'l', b'o'];
        let mut r = Reader::new(&long_str);
        assert_eq!(r.read_str::<4>(), Err(ProtoError::BufferTooSmall));

        // UnexpectedEof when length exceeds available input
        let trunc = [0x10, 0x00, b'a', b'b'];
        let mut r = Reader::new(&trunc);
        assert_eq!(r.read_str::<32>(), Err(ProtoError::UnexpectedEof));

        // str_trunc preserves UTF-8 char boundaries on Chinese text
        let t: String<7> = str_trunc("复兴中路"); // each char is 3 bytes -> fits 2 chars = 6 bytes
        assert_eq!(t.as_str(), "复兴");
    }

    // -------------------------------------------------------------------------
    // system.rs tests (CHANNEL_SYSTEM = 0x0F)
    // -------------------------------------------------------------------------

    #[test]
    fn system_all_messages_roundtrip() {
        let cases = [
            SystemMessage::ClockSync(ClockSync {
                year: 2026,
                month: 12,
                day: 19,
                weekday: 6,
                hour: 20,
                minute: 9,
                second: 19,
            }),
            SystemMessage::PhoneState(PhoneState {
                battery_pct: 87,
                charging: true,
                screen_on: false,
                rssi_dbm: -63,
            }),
            SystemMessage::SettingsSync(SettingsSync {
                wake_mode: WakeMode::Off,
                distance_preset: 0,
                brightness: 50,
                parallax_pct: 25,
                light_home: false,
                tap_sensitivity: 3,
                wake_angle_deg: 20,
                debug_hud: false,
            }),
            SystemMessage::SettingsSync(SettingsSync {
                wake_mode: WakeMode::HeadUp,
                distance_preset: 2,
                brightness: 80,
                parallax_pct: 60,
                light_home: true,
                tap_sensitivity: 5,
                wake_angle_deg: 28,
                debug_hud: true,
            }),
            SystemMessage::SettingsSync(SettingsSync {
                wake_mode: WakeMode::HeadDown,
                distance_preset: 1,
                brightness: 100,
                parallax_pct: 100,
                light_home: true,
                tap_sensitivity: 1,
                wake_angle_deg: 15,
                debug_hud: false,
            }),
            SystemMessage::HandoffCmd(HandoffCmd::StartNav),
            SystemMessage::HandoffCmd(HandoffCmd::StartMusic),
            SystemMessage::HandoffCmd(HandoffCmd::StartReader),
            SystemMessage::HandoffCmd(HandoffCmd::WakeHome),
            SystemMessage::HandoffCmd(HandoffCmd::PauseByPhoneWake),
            SystemMessage::HandoffCmd(HandoffCmd::StopProjection),
            SystemMessage::GlassesStatus(GlassesStatus {
                screen_on: true,
                active_app: APP_TAG_NAV,
                bat_left: 92,
                bat_right: 89,
                worn: true,
                handoff_active: true,
                fps_x10: 598,
            }),
        ];

        let mut buf = [0u8; MAX_PAYLOAD_BYTES];
        for msg in cases {
            let n = msg.encode(&mut buf).unwrap();
            assert!(n <= MAX_PAYLOAD_BYTES);
            assert_eq!(buf[0], PROTOCOL_VERSION);
            let decoded = SystemMessage::decode(&buf[..n]).unwrap();
            assert_eq!(decoded, msg);

            // Buffer 1 byte too small must fail cleanly
            assert_eq!(
                msg.encode(&mut buf[..n - 1]),
                Err(ProtoError::BufferTooSmall)
            );
            // Truncated input must fail cleanly (SettingsSync keeps trailing `debug_hud` byte
            // optional for 9-byte backward compatibility, so test both 9B legacy and 8B EOF).
            if let SystemMessage::SettingsSync(s) = msg {
                let legacy = SystemMessage::decode(&buf[..n - 1]).unwrap();
                assert_eq!(
                    legacy,
                    SystemMessage::SettingsSync(SettingsSync {
                        debug_hud: false,
                        ..s
                    })
                );
                assert_eq!(
                    SystemMessage::decode(&buf[..n - 2]),
                    Err(ProtoError::UnexpectedEof)
                );
            } else {
                assert_eq!(
                    SystemMessage::decode(&buf[..n - 1]),
                    Err(ProtoError::UnexpectedEof)
                );
            }
        }
    }

    #[test]
    fn system_golden_bytes_and_errors() {
        let msg = SystemMessage::ClockSync(ClockSync {
            year: 2026,
            month: 12,
            day: 19,
            weekday: 6,
            hour: 20,
            minute: 9,
            second: 19,
        });
        let mut buf = [0u8; 16];
        let n = msg.encode(&mut buf).unwrap();
        // 2026 = 0x07EA -> LE [0xEA, 0x07]
        assert_eq!(&buf[..n], &[0x01, 0x01, 0xEA, 0x07, 12, 19, 6, 20, 9, 19]);

        // Legacy protobuf envelope starts with 0x08 -> UnsupportedVersion
        assert_eq!(
            SystemMessage::decode(&[0x08, 0x01, 0x10, 0x01]),
            Err(ProtoError::UnsupportedVersion)
        );
        // Invalid system tag
        assert_eq!(
            SystemMessage::decode(&[0x01, 0x7F]),
            Err(ProtoError::InvalidTag)
        );
        // Invalid WakeMode / HandoffCmd
        assert_eq!(
            SystemMessage::decode(&[0x01, 0x03, 99, 0, 0, 0, 0, 0, 0]),
            Err(ProtoError::InvalidTag)
        );
        assert_eq!(
            SystemMessage::decode(&[0x01, 0x04, 99]),
            Err(ProtoError::InvalidTag)
        );
    }

    // -------------------------------------------------------------------------
    // notify.rs tests (CHANNEL_NOTIFY = 0x15)
    // -------------------------------------------------------------------------

    #[test]
    fn notify_all_messages_and_max_size() {
        let kinds = [
            NotifyAppKind::Generic,
            NotifyAppKind::WeChat,
            NotifyAppKind::Lark,
            NotifyAppKind::Sms,
            NotifyAppKind::Calendar,
            NotifyAppKind::PhoneCall,
            NotifyAppKind::Navigation,
            NotifyAppKind::Music,
        ];

        let mut buf = [0u8; MAX_PAYLOAD_BYTES];
        for (i, kind) in kinds.into_iter().enumerate() {
            let toast = NotifyMessage::Toast(NotificationToast {
                id: 1000 + i as u32,
                app: kind,
                ttl_ms: 4500,
                sender: hs("微信 · 张三"),
                preview: hs("在复兴中路全家便利店门口等你，到了说一声！"),
                icon_16x16: None,
            });
            let n = toast.encode(&mut buf).unwrap();
            assert!(n <= MAX_PAYLOAD_BYTES);
            assert_eq!(NotifyMessage::decode(&buf[..n]).unwrap(), toast);
        }

        let dismiss = NotifyMessage::Dismiss(NotificationDismiss { id: 0x1234_5678 });
        let n = dismiss.encode(&mut buf).unwrap();
        assert_eq!(n, 6);
        assert_eq!(&buf[..n], &[0x01, 0x02, 0x78, 0x56, 0x34, 0x12]);
        assert_eq!(NotifyMessage::decode(&buf[..n]).unwrap(), dismiss);

        // Max-capacity toast without icon stays 181 B (legacy compatible)
        let max_toast = NotifyMessage::Toast(NotificationToast {
            id: u32::MAX,
            app: NotifyAppKind::WeChat,
            ttl_ms: u16::MAX,
            sender: hs(&"A".repeat(40)),
            preview: hs(&"B".repeat(128)),
            icon_16x16: None,
        });
        let max_n = max_toast.encode(&mut buf).unwrap();
        assert_eq!(max_n, 181);
        assert!(max_n <= MAX_PAYLOAD_BYTES);
        assert_eq!(NotifyMessage::decode(&buf[..max_n]).unwrap(), max_toast);

        // Max-capacity toast WITH 16x16 1-bit app icon roundtrip (181 + 33 = 214 B)
        let mut icon_bits = [0u8; NOTIFY_ICON_16X16_BYTES];
        for (idx, b) in icon_bits.iter_mut().enumerate() {
            *b = (idx as u8).wrapping_mul(0x35) ^ 0xA5;
        }
        let icon_toast = NotifyMessage::Toast(NotificationToast {
            id: 777,
            app: NotifyAppKind::Generic,
            ttl_ms: 5000,
            sender: hs(&"A".repeat(40)),
            preview: hs(&"B".repeat(128)),
            icon_16x16: Some(icon_bits),
        });
        let icon_n = icon_toast.encode(&mut buf).unwrap();
        assert_eq!(icon_n, 214);
        assert!(icon_n <= MAX_PAYLOAD_BYTES);
        assert_eq!(NotifyMessage::decode(&buf[..icon_n]).unwrap(), icon_toast);
        // Truncated icon payload fails cleanly
        assert_eq!(
            NotifyMessage::decode(&buf[..icon_n - 1]),
            Err(ProtoError::UnexpectedEof)
        );

        // Error checks
        assert_eq!(
            NotifyMessage::decode(&[0x02, 0x01]),
            Err(ProtoError::UnsupportedVersion)
        );
        assert_eq!(
            NotifyMessage::decode(&[0x01, 0x99]),
            Err(ProtoError::InvalidTag)
        );
    }

    // -------------------------------------------------------------------------
    // nav.rs tests (CHANNEL_APP = 0xF1, APP_TAG_NAV = 0x01)
    // -------------------------------------------------------------------------

    #[test]
    fn nav_summary_and_stop_roundtrip() {
        let maneuvers = [
            Maneuver::Straight,
            Maneuver::TurnRight,
            Maneuver::TurnLeft,
            Maneuver::SlightRight,
            Maneuver::SlightLeft,
            Maneuver::Uturn,
            Maneuver::Roundabout,
            Maneuver::Arrive,
        ];
        let modes = [
            NavDisplayMode::Immersive3D,
            NavDisplayMode::Map2D,
            NavDisplayMode::Lite,
        ];

        let mut buf = [0u8; MAX_PAYLOAD_BYTES];
        for (idx, maneuver) in maneuvers.into_iter().enumerate() {
            let msg = NavMessage::Summary(NavSummary {
                maneuver,
                dist_to_turn_m: 120 + idx as u32 * 50,
                remaining_m: 3_450,
                remaining_min: 14,
                near_junction: idx % 2 == 0,
                mode: modes[idx % modes.len()],
                road_name: hs("复兴中路"),
                eta_text: hs("20:25 到达"),
            });
            let n = msg.encode(&mut buf).unwrap();
            assert!(n <= MAX_PAYLOAD_BYTES);
            assert_eq!(NavMessage::decode(&buf[..n]).unwrap(), msg);

            // Bit-identical to AppPayload::Nav
            let mut app_buf = [0u8; MAX_PAYLOAD_BYTES];
            let app_n = AppPayload::Nav(msg.clone()).encode(&mut app_buf).unwrap();
            assert_eq!(&buf[..n], &app_buf[..app_n]);
            assert_eq!(AppPayload::decode(&buf[..n]).unwrap(), AppPayload::Nav(msg));
        }

        // Stop
        let n = NavMessage::Stop.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[0x01, 0x01, 0x03]);
        assert_eq!(
            AppPayload::decode(&buf[..n]).unwrap(),
            AppPayload::Nav(NavMessage::Stop)
        );
    }

    #[test]
    fn nav_vector_frame_typical_and_full_capacity_under_480b() {
        let mut buf = [0u8; MAX_PAYLOAD_BYTES];

        // Realistic scene with Chinese POI names
        let mut frame = NavVectorFrame {
            seq: 42,
            heading_cdeg: -4525,
            speed_cms: 145,
            route: Vec::new(),
            buildings: Vec::new(),
            pois: Vec::new(),
        };
        for i in 0..12 {
            frame
                .route
                .push(RoutePoint {
                    x_dm: (i as i16 - 4) * 5,
                    z_dm: i as i16 * 35,
                })
                .unwrap();
        }
        for i in 0..8 {
            frame
                .buildings
                .push(BuildingFootprint {
                    cx_dm: if i % 2 == 0 { -120 } else { 120 },
                    cz_dm: 40 + i as i16 * 60,
                    w_dm: 85,
                    d_dm: 65,
                    h_dm: 180 + i as u16 * 20,
                    yaw_cdeg: 9000,
                })
                .unwrap();
        }
        frame
            .pois
            .push(PoiLabel {
                x_dm: 65,
                z_dm: 180,
                name: hs("全家便利店"),
            })
            .unwrap();
        frame
            .pois
            .push(PoiLabel {
                x_dm: -90,
                z_dm: 260,
                name: hs("复兴中路地铁口"),
            })
            .unwrap();

        let msg = NavMessage::VectorFrame(frame);
        let n = msg.encode(&mut buf).unwrap();
        assert!(n < 460, "typical NavVectorFrame was {n} bytes");
        assert_eq!(AppPayload::decode(&buf[..n]).unwrap(), AppPayload::Nav(msg));

        // Absolute worst-case saturated frame: 24 route pts + 20 buildings + 4 max-24B POIs
        let mut full = NavVectorFrame {
            seq: u16::MAX,
            heading_cdeg: i16::MIN,
            speed_cms: u16::MAX,
            route: Vec::new(),
            buildings: Vec::new(),
            pois: Vec::new(),
        };
        for i in 0..MAX_ROUTE_POINTS {
            full.route
                .push(RoutePoint {
                    x_dm: i as i16 * 10,
                    z_dm: i as i16 * 25,
                })
                .unwrap();
        }
        for i in 0..MAX_BUILDINGS {
            full.buildings
                .push(BuildingFootprint {
                    cx_dm: -500 + i as i16 * 50,
                    cz_dm: 100 + i as i16 * 40,
                    w_dm: 120,
                    d_dm: 90,
                    h_dm: 300,
                    yaw_cdeg: -18000,
                })
                .unwrap();
        }
        for _ in 0..MAX_POIS {
            // 8 CJK chars = 24 UTF-8 bytes (exact PoiLabel::name capacity)
            full.pois
                .push(PoiLabel {
                    x_dm: 100,
                    z_dm: 200,
                    name: hs("全家便利店复兴路"),
                })
                .unwrap();
        }

        let full_msg = NavMessage::VectorFrame(full);
        let full_n = full_msg.encode(&mut buf).unwrap();
        // 3 hdr + 6 meta + (1+96) route + (1+240) buildings + (1+4*(4+2+24)) pois = 468 B
        assert_eq!(full_n, 468);
        assert!(full_n <= MAX_PAYLOAD_BYTES);
        assert_eq!(NavMessage::decode(&buf[..full_n]).unwrap(), full_msg);

        // Overflowing route count (> 24) must return BufferTooSmall
        let bad_count = [0x01, APP_TAG_NAV, nav::TAG_VECTOR_FRAME, 0, 0, 0, 0, 0, 0, 25];
        assert_eq!(
            NavMessage::decode(&bad_count),
            Err(ProtoError::BufferTooSmall)
        );
    }

    // -------------------------------------------------------------------------
    // music.rs tests (CHANNEL_APP = 0xF1, APP_TAG_MUSIC = 0x02)
    // -------------------------------------------------------------------------

    #[test]
    fn music_all_messages_and_chinese_syllables_roundtrip() {
        let mut buf = [0u8; MAX_PAYLOAD_BYTES];

        let meta = MusicMessage::Meta(MusicMeta {
            playing: true,
            volume_pct: 72,
            duration_ms: 269_000,
            position_ms: 48_320,
            title: hs("晴天"),
            artist: hs("周杰伦"),
        });
        let n = meta.encode(&mut buf).unwrap();
        assert!(n <= MAX_PAYLOAD_BYTES);
        assert_eq!(
            AppPayload::decode(&buf[..n]).unwrap(),
            AppPayload::Music(meta)
        );

        // Syllable-level Chinese karaoke lyric line: "故事的小黄花"
        let mut syllables = Vec::new();
        for i in 0u8..6 {
            syllables
                .push(LyricSyllable {
                    char_start: i,
                    char_len: 1,
                    offset_ms: u16::from(i) * 320,
                    dur_ms: 300,
                })
                .unwrap();
        }
        let lyric = MusicMessage::LyricLine(MusicLyricLine {
            line_index: 3,
            start_ms: 28_500,
            dur_ms: 2_100,
            text: hs("故事的小黄花"),
            syllables,
        });
        let n = lyric.encode(&mut buf).unwrap();
        assert!(n <= MAX_PAYLOAD_BYTES);
        assert_eq!(MusicMessage::decode(&buf[..n]).unwrap(), lyric);

        // Max-capacity lyric line (96 B text + 32 syllables) stays well below 480 B
        let mut max_syls = Vec::new();
        for i in 0..MAX_LYRIC_SYLLABLES {
            max_syls
                .push(LyricSyllable {
                    char_start: i as u8,
                    char_len: 1,
                    offset_ms: i as u16 * 100,
                    dur_ms: 100,
                })
                .unwrap();
        }
        let max_lyric = MusicMessage::LyricLine(MusicLyricLine {
            line_index: 99,
            start_ms: 120_000,
            dur_ms: 4_000,
            text: hs(&"a".repeat(96)),
            syllables: max_syls,
        });
        let max_n = max_lyric.encode(&mut buf).unwrap();
        assert_eq!(max_n, 302);
        assert!(max_n <= MAX_PAYLOAD_BYTES);
        assert_eq!(MusicMessage::decode(&buf[..max_n]).unwrap(), max_lyric);

        // ClearLyrics
        let n = MusicMessage::ClearLyrics.encode(&mut buf).unwrap();
        assert_eq!(&buf[..n], &[0x01, 0x02, 0x03]);
        assert_eq!(
            AppPayload::decode(&buf[..n]).unwrap(),
            AppPayload::Music(MusicMessage::ClearLyrics)
        );

        // All MusicControl variants
        let controls = [
            MusicControl::TogglePlay,
            MusicControl::Next,
            MusicControl::Prev,
            MusicControl::VolumeDelta(5),
            MusicControl::VolumeDelta(-5),
        ];
        for ctrl in controls {
            let msg = MusicMessage::Control(ctrl);
            let n = msg.encode(&mut buf).unwrap();
            assert!(n <= 5);
            assert_eq!(
                AppPayload::decode(&buf[..n]).unwrap(),
                AppPayload::Music(msg)
            );
        }
        // Golden byte check for VolumeDelta(-5)
        let n = MusicMessage::Control(MusicControl::VolumeDelta(-5))
            .encode(&mut buf)
            .unwrap();
        assert_eq!(&buf[..n], &[0x01, 0x02, 0x04, 0x04, (-5i8) as u8]);

        // All MusicStyleConfig combinations roundtrip + golden bytes
        let styles = [
            MusicStyleConfig::default(),
            MusicStyleConfig {
                layout_mode: MusicLayoutMode::LeftAligned,
                bold_font: true,
                show_controls: false,
                show_header: true,
            },
            MusicStyleConfig {
                layout_mode: MusicLayoutMode::MinimalSingleLine,
                bold_font: true,
                show_controls: false,
                show_header: false,
            },
        ];
        for style in styles {
            let msg = MusicMessage::StyleConfig(style);
            let n = msg.encode(&mut buf).unwrap();
            assert_eq!(n, 5);
            assert_eq!(
                AppPayload::decode(&buf[..n]).unwrap(),
                AppPayload::Music(msg)
            );
        }
        let n = MusicMessage::StyleConfig(MusicStyleConfig {
            layout_mode: MusicLayoutMode::LeftAligned,
            bold_font: true,
            show_controls: false,
            show_header: true,
        })
        .encode(&mut buf)
        .unwrap();
        assert_eq!(&buf[..n], &[0x01, 0x02, 0x05, 0x01, 0x05]);
        assert_eq!(
            MusicMessage::decode(&[0x01, 0x02, 0x05, 0x09, 0x00]),
            Err(ProtoError::InvalidTag)
        );
    }

    // -------------------------------------------------------------------------
    // reader.rs tests (CHANNEL_APP = 0xF1, APP_TAG_READER = 0x03)
    // -------------------------------------------------------------------------

    #[test]
    fn reader_all_messages_and_max_chunk_roundtrip() {
        let mut buf = [0u8; MAX_PAYLOAD_BYTES];

        let meta = ReaderMessage::Meta(BookMeta {
            book_id: 42,
            total_bytes: 512_000,
            cur_offset: 12_288,
            title: hs("《三体》"),
            chapter: hs("第一章 科学边界"),
        });
        let n = meta.encode(&mut buf).unwrap();
        assert!(n <= MAX_PAYLOAD_BYTES);
        assert_eq!(
            AppPayload::decode(&buf[..n]).unwrap(),
            AppPayload::Reader(meta)
        );

        // Chinese prose chunk (> 255 bytes to explicitly test u16 length prefix!)
        let mut prose: String<360> = String::new();
        let sentence = "《三体》：给岁月以文明，而不是给文明以岁月。"; // 66 UTF-8 bytes
        for _ in 0..5 {
            prose.push_str(sentence).unwrap(); // 330 UTF-8 bytes (> 255!)
        }
        assert!(prose.len() > 255 && prose.len() <= 360);

        let chunk = ReaderMessage::Chunk(BookTextChunk {
            book_id: 42,
            offset: 12_288,
            text: prose,
        });
        let n = chunk.encode(&mut buf).unwrap();
        assert!(n <= MAX_PAYLOAD_BYTES);
        assert_eq!(ReaderMessage::decode(&buf[..n]).unwrap(), chunk);

        // Absolute max 360-byte text chunk
        let max_chunk = ReaderMessage::Chunk(BookTextChunk {
            book_id: 7,
            offset: 0,
            text: hs(&"X".repeat(360)),
        });
        let max_n = max_chunk.encode(&mut buf).unwrap();
        assert_eq!(max_n, 373);
        assert!(max_n <= MAX_PAYLOAD_BYTES);
        assert_eq!(ReaderMessage::decode(&buf[..max_n]).unwrap(), max_chunk);

        // Progress (Glasses -> Phone)
        let progress = ReaderMessage::Progress(ReaderProgress {
            book_id: 42,
            offset: 12_618,
            progress_permille: 246,
        });
        let n = progress.encode(&mut buf).unwrap();
        assert_eq!(n, 13);
        assert_eq!(
            AppPayload::decode(&buf[..n]).unwrap(),
            AppPayload::Reader(progress)
        );

        // RequestChunk (Glasses -> Phone)
        let req = ReaderMessage::RequestChunk {
            book_id: 42,
            offset: 12_648,
        };
        let n = req.encode(&mut buf).unwrap();
        assert_eq!(n, 11);
        assert_eq!(
            AppPayload::decode(&buf[..n]).unwrap(),
            AppPayload::Reader(req)
        );
    }

    // -------------------------------------------------------------------------
    // AppPayload cross-app error dispatch checks
    // -------------------------------------------------------------------------

    #[test]
    fn app_payload_rejects_bad_version_and_app_tag() {
        assert_eq!(
            AppPayload::decode(&[0x99, APP_TAG_NAV, nav::TAG_STOP]),
            Err(ProtoError::UnsupportedVersion)
        );
        assert_eq!(
            AppPayload::decode(&[PROTOCOL_VERSION, 0xFF, 0x01]),
            Err(ProtoError::InvalidTag)
        );
        // Cross-decoding Music payload via NavMessage::decode must fail with InvalidTag
        let mut buf = [0u8; 16];
        let n = MusicMessage::ClearLyrics.encode(&mut buf).unwrap();
        assert_eq!(NavMessage::decode(&buf[..n]), Err(ProtoError::InvalidTag));
        assert_eq!(ReaderMessage::decode(&buf[..n]), Err(ProtoError::InvalidTag));
    }

    #[test]
    fn empty_collections_and_additional_error_paths() {
        let mut buf = [0u8; MAX_PAYLOAD_BYTES];

        // Empty NavVectorFrame
        let empty_nav = NavMessage::VectorFrame(NavVectorFrame {
            seq: 0,
            heading_cdeg: 0,
            speed_cms: 0,
            route: Vec::new(),
            buildings: Vec::new(),
            pois: Vec::new(),
        });
        let n = empty_nav.encode(&mut buf).unwrap();
        assert_eq!(n, 12); // 3 hdr + 6 meta + 3 zero counts
        assert_eq!(NavMessage::decode(&buf[..n]).unwrap(), empty_nav);

        // Empty lyric text & 0 syllables
        let empty_lyric = MusicMessage::LyricLine(MusicLyricLine {
            line_index: 0,
            start_ms: 0,
            dur_ms: 0,
            text: String::new(),
            syllables: Vec::new(),
        });
        let n = empty_lyric.encode(&mut buf).unwrap();
        assert_eq!(n, 14);
        assert_eq!(MusicMessage::decode(&buf[..n]).unwrap(), empty_lyric);

        // Invalid MusicControl sub-tag & MusicMessage tag
        assert_eq!(
            MusicMessage::decode(&[PROTOCOL_VERSION, APP_TAG_MUSIC, music::TAG_CONTROL, 0x7F]),
            Err(ProtoError::InvalidTag)
        );
        assert_eq!(
            MusicMessage::decode(&[PROTOCOL_VERSION, APP_TAG_MUSIC, 0x7F]),
            Err(ProtoError::InvalidTag)
        );
        // Oversized syllable count (> 32)
        let bad_syls = [
            PROTOCOL_VERSION,
            APP_TAG_MUSIC,
            music::TAG_LYRIC_LINE,
            0,
            0, // line_index
            0,
            0,
            0,
            0, // start_ms
            0,
            0, // dur_ms
            0,
            0,  // empty text
            33, // > MAX_LYRIC_SYLLABLES
        ];
        assert_eq!(
            MusicMessage::decode(&bad_syls),
            Err(ProtoError::BufferTooSmall)
        );

        // Invalid ReaderMessage tag & oversized BookTextChunk (> 360 bytes)
        assert_eq!(
            ReaderMessage::decode(&[PROTOCOL_VERSION, APP_TAG_READER, 0x7F]),
            Err(ProtoError::InvalidTag)
        );
        let mut oversized_chunk = [0u8; 380];
        oversized_chunk[0] = PROTOCOL_VERSION;
        oversized_chunk[1] = APP_TAG_READER;
        oversized_chunk[2] = reader::TAG_CHUNK;
        // book_id = 0, offset = 0 (bytes 3..11)
        // text len = 361 (0x0169 -> LE [0x69, 0x01])
        oversized_chunk[11] = 0x69;
        oversized_chunk[12] = 0x01;
        for b in &mut oversized_chunk[13..13 + 361] {
            *b = b'a';
        }
        assert_eq!(
            ReaderMessage::decode(&oversized_chunk[..13 + 361]),
            Err(ProtoError::BufferTooSmall)
        );

        // Invalid NotifyAppKind
        assert_eq!(
            NotifyMessage::decode(&[PROTOCOL_VERSION, notify::TAG_TOAST, 1, 0, 0, 0, 99, 0, 0]),
            Err(ProtoError::InvalidTag)
        );

        // Reader::read_bytes_vec and read_str_ref
        let mut w = Writer::new(&mut buf);
        w.write_bytes(&[1, 2, 3, 4]).unwrap();
        w.write_str("《三体》").unwrap();
        let written = w.pos();
        let mut r = Reader::new(&buf[..written]);
        let v: Vec<u8, 4> = r.read_bytes_vec().unwrap();
        assert_eq!(v.as_slice(), &[1, 2, 3, 4]);
        assert_eq!(r.read_str_ref().unwrap(), "《三体》");
        assert!(r.is_empty());

        // Display impl on ProtoError
        assert!(!format!("{}", ProtoError::UnsupportedVersion).is_empty());
    }
}
