//! Music & syllable-level lyrics sub-app (`CHANNEL_APP = 0xF1`, `APP_TAG_MUSIC = 0x02`).
//!
//! Wire envelope on RNLink `Business::NativeAppData (0xF1)`:
//! ```text
//! [version: u8 = 0x01][app_tag: u8 = 0x02][msg_tag: u8][payload...]
//! ```
//!
//! Message tags:
//! - `0x01`: [`MusicMeta`] (Phone -> Glasses, max 129 bytes)
//! - `0x02`: [`MusicLyricLine`] (Phone -> Glasses, max 302 bytes)
//! - `0x03`: `MusicMessage::ClearLyrics` (Phone -> Glasses, 3 bytes)
//! - `0x04`: [`MusicControl`] (Glasses -> Phone, 4–5 bytes)

use heapless::{String, Vec};

use crate::PROTOCOL_VERSION;
use crate::wire::{ProtoError, Reader, Writer};

/// Sub-app identifier on [`crate::CHANNEL_APP`] (`0xF1`) for Music.
pub const APP_TAG_MUSIC: u8 = 0x02;

/// `MusicMessage` wire tags.
pub const TAG_META: u8 = 0x01;
pub const TAG_LYRIC_LINE: u8 = 0x02;
pub const TAG_CLEAR_LYRICS: u8 = 0x03;
pub const TAG_CONTROL: u8 = 0x04;

/// `MusicControl` sub-tags (follows `TAG_CONTROL`).
pub const CTRL_TOGGLE_PLAY: u8 = 0x01;
pub const CTRL_NEXT: u8 = 0x02;
pub const CTRL_PREV: u8 = 0x03;
pub const CTRL_VOLUME_DELTA: u8 = 0x04;

/// Maximum per-character/syllable timing spans in a single [`MusicLyricLine`].
pub const MAX_LYRIC_SYLLABLES: usize = 32;

/// Now-playing track metadata and playback progress (`msg_tag = 0x01`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MusicMeta {
    pub playing: bool,
    pub volume_pct: u8,
    pub duration_ms: u32,
    pub position_ms: u32,
    pub title: String<64>,
    pub artist: String<48>,
}

/// Per-character / per-syllable karaoke timing span inside a [`MusicLyricLine`].
///
/// Wire size: 6 bytes (`char_start: u8, char_len: u8, offset_ms: u16 LE, dur_ms: u16 LE`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct LyricSyllable {
    pub char_start: u8,
    pub char_len: u8,
    pub offset_ms: u16,
    pub dur_ms: u16,
}

/// Synchronized lyric line with optional syllable-level timing (`msg_tag = 0x02`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct MusicLyricLine {
    pub line_index: u16,
    pub start_ms: u32,
    pub dur_ms: u16,
    pub text: String<96>,
    pub syllables: Vec<LyricSyllable, MAX_LYRIC_SYLLABLES>,
}

/// Playback control action sent from Glasses to Phone (`msg_tag = 0x04`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MusicControl {
    TogglePlay,
    Next,
    Prev,
    VolumeDelta(i8),
}

/// Music message enum (`CHANNEL_APP = 0xF1`, `APP_TAG_MUSIC = 0x02`).
#[allow(clippy::large_enum_variant)] // `no_std` crate without `alloc`; inline fixed-capacity buffers.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum MusicMessage {
    Meta(MusicMeta),
    LyricLine(MusicLyricLine),
    ClearLyrics,
    Control(MusicControl),
}

impl MusicMessage {
    /// Encode this message with its full `0xF1` header `[PROTOCOL_VERSION, APP_TAG_MUSIC, msg_tag, ...]`.
    pub fn encode(&self, out: &mut [u8]) -> Result<usize, ProtoError> {
        let mut w = Writer::new(out);
        w.write_u8(PROTOCOL_VERSION)?;
        w.write_u8(APP_TAG_MUSIC)?;
        self.encode_body(&mut w)?;
        Ok(w.pos())
    }

    /// Decode a [`MusicMessage`] from a full `0xF1` payload slice.
    pub fn decode(buf: &[u8]) -> Result<Self, ProtoError> {
        let mut r = Reader::new(buf);
        let ver = r.read_u8()?;
        if ver != PROTOCOL_VERSION {
            return Err(ProtoError::UnsupportedVersion);
        }
        let app_tag = r.read_u8()?;
        if app_tag != APP_TAG_MUSIC {
            return Err(ProtoError::InvalidTag);
        }
        Self::decode_body(&mut r)
    }

