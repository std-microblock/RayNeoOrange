//! High-speed `L8` (8-bit GPU render target) -> `Gray4Canvas` (4-bit packed `IV654DSF`)
//! scanline packer with register-only 4-pixel SWAR 16-level quantization (256/256 bit-exact,
//! zero LUT reads, zero halftone dots), 32-pixel zero-skip fast path, and parallax margin clearing.

use core::sync::atomic::{AtomicU8, Ordering};

use crate::GPU_VIEWPORT_H;

/// Cortex-M55 Media and VFP Feature Register 1 (`SCB_MVFR1`).
///
/// Bits `[11:8]` (`MVE` field): `0` = no MVE, `1` = MVE-I (integer), `2` = MVE-I + MVE-F.
#[cfg(target_arch = "arm")]
const SCB_MVFR1: usize = 0xE000_EF44;

/// Cached Helium MVE availability (`0` = unknown, `1` = unavailable, `2` = available).
static MVE_PROBE_STATE: AtomicU8 = AtomicU8::new(0);

/// Read raw `SCB_MVFR1` (`0xE000_EF44`) on ARM targets (`0` on host).
#[inline]
pub fn mvfr1_raw() -> u32 {
    #[cfg(target_arch = "arm")]
    {
        unsafe { core::ptr::read_volatile(SCB_MVFR1 as *const u32) }
    }
    #[cfg(not(target_arch = "arm"))]
    {
        0
    }
}

/// Returns `true` when running on an Armv8.1-M Cortex-M55 with Helium MVE-I (`MVFR1[11:8] >= 1`).
///
/// Safely returns `false` on Renode (`MVFR1 == 0`) and host tests so MVE instructions are never
/// executed on CPUs without Helium support.
#[inline]
pub fn has_helium_mve() -> bool {
    let cached = MVE_PROBE_STATE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached == 2;
    }
    let mve_field = (mvfr1_raw() >> 8) & 0xF;
    let supported = mve_field >= 1;
    MVE_PROBE_STATE.store(if supported { 2 } else { 1 }, Ordering::Relaxed);
    supported
}

/// Quantization / dithering strategy when converting 8-bit `L8` pixels to 4-bit `Gray4`.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum DitherMode {
    /// Direct top-nibble truncation (`luma >> 4`).
    None,
    /// Pure per-pixel 16-level nearest-neighbor quantization (`round(luma * 15 / 255)`).
    ///
    /// Uses `IV654DSF`'s native 16 physical luminance levels (`0..=15`) with **zero halftone
    /// dots** while strictly preserving pure black (`0 -> 0`) and peak brightness (`255 -> 15`).
    #[default]
    Round,
    /// Ordered 2×2 Bayer dithering (`[0, 8]` even rows, `[12, 4]` odd rows) clamped to `255`
    /// before `>> 4`. Useful for long low-contrast gradients when spatial dots are acceptable.
    Bayer2x2,
}

/// Bit-exact 4-pixel-parallel SWAR `L8 -> Gray4` rounding (`round(v * 15 / 255)`).
///
/// For every `v in 0..=255`, `((v - (v >> 4) + 7 + (v >> 7)) >> 4)` is algebraically identical
/// to `(v * 15 + 127) / 255` with zero inter-lane borrow or overflow:
/// - `v - (v >> 4)` lies in `0..=240`
/// - `+ 7 + (v >> 7)` lies in `7..=248 <= 255`
///
/// Packs 4 input bytes `[p0, p1, p2, p3]` (little-endian `u32`) into 2 Gray4 bytes
/// `[(q0 << 4) | q1, (q2 << 4) | q3]` with zero LUT memory accesses.
#[inline(always)]
fn swar_pack4_round(w: u32) -> u16 {
    let q = (w - ((w >> 4) & 0x0F0F_0F0F)) + 0x0707_0707 + ((w >> 7) & 0x0101_0101);
    let p = (q & 0x00F0_00F0) | ((q >> 12) & 0x000F_000F);
    ((p & 0xFF) | ((p >> 8) & 0xFF00)) as u16
}

/// Scalar bit-exact `round(v * 15 / 255)` for odd tail pixel pairs.
#[inline(always)]
const fn round_l8_to_gray4(v: u8) -> u8 {
    let x = v as u32;
    ((x - (x >> 4) + 7 + (x >> 7)) >> 4) as u8
}

