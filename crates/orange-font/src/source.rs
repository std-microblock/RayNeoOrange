//! Streaming font byte-source abstraction and paged big-endian reader.
//!
//! Designed so TrueType tables and glyphs can be parsed directly over paged
//! SPI NAND LittleFS files without loading multi-megabyte CJK fonts into RAM,
//! while remaining zero-overhead for `&[u8]` slices resident in PSRAM or host memory.

/// Random-access byte source for TrueType font data.
///
/// Implementations may be an in-memory `&[u8]` slice (PSRAM / desktop simulator)
/// or a streaming flash / LittleFS file handle on Cortex-M55.
pub trait FontData {
    /// Total length of the font file in bytes.
    fn len(&self) -> usize;

    /// Returns `true` if the font source has zero length.
    #[inline]
    fn is_empty(&self) -> bool {
        self.len() == 0
    }

    /// Reads bytes starting at `offset` into `out`, returning the number of bytes read.
    ///
    /// Returns `0` if `offset >= self.len()`. Never panics on out-of-bounds offsets.
    fn read_at(&self, offset: usize, out: &mut [u8]) -> usize;
}

impl FontData for [u8] {
    #[inline]
    fn len(&self) -> usize {
        self.len()
    }

    #[inline]
    fn read_at(&self, offset: usize, out: &mut [u8]) -> usize {
        if offset >= self.len() || out.is_empty() {
            return 0;
        }
        let avail = self.len() - offset;
        let n = avail.min(out.len());
        out[..n].copy_from_slice(&self[offset..offset + n]);
        n
    }
}

impl<T: FontData + ?Sized> FontData for &T {
    #[inline]
    fn len(&self) -> usize {
        (**self).len()
    }

    #[inline]
    fn read_at(&self, offset: usize, out: &mut [u8]) -> usize {
        (**self).read_at(offset, out)
    }
}

/// Small stack-resident buffered reader over any [`FontData`] source.
///
/// Caches a `BUF`-byte window (default `128` bytes) to coalesce small big-endian
/// reads during `cmap` binary search and `glyf` contour decoding into far fewer
/// underlying [`FontData::read_at`] calls on SPI flash.
pub struct CachedReader<'a, D: FontData + ?Sized, const BUF: usize = 128> {
    data: &'a D,
    total_len: usize,
    buf: [u8; BUF],
    buf_start: usize,
    buf_len: usize,
    pos: usize,
}

impl<'a, D: FontData + ?Sized, const BUF: usize> CachedReader<'a, D, BUF> {
    /// Create a new reader positioned at byte offset `0`.
    #[inline]
    pub fn new(data: &'a D) -> Self {
        Self::new_at(data, 0)
    }

    /// Create a new reader positioned at byte `offset`.
    #[inline]
    pub fn new_at(data: &'a D, offset: usize) -> Self {
        Self {
            data,
            total_len: data.len(),
            buf: [0u8; BUF],
            buf_start: 0,
            buf_len: 0,
            pos: offset,
        }
    }

    /// Current byte position in the underlying source.
    #[inline]
    pub fn pos(&self) -> usize {
        self.pos
    }

    /// Total byte length of the underlying source.
    #[inline]
    pub fn len(&self) -> usize {
        self.total_len
    }

    /// Returns `true` if the underlying source has zero length.
    #[inline]
    pub fn is_empty(&self) -> bool {
        self.total_len == 0
    }

    /// Move the cursor to absolute byte `offset`.
    #[inline]
    pub fn seek(&mut self, offset: usize) {
        self.pos = offset;
    }

    /// Advance the cursor by `n` bytes (saturating).
    #[inline]
    pub fn skip(&mut self, n: usize) {
        self.pos = self.pos.saturating_add(n);
    }

    /// Refill the cache window so it covers `offset`.
    #[inline]
    fn ensure_window(&mut self, offset: usize, needed: usize) -> bool {
        if needed == 0 {
            return true;
        }
        let end = match offset.checked_add(needed) {
            Some(e) if e <= self.total_len => e,
            _ => return false,
        };
        if offset >= self.buf_start && end <= self.buf_start + self.buf_len {
            return true;
        }
        if needed > BUF {
            return false;
        }
        // Align window start down to a power-of-two chunk boundary if `offset..end`
        // still fits within that aligned window; otherwise start directly at `offset`.
        let mut start = if BUF.is_power_of_two() {
            let base = offset & !(BUF - 1);
            if end <= base + BUF { base } else { offset }
        } else {
            offset
        };
        let want = (self.total_len - start).min(BUF);
        let mut total = self.data.read_at(start, &mut self.buf[..want]);
        if start + total < end {
            // If a short-read paged backend stopped before reaching `offset`,
            // re-anchor directly at `offset` instead of discarding intermediate pages.
            if start < offset && start + total <= offset {
                start = offset;
                let want2 = (self.total_len - start).min(BUF);
                total = self.data.read_at(start, &mut self.buf[..want2]);
            }
            while start + total < end && total < BUF {
                let want_rem = (self.total_len - (start + total)).min(BUF - total);
                if want_rem == 0 {
                    break;
                }
                let n = self
                    .data
                    .read_at(start + total, &mut self.buf[total..total + want_rem]);
                if n == 0 {
                    break;
                }
                total += n;
            }
        }
        self.buf_start = start;
        self.buf_len = total;
        offset >= self.buf_start && end <= self.buf_start + self.buf_len
    }

