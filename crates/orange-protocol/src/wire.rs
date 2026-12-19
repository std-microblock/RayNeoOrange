//! Zero-allocation little-endian binary reader and writer primitives.
//!
//! All multi-byte integers and IEEE-754 `f32` values are encoded in **little-endian**
//! byte order. Length-prefixed byte slices and UTF-8 strings use a **`u16` LE**
//! byte-length prefix followed immediately by the raw bytes (no NUL terminator).
//! Booleans are encoded as a single byte (`0x00` = `false`, `0x01` = `true`);
//! any other value is rejected with [`ProtoError::InvalidTag`].

use core::fmt;
use heapless::{String, Vec};

/// Wire encoding / decoding errors returned by all codecs in `orange-protocol`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ProtoError {
    /// Output buffer (when encoding) or fixed-capacity `heapless` container (when decoding)
    /// is too small to hold the value.
    BufferTooSmall,
    /// Input slice ended before all expected bytes of a message or field were read.
    UnexpectedEof,
    /// Unknown message tag, sub-app tag, enum discriminant, or non-boolean byte (`!= 0, 1`).
    InvalidTag,
    /// Byte sequence for a string field was not valid UTF-8.
    InvalidUtf8,
    /// Leading protocol version byte did not match [`crate::PROTOCOL_VERSION`].
    UnsupportedVersion,
}

impl fmt::Display for ProtoError {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::BufferTooSmall => f.write_str("buffer or fixed container too small"),
            Self::UnexpectedEof => f.write_str("unexpected end of input buffer"),
            Self::InvalidTag => f.write_str("invalid tag or enum discriminant"),
            Self::InvalidUtf8 => f.write_str("invalid UTF-8 string bytes"),
            Self::UnsupportedVersion => f.write_str("unsupported protocol version"),
        }
    }
}

/// Safe, zero-allocation little-endian binary writer over a caller-supplied `&mut [u8]`.
pub struct Writer<'a> {
    buf: &'a mut [u8],
    pos: usize,
}

impl<'a> Writer<'a> {
    /// Create a new writer targeting `buf`, starting at byte offset `0`.
    #[inline]
    pub fn new(buf: &'a mut [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Number of bytes written so far.
    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    /// Remaining writable capacity in bytes.
    #[inline]
    pub const fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Borrow the slice of bytes written so far.
    #[inline]
    pub fn as_slice(&self) -> &[u8] {
        &self.buf[..self.pos]
    }

    /// Write raw unprefixed bytes.
    #[inline]
    pub fn write_raw(&mut self, bytes: &[u8]) -> Result<(), ProtoError> {
        let end = self
            .pos
            .checked_add(bytes.len())
            .ok_or(ProtoError::BufferTooSmall)?;
        if end > self.buf.len() {
            return Err(ProtoError::BufferTooSmall);
        }
        self.buf[self.pos..end].copy_from_slice(bytes);
        self.pos = end;
        Ok(())
    }

    /// Write a `u8`.
    #[inline]
    pub fn write_u8(&mut self, v: u8) -> Result<(), ProtoError> {
        if self.pos >= self.buf.len() {
            return Err(ProtoError::BufferTooSmall);
        }
        self.buf[self.pos] = v;
        self.pos += 1;
        Ok(())
    }

    /// Write an `i8`.
    #[inline]
    pub fn write_i8(&mut self, v: i8) -> Result<(), ProtoError> {
        self.write_u8(v as u8)
    }

    /// Write a `bool` as `0x00` (`false`) or `0x01` (`true`).
    #[inline]
    pub fn write_bool(&mut self, v: bool) -> Result<(), ProtoError> {
        self.write_u8(u8::from(v))
    }

    /// Write a little-endian `u16`.
    #[inline]
    pub fn write_u16(&mut self, v: u16) -> Result<(), ProtoError> {
        self.write_raw(&v.to_le_bytes())
    }

    /// Write a little-endian `i16`.
    #[inline]
    pub fn write_i16(&mut self, v: i16) -> Result<(), ProtoError> {
        self.write_raw(&v.to_le_bytes())
    }

    /// Write a little-endian `u32`.
    #[inline]
    pub fn write_u32(&mut self, v: u32) -> Result<(), ProtoError> {
        self.write_raw(&v.to_le_bytes())
    }

    /// Write a little-endian `i32`.
    #[inline]
    pub fn write_i32(&mut self, v: i32) -> Result<(), ProtoError> {
        self.write_raw(&v.to_le_bytes())
    }

    /// Write an IEEE-754 little-endian `f32`.
    #[inline]
    pub fn write_f32(&mut self, v: f32) -> Result<(), ProtoError> {
        self.write_raw(&v.to_le_bytes())
    }

    /// Write a `u16` LE length-prefixed byte slice (`[len: u16 LE][bytes...]`).
    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) -> Result<(), ProtoError> {
        let len = u16::try_from(bytes.len()).map_err(|_| ProtoError::BufferTooSmall)?;
        self.write_u16(len)?;
        self.write_raw(bytes)
    }

    /// Write a `u16` LE length-prefixed UTF-8 string (`[byte_len: u16 LE][utf8_bytes...]`).
    #[inline]
    pub fn write_str(&mut self, s: &str) -> Result<(), ProtoError> {
        self.write_bytes(s.as_bytes())
    }
}

