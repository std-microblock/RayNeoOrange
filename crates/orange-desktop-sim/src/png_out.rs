//! Zero-dependency uncompressed-DEFLATE PNG encoder and RayNeoOrange Micro-LED
//! monochrome green waveguide phosphor palette converter.
//!
//! Produces standard 24-bit RGB PNGs (color type 2, bit depth 8) using valid
//! zlib stored blocks (`0x78 0x01`), IEEE CRC32, and Adler-32 checksums with
//! zero external crate dependencies.

use std::fs;
use std::io;
use std::path::Path;

/// Logical waveguide display width in pixels.
pub const WAVEGUIDE_W: usize = 540;

/// Logical waveguide display height in pixels.
pub const WAVEGUIDE_H: usize = 220;

/// Map a native `Gray4` level (`0..=15`) to a crisp 525 nm monochrome green Micro-LED
/// waveguide phosphor RGB triplet.
///
/// - Level `0` maps strictly to `(0, 0, 0)` (optically transparent waveguide air).
/// - Levels `1..=15` follow a slight perceptual curve (`t^0.86`) so faint atmospheric
///   washes and edge fades stay silky and legible while `Gray4::15` peaks at vivid
///   luminous waveguide green `(72, 255, 116)`.
#[inline]
pub fn gray4_to_waveguide_rgb(q: u8) -> [u8; 3] {
    let q = q.min(15);
    if q == 0 {
        return [0, 0, 0];
    }
    let t = (q as f32) / 15.0;
    let g_curve = t.powf(0.86);
    let g = (g_curve * 255.0).round().clamp(1.0, 255.0) as u8;
    // Authentic narrow-band green Micro-LED phosphor with subtle cyan-white highlight bloom.
    let r = (t * t * 72.0).round().clamp(0.0, 255.0) as u8;
    let b = (g_curve * 116.0).round().clamp(0.0, 255.0) as u8;
    [r, g, b]
}

/// Quantize an 8-bit linear luminance (`0..=255`) to native `Gray4` (`0..=15`) using
/// nearest-step rounding and map it to a monochrome green Micro-LED phosphor RGB triplet.
#[inline]
pub fn luma_to_waveguide_rgb(luma: u8) -> [u8; 3] {
    let q = ((u16::from(luma) * 15 + 127) / 255) as u8;
    gray4_to_waveguide_rgb(q)
}

/// Quantize `luma` (`0..=255`) at waveguide pixel `(x, y)` into native `Gray4` (`0..=15`)
/// with hardware-matching `2×2` Bayer ordered dithering (`DitherMode::Bayer2x2`).
///
/// Exact multiples of 17 (`0, 17, 34, ..., 255` — all `luma::*` constants) have zero
/// remainder and quantize with zero spatial speckle; intermediate gradient & edge-fade
/// values dither cleanly across adjacent 4-bit steps without hard quantization bands.
#[inline]
pub fn quantize_gray4_bayer(luma: u8, x: usize, y: usize) -> u8 {
    if luma == 0 {
        return 0;
    }
    const BAYER_THRESH: [[u16; 2]; 2] = [[32, 160], [224, 96]];
    let scaled = u16::from(luma) * 15;
    let base = (scaled / 255) as u8;
    let rem = scaled % 255;
    if rem >= BAYER_THRESH[y & 1][x & 1] && base < 15 {
        base + 1
    } else {
        base
    }
}

/// Convert an `L8` buffer (`w × h`) to a Gray4-quantized green waveguide RGB buffer,
/// optionally upscaled by integer `scale` (`1` -> `540×220`, `2` -> `1080×440`) via
/// pixel-exact nearest-neighbor replication so every physical waveguide pixel is crisp.
pub fn l8_to_waveguide_rgb_scaled(l8: &[u8], w: usize, h: usize, scale: usize) -> Vec<u8> {
    let s = scale.max(1);
    let out_w = w * s;
    let out_h = h * s;
    let mut rgb = vec![0u8; out_w * out_h * 3];
    for y in 0..h {
        let src_row = &l8[y * w..(y + 1) * w];
        for sy in 0..s {
            let dst_y = y * s + sy;
            let dst_row = &mut rgb[dst_y * out_w * 3..(dst_y + 1) * out_w * 3];
            for (x, &luma) in src_row.iter().enumerate() {
                if luma == 0 {
                    continue;
                }
                let q = quantize_gray4_bayer(luma, x, y);
                if q == 0 {
                    continue;
                }
                let px = gray4_to_waveguide_rgb(q);
                let base = x * s * 3;
                for sx in 0..s {
                    let off = base + sx * 3;
                    dst_row[off] = px[0];
                    dst_row[off + 1] = px[1];
                    dst_row[off + 2] = px[2];
                }
            }
        }
    }
    rgb
}