/// Zero-spill ARM Thumb-2 burst zero-skipper for 16-pixel (`16 B L8 -> 8 B Gray4`) spans.
///
/// Requires 4-byte aligned `sp` and `dp`, and `chunks > 0`. Advances across consecutive all-zero
/// 16-pixel chunks using 64-bit `ldrd` + `strd` bursts (arbitrary register order, zero assembler
/// ordering warnings), stopping at the first non-zero 16-pixel chunk (with `sp` rewound to its
/// start) or when `chunks == 0`.
#[cfg(target_arch = "arm")]
#[inline(always)]
unsafe fn skip_zero_chunks_16_arm(
    mut sp: *const u8,
    mut dp: *mut u8,
    mut chunks: usize,
) -> (*const u8, *mut u8, usize) {
    let zero: u32 = 0;
    unsafe {
        core::arch::asm!(
            "2:",
            "ldrd {w0}, {w1}, [{sp}], #8",
            "ldrd {w2}, {w3}, [{sp}], #8",
            "orr {w0}, {w0}, {w1}",
            "orr {w2}, {w2}, {w3}",
            "orrs {w0}, {w0}, {w2}",
            "bne 3f",
            "strd {z}, {z}, [{dp}], #8",
            "subs {cnt}, #1",
            "bne 2b",
            "b 4f",
            "3:",
            "subs {sp}, #16",
            "4:",
            sp = inout(reg) sp,
            dp = inout(reg) dp,
            cnt = inout(reg) chunks,
            z = in(reg) zero,
            w0 = out(reg) _,
            w1 = out(reg) _,
            w2 = out(reg) _,
            w3 = out(reg) _,
            options(nostack),
        );
    }
    (sp, dp, chunks)
}

/// Inline margin zeroer avoiding per-row `memset` function-call overhead on 16-byte parallax bands.
#[inline(always)]
unsafe fn zero_margin_fast(mut ptr: *mut u8, mut len: usize) {
    unsafe {
        if len == 16 {
            ptr.cast::<u32>().write_unaligned(0);
            ptr.add(4).cast::<u32>().write_unaligned(0);
            ptr.add(8).cast::<u32>().write_unaligned(0);
            ptr.add(12).cast::<u32>().write_unaligned(0);
            return;
        }
        while len >= 4 {
            ptr.cast::<u32>().write_unaligned(0);
            ptr = ptr.add(4);
            len -= 4;
        }
        while len > 0 {
            *ptr = 0;
            ptr = ptr.add(1);
            len -= 1;
        }
    }
}