    /// Read exact bytes at an arbitrary `offset` without moving the sequential cursor.
    #[inline]
    pub fn read_exact_at(&mut self, offset: usize, out: &mut [u8]) -> Option<()> {
        let len = out.len();
        if len == 0 {
            return Some(());
        }
        let end = offset.checked_add(len)?;
        if end > self.total_len {
            return None;
        }
        if len <= BUF && self.ensure_window(offset, len) {
            let rel = offset - self.buf_start;
            out.copy_from_slice(&self.buf[rel..rel + len]);
            return Some(());
        }
        let mut done = 0;
        while done < len {
            let n = self.data.read_at(offset + done, &mut out[done..]);
            if n == 0 {
                return None;
            }
            done += n;
        }
        Some(())
    }

    /// Read exact bytes at the current cursor and advance the cursor.
    #[inline]
    pub fn read_exact(&mut self, out: &mut [u8]) -> Option<()> {
        self.read_exact_at(self.pos, out)?;
        self.pos += out.len();
        Some(())
    }

    /// Read a `u8` at `offset` without moving the cursor.
    #[inline]
    pub fn u8_at(&mut self, offset: usize) -> Option<u8> {
        if self.ensure_window(offset, 1) {
            Some(self.buf[offset - self.buf_start])
        } else {
            None
        }
    }

    /// Read a `u8` at the current cursor and advance by 1.
    #[inline]
    pub fn read_u8(&mut self) -> Option<u8> {
        let v = self.u8_at(self.pos)?;
        self.pos += 1;
        Some(v)
    }

    /// Read an `i8` at the current cursor and advance by 1.
    #[inline]
    pub fn read_i8(&mut self) -> Option<i8> {
        self.read_u8().map(|b| b as i8)
    }

    /// Read a big-endian `u16` at `offset` without moving the cursor.
    #[inline]
    pub fn be_u16_at(&mut self, offset: usize) -> Option<u16> {
        let mut b = [0u8; 2];
        self.read_exact_at(offset, &mut b)?;
        Some(u16::from_be_bytes(b))
    }

    /// Read a big-endian `i16` at `offset` without moving the cursor.
    #[inline]
    pub fn be_i16_at(&mut self, offset: usize) -> Option<i16> {
        self.be_u16_at(offset).map(|v| v as i16)
    }

    /// Read a big-endian `u32` at `offset` without moving the cursor.
    #[inline]
    pub fn be_u32_at(&mut self, offset: usize) -> Option<u32> {
        let mut b = [0u8; 4];
        self.read_exact_at(offset, &mut b)?;
        Some(u32::from_be_bytes(b))
    }

    /// Read a big-endian `i32` at `offset` without moving the cursor.
    #[inline]
    pub fn be_i32_at(&mut self, offset: usize) -> Option<i32> {
        self.be_u32_at(offset).map(|v| v as i32)
    }

    /// Read a big-endian `u16` at the current cursor and advance by 2.
    #[inline]
    pub fn be_u16(&mut self) -> Option<u16> {
        let v = self.be_u16_at(self.pos)?;
        self.pos += 2;
        Some(v)
    }

    /// Read a big-endian `i16` at the current cursor and advance by 2.
    #[inline]
    pub fn be_i16(&mut self) -> Option<i16> {
        let v = self.be_i16_at(self.pos)?;
        self.pos += 2;
        Some(v)
    }

    /// Read a big-endian `u32` at the current cursor and advance by 4.
    #[inline]
    pub fn be_u32(&mut self) -> Option<u32> {
        let v = self.be_u32_at(self.pos)?;
        self.pos += 4;
        Some(v)
    }

    /// Read a big-endian `i32` at the current cursor and advance by 4.
    #[inline]
    pub fn be_i32(&mut self) -> Option<i32> {
        let v = self.be_i32_at(self.pos)?;
        self.pos += 4;
        Some(v)
    }

    /// Read a 4-byte OpenType tag at the current cursor and advance by 4.
    #[inline]
    pub fn tag(&mut self) -> Option<[u8; 4]> {
        let mut b = [0u8; 4];
        self.read_exact(&mut b)?;
        Some(b)
    }
}