/// Safe, zero-allocation little-endian binary reader over an immutable `&[u8]`.
pub struct Reader<'a> {
    buf: &'a [u8],
    pos: usize,
}

impl<'a> Reader<'a> {
    /// Create a new reader over `buf`, starting at byte offset `0`.
    #[inline]
    pub const fn new(buf: &'a [u8]) -> Self {
        Self { buf, pos: 0 }
    }

    /// Current read cursor offset in bytes.
    #[inline]
    pub const fn pos(&self) -> usize {
        self.pos
    }

    /// Remaining unread byte count.
    #[inline]
    pub const fn remaining(&self) -> usize {
        self.buf.len() - self.pos
    }

    /// Returns `true` when no unread bytes remain.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.pos >= self.buf.len()
    }

    /// Read an exact unprefixed slice of `len` bytes.
    #[inline]
    pub fn read_exact(&mut self, len: usize) -> Result<&'a [u8], ProtoError> {
        let end = self
            .pos
            .checked_add(len)
            .ok_or(ProtoError::UnexpectedEof)?;
        if end > self.buf.len() {
            return Err(ProtoError::UnexpectedEof);
        }
        let slice = &self.buf[self.pos..end];
        self.pos = end;
        Ok(slice)
    }

    /// Read a `u8`.
    #[inline]
    pub fn read_u8(&mut self) -> Result<u8, ProtoError> {
        if self.pos >= self.buf.len() {
            return Err(ProtoError::UnexpectedEof);
        }
        let b = self.buf[self.pos];
        self.pos += 1;
        Ok(b)
    }

    /// Read an `i8`.
    #[inline]
    pub fn read_i8(&mut self) -> Result<i8, ProtoError> {
        Ok(self.read_u8()? as i8)
    }

    /// Read a `bool` (`0x00` => `false`, `0x01` => `true`, anything else => [`ProtoError::InvalidTag`]).
    #[inline]
    pub fn read_bool(&mut self) -> Result<bool, ProtoError> {
        match self.read_u8()? {
            0 => Ok(false),
            1 => Ok(true),
            _ => Err(ProtoError::InvalidTag),
        }
    }

    /// Read a little-endian `u16`.
    #[inline]
    pub fn read_u16(&mut self) -> Result<u16, ProtoError> {
        let b = self.read_exact(2)?;
        Ok(u16::from_le_bytes([b[0], b[1]]))
    }

    /// Read a little-endian `i16`.
    #[inline]
    pub fn read_i16(&mut self) -> Result<i16, ProtoError> {
        let b = self.read_exact(2)?;
        Ok(i16::from_le_bytes([b[0], b[1]]))
    }

    /// Read a little-endian `u32`.
    #[inline]
    pub fn read_u32(&mut self) -> Result<u32, ProtoError> {
        let b = self.read_exact(4)?;
        Ok(u32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read a little-endian `i32`.
    #[inline]
    pub fn read_i32(&mut self) -> Result<i32, ProtoError> {
        let b = self.read_exact(4)?;
        Ok(i32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read an IEEE-754 little-endian `f32`.
    #[inline]
    pub fn read_f32(&mut self) -> Result<f32, ProtoError> {
        let b = self.read_exact(4)?;
        Ok(f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
    }

    /// Read a `u16` LE length-prefixed byte slice without copying.
    #[inline]
    pub fn read_bytes(&mut self) -> Result<&'a [u8], ProtoError> {
        let len = self.read_u16()? as usize;
        self.read_exact(len)
    }

    /// Read a `u16` LE length-prefixed byte slice into a fixed-capacity [`heapless::Vec`].
    #[inline]
    pub fn read_bytes_vec<const N: usize>(&mut self) -> Result<Vec<u8, N>, ProtoError> {
        let bytes = self.read_bytes()?;
        let mut out = Vec::new();
        out.extend_from_slice(bytes)
            .map_err(|_| ProtoError::BufferTooSmall)?;
        Ok(out)
    }

    /// Read a `u16` LE length-prefixed UTF-8 string slice without copying.
    #[inline]
    pub fn read_str_ref(&mut self) -> Result<&'a str, ProtoError> {
        let bytes = self.read_bytes()?;
        core::str::from_utf8(bytes).map_err(|_| ProtoError::InvalidUtf8)
    }

    /// Read a `u16` LE length-prefixed UTF-8 string into a fixed-capacity [`heapless::String`].
    #[inline]
    pub fn read_str<const N: usize>(&mut self) -> Result<String<N>, ProtoError> {
        let bytes = self.read_bytes()?;
        if bytes.len() > N {
            return Err(ProtoError::BufferTooSmall);
        }
        let s = core::str::from_utf8(bytes).map_err(|_| ProtoError::InvalidUtf8)?;
        let mut out = String::new();
        out.push_str(s).map_err(|_| ProtoError::BufferTooSmall)?;
        Ok(out)
    }
}

/// Convert a `&str` into a [`heapless::String<N>`], truncating safely on a UTF-8 char boundary
/// if `s.len() > N`.
pub fn str_trunc<const N: usize>(s: &str) -> String<N> {
    let mut out = String::new();
    for ch in s.chars() {
        if out.len() + ch.len_utf8() > N {
            break;
        }
        let _ = out.push(ch);
    }
    out
}