/// Pack an 8-bit `L8` framebuffer (`l8_stride >= width`) into a 4-bit strided `Gray4Canvas`
/// buffer (`2` pixels/byte: high nibble = even `x`, low nibble = odd `x`).
///
/// Clears both left (`0..margin_left_bytes`) and right (`margin_left_bytes + width/2 .. gray4_stride`)
/// horizontal margins to `0` on every row so hardware binocular parallax / IMU X-shifts never
/// expose stale border artifacts.
///
/// Optimized for AR waveguide HUDs (mostly transparent black `0x00`): checks 32 source pixels
/// (`8 × u32`) at a time and skips all-zero spans with 4 zero stores; lit spans use register-only
/// 4-pixel-parallel SWAR arithmetic with zero LUT lookups.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.pack"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn pack_l8_to_gray4(
    l8_buf: &[u8],
    l8_stride: usize,
    gray4_buf: &mut [u8],
    gray4_stride: usize,
    margin_left_bytes: usize,
    width: usize,
    height: usize,
    dither: DitherMode,
) {
    let packed_cols = width / 2;
    let right_start = margin_left_bytes + packed_cols;
    debug_assert!(width <= l8_stride);
    debug_assert!(right_start <= gray4_stride);
    debug_assert!(l8_buf.len() >= height.saturating_mul(l8_stride));
    debug_assert!(gray4_buf.len() >= height.saturating_mul(gray4_stride));

    for y in 0..height {
        let src_row = &l8_buf[y * l8_stride..y * l8_stride + packed_cols * 2];
        let dst_row = &mut gray4_buf[y * gray4_stride..(y + 1) * gray4_stride];

        // Zero left and right parallax margins inline (avoids 880 `memset` calls/frame).
        if margin_left_bytes > 0 {
            unsafe { zero_margin_fast(dst_row.as_mut_ptr(), margin_left_bytes) };
        }
        if right_start < gray4_stride {
            unsafe {
                zero_margin_fast(
                    dst_row.as_mut_ptr().add(right_start),
                    gray4_stride - right_start,
                )
            };
        }

        let dst_active = &mut dst_row[margin_left_bytes..right_start];

        match dither {
            DitherMode::None => {
                let mut src_chunks = src_row.chunks_exact(8);
                let mut dst_chunks = dst_active.chunks_exact_mut(4);
                for (s, d) in (&mut src_chunks).zip(&mut dst_chunks) {
                    let w0 = u32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
                    let w1 = u32::from_ne_bytes([s[4], s[5], s[6], s[7]]);
                    if (w0 | w1) == 0 {
                        d.copy_from_slice(&[0u8; 4]);
                    } else {
                        d.copy_from_slice(&[
                            (s[0] & 0xF0) | (s[1] >> 4),
                            (s[2] & 0xF0) | (s[3] >> 4),
                            (s[4] & 0xF0) | (s[5] >> 4),
                            (s[6] & 0xF0) | (s[7] >> 4),
                        ]);
                    }
                }
                for (s, d) in src_chunks
                    .remainder()
                    .chunks_exact(2)
                    .zip(dst_chunks.into_remainder().iter_mut())
                {
                    *d = (s[0] & 0xF0) | (s[1] >> 4);
                }
            }
            DitherMode::Round => {
                // Fast 32-pixel (4× u64 `ldrd`) zero-skip + register-only SWAR 4-pixel packing,
                // aligning `dp` to 4 bytes on odd rows (`STRIDE = 302` is 2-byte aligned on odd rows!).
                let mut sp = src_row.as_ptr();
                let mut dp = dst_active.as_mut_ptr();
                let mut rem = packed_cols;

                // SAFETY: `rem` counts remaining packed output bytes (`<= dst_active.len()`);
                // every output byte consumes exactly 2 source bytes (`<= src_row.len()`).
                unsafe {
                    if rem >= 2 && ((dp as usize) & 3) == 2 {
                        let w = sp.cast::<u32>().read_unaligned();
                        let out16 = if w == 0 { 0u16 } else { swar_pack4_round(w) };
                        dp.cast::<u16>().write_unaligned(out16);
                        sp = sp.add(4);
                        dp = dp.add(2);
                        rem -= 2;
                    }

                    let dp_aligned4 = ((dp as usize) & 3) == 0;

                    #[cfg(target_arch = "arm")]
                    if dp_aligned4 && ((sp as usize) & 3) == 0 {
                        let mut chunks16 = rem >> 3; // each 16-pixel chunk outputs 8 bytes
                        while chunks16 > 0 {
                            let (nsp, ndp, left) = skip_zero_chunks_16_arm(sp, dp, chunks16);
                            sp = nsp;
                            dp = ndp;
                            chunks16 = left;
                            if chunks16 == 0 {
                                break;
                            }
                            // Pack the non-zero 16-pixel chunk in registers with bit-exact SWAR.
                            let w0 = sp.cast::<u32>().read();
                            let w1 = sp.add(4).cast::<u32>().read();
                            let w2 = sp.add(8).cast::<u32>().read();
                            let w3 = sp.add(12).cast::<u32>().read();
                            let d0 = if (w0 | w1) == 0 {
                                0u32
                            } else {
                                (swar_pack4_round(w0) as u32)
                                    | ((swar_pack4_round(w1) as u32) << 16)
                            };
                            let d1 = if (w2 | w3) == 0 {
                                0u32
                            } else {
                                (swar_pack4_round(w2) as u32)
                                    | ((swar_pack4_round(w3) as u32) << 16)
                            };
                            dp.cast::<u32>().write(d0);
                            dp.add(4).cast::<u32>().write(d1);
                            sp = sp.add(16);
                            dp = dp.add(8);
                            chunks16 -= 1;
                        }
                        rem &= 7;
                    }

                    while rem >= 16 {
                        let q0 = sp.cast::<u64>().read_unaligned();
                        let q1 = sp.add(8).cast::<u64>().read_unaligned();
                        let q2 = sp.add(16).cast::<u64>().read_unaligned();
                        let q3 = sp.add(24).cast::<u64>().read_unaligned();
                        if (q0 | q1 | q2 | q3) == 0 {
                            if dp_aligned4 {
                                dp.cast::<u32>().write(0);
                                dp.add(4).cast::<u32>().write(0);
                                dp.add(8).cast::<u32>().write(0);
                                dp.add(12).cast::<u32>().write(0);
                            } else {
                                dp.cast::<u32>().write_unaligned(0);
                                dp.add(4).cast::<u32>().write_unaligned(0);
                                dp.add(8).cast::<u32>().write_unaligned(0);
                                dp.add(12).cast::<u32>().write_unaligned(0);
                            }
                        } else {
                            let d0 = if q0 == 0 {
                                0u32
                            } else {
                                (swar_pack4_round(q0 as u32) as u32)
                                    | ((swar_pack4_round((q0 >> 32) as u32) as u32) << 16)
                            };
                            let d1 = if q1 == 0 {
                                0u32
                            } else {
                                (swar_pack4_round(q1 as u32) as u32)
                                    | ((swar_pack4_round((q1 >> 32) as u32) as u32) << 16)
                            };
                            let d2 = if q2 == 0 {
                                0u32
                            } else {
                                (swar_pack4_round(q2 as u32) as u32)
                                    | ((swar_pack4_round((q2 >> 32) as u32) as u32) << 16)
                            };
                            let d3 = if q3 == 0 {
                                0u32
                            } else {
                                (swar_pack4_round(q3 as u32) as u32)
                                    | ((swar_pack4_round((q3 >> 32) as u32) as u32) << 16)
                            };
                            if dp_aligned4 {
                                dp.cast::<u32>().write(d0);
                                dp.add(4).cast::<u32>().write(d1);
                                dp.add(8).cast::<u32>().write(d2);
                                dp.add(12).cast::<u32>().write(d3);
                            } else {
                                dp.cast::<u32>().write_unaligned(d0);
                                dp.add(4).cast::<u32>().write_unaligned(d1);
                                dp.add(8).cast::<u32>().write_unaligned(d2);
                                dp.add(12).cast::<u32>().write_unaligned(d3);
                            }
                        }
                        sp = sp.add(32);
                        dp = dp.add(16);
                        rem -= 16;
                    }
                    while rem >= 4 {
                        let q0 = sp.cast::<u64>().read_unaligned();
                        let d0 = if q0 == 0 {
                            0u32
                        } else {
                            (swar_pack4_round(q0 as u32) as u32)
                                | ((swar_pack4_round((q0 >> 32) as u32) as u32) << 16)
                        };
                        if dp_aligned4 {
                            dp.cast::<u32>().write(d0);
                        } else {
                            dp.cast::<u32>().write_unaligned(d0);
                        }
                        sp = sp.add(8);
                        dp = dp.add(4);
                        rem -= 4;
                    }
                    while rem > 0 {
                        let s0 = *sp;
                        let s1 = *sp.add(1);
                        *dp = (round_l8_to_gray4(s0) << 4) | round_l8_to_gray4(s1);
                        sp = sp.add(2);
                        dp = dp.add(1);
                        rem -= 1;
                    }
                }
            }
            DitherMode::Bayer2x2 => {
                // Even row: [0, 8], Odd row: [12, 4] (max offset 12 < 16 -> 0 always maps to 0)
                let (b_even, b_odd): (u8, u8) = if (y & 1) == 0 { (0, 8) } else { (12, 4) };
                let mut src_chunks = src_row.chunks_exact(8);
                let mut dst_chunks = dst_active.chunks_exact_mut(4);
                for (s, d) in (&mut src_chunks).zip(&mut dst_chunks) {
                    let w0 = u32::from_ne_bytes([s[0], s[1], s[2], s[3]]);
                    let w1 = u32::from_ne_bytes([s[4], s[5], s[6], s[7]]);
                    if (w0 | w1) == 0 {
                        d.copy_from_slice(&[0u8; 4]);
                    } else {
                        d.copy_from_slice(&[
                            (s[0].saturating_add(b_even) & 0xF0) | (s[1].saturating_add(b_odd) >> 4),
                            (s[2].saturating_add(b_even) & 0xF0) | (s[3].saturating_add(b_odd) >> 4),
                            (s[4].saturating_add(b_even) & 0xF0) | (s[5].saturating_add(b_odd) >> 4),
                            (s[6].saturating_add(b_even) & 0xF0) | (s[7].saturating_add(b_odd) >> 4),
                        ]);
                    }
                }
                for (s, d) in src_chunks
                    .remainder()
                    .chunks_exact(2)
                    .zip(dst_chunks.into_remainder().iter_mut())
                {
                    *d = (s[0].saturating_add(b_even) & 0xF0) | (s[1].saturating_add(b_odd) >> 4);
                }
            }
        }
    }
}