    /// Encode only `[msg_tag, payload...]` (used by [`crate::AppPayload`]).
    pub fn encode_body(&self, w: &mut Writer<'_>) -> Result<(), ProtoError> {
        match self {
            Self::Meta(m) => {
                w.write_u8(TAG_META)?;
                w.write_bool(m.playing)?;
                w.write_u8(m.volume_pct)?;
                w.write_u32(m.duration_ms)?;
                w.write_u32(m.position_ms)?;
                w.write_str(&m.title)?;
                w.write_str(&m.artist)?;
            }
            Self::LyricLine(l) => {
                w.write_u8(TAG_LYRIC_LINE)?;
                w.write_u16(l.line_index)?;
                w.write_u32(l.start_ms)?;
                w.write_u16(l.dur_ms)?;
                w.write_str(&l.text)?;
                w.write_u8(l.syllables.len() as u8)?;
                for s in &l.syllables {
                    w.write_u8(s.char_start)?;
                    w.write_u8(s.char_len)?;
                    w.write_u16(s.offset_ms)?;
                    w.write_u16(s.dur_ms)?;
                }
            }
            Self::ClearLyrics => {
                w.write_u8(TAG_CLEAR_LYRICS)?;
            }
            Self::Control(ctrl) => {
                w.write_u8(TAG_CONTROL)?;
                match *ctrl {
                    MusicControl::TogglePlay => w.write_u8(CTRL_TOGGLE_PLAY)?,
                    MusicControl::Next => w.write_u8(CTRL_NEXT)?,
                    MusicControl::Prev => w.write_u8(CTRL_PREV)?,
                    MusicControl::VolumeDelta(delta) => {
                        w.write_u8(CTRL_VOLUME_DELTA)?;
                        w.write_i8(delta)?;
                    }
                }
            }
        }
        Ok(())
    }

    /// Decode `[msg_tag, payload...]` after `[version, app_tag]` have been consumed.
    pub fn decode_body(r: &mut Reader<'_>) -> Result<Self, ProtoError> {
        let tag = r.read_u8()?;
        match tag {
            TAG_META => Ok(Self::Meta(MusicMeta {
                playing: r.read_bool()?,
                volume_pct: r.read_u8()?,
                duration_ms: r.read_u32()?,
                position_ms: r.read_u32()?,
                title: r.read_str()?,
                artist: r.read_str()?,
            })),
            TAG_LYRIC_LINE => {
                let line_index = r.read_u16()?;
                let start_ms = r.read_u32()?;
                let dur_ms = r.read_u16()?;
                let text = r.read_str()?;
                let syl_count = r.read_u8()? as usize;
                if syl_count > MAX_LYRIC_SYLLABLES {
                    return Err(ProtoError::BufferTooSmall);
                }
                let mut syllables = Vec::new();
                for _ in 0..syl_count {
                    let s = LyricSyllable {
                        char_start: r.read_u8()?,
                        char_len: r.read_u8()?,
                        offset_ms: r.read_u16()?,
                        dur_ms: r.read_u16()?,
                    };
                    syllables.push(s).map_err(|_| ProtoError::BufferTooSmall)?;
                }
                Ok(Self::LyricLine(MusicLyricLine {
                    line_index,
                    start_ms,
                    dur_ms,
                    text,
                    syllables,
                }))
            }
            TAG_CLEAR_LYRICS => Ok(Self::ClearLyrics),
            TAG_CONTROL => {
                let ctrl_tag = r.read_u8()?;
                let ctrl = match ctrl_tag {
                    CTRL_TOGGLE_PLAY => MusicControl::TogglePlay,
                    CTRL_NEXT => MusicControl::Next,
                    CTRL_PREV => MusicControl::Prev,
                    CTRL_VOLUME_DELTA => MusicControl::VolumeDelta(r.read_i8()?),
                    _ => return Err(ProtoError::InvalidTag),
                };
                Ok(Self::Control(ctrl))
            }
            _ => Err(ProtoError::InvalidTag),
        }
    }
}