/// Pack Left and Right eye `L8` buffers (`w × h` each) side-by-side into a `(2*w) × h`
/// (`1080 × 220`) monochrome green waveguide RGB buffer for binocular stereo inspection.
pub fn stereo_lr_side_by_side_rgb(left_l8: &[u8], right_l8: &[u8], w: usize, h: usize) -> Vec<u8> {
    let out_w = w * 2;
    let mut rgb = vec![0u8; out_w * h * 3];
    for y in 0..h {
        let dst_row = &mut rgb[y * out_w * 3..(y + 1) * out_w * 3];
        let l_row = &left_l8[y * w..(y + 1) * w];
        let r_row = &right_l8[y * w..(y + 1) * w];
        for (x, &lv) in l_row.iter().enumerate() {
            if lv != 0 {
                let q = quantize_gray4_bayer(lv, x, y);
                if q != 0 {
                    let px = gray4_to_waveguide_rgb(q);
                    let off = x * 3;
                    dst_row[off] = px[0];
                    dst_row[off + 1] = px[1];
                    dst_row[off + 2] = px[2];
                }
            }
        }
        for (x, &rv) in r_row.iter().enumerate() {
            if rv != 0 {
                let q = quantize_gray4_bayer(rv, x, y);
                if q != 0 {
                    let px = gray4_to_waveguide_rgb(q);
                    let off = (w + x) * 3;
                    dst_row[off] = px[0];
                    dst_row[off + 1] = px[1];
                    dst_row[off + 2] = px[2];
                }
            }
        }
        // Subtle 1px dark emerald center seam ticks at top & bottom borders (non-intrusive)
        if y < 8 || y >= h.saturating_sub(8) {
            let seam = (w - 1) * 3;
            dst_row[seam] = 0;
            dst_row[seam + 1] = 48;
            dst_row[seam + 2] = 32;
        }
    }
    rgb
}

/// Composite Left (emerald/cyan) and Right (lime/amber) eyes into a single overlapped
/// dual-tint RGB buffer (`(w*scale) × (h*scale)`) where coincident pixels glow bright
/// green-white and stereo-shifted depths separate visually into cyan vs amber fringes.
pub fn stereo_dual_tint_rgb_scaled(
    left_l8: &[u8],
    right_l8: &[u8],
    w: usize,
    h: usize,
    scale: usize,
) -> Vec<u8> {
    let s = scale.max(1);
    let out_w = w * s;
    let out_h = h * s;
    let mut rgb = vec![0u8; out_w * out_h * 3];
    for y in 0..h {
        for x in 0..w {
            let lv = left_l8[y * w + x];
            let rv = right_l8[y * w + x];
            if lv == 0 && rv == 0 {
                continue;
            }
            let lq = (((u16::from(lv) * 15 + 127) / 255) as f32 / 15.0).powf(0.82);
            let rq = (((u16::from(rv) * 15 + 127) / 255) as f32 / 15.0).powf(0.82);
            let r = (rq * 220.0).round().clamp(0.0, 255.0) as u8;
            let g = ((lq.max(rq) * 0.85 + lq.min(rq) * 0.15) * 255.0)
                .round()
                .clamp(0.0, 255.0) as u8;
            let b = (lq * 230.0).round().clamp(0.0, 255.0) as u8;
            for sy in 0..s {
                let dst_y = y * s + sy;
                for sx in 0..s {
                    let off = (dst_y * out_w + x * s + sx) * 3;
                    rgb[off] = r;
                    rgb[off + 1] = g;
                    rgb[off + 2] = b;
                }
            }
        }
    }
    rgb
}

/// Encode a 24-bit RGB image (`rgb.len() == w * h * 3`) into a valid PNG byte vector
/// using uncompressed DEFLATE stored blocks (zero external dependencies).
pub fn encode_rgb_png(w: u32, h: u32, rgb: &[u8]) -> Vec<u8> {
    let row_bytes = (w as usize) * 3;
    assert_eq!(rgb.len(), row_bytes * (h as usize), "RGB buffer size mismatch");

    // Raw PNG scanlines: 1 filter byte (`0x00` = None) + RGB pixels per row.
    let raw_len = (h as usize) * (1 + row_bytes);
    let mut raw = Vec::with_capacity(raw_len);
    for y in 0..(h as usize) {
        raw.push(0u8);
        raw.extend_from_slice(&rgb[y * row_bytes..(y + 1) * row_bytes]);
    }

    // Wrap `raw` in a zlib stream (`CMF=0x78, FLG=0x01`) with stored DEFLATE blocks.
    const MAX_BLOCK: usize = 65_535;
    let block_count = raw.len().div_ceil(MAX_BLOCK).max(1);
    let mut zlib = Vec::with_capacity(2 + raw.len() + block_count * 5 + 4);
    zlib.push(0x78);
    zlib.push(0x01);

    let mut offset = 0usize;
    loop {
        let rem = raw.len() - offset;
        let len = rem.min(MAX_BLOCK);
        let is_final = offset + len >= raw.len();
        zlib.push(if is_final { 0x01 } else { 0x00 });
        let len_u16 = len as u16;
        zlib.extend_from_slice(&len_u16.to_le_bytes());
        zlib.extend_from_slice(&(!len_u16).to_le_bytes());
        zlib.extend_from_slice(&raw[offset..offset + len]);
        offset += len;
        if is_final {
            break;
        }
    }
    zlib.extend_from_slice(&adler32(&raw).to_be_bytes());

    let mut out = Vec::with_capacity(8 + 25 + 12 + zlib.len() + 12);
    out.extend_from_slice(&[137, 80, 78, 71, 13, 10, 26, 10]);

    let mut ihdr = [0u8; 13];
    ihdr[0..4].copy_from_slice(&w.to_be_bytes());
    ihdr[4..8].copy_from_slice(&h.to_be_bytes());
    ihdr[8] = 8; // bit depth
    ihdr[9] = 2; // color type: Truecolor RGB
    ihdr[10] = 0; // compression: deflate
    ihdr[11] = 0; // filter: adaptive
    ihdr[12] = 0; // interlace: none
    write_chunk(&mut out, b"IHDR", &ihdr);
    write_chunk(&mut out, b"IDAT", &zlib);
    write_chunk(&mut out, b"IEND", &[]);
    out
}