/// Aligned 4-word burst load (`2 × ldrd`) of 16 `L8` pixels on ARM Cortex-M55.
///
/// Uses `ldrd` (arbitrary register order, 2-word 64-bit burst) instead of `ldmia` to avoid
/// ARM register-list ascending-order constraints while keeping single-burst DTCM throughput.
#[cfg(target_arch = "arm")]
#[inline(always)]
unsafe fn load4_u32_aligned(sp: *const u8) -> (u32, u32, u32, u32) {
    let (w0, w1, w2, w3): (u32, u32, u32, u32);
    unsafe {
        core::arch::asm!(
            "ldrd {w0}, {w1}, [{sp}, #0]",
            "ldrd {w2}, {w3}, [{sp}, #8]",
            sp = in(reg) sp,
            w0 = out(reg) w0,
            w1 = out(reg) w1,
            w2 = out(reg) w2,
            w3 = out(reg) w3,
            options(nostack, readonly, preserves_flags),
        );
    }
    (w0, w1, w2, w3)
}

/// Aligned 2-word store (`strd`) of 8 packed `Gray4` bytes on ARM Cortex-M55.
#[cfg(target_arch = "arm")]
#[inline(always)]
unsafe fn store2_u32_aligned(dp: *mut u8, d0: u32, d1: u32) {
    unsafe {
        core::arch::asm!(
            "strd {d0}, {d1}, [{dp}]",
            dp = in(reg) dp,
            d0 = in(reg) d0,
            d1 = in(reg) d1,
            options(nostack, preserves_flags),
        );
    }
}

/// Host/non-ARM aligned 4-word load helper.
#[cfg(not(target_arch = "arm"))]
#[inline(always)]
unsafe fn load4_u32_aligned(sp: *const u8) -> (u32, u32, u32, u32) {
    unsafe {
        (
            sp.cast::<u32>().read(),
            sp.add(4).cast::<u32>().read(),
            sp.add(8).cast::<u32>().read(),
            sp.add(12).cast::<u32>().read(),
        )
    }
}

/// Host/non-ARM aligned 2-word store helper.
#[cfg(not(target_arch = "arm"))]
#[inline(always)]
unsafe fn store2_u32_aligned(dp: *mut u8, d0: u32, d1: u32) {
    unsafe {
        dp.cast::<u32>().write(d0);
        dp.add(4).cast::<u32>().write(d1);
    }
}

/// Pack 16 aligned `L8` pixels (`16 B`, 4-byte aligned) into 8 aligned `Gray4` bytes (`8 B`,
/// 4-byte aligned) in a single register burst (`ldmia` + register SWAR + `strd`, zero reloads).
#[inline(always)]
unsafe fn pack16_round_aligned(sp: *const u8, dp: *mut u8) {
    unsafe {
        let (w0, w1, w2, w3) = load4_u32_aligned(sp);
        if (w0 | w1 | w2 | w3) == 0 {
            store2_u32_aligned(dp, 0, 0);
            return;
        }
        let d0 = if (w0 | w1) == 0 {
            0u32
        } else {
            (swar_pack4_round(w0) as u32) | ((swar_pack4_round(w1) as u32) << 16)
        };
        let d1 = if (w2 | w3) == 0 {
            0u32
        } else {
            (swar_pack4_round(w2) as u32) | ((swar_pack4_round(w3) as u32) << 16)
        };
        store2_u32_aligned(dp, d0, d1);
    }
}

/// Pack 16 `L8` pixels (`4 × u32`) into 8 `Gray4` bytes (`2 × u32`) with unaligned access safety.
#[inline(always)]
unsafe fn pack16_round_unaligned(sp: *const u8, dp: *mut u8) {
    unsafe {
        let w0 = sp.cast::<u32>().read_unaligned();
        let w1 = sp.add(4).cast::<u32>().read_unaligned();
        let w2 = sp.add(8).cast::<u32>().read_unaligned();
        let w3 = sp.add(12).cast::<u32>().read_unaligned();
        let (d0, d1) = if (w0 | w1 | w2 | w3) == 0 {
            (0u32, 0u32)
        } else {
            let lo = if (w0 | w1) == 0 {
                0u32
            } else {
                (swar_pack4_round(w0) as u32) | ((swar_pack4_round(w1) as u32) << 16)
            };
            let hi = if (w2 | w3) == 0 {
                0u32
            } else {
                (swar_pack4_round(w2) as u32) | ((swar_pack4_round(w3) as u32) << 16)
            };
            (lo, hi)
        };
        dp.cast::<u32>().write_unaligned(d0);
        dp.add(4).cast::<u32>().write_unaligned(d1);
    }
}