/// Encode and write a 24-bit RGB PNG file to `path` (creating parent directories if needed).
pub fn write_rgb_png(path: &Path, w: u32, h: u32, rgb: &[u8]) -> io::Result<()> {
    if let Some(parent) = path.parent()
        && !parent.as_os_str().is_empty()
    {
        fs::create_dir_all(parent)?;
    }
    let bytes = encode_rgb_png(w, h, rgb);
    fs::write(path, bytes)
}

/// Write an `L8` waveguide frame (`w × h`) as a Gray4-quantized green phosphor PNG scaled by `scale`.
pub fn write_waveguide_png(
    path: &Path,
    l8: &[u8],
    w: usize,
    h: usize,
    scale: usize,
) -> io::Result<()> {
    let s = scale.max(1);
    let rgb = l8_to_waveguide_rgb_scaled(l8, w, h, s);
    write_rgb_png(path, (w * s) as u32, (h * s) as u32, &rgb)
}

fn write_chunk(out: &mut Vec<u8>, chunk_type: &[u8; 4], data: &[u8]) {
    out.extend_from_slice(&(data.len() as u32).to_be_bytes());
    out.extend_from_slice(chunk_type);
    out.extend_from_slice(data);
    let mut crc = 0xFFFF_FFFFu32;
    crc = crc32_update(crc, chunk_type);
    crc = crc32_update(crc, data);
    out.extend_from_slice(&(!crc).to_be_bytes());
}

fn crc32_update(mut crc: u32, bytes: &[u8]) -> u32 {
    for &b in bytes {
        crc ^= u32::from(b);
        for _ in 0..8 {
            let mask = (crc & 1).wrapping_neg();
            crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
        }
    }
    crc
}

fn adler32(bytes: &[u8]) -> u32 {
    const MOD: u32 = 65_521;
    let mut s1: u32 = 1;
    let mut s2: u32 = 0;
    for chunk in bytes.chunks(5552) {
        for &b in chunk {
            s1 += u32::from(b);
            s2 += s1;
        }
        s1 %= MOD;
        s2 %= MOD;
    }
    (s2 << 16) | s1
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_header_and_chunks_valid() {
        let rgb = vec![0u8, 255, 100, 0, 0, 0, 10, 180, 50, 72, 255, 116];
        let png = encode_rgb_png(2, 2, &rgb);
        assert_eq!(&png[..8], &[137, 80, 78, 71, 13, 10, 26, 10]);
        assert_eq!(&png[12..16], b"IHDR");
        assert_eq!(u32::from_be_bytes(png[16..20].try_into().unwrap()), 2);
        assert_eq!(u32::from_be_bytes(png[20..24].try_into().unwrap()), 2);
        assert_eq!(&png[png.len() - 8..png.len() - 4], b"IEND");
        // Standard IEND CRC32 = 0xAE426082
        assert_eq!(&png[png.len() - 4..], &[0xAE, 0x42, 0x60, 0x82]);
    }

    #[test]
    fn palette_monotonic_and_black_at_zero() {
        assert_eq!(luma_to_waveguide_rgb(0), [0, 0, 0]);
        let mut prev_g = 0u8;
        for step in 1..=15u8 {
            let [r, g, b] = luma_to_waveguide_rgb(step * 17);
            assert!(g > prev_g, "green channel must increase at step {step}");
            assert!(g > b && b >= r, "must remain monochrome green dominant");
            prev_g = g;
        }
        assert_eq!(luma_to_waveguide_rgb(255)[1], 255);
    }
}