/// Pack the trailing 12 pixels (`x = 528..540`, `6` Gray4 bytes) of a 540-pixel scanline.
#[inline(always)]
unsafe fn pack12_round_tail(sp: *const u8, dp: *mut u8) {
    unsafe {
        let w0 = sp.cast::<u32>().read_unaligned();
        let w1 = sp.add(4).cast::<u32>().read_unaligned();
        let d0 = if (w0 | w1) == 0 {
            0u32
        } else {
            (swar_pack4_round(w0) as u32) | ((swar_pack4_round(w1) as u32) << 16)
        };
        dp.cast::<u32>().write_unaligned(d0);
        let w2 = sp.add(8).cast::<u32>().read_unaligned();
        let d16 = if w2 == 0 { 0u16 } else { swar_pack4_round(w2) };
        dp.add(4).cast::<u16>().write_unaligned(d16);
    }
}

/// Armv8.1-M Cortex-M55 Helium MVE 128-bit SIMD tiled scanline packer (`32` pixels per iteration).
///
/// Processes every active 32-pixel block in `0..512` (`act32` has bits set at even bit positions
/// `0, 2, 4, ..., 30`):
/// - When `cur32` bit is `0` (became black): clears `16` output bytes via a single `vstrb.8` with
///   zero `L8` reads.
/// - When `cur32` bit is `1`: deinterleaves `32` `L8` pixels via `vld20.8` + `vld21.8`, computes
///   256/256 bit-exact `round(v * 15 / 255)` in parallel across all 16 even and 16 odd pixels,
///   packs nibbles with `vorr`, and writes `16` `Gray4` bytes in a single `vstrb.8`!
///
/// SAFETY: Caller MUST verify `has_helium_mve() == true` (`MVFR1[11:8] >= 1`), `act32 != 0`,
/// `src_row` has at least `512` readable bytes, and `dst_row` has at least `256` writable bytes.
#[cfg(target_arch = "arm")]
#[unsafe(link_section = ".itcm.pack")]
#[inline(never)]
unsafe fn pack_row_mve_arm(src_row: *const u8, dst_row: *mut u8, act32: u32, cur32: u32) {
    unsafe {
        core::arch::asm!(
            ".cpu cortex-m55",
            "vpush {{d8-d11}}",
            "mov.w r12, #7",
            "vdup.8 q4, r12",
            "mov.w r12, #0xf0",
            "vdup.8 q5, r12",
            "1:",
            "rbit r8, r2",
            "clz r8, r8",
            "sub.w r12, r2, #1",
            "and.w r2, r2, r12",
            "add.w r5, r1, r8, lsl #3",
            "lsr.w r12, r3, r8",
            "tst.w r12, #1",
            "beq 2f",
            "add.w r4, r0, r8, lsl #4",
            "vld20.8 {{q0, q1}}, [r4]",
            "vld21.8 {{q0, q1}}, [r4]",
            "vshr.u8 q2, q0, #4",
            "vshr.u8 q3, q0, #7",
            "vsub.i8 q0, q0, q2",
            "vadd.i8 q0, q0, q3",
            "vadd.i8 q0, q0, q4",
            "vand q0, q0, q5",
            "vshr.u8 q2, q1, #4",
            "vshr.u8 q3, q1, #7",
            "vsub.i8 q1, q1, q2",
            "vadd.i8 q1, q1, q3",
            "vadd.i8 q1, q1, q4",
            "vshr.u8 q1, q1, #4",
            "vorr q0, q0, q1",
            "vstrb.8 q0, [r5]",
            "cmp r2, #0",
            "bne 1b",
            "b 3f",
            "2:",
            "veor q0, q0, q0",
            "vstrb.8 q0, [r5]",
            "cmp r2, #0",
            "bne 1b",
            "3:",
            "vpop {{d8-d11}}",
            ".arch armv8-m.main",
            ".fpu fpv5-d16",
            in("r0") src_row,
            in("r1") dst_row,
            inout("r2") act32 => _,
            in("r3") cur32,
            out("r4") _,
            out("r5") _,
            out("r8") _,
            out("r12") _,
            out("d0") _,
            out("d1") _,
            out("d2") _,
            out("d3") _,
            out("d4") _,
            out("d5") _,
            out("d6") _,
            out("d7") _,
        );
    }
}

/// Zero-copy-skipping, 16-pixel tile-masked `L8 -> Gray4` packer residing in zero-wait-state ITCM.
///
/// Only touches 16-pixel horizontal tiles (`34` tiles/row for `540` px: 32 full `16`-px tiles in
/// `bits[0..31]` covering `0..512`, plus `bit 32` for `512..528` and `bit 33` for `528..540`)
/// that are marked dirty in either `cur_tiles` (current frame) or `prev_tiles` (previous frame):
/// - `(cur | prev) == 0` -> skips the entire row with zero reads and zero writes.
/// - Tile dirty only in `prev` -> zeroes `8` output bytes via a single `strd` with zero `L8` reads.
/// - Tile dirty in `cur` -> single-pass `ldmia` + register SWAR + `strd` with zero bounds/tail branches.
///
/// Assumes parallax margins (`0..margin_left_bytes` and `right_start..gray4_stride`) remain zero
/// from initial `.bss` zeroing; falls back to full [`pack_l8_to_gray4`] for non-`Round` modes.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.pack"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
pub fn pack_l8_to_gray4_tiled(
    l8_buf: &[u8],
    l8_stride: usize,
    gray4_buf: &mut [u8],
    gray4_stride: usize,
    margin_left_bytes: usize,
    width: usize,
    height: usize,
    dither: DitherMode,
    cur_tiles: &[u64; GPU_VIEWPORT_H],
    prev_tiles: &mut [u64; GPU_VIEWPORT_H],
) {
    if dither != DitherMode::Round || height > GPU_VIEWPORT_H || width != 540 {
        pack_l8_to_gray4(
            l8_buf,
            l8_stride,
            gray4_buf,
            gray4_stride,
            margin_left_bytes,
            width,
            height,
            dither,
        );
        prev_tiles.fill(crate::cmdbuf::ALL_TILES_MASK);
        return;
    }

    let packed_cols = width / 2;
    debug_assert!(width <= l8_stride);
    debug_assert!(margin_left_bytes + packed_cols <= gray4_stride);
    debug_assert!(l8_buf.len() >= height.saturating_mul(l8_stride));
    debug_assert!(gray4_buf.len() >= height.saturating_mul(gray4_stride));

    let l8_base = l8_buf.as_ptr();
    let g4_base = gray4_buf.as_mut_ptr();

    // Production layout (`GPU_L8_STRIDE = 576`, `STRIDE = 304`, `MARGIN_LEFT_BYTES = 16`,
    // `l8_fb` 64B-aligned, `Gray4Canvas` 16B-aligned) satisfies 4-byte alignment on EVERY row!
    let fully_aligned = ((l8_base as usize) & 3) == 0
        && (l8_stride & 3) == 0
        && (((g4_base as usize) + margin_left_bytes) & 3) == 0
        && (gray4_stride & 3) == 0;

    // SAFETY: Caller / debug_assert guarantees bounds across `height` rows and `packed_cols == 270` bytes.
    unsafe {
        #[cfg(target_arch = "arm")]
        if fully_aligned && has_helium_mve() {
            for y in 0..height {
                let cur = *cur_tiles.get_unchecked(y);
                let prev = *prev_tiles.get_unchecked(y);
                *prev_tiles.get_unchecked_mut(y) = cur;
                let active = cur | prev;
                if active == 0 {
                    continue;
                }

                let src_row = l8_base.add(y * l8_stride);
                let dst_row = g4_base.add(y * gray4_stride + margin_left_bytes);

                let active_lo = active as u32;
                if active_lo != 0 {
                    let cur_lo = cur as u32;
                    let act32 = (active_lo | (active_lo >> 1)) & 0x5555_5555;
                    let cur32 = (cur_lo | (cur_lo >> 1)) & 0x5555_5555;
                    pack_row_mve_arm(src_row, dst_row, act32, cur32);
                }

                let active_hi = (active >> 32) as u32;
                if active_hi != 0 {
                    let cur_hi = (cur >> 32) as u32;
                    if (active_hi & 1) != 0 {
                        let dp = dst_row.add(256);
                        if (cur_hi & 1) == 0 {
                            store2_u32_aligned(dp, 0, 0);
                        } else {
                            pack16_round_aligned(src_row.add(512), dp);
                        }
                    }
                    if (active_hi & 2) != 0 {
                        let dp = dst_row.add(264);
                        if (cur_hi & 2) == 0 {
                            dp.cast::<u32>().write(0);
                            dp.add(4).cast::<u16>().write(0);
                        } else {
                            pack12_round_tail(src_row.add(528), dp);
                        }
                    }
                }
            }
            return;
        }

        if fully_aligned {
            for y in 0..height {
                let cur = *cur_tiles.get_unchecked(y);
                let prev = *prev_tiles.get_unchecked(y);
                *prev_tiles.get_unchecked_mut(y) = cur;
                let active = cur | prev;
                if active == 0 {
                    continue;
                }

                let src_row = l8_base.add(y * l8_stride);
                let dst_row = g4_base.add(y * gray4_stride + margin_left_bytes);

                // Tiles 0..31 (x = 0..512): guaranteed 16 px -> 8 B, 4B+ aligned, zero tail branches!
                let cur_lo = cur as u32;
                let mut active_lo = active as u32;
                while active_lo != 0 {
                    let tile = active_lo.trailing_zeros() as usize;
                    active_lo &= active_lo - 1;
                    let dp = dst_row.add(tile << 3);
                    if (cur_lo & (1u32 << tile)) == 0 {
                        store2_u32_aligned(dp, 0, 0);
                    } else {
                        pack16_round_aligned(src_row.add(tile << 4), dp);
                    }
                }

                // Right-edge tiles 32 (`x = 512..528`, 8 B) and 33 (`x = 528..540`, 6 B).
                let active_hi = (active >> 32) as u32;
                if active_hi != 0 {
                    let cur_hi = (cur >> 32) as u32;
                    if (active_hi & 1) != 0 {
                        let dp = dst_row.add(256);
                        if (cur_hi & 1) == 0 {
                            store2_u32_aligned(dp, 0, 0);
                        } else {
                            pack16_round_aligned(src_row.add(512), dp);
                        }
                    }
                    if (active_hi & 2) != 0 {
                        let dp = dst_row.add(264);
                        if (cur_hi & 2) == 0 {
                            dp.cast::<u32>().write(0);
                            dp.add(4).cast::<u16>().write(0);
                        } else {
                            pack12_round_tail(src_row.add(528), dp);
                        }
                    }
                }
            }
        } else {
            // Unaligned-stride fallback (e.g. legacy 302-byte stride unit tests).
            for y in 0..height {
                let cur = *cur_tiles.get_unchecked(y);
                let prev = *prev_tiles.get_unchecked(y);
                *prev_tiles.get_unchecked_mut(y) = cur;
                let active = cur | prev;
                if active == 0 {
                    continue;
                }

                let src_row = l8_base.add(y * l8_stride);
                let dst_row = g4_base.add(y * gray4_stride + margin_left_bytes);

                let cur_lo = cur as u32;
                let mut active_lo = active as u32;
                while active_lo != 0 {
                    let tile = active_lo.trailing_zeros() as usize;
                    active_lo &= active_lo - 1;
                    let dp = dst_row.add(tile << 3);
                    if (cur_lo & (1u32 << tile)) == 0 {
                        dp.cast::<u32>().write_unaligned(0);
                        dp.add(4).cast::<u32>().write_unaligned(0);
                    } else {
                        pack16_round_unaligned(src_row.add(tile << 4), dp);
                    }
                }

                let active_hi = (active >> 32) as u32;
                if active_hi != 0 {
                    let cur_hi = (cur >> 32) as u32;
                    if (active_hi & 1) != 0 {
                        let dp = dst_row.add(256);
                        if (cur_hi & 1) == 0 {
                            dp.cast::<u32>().write_unaligned(0);
                            dp.add(4).cast::<u32>().write_unaligned(0);
                        } else {
                            pack16_round_unaligned(src_row.add(512), dp);
                        }
                    }
                    if (active_hi & 2) != 0 {
                        let dp = dst_row.add(264);
                        if (cur_hi & 2) == 0 {
                            dp.cast::<u32>().write_unaligned(0);
                            dp.add(4).cast::<u16>().write_unaligned(0);
                        } else {
                            pack12_round_tail(src_row.add(528), dp);
                        }
                    }
                }
            }
        }
    }
}
