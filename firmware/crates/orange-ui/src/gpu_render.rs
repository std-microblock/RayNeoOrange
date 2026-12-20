//! Hardware 2.5D Vector GPU HUD renderer for RayNeoOrange OS (`GC265` / `GCNanoUltraV`).
//!
//! Renders all four stereoscopic AR HUD pages directly into the GPU's `540 × 220` `L8`
//! render target using 16×-AA vector paths, hardware 256-step linear gradients, 2.5D
//! projective perspective sampling (`Matrix3::perspective_tilt`), and the `A8` glyph atlas,
//! then packs each eye cleanly into [`StereoFramebuffer`] with optional 2×2 Bayer dithering.

use core::f32::consts::FRAC_PI_2;
use core::fmt::Write;

use heapless::String;
use orange_display::{DistancePreset, MARGIN_LEFT_BYTES, STRIDE, StereoFramebuffer};
use orange_gpu::{
    BlendMode, DitherMode, FillRule, GPU_CMD_WORDS, Gpu25DCanvas, Gpu25DRecorder, GpuError, GpuFont,
    GpuFrameStats, Matrix3,
    PathBuf, Quality, Rect, TextAlign,
};

use crate::widgets::{fmt_signed_1dp, fmt_unsigned_1dp};
use crate::{HudState, PAGE_COUNT, PAGE_HOME, PAGE_IMU, PAGE_STEREO};

// Exact 16-level native IV654DSF luminance palette (`k * 17`, 0..=15 -> 0..=255).
// Aligning flat surfaces to native panel luminance steps eliminates all spatial halftone dots
// while letting GC265's 16× AA and BiLinear subpixel filtering use every intermediate level.
const L_BG: u8 = 0;       // Gray4 0 (optically transparent)
const L_SUBTLE: u8 = 17;  // Gray4 1
const L_FAINT: u8 = 34;   // Gray4 2
const L_BORDER: u8 = 68;  // Gray4 4
const L_DIM: u8 = 119;    // Gray4 7
const L_TEXT: u8 = 187;   // Gray4 11
const L_BRIGHT: u8 = 255; // Gray4 15 (peak luminance)

// Relative stereoscopic depth planes (continuous subpixel f32 per eye; >0 floats closer).
const DEPTH_BG: f32 = 0.0;
const DEPTH_MID: f32 = 2.0;
const DEPTH_FOCAL: f32 = 4.0;

/// Combined stereo performance and workload telemetry from a dual-eye GPU frame.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct GpuStereoStats {
    pub left: GpuFrameStats,
    pub right: GpuFrameStats,
    pub total_gpu_us: u32,
    pub total_pack_us: u32,
    pub total_draws: u16,
}

/// Render a single stereoscopic eye (`eye_sign = +1.0` for Left, `-1.0` for Right) on the
/// hardware `GC265` 2.5D GPU and pack it directly into `dst_gray4`.
///
/// Designed for concurrent ping-pong pipelining with `DisplayController::present_eye_async`
/// on the opposite eye; keeps GPU awake between eyes for minimal frame latency.
pub async fn render_hud_eye_gpu_async(
    gpu: &mut Gpu25DCanvas,
    dst_gray4: &mut [u8],
    state: &HudState,
    eye_sign: f32,
    dither: DitherMode,
) -> Result<GpuFrameStats, GpuError> {
    if eye_sign < 0.0 && gpu.can_replay_right_eye() {
        return gpu
            .replay_right_eye_into_gray4_async(dst_gray4, STRIDE, MARGIN_LEFT_BYTES, dither)
            .await;
    }
    let page = state.active_page % PAGE_COUNT;
    render_eye_async(gpu, state, page, 0.0, 0.0, eye_sign, dst_gray4, dither).await
}

/// Render both Left and Right stereoscopic AR HUD views on the hardware `GC265` 2.5D GPU
/// and pack them into `fb` using `dither`.
///
/// Automatically gates GPU clocks back to light sleep (`gpu.sleep()`) before returning so
/// the GPU draws minimal power while LCDC scans out and during idle waits.
pub async fn render_hud_gpu_async(
    gpu: &mut Gpu25DCanvas,
    fb: &mut StereoFramebuffer,
    state: &HudState,
    dither: DitherMode,
) -> Result<GpuStereoStats, GpuError> {
    let left = match render_hud_eye_gpu_async(gpu, fb.left.as_bytes_mut(), state, 1.0, dither).await
    {
        Ok(stats) => stats,
        Err(e) => {
            gpu.sleep();
            return Err(e);
        }
    };

    let right =
        match render_hud_eye_gpu_async(gpu, fb.right.as_bytes_mut(), state, -1.0, dither).await {
            Ok(stats) => stats,
            Err(e) => {
                gpu.sleep();
                return Err(e);
            }
        };

    gpu.sleep();

    Ok(GpuStereoStats {
        left,
        right,
        total_gpu_us: left.gpu_us.saturating_add(right.gpu_us),
        total_pack_us: left.pack_us.saturating_add(right.pack_us),
        total_draws: left.draw_calls.saturating_add(right.draw_calls),
    })
}

type Recorder<'a> = Gpu25DRecorder<'a, GPU_CMD_WORDS>;

#[allow(clippy::too_many_arguments)]
async fn render_eye_async(
    gpu: &mut Gpu25DCanvas,
    state: &HudState,
    page: u8,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
    dst_gray4: &mut [u8],
    dither: DitherMode,
) -> Result<GpuFrameStats, GpuError> {
    gpu.begin_frame(base_dx, base_dy);
    gpu.record(|rec| {
        rec.clear(L_BG)?;
        draw_status_bar_gpu(rec, state, base_dx, base_dy, eye_sign)?;
        match page {
            PAGE_HOME => draw_page_home_gpu(rec, state, base_dx, base_dy, eye_sign),
            PAGE_IMU => draw_page_imu_gpu(rec, state, base_dx, base_dy, eye_sign),
            PAGE_STEREO => draw_page_stereo_gpu(rec, state, base_dx, base_dy, eye_sign),
            _ => draw_page_diag_gpu(rec, state, base_dx, base_dy, eye_sign),
        }
    })?;
    if gpu.needs_flush(1200) {
        gpu.submit_and_continue_async().await?;
    }
    gpu.record(|rec| draw_nav_bar_gpu(rec, state, base_dx, base_dy, eye_sign))?;
    let eye_idx = if eye_sign >= 0.0 { 0 } else { 1 };
    gpu.finish_eye_into_gray4_async(eye_idx, dst_gray4, STRIDE, MARGIN_LEFT_BYTES, dither)
        .await
}

// ============================================================================
// Zero-`core::fmt` ITCM Stack ASCII Formatter (eliminates XIP flash fmt stalls)
// ============================================================================

struct FastFmt<const N: usize> {
    buf: [u8; N],
    len: usize,
}

impl<const N: usize> FastFmt<N> {
    #[inline(always)]
    const fn new() -> Self {
        Self {
            buf: [0u8; N],
            len: 0,
        }
    }

    #[inline(always)]
    fn as_str(&self) -> &str {
        // SAFETY: Only valid ASCII bytes (`0x20..=0x7E`) are ever written into `self.buf`.
        unsafe { core::str::from_utf8_unchecked(&self.buf[..self.len]) }
    }

    #[inline(always)]
    fn push_byte(&mut self, b: u8) {
        if self.len < N {
            self.buf[self.len] = b;
            self.len += 1;
        }
    }

    #[inline(always)]
    fn push_str(&mut self, s: &str) {
        let bytes = s.as_bytes();
        let copy_len = bytes.len().min(N - self.len);
        self.buf[self.len..self.len + copy_len].copy_from_slice(&bytes[..copy_len]);
        self.len += copy_len;
    }

    #[inline(always)]
    fn push_u32(&mut self, mut v: u32) {
        let mut tmp = [0u8; 10];
        let mut n = 0usize;
        loop {
            tmp[n] = b'0' + (v % 10) as u8;
            n += 1;
            v /= 10;
            if v == 0 {
                break;
            }
        }
        while n > 0 {
            n -= 1;
            self.push_byte(tmp[n]);
        }
    }

    #[inline(always)]
    fn push_2d(&mut self, v: u8) {
        let c = v.min(99);
        self.push_byte(b'0' + c / 10);
        self.push_byte(b'0' + c % 10);
    }

    #[inline(always)]
    fn push_u32_pad4(&mut self, v: u16) {
        let n = v.min(9999);
        self.push_byte(b'0' + (n / 1000) as u8);
        self.push_byte(b'0' + ((n / 100) % 10) as u8);
        self.push_byte(b'0' + ((n / 10) % 10) as u8);
        self.push_byte(b'0' + (n % 10) as u8);
    }

    #[inline(always)]
    fn push_pct_pad3(&mut self, v: u8) {
        let n = v.min(100);
        if n >= 100 {
            self.push_str("100");
        } else if n >= 10 {
            self.push_byte(b' ');
            self.push_byte(b'0' + n / 10);
            self.push_byte(b'0' + n % 10);
        } else {
            self.push_str("  ");
            self.push_byte(b'0' + n);
        }
    }

    #[inline(always)]
    fn push_i32_signed(&mut self, v: i32) {
        if v < 0 {
            self.push_byte(b'-');
            self.push_u32(v.unsigned_abs());
        } else {
            self.push_byte(b'+');
            self.push_u32(v as u32);
        }
    }
}

// ============================================================================
// Synchronous Direct-Recorder GPU Drawing Helpers
// ============================================================================

#[inline]
fn set_depth_layer(
    gpu: &mut Recorder<'_>,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
    depth_px: f32,
) -> f32 {
    let eff_dx = base_dx + eye_sign * depth_px;
    gpu.set_offset(eff_dx, base_dy);
    eff_dx
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn draw_text_safe(
    gpu: &mut Recorder<'_>,
    font: GpuFont,
    text: &str,
    x: f32,
    y: f32,
    luma: u8,
    alpha: u8,
    align: TextAlign,
) -> Result<(), GpuError> {
    gpu.draw_text(font, text, x, y, luma, alpha, align)
}

fn draw_text_transformed_safe(
    gpu: &mut Recorder<'_>,
    font: GpuFont,
    text: &str,
    matrix: &Matrix3,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    let non_space = text.chars().filter(|&c| c != ' ').count();
    if non_space == 0 {
        return Ok(());
    }
    gpu.draw_text_transformed(font, text, matrix, luma, alpha)
}

#[allow(clippy::too_many_arguments)]
fn fill_rounded_rect_safe(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.fill_rounded_rect(x, y, w, h, r, luma, alpha)
}

#[allow(clippy::too_many_arguments)]
fn stroke_rounded_rect_safe(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    stroke_w: f32,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.stroke_rounded_rect(x, y, w, h, r, stroke_w, luma, alpha)
}

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn fill_grad_rounded_rect_safe(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    r: f32,
    p0: (f32, f32),
    p1: (f32, f32),
    luma0: u8,
    luma1: u8,
) -> Result<(), GpuError> {
    let mut path = PathBuf::<96>::new();
    path.add_rounded_rect(x, y, w, h, r).finish();
    gpu.fill_path_linear_gradient(
        &path,
        &Matrix3::identity(),
        p0,
        p1,
        luma0,
        luma1,
        255,
        255,
        FillRule::NonZero,
        Quality::High16x,
        BlendMode::SrcOver,
    )
}

fn fill_circle_safe(
    gpu: &mut Recorder<'_>,
    cx: f32,
    cy: f32,
    r: f32,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.fill_circle(cx, cy, r, luma, alpha)
}

fn stroke_circle_safe(
    gpu: &mut Recorder<'_>,
    cx: f32,
    cy: f32,
    r: f32,
    stroke_w: f32,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.stroke_circle(cx, cy, r, stroke_w, luma, alpha)
}

#[allow(clippy::too_many_arguments)]
fn stroke_arc_safe(
    gpu: &mut Recorder<'_>,
    cx: f32,
    cy: f32,
    r: f32,
    start_rad: f32,
    sweep_rad: f32,
    stroke_w: f32,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.stroke_arc(cx, cy, r, start_rad, sweep_rad, stroke_w, luma, alpha)
}

#[allow(clippy::too_many_arguments)]
fn stroke_line_safe(
    gpu: &mut Recorder<'_>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke_w: f32,
    round_caps: bool,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.stroke_line(x0, y0, x1, y1, stroke_w, round_caps, luma, alpha)
}

#[allow(clippy::too_many_arguments)]
fn fill_triangle_safe(
    gpu: &mut Recorder<'_>,
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    x2: f32,
    y2: f32,
    luma: u8,
    alpha: u8,
) -> Result<(), GpuError> {
    gpu.fill_triangle(x0, y0, x1, y1, x2, y2, luma, alpha)
}

// ============================================================================
// Reusable 2.5D Vector HUD Widgets
// ============================================================================

/// Draw a 16×-AA rounded HUD card with subtle vertical linear-gradient interior sheen.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_card_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    radius: f32,
    sheen_top: u8,
    sheen_bot: u8,
    border_w: f32,
    border_luma: u8,
) -> Result<(), GpuError> {
    if sheen_top > 0 || sheen_bot > 0 {
        fill_grad_rounded_rect_safe(
            gpu,
            x,
            y,
            w,
            h,
            radius,
            (x, y),
            (x, y + h),
            sheen_top,
            sheen_bot,
        )
        ?;
    }
    stroke_rounded_rect_safe(gpu, x, y, w, h, radius, border_w, border_luma, 255)
}

/// Draw crisp L-shaped AR HUD corner brackets using zero-tessellation direct hardware rects
/// (keeping the hollow center clean in the 32-pixel dirty-tile packer mask).
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_corner_brackets_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    arm: f32,
    thickness: f32,
    luma: u8,
) -> Result<(), GpuError> {
    let x1 = x + w;
    let y1 = y + h;
    let t = orange_gpu::fpu::roundf(thickness).max(1.0);
    let a = orange_gpu::fpu::roundf(arm).max(t);
    let rem = (a - t).max(0.0);

    // Top-left L
    gpu.fill_rect(x, y, a, t, luma, 255)?;
    if rem > 0.0 {
        gpu.fill_rect(x, y + t, t, rem, luma, 255)?;
    }
    // Top-right L
    gpu.fill_rect(x1 - a, y, a, t, luma, 255)?;
    if rem > 0.0 {
        gpu.fill_rect(x1 - t, y + t, t, rem, luma, 255)?;
    }
    // Bottom-left L
    gpu.fill_rect(x, y1 - t, a, t, luma, 255)?;
    if rem > 0.0 {
        gpu.fill_rect(x, y1 - a, t, rem, luma, 255)?;
    }
    // Bottom-right L
    gpu.fill_rect(x1 - a, y1 - t, a, t, luma, 255)?;
    if rem > 0.0 {
        gpu.fill_rect(x1 - t, y1 - a, t, rem, luma, 255)?;
    }
    Ok(())
}

/// Draw a 16×-AA pill badge (`filled` = bright horizontal linear gradient + dark inverted text).
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_pill_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    label: &str,
    filled: bool,
    accent_luma: u8,
) -> Result<(), GpuError> {
    let r = (h * 0.35).min(6.0);
    let cx = x + w * 0.5;
    let ty = y + (h - 10.0) * 0.5;
    if filled {
        let low = ((accent_luma as u16) * 72 / 100) as u8;
        fill_grad_rounded_rect_safe(gpu, x, y, w, h, r, (x, y), (x + w, y + h), accent_luma, low)
            ?;
        draw_text_safe(gpu, GpuFont::Small6x10, label, cx, ty, L_BG, 255, TextAlign::Center)
    } else {
        stroke_rounded_rect_safe(gpu, x, y, w, h, r, 1.15, accent_luma, 255)?;
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            label,
            cx,
            ty,
            accent_luma,
            255,
            TextAlign::Center,
        )
    }
}

/// Draw a smooth 16×-AA horizontal progress bar with a hardware linear-gradient fill.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
#[allow(clippy::too_many_arguments)]
fn draw_grad_progress_bar_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    w: f32,
    h: f32,
    pct: u8,
    grad_luma0: u8,
    grad_luma1: u8,
) -> Result<(), GpuError> {
    let r = (h * 0.42).min(4.0);
    fill_rounded_rect_safe(gpu, x, y, w, h, r, L_SUBTLE, 200)?;
    stroke_rounded_rect_safe(gpu, x, y, w, h, r, 1.0, L_BORDER, 255)?;

    let pct = pct.min(100) as f32;
    if w > 4.0 && h > 3.5 && pct > 0.0 {
        let pad = 1.6;
        let inner_w = w - 2.0 * pad;
        let inner_h = h - 2.0 * pad;
        let fill_w = (inner_w * pct * 0.01).max(2.5).min(inner_w);
        let ir = (inner_h * 0.45).min(2.5);
        fill_grad_rounded_rect_safe(
            gpu,
            x + pad,
            y + pad,
            fill_w,
            inner_h,
            ir,
            (x + pad, y + pad),
            (x + pad + inner_w, y + pad),
            grad_luma0,
            grad_luma1,
        )
        ?;
    }
    Ok(())
}

/// Draw a smooth 16×-AA vector battery icon (`16 × 9` + terminal nub) with gradient charge fill.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_battery_icon_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    pct: u8,
) -> Result<(), GpuError> {
    let pct = pct.min(100);
    stroke_rounded_rect_safe(gpu, x, y, 16.0, 9.0, 2.0, 1.15, L_DIM, 255)?;
    fill_rounded_rect_safe(gpu, x + 16.2, y + 2.5, 2.0, 4.0, 0.8, L_DIM, 255)?;

    if pct > 0 {
        let fill_w = (12.0 * (pct as f32) * 0.01).clamp(1.8, 12.0);
        let (l0, l1) = if pct <= 15 { (200, L_BRIGHT) } else { (130, L_BRIGHT) };
        fill_grad_rounded_rect_safe(
            gpu,
            x + 2.0,
            y + 2.0,
            fill_w,
            5.0,
            1.0,
            (x + 2.0, y + 2.0),
            (x + 14.0, y + 2.0),
            l0,
            l1,
        )
        ?;
    }
    Ok(())
}

/// Draw one 16×-AA chamfered geometric 7-segment digit (`26 × 42`) using `add_beveled_segment`.
///
/// Inactive segments render as faint ghost outlines (avionics HUD aesthetic) and lit segments
/// render at peak luminance in a single vector fill pass.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_beveled_digit_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    digit: u8,
    luma: u8,
) -> Result<(), GpuError> {
    const SEG_MASK: [u8; 10] = [
        0b011_1111, // 0
        0b000_0110, // 1
        0b101_1011, // 2
        0b100_1111, // 3
        0b110_0110, // 4
        0b110_1101, // 5
        0b111_1101, // 6
        0b000_0111, // 7
        0b111_1111, // 8
        0b110_1111, // 9
    ];
    let mask = SEG_MASK[(digit % 10) as usize];
    let segs: [(f32, f32, f32, f32, bool); 7] = [
        (x + 3.2, y, 19.6, 4.4, true),         // 0: top
        (x + 21.6, y + 2.6, 4.4, 17.6, false), // 1: top-right
        (x + 21.6, y + 21.8, 4.4, 17.6, false),// 2: bottom-right
        (x + 3.2, y + 37.6, 19.6, 4.4, true),  // 3: bottom
        (x, y + 21.8, 4.4, 17.6, false),       // 4: bottom-left
        (x, y + 2.6, 4.4, 17.6, false),        // 5: top-left
        (x + 3.2, y + 18.8, 19.6, 4.4, true),  // 6: middle
    ];

    // Faint inactive ghost segments (if any)
    let off_mask = (!mask) & 0x7F;
    if off_mask != 0 {
        let mut p = PathBuf::<160>::new();
        for (bit, &(sx, sy, sw, sh, horiz)) in segs.iter().enumerate() {
            if (off_mask & (1 << bit)) != 0 {
                p.add_beveled_segment(sx, sy, sw, sh, horiz);
            }
        }
        p.finish();
        gpu.fill_path(
            &p,
            &Matrix3::identity(),
            L_SUBTLE,
            160,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )?;
    }

    // Crisp lit beveled segments
    let mut p = PathBuf::<160>::new();
    for (bit, &(sx, sy, sw, sh, horiz)) in segs.iter().enumerate() {
        if (mask & (1 << bit)) != 0 {
            p.add_beveled_segment(sx, sy, sw, sh, horiz);
        }
    }
    p.finish();
    gpu.fill_path(
        &p,
        &Matrix3::identity(),
        luma,
        255,
        FillRule::NonZero,
        Quality::High16x,
        BlendMode::SrcOver,
    )
}

/// Draw the 16×-AA geometric `HH:MM` vector clock (`144 × 42` px).
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_beveled_clock_gpu(
    gpu: &mut Recorder<'_>,
    x: f32,
    y: f32,
    hour: u8,
    minute: u8,
    colon_on: bool,
    luma: u8,
) -> Result<(), GpuError> {
    let h = hour.min(23);
    let m = minute.min(59);

    draw_beveled_digit_gpu(gpu, x, y, h / 10, luma)?;
    draw_beveled_digit_gpu(gpu, x + 33.0, y, h % 10, luma)?;

    let colon_luma = if colon_on { luma } else { L_BORDER };
    fill_circle_safe(gpu, x + 71.5, y + 13.5, 2.7, colon_luma, 255)?;
    fill_circle_safe(gpu, x + 71.5, y + 28.5, 2.7, colon_luma, 255)?;

    draw_beveled_digit_gpu(gpu, x + 84.0, y, m / 10, luma)?;
    draw_beveled_digit_gpu(gpu, x + 117.0, y, m % 10, luma)
}

// ============================================================================
// Global Chrome: Status Bar & Bottom Navigation Bar (`depth = 0`)
// ============================================================================

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_status_bar_gpu(
    gpu: &mut Recorder<'_>,
    state: &HudState,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
) -> Result<(), GpuError> {
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_BG);

    // Brand mark
    draw_text_safe(
        gpu,
        GpuFont::Medium9x15Bold,
        "ORANGE",
        26.0,
        12.0,
        L_BRIGHT,
        255,
        TextAlign::Left,
    )
    ?;
    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "OS",
        84.0,
        15.0,
        L_DIM,
        255,
        TextAlign::Left,
    )
    ?;

    // BLE status pill (linear gradient highlight when connected)
    let (ble_tag, ble_filled, ble_luma) = if state.ble_connected {
        ("BLE CONN", true, L_BRIGHT)
    } else if state.ble_ready {
        ("BLE RDY", false, L_TEXT)
    } else {
        ("BLE OFF", false, L_DIM)
    };
    draw_pill_gpu(gpu, 108.0, 12.0, 62.0, 16.0, ble_tag, ble_filled, ble_luma)?;

    // Center telemetry + live hardware FPS readout (visible across all 4 HUD pages)
    {
        let mut center = FastFmt::<28>::new();
        if (state.active_page % PAGE_COUNT) == PAGE_HOME {
            if state.fps_x10 > 0 {
                center.push_str(state.distance_mode.short_label());
                center.push_str("  ");
                center.push_u32((state.fps_x10 / 10) as u32);
                center.push_byte(b'.');
                center.push_byte(b'0' + (state.fps_x10 % 10) as u8);
                center.push_str(" FPS");
            } else {
                center.push_str("PLANE ");
                center.push_str(state.distance_mode.short_label());
            }
        } else if state.fps_x10 > 0 {
            center.push_2d(state.hour.min(23));
            center.push_byte(b':');
            center.push_2d(state.minute.min(59));
            center.push_byte(b':');
            center.push_2d(state.second.min(59));
            center.push_str("  ");
            center.push_u32((state.fps_x10 / 10) as u32);
            center.push_byte(b'.');
            center.push_byte(b'0' + (state.fps_x10 % 10) as u8);
            center.push_str("FPS");
        } else {
            center.push_2d(state.hour.min(23));
            center.push_byte(b':');
            center.push_2d(state.minute.min(59));
            center.push_byte(b':');
            center.push_2d(state.second.min(59));
            center.push_byte(b' ');
            center.push_str(state.distance_mode.short_label());
        }
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            center.as_str(),
            280.0,
            15.0,
            L_TEXT,
            255,
            TextAlign::Center,
        )
        ?;
    }

    // Right dual-battery indicators
    draw_battery_icon_gpu(gpu, 392.0, 15.0, state.battery_left_pct)?;
    {
        let mut lb = FastFmt::<10>::new();
        lb.push_byte(b'L');
        lb.push_pct_pad3(state.battery_left_pct);
        lb.push_byte(b'%');
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            lb.as_str(),
            446.0,
            15.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }

    draw_battery_icon_gpu(gpu, 460.0, 15.0, state.battery_right_pct)?;
    {
        let mut rb = FastFmt::<10>::new();
        rb.push_byte(b'R');
        rb.push_pct_pad3(state.battery_right_pct);
        rb.push_byte(b'%');
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            rb.as_str(),
            514.0,
            15.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }

    // Full-width separator hairline with bright accent end caps
    gpu.fill_rect(22.0, 34.0, 496.0, 1.0, L_BORDER, 255)?;
    gpu.fill_rect(22.0, 34.0, 18.0, 2.0, L_BRIGHT, 255)?;
    gpu.fill_rect(500.0, 34.0, 18.0, 2.0, L_BRIGHT, 255)
}

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_nav_bar_gpu(
    gpu: &mut Recorder<'_>,
    state: &HudState,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
) -> Result<(), GpuError> {
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_BG);
    let page = state.active_page % PAGE_COUNT;

    // Hairline above nav bar with subtle corner ticks
    gpu.fill_rect(22.0, 189.0, 496.0, 1.0, L_FAINT, 255)?;
    gpu.fill_rect(22.0, 189.0, 12.0, 2.0, L_BORDER, 255)?;
    gpu.fill_rect(506.0, 189.0, 12.0, 2.0, L_BORDER, 255)?;

    // Left: Crown position
    {
        let mut crown_s = FastFmt::<20>::new();
        crown_s.push_str("CROWN ");
        crown_s.push_i32_signed(state.crown_pos);
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            crown_s.as_str(),
            26.0,
            195.0,
            L_DIM,
            255,
            TextAlign::Left,
        )
        ?;
    }

    // Center: 4 page indicators (16×-AA gradient pill for active page, smooth AA circles for others)
    const DOT_CENTERS: [f32; 4] = [212.0, 240.0, 268.0, 296.0];
    for (idx, &cx) in DOT_CENTERS.iter().enumerate() {
        if idx as u8 == page {
            fill_grad_rounded_rect_safe(
                gpu,
                cx - 9.0,
                197.0,
                18.0,
                6.0,
                3.0,
                (cx - 9.0, 197.0),
                (cx + 9.0, 197.0),
                190,
                L_BRIGHT,
            )
            ?;
        } else {
            stroke_circle_safe(gpu, cx, 200.0, 3.0, 1.2, L_DIM, 255)?;
        }
    }

    // Active page name
    let page_name = match page {
        0 => "HOME",
        1 => "IMU",
        2 => "STEREO",
        _ => "DIAG",
    };
    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        page_name,
        320.0,
        195.0,
        L_TEXT,
        255,
        TextAlign::Left,
    )
    ?;

    // Right: Page fraction + GPU badge
    {
        let mut idx_s = FastFmt::<12>::new();
        idx_s.push_byte(b'1' + page);
        idx_s.push_byte(b'/');
        idx_s.push_byte(b'0' + PAGE_COUNT);
        idx_s.push_str(" [GPU]");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            idx_s.as_str(),
            514.0,
            195.0,
            L_DIM,
            255,
            TextAlign::Right,
        )
        ?;
    }

    Ok(())
}

// ============================================================================
// Page 0: Home — Vector Geometric Clock + Telemetry
// ============================================================================

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_page_home_gpu(
    gpu: &mut Recorder<'_>,
    state: &HudState,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
) -> Result<(), GpuError> {
    // Background outer reticle brackets (depth = 0)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_BG);
    draw_corner_brackets_gpu(gpu, 22.0, 42.0, 496.0, 142.0, 9.0, 1.2, L_BORDER)?;

    // Left Hero Focal Card (depth = +4 -> floats closer to wearer)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_FOCAL);
    draw_card_gpu(gpu, 28.0, 46.0, 266.0, 134.0, 10.0, 0, 0, 1.25, L_TEXT)?;
    draw_corner_brackets_gpu(gpu, 28.0, 46.0, 266.0, 134.0, 11.0, 1.6, L_BRIGHT)?;

    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "LOCAL TIME",
        42.0,
        56.0,
        L_DIM,
        255,
        TextAlign::Left,
    )
    ?;
    {
        let mut badge = FastFmt::<20>::new();
        if state.gpu_hw && state.gpu_last_us > 0 {
            badge.push_str("GC265 ");
            badge.push_u32(state.gpu_last_us / 1000);
            badge.push_byte(b'.');
            badge.push_byte(b'0' + ((state.gpu_last_us % 1000) / 100) as u8);
            badge.push_str("ms");
        } else {
            badge.push_str("GC265 2.5D");
        }
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            badge.as_str(),
            280.0,
            56.0,
            L_DIM,
            255,
            TextAlign::Right,
        )
        ?;
    }

    // 16×-AA chamfered geometric vector clock HH:MM
    draw_beveled_clock_gpu(
        gpu,
        42.0,
        72.0,
        state.hour,
        state.minute,
        (state.second & 1) == 0,
        L_BRIGHT,
    )
    ?;

    // :SS seconds + smooth gradient sweep progress bar
    {
        let mut sec_s = FastFmt::<8>::new();
        sec_s.push_byte(b':');
        sec_s.push_2d(state.second.min(59));
        draw_text_safe(
            gpu,
            GpuFont::Large10x20,
            sec_s.as_str(),
            194.0,
            90.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }
    let sec_pct = ((state.second.min(59) as u16) * 100 / 59) as u8;
    draw_grad_progress_bar_gpu(gpu, 196.0, 115.0, 82.0, 6.5, sec_pct, 110, L_BRIGHT)?;

    // Date line + convergence distance pill
    {
        let mut date_s = FastFmt::<20>::new();
        date_s.push_u32_pad4(state.year);
        date_s.push_byte(b'-');
        date_s.push_2d(state.month.clamp(1, 12));
        date_s.push_byte(b'-');
        date_s.push_2d(state.day.clamp(1, 31));
        draw_text_safe(
            gpu,
            GpuFont::Medium9x15Bold,
            date_s.as_str(),
            42.0,
            131.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }
    draw_pill_gpu(
        gpu,
        188.0,
        131.0,
        90.0,
        16.0,
        state.distance_mode.label(),
        false,
        L_TEXT,
    )
    ?;

    // Bottom temple / ambient lux strip
    {
        let mut sub = FastFmt::<40>::new();
        sub.push_str(if state.temple_open {
            "TEMPLE:OPEN  LUX:"
        } else {
            "TEMPLE:FOLD  LUX:"
        });
        sub.push_u32(state.light_lux as u32);
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            sub.as_str(),
            42.0,
            158.0,
            L_DIM,
            255,
            TextAlign::Left,
        )
        ?;
    }

    // Right Column Secondary Cards (depth = +2)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_MID);

    // Top Right Card: Bluetooth & Crown
    draw_card_gpu(gpu, 306.0, 46.0, 206.0, 62.0, 8.0, 0, 0, 1.15, L_BORDER)?;
    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "BLUETOOTH",
        318.0,
        54.0,
        L_DIM,
        255,
        TextAlign::Left,
    )
    ?;

    let ble_luma = if state.ble_connected {
        L_BRIGHT
    } else if state.ble_ready {
        L_TEXT
    } else {
        L_DIM
    };
    // Smooth 16×-AA glowing status dot (halo + bright core)
    fill_circle_safe(gpu, 497.0, 58.0, 5.5, ble_luma, 64)?;
    fill_circle_safe(gpu, 497.0, 58.0, 3.0, ble_luma, 255)?;

    {
        let mut ble_line: String<20> = String::new();
        let raw_ble = if state.ble_status.is_empty() {
            if state.ble_connected {
                "CONNECTED"
            } else if state.ble_ready {
                "ADVERTISING"
            } else {
                "STANDBY"
            }
        } else {
            state.ble_status
        };
        for ch in raw_ble.chars().take(18) {
            let _ = ble_line.push(ch);
        }
        draw_text_safe(
            gpu,
            GpuFont::Medium9x15Bold,
            ble_line.as_str(),
            318.0,
            69.0,
            ble_luma,
            255,
            TextAlign::Left,
        )
        ?;
    }
    {
        let mut crown_line = FastFmt::<28>::new();
        crown_line.push_str("CROWN ");
        crown_line.push_i32_signed(state.crown_pos);
        crown_line.push_str("  DISP d=");
        crown_line.push_i32_signed(state.distance_mode.disparity_px() as i32);
        crown_line.push_str("px");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            crown_line.as_str(),
            318.0,
            91.0,
            L_DIM,
            255,
            TextAlign::Left,
        )
        ?;
    }

    // Bottom Right Card: Dual Power with linear-gradient battery bars
    draw_card_gpu(gpu, 306.0, 116.0, 206.0, 64.0, 8.0, 0, 0, 1.15, L_BORDER)?;
    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "DUAL POWER",
        318.0,
        124.0,
        L_DIM,
        255,
        TextAlign::Left,
    )
    ?;
    {
        let mut mv_s = FastFmt::<12>::new();
        mv_s.push_u32(state.battery_mv as u32);
        mv_s.push_str("mV");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            mv_s.as_str(),
            500.0,
            124.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }

    draw_text_safe(gpu, GpuFont::Small6x10, "L", 318.0, 140.0, L_TEXT, 255, TextAlign::Left)?;
    draw_grad_progress_bar_gpu(
        gpu,
        330.0,
        141.0,
        132.0,
        9.0,
        state.battery_left_pct,
        135,
        L_BRIGHT,
    )
    ?;
    {
        let mut lp = FastFmt::<8>::new();
        lp.push_pct_pad3(state.battery_left_pct);
        lp.push_byte(b'%');
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            lp.as_str(),
            500.0,
            140.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }

    draw_text_safe(gpu, GpuFont::Small6x10, "R", 318.0, 158.0, L_TEXT, 255, TextAlign::Left)?;
    draw_grad_progress_bar_gpu(
        gpu,
        330.0,
        159.0,
        132.0,
        9.0,
        state.battery_right_pct,
        105,
        215,
    )
    ?;
    {
        let mut rp = FastFmt::<8>::new();
        rp.push_pct_pad3(state.battery_right_pct);
        rp.push_byte(b'%');
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            rp.as_str(),
            500.0,
            158.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }

    Ok(())
}

// ============================================================================
// Page 1: Spatial IMU Horizon — 2.5D Vector & Perspective Showcase
// ============================================================================

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_page_imu_gpu(
    gpu: &mut Recorder<'_>,
    state: &HudState,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
) -> Result<(), GpuError> {
    let cx = 166.0f32;
    let cy = 124.0f32;

    // Left Horizon Card & Instruments (depth = +2)
    let mid_dx = set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_MID);
    draw_card_gpu(gpu, 26.0, 46.0, 282.0, 136.0, 10.0, 0, 0, 1.2, L_BORDER)?;

    // Yaw compass strip along top of horizon card (y = 50..66)
    stroke_line_safe(gpu, 40.0, 66.0, 292.0, 66.0, 1.0, false, L_FAINT, 255)?;
    let yaw = ((state.imu_yaw_deg % 360.0) + 360.0) % 360.0;
    let base_deg = (libm::floorf(yaw / 15.0) as i32) * 15;
    for step in -4..=4 {
        let mark_deg = base_deg + step * 15;
        let delta = (mark_deg as f32) - yaw;
        let px = cx + delta * 1.9;
        if (44.0..=288.0).contains(&px) {
            let norm = ((mark_deg % 360) + 360) % 360;
            let major = (norm % 45) == 0;
            stroke_line_safe(
                gpu,
                px,
                if major { 60.5 } else { 62.5 },
                px,
                66.0,
                if major { 1.3 } else { 1.0 },
                false,
                if major { L_TEXT } else { L_DIM },
                255,
            )
            ?;

            let cardinal = match norm {
                0 => Some("N"),
                90 => Some("E"),
                180 => Some("S"),
                270 => Some("W"),
                _ => None,
            };
            if let Some(ch) = cardinal {
                draw_text_safe(
                    gpu,
                    GpuFont::Small6x10,
                    ch,
                    px,
                    50.0,
                    L_BRIGHT,
                    255,
                    TextAlign::Center,
                )
                ?;
            }
        }
    }
    // Center yaw pointer triangle
    fill_triangle_safe(gpu, cx - 3.5, 66.0, cx + 3.5, 66.0, cx, 71.0, L_BRIGHT, 255)?;

    // Outer attitude ring, inner reference ring & bank-angle index ticks
    stroke_circle_safe(gpu, cx, cy, 48.0, 1.35, L_BORDER, 255)?;
    stroke_circle_safe(gpu, cx, cy, 34.0, 0.85, L_FAINT, 200)?;
    draw_bank_ticks_gpu(gpu, cx, cy, 48.0)?;

    // Dynamic 16×-AA circular bank-angle arc gauge reacting to live IMU roll
    let roll_clamped = state.imu_roll_deg.clamp(-60.0, 60.0);
    if libm::fabsf(roll_clamped) > 0.6 {
        let sweep_rad = (-roll_clamped).to_radians();
        stroke_arc_safe(gpu, cx, cy, 52.0, -FRAC_PI_2, sweep_rad, 2.5, L_BRIGHT, 255)?;
    } else {
        // Level flight center pip at top of bank arc
        fill_circle_safe(gpu, cx, cy - 52.0, 2.0, L_BRIGHT, 255)?;
    }

    // Clip rotating horizon & 2.5D perspective plane cleanly to horizon interior (target space)
    let clip_rect = Rect::new(
        (libm::floorf(cx + mid_dx) as i32) - 46,
        (libm::floorf(cy + base_dy) as i32) - 46,
        93,
        93,
    );
    gpu.set_clip(Some(clip_rect));

    // Subtle 2.5D perspective-tilted HUD pitch/roll plane grid inside horizon circle
    draw_perspective_plane_gpu(gpu, cx, cy, state.imu_pitch_deg, state.imu_roll_deg)?;

    // Smooth 16×-AA rotating artificial horizon & pitch ladder
    let roll_rad = -state.imu_roll_deg.to_radians();
    let cos_r = libm::cosf(roll_rad);
    let sin_r = libm::sinf(roll_rad);
    let pitch_px = (state.imu_pitch_deg * 1.5).clamp(-34.0, 34.0);

    for &(ladder_deg, half_len, stroke_w, luma) in &[
        (-20.0f32, 16.0f32, 1.1f32, L_DIM),
        (-10.0f32, 24.0f32, 1.25f32, L_DIM),
        (0.0f32, 43.0f32, 2.0f32, L_BRIGHT),
        (10.0f32, 24.0f32, 1.25f32, L_DIM),
        (20.0f32, 16.0f32, 1.1f32, L_DIM),
    ] {
        let offset_y = pitch_px - ladder_deg * 1.5;
        if libm::fabsf(offset_y) > 41.0 {
            continue;
        }
        let max_half = libm::sqrtf((44.5 * 44.5 - offset_y * offset_y).max(0.0));
        let hl = half_len.min(max_half);
        if hl < 4.5 {
            continue;
        }
        let lcx = cx - sin_r * offset_y;
        let lcy = cy + cos_r * offset_y;

        if ladder_deg == 0.0 && hl > 14.0 {
            // Split primary horizon bar cleanly around center boresight gap
            let gap = 9.0f32;
            let lx0 = lcx - cos_r * hl;
            let ly0 = lcy - sin_r * hl;
            let lx1 = lcx - cos_r * gap;
            let ly1 = lcy - sin_r * gap;
            let rx0 = lcx + cos_r * gap;
            let ry0 = lcy + sin_r * gap;
            let rx1 = lcx + cos_r * hl;
            let ry1 = lcy + sin_r * hl;
            stroke_line_safe(gpu, lx0, ly0, lx1, ly1, stroke_w, true, luma, 255)?;
            stroke_line_safe(gpu, rx0, ry0, rx1, ry1, stroke_w, true, luma, 255)?;
        } else {
            let x0 = lcx - cos_r * hl;
            let y0 = lcy - sin_r * hl;
            let x1 = lcx + cos_r * hl;
            let y1 = lcy + sin_r * hl;
            stroke_line_safe(gpu, x0, y0, x1, y1, stroke_w, true, luma, 255)?;
        }
    }

    gpu.set_clip(None);

    // Bottom labels: static "HORIZON" + live 2.5D perspective-tilted "6-DOF" hardware blit!
    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "HORIZON",
        36.0,
        166.0,
        L_DIM,
        255,
        TextAlign::Left,
    )
    ?;

    // Real 2.5D hardware projective sampling (3×3 homography with w != 1 + BiLinear filtering)
    let tx = 262.0f32;
    let ty = 165.0f32;
    let pivot_x = tx + 15.0;
    let pivot_y = ty + 5.0;
    let p_tilt = (state.imu_pitch_deg.clamp(-25.0, 25.0) * 0.55 + 12.0).to_radians();
    let r_tilt = (-state.imu_roll_deg.clamp(-25.0, 25.0) * 0.30).to_radians();
    let y_tilt = (state.imu_roll_deg.clamp(-25.0, 25.0) * 0.45 - 8.0).to_radians();
    let persp_mat = Matrix3::perspective_tilt(pivot_x, pivot_y, p_tilt, r_tilt, y_tilt, 220.0)
        .mul(&Matrix3::translate(tx, ty));
    draw_text_transformed_safe(gpu, GpuFont::Small6x10, "6-DOF", &persp_mat, L_TEXT, 255)?;

    // Center aircraft boresight chevron floating at foreground depth (+5 px)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_FOCAL + 1.0);
    draw_boresight_chevron_gpu(gpu, cx, cy)?;

    // Right Telemetry & Anti-Shake Stabilizer Card (depth = +2)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_MID);
    draw_card_gpu(gpu, 318.0, 46.0, 196.0, 136.0, 8.0, 0, 0, 1.15, L_BORDER)?;

    draw_text_safe(
        gpu,
        GpuFont::Medium9x15Bold,
        "SPATIAL IMU",
        330.0,
        54.0,
        L_BRIGHT,
        255,
        TextAlign::Left,
    )
    ?;

    {
        let mut p_line: String<28> = String::new();
        let _ = p_line.push_str("PITCH: ");
        fmt_signed_1dp(&mut p_line, state.imu_pitch_deg);
        let _ = p_line.push_str(" deg");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            p_line.as_str(),
            330.0,
            73.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }
    {
        let mut r_line: String<28> = String::new();
        let _ = r_line.push_str("ROLL : ");
        fmt_signed_1dp(&mut r_line, state.imu_roll_deg);
        let _ = r_line.push_str(" deg");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            r_line.as_str(),
            330.0,
            85.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }
    {
        let mut y_line: String<28> = String::new();
        let _ = y_line.push_str("YAW  : ");
        fmt_unsigned_1dp(&mut y_line, state.imu_yaw_deg);
        let _ = y_line.push_str(" deg");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            y_line.as_str(),
            330.0,
            97.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    stroke_line_safe(gpu, 328.0, 111.0, 504.0, 111.0, 1.0, false, L_FAINT, 255)?;

    // 2-axis attitude bubble indicator (56 × 56 at 330..386, 118..174)
    let bx = 330.0f32;
    let by = 118.0f32;
    let bcx = bx + 28.0;
    let bcy = by + 28.0;
    stroke_rounded_rect_safe(gpu, bx, by, 56.0, 56.0, 6.0, 1.15, L_BORDER, 255)?;
    stroke_circle_safe(gpu, bcx, bcy, 15.0, 0.9, L_FAINT, 220)?;
    stroke_line_safe(gpu, bcx, by + 4.0, bcx, by + 52.0, 0.9, false, L_FAINT, 255)?;
    stroke_line_safe(gpu, bx + 4.0, bcy, bx + 52.0, bcy, 0.9, false, L_FAINT, 255)?;

    let dot_x = bcx + (state.imu_roll_deg * 0.6).clamp(-22.0, 22.0);
    let dot_y = bcy + (-state.imu_pitch_deg * 0.6).clamp(-22.0, 22.0);
    stroke_line_safe(gpu, bcx, bcy, dot_x, dot_y, 1.6, true, L_TEXT, 255)?;

    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "LEVEL BUBBLE",
        396.0,
        118.0,
        L_DIM,
        255,
        TextAlign::Left,
    )
    ?;
    {
        let mut ps: String<16> = String::new();
        let _ = ps.push_str("P:");
        fmt_signed_1dp(&mut ps, state.imu_pitch_deg);
        draw_text_safe(
            gpu,
            GpuFont::Medium9x15Bold,
            ps.as_str(),
            396.0,
            134.0,
            L_BRIGHT,
            255,
            TextAlign::Left,
        )
        ?;
    }
    {
        let mut rs: String<16> = String::new();
        let _ = rs.push_str("R:");
        fmt_signed_1dp(&mut rs, state.imu_roll_deg);
        draw_text_safe(
            gpu,
            GpuFont::Medium9x15Bold,
            rs.as_str(),
            396.0,
            154.0,
            L_BRIGHT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    // Floating glowing vector puck on foreground depth layer (+4 px)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_FOCAL);
    fill_circle_safe(gpu, dot_x, dot_y, 6.0, L_BRIGHT, 72)?;
    fill_circle_safe(gpu, dot_x, dot_y, 3.2, L_BRIGHT, 255)
}

fn draw_bank_ticks_gpu(
    gpu: &mut Recorder<'_>,
    cx: f32,
    cy: f32,
    r: f32,
) -> Result<(), GpuError> {
    let mut p = PathBuf::<128>::new();
    for &deg in &[-45.0f32, -30.0, -15.0, 0.0, 15.0, 30.0, 45.0] {
        let ang = -FRAC_PI_2 + deg.to_radians();
        let (sa, ca) = (libm::sinf(ang), libm::cosf(ang));
        let inner = if deg == 0.0 || deg == -30.0 || deg == 30.0 {
            r - 4.5
        } else {
            r - 2.8
        };
        p.add_line_stroke(
            cx + inner * ca,
            cy + inner * sa,
            cx + (r + 0.5) * ca,
            cy + (r + 0.5) * sa,
            1.1,
            false,
        );
    }
    p.finish();
    gpu.fill_path(
        &p,
        &Matrix3::identity(),
        L_DIM,
        255,
        FillRule::NonZero,
        Quality::High16x,
        BlendMode::SrcOver,
    )
}

fn draw_perspective_plane_gpu(
    gpu: &mut Recorder<'_>,
    cx: f32,
    cy: f32,
    pitch_deg: f32,
    roll_deg: f32,
) -> Result<(), GpuError> {
    let p_rad = (pitch_deg.clamp(-30.0, 30.0) * 0.7 + 42.0).to_radians();
    let r_rad = (-roll_deg.clamp(-45.0, 45.0)).to_radians();
    let mat = Matrix3::perspective_tilt(cx, cy, p_rad, r_rad, 0.0, 220.0);

    let mut p = PathBuf::<160>::new();
    // Subtle 3×3 perspective attitude plane grid projected in 2.5D
    for &gy in &[-24.0f32, 0.0, 24.0] {
        let (x0, y0) = mat.transform_point(cx - 32.0, cy + gy);
        let (x1, y1) = mat.transform_point(cx + 32.0, cy + gy);
        p.add_line_stroke(x0, y0, x1, y1, 0.85, false);
    }
    for &gx in &[-32.0f32, 0.0, 32.0] {
        let (x0, y0) = mat.transform_point(cx + gx, cy - 24.0);
        let (x1, y1) = mat.transform_point(cx + gx, cy + 24.0);
        p.add_line_stroke(x0, y0, x1, y1, 0.85, false);
    }
    p.finish();
    gpu.fill_path(
        &p,
        &Matrix3::identity(),
        L_FAINT,
        190,
        FillRule::NonZero,
        Quality::High16x,
        BlendMode::SrcOver,
    )
}

fn draw_boresight_chevron_gpu(
    gpu: &mut Recorder<'_>,
    cx: f32,
    cy: f32,
) -> Result<(), GpuError> {
    // Crisp 16×-AA aircraft boresight wings + center V-chevron
    let mut p = PathBuf::<192>::new();
    p.add_line_stroke(cx - 20.0, cy, cx - 7.0, cy, 1.8, true);
    p.add_line_stroke(cx - 7.0, cy, cx, cy + 6.0, 1.8, true);
    p.add_line_stroke(cx, cy + 6.0, cx + 7.0, cy, 1.8, true);
    p.add_line_stroke(cx + 7.0, cy, cx + 20.0, cy, 1.8, true);
    p.finish();
    gpu.fill_path(
        &p,
        &Matrix3::identity(),
        L_BRIGHT,
        255,
        FillRule::NonZero,
        Quality::High16x,
        BlendMode::SrcOver,
    )?;

    // Subtle halo + crisp center pip
    fill_circle_safe(gpu, cx, cy, 3.8, L_BRIGHT, 64)?;
    fill_circle_safe(gpu, cx, cy, 1.9, L_BRIGHT, 255)
}

// ============================================================================
// Page 2: Stereo Depth Lab
// ============================================================================

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_page_stereo_gpu(
    gpu: &mut Recorder<'_>,
    state: &HudState,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
) -> Result<(), GpuError> {
    // Banner (depth = +1)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, 1.0);
    draw_text_safe(
        gpu,
        GpuFont::Medium9x15Bold,
        "STEREO DEPTH LAB",
        28.0,
        44.0,
        L_BRIGHT,
        255,
        TextAlign::Left,
    )
    ?;
    {
        let mut mode_s: String<32> = String::new();
        let _ = write!(
            mode_s,
            "PLANE {} (d={:+}px)",
            state.distance_mode.label(),
            state.distance_mode.disparity_px()
        );
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            mode_s.as_str(),
            512.0,
            47.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }

    // Layer 0: FAR background plane (relative depth = 0 px)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, 0.0);
    draw_card_gpu(gpu, 26.0, 66.0, 152.0, 92.0, 8.0, 0, 0, 1.1, L_BORDER)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "L0 - FAR PLANE", 38.0, 76.0, L_DIM, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Large10x20, "5.0 m", 38.0, 94.0, L_DIM, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "REL SHIFT:  0 px", 38.0, 122.0, L_DIM, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "BACKGROUND LAYER", 38.0, 138.0, L_BORDER, 255, TextAlign::Left)?;

    // Layer 1: MID HUD plane (relative depth = +3 px -> 6 px L-R separation)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, 3.0);
    draw_card_gpu(gpu, 194.0, 66.0, 152.0, 92.0, 8.0, L_FAINT, 0, 1.25, L_TEXT)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "L1 - MID PLANE", 206.0, 76.0, L_TEXT, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Large10x20, "2.5 m", 206.0, 94.0, L_TEXT, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "REL SHIFT: +3 px", 206.0, 122.0, L_TEXT, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "STANDARD HUD", 206.0, 138.0, L_DIM, 255, TextAlign::Left)?;

    // Layer 2: NEAR focal pop-out card (relative depth = +6 px -> 12 px L-R separation)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, 6.0);
    draw_card_gpu(gpu, 362.0, 66.0, 152.0, 92.0, 8.0, 51, L_SUBTLE, 1.5, L_BRIGHT)?;
    draw_corner_brackets_gpu(gpu, 362.0, 66.0, 152.0, 92.0, 10.0, 1.6, L_BRIGHT)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "L2 - FOCAL POP", 374.0, 76.0, L_BRIGHT, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Large10x20, "1.5 m", 374.0, 94.0, L_BRIGHT, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "REL SHIFT: +6 px", 374.0, 122.0, L_BRIGHT, 255, TextAlign::Left)?;
    draw_text_safe(gpu, GpuFont::Small6x10, "FOREGROUND CARD", 374.0, 138.0, L_TEXT, 255, TextAlign::Left)?;

    // Preset selector pills highlighting the active DistancePreset (depth = +2)
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_MID);
    let is_far = matches!(state.distance_mode, DistancePreset::Far);
    let is_med = matches!(state.distance_mode, DistancePreset::Medium);
    let is_near = matches!(state.distance_mode, DistancePreset::Near);
    let is_cust = matches!(state.distance_mode, DistancePreset::Custom(_));

    draw_pill_gpu(
        gpu,
        26.0,
        166.0,
        114.0,
        16.0,
        "FAR 5.0m (0)",
        is_far,
        if is_far { L_BRIGHT } else { L_BORDER },
    )
    ?;
    draw_pill_gpu(
        gpu,
        152.0,
        166.0,
        114.0,
        16.0,
        "MED 2.5m (+4)",
        is_med,
        if is_med { L_BRIGHT } else { L_BORDER },
    )
    ?;
    draw_pill_gpu(
        gpu,
        278.0,
        166.0,
        114.0,
        16.0,
        "NEAR 1.5m (+10)",
        is_near,
        if is_near { L_BRIGHT } else { L_BORDER },
    )
    ?;
    draw_pill_gpu(
        gpu,
        404.0,
        166.0,
        110.0,
        16.0,
        "CUSTOM",
        is_cust,
        if is_cust { L_BRIGHT } else { L_BORDER },
    )
}

// ============================================================================
// Page 3: System & Sensors Diagnostics
// ============================================================================

#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.ui"))]
#[inline(never)]
fn draw_page_diag_gpu(
    gpu: &mut Recorder<'_>,
    state: &HudState,
    base_dx: f32,
    base_dy: f32,
    eye_sign: f32,
) -> Result<(), GpuError> {
    set_depth_layer(gpu, base_dx, base_dy, eye_sign, DEPTH_MID);

    // Left Card: System & Power
    draw_card_gpu(gpu, 26.0, 46.0, 236.0, 136.0, 8.0, 0, 0, 1.15, L_BORDER)?;
    draw_text_safe(
        gpu,
        GpuFont::Medium9x15Bold,
        "SYSTEM & POWER",
        38.0,
        53.0,
        L_BRIGHT,
        255,
        TextAlign::Left,
    )
    ?;
    if state.gpu_hw && state.gpu_last_us > 0 {
        let mut perf_s: String<20> = String::new();
        let _ = write!(
            perf_s,
            "{}.{}ms+{}.{}ms",
            state.gpu_last_us / 1000,
            (state.gpu_last_us % 1000) / 100,
            state.gpu_last_pack_us / 1000,
            (state.gpu_last_pack_us % 1000) / 100
        );
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            perf_s.as_str(),
            254.0,
            56.0,
            L_TEXT,
            255,
            TextAlign::Right,
        )
        ?;
    }
    stroke_line_safe(gpu, 36.0, 70.0, 252.0, 70.0, 1.0, false, L_FAINT, 255)?;

    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "SOC  : BEST1700 CM55",
        38.0,
        75.0,
        L_TEXT,
        255,
        TextAlign::Left,
    )
    ?;

    {
        let mut gpu_s: String<36> = String::new();
        let gpu_luma = if state.gpu_hw {
            let freq = if state.gpu_freq_mhz > 0 {
                state.gpu_freq_mhz
            } else {
                200
            };
            let _ = write!(gpu_s, "GPU  : GC265 {}MHz [HW]", freq);
            L_BRIGHT
        } else {
            let _ = gpu_s.push_str("GPU  : CPU FALLBACK");
            L_DIM
        };
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            gpu_s.as_str(),
            38.0,
            89.0,
            gpu_luma,
            255,
            TextAlign::Left,
        )
        ?;
    }

    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        "DISP : IV654DSF 540x220 G4",
        38.0,
        103.0,
        L_TEXT,
        255,
        TextAlign::Left,
    )
    ?;

    {
        let mut batt_s: String<36> = String::new();
        let _ = write!(
            batt_s,
            "BATT : {}mV L:{}% R:{}%",
            state.battery_mv,
            state.battery_left_pct.min(100),
            state.battery_right_pct.min(100)
        );
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            batt_s.as_str(),
            38.0,
            117.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    {
        let mut ble_s: String<36> = String::new();
        let _ = write!(
            ble_s,
            "BLE  : {}/{} ",
            if state.ble_ready { "RDY" } else { "OFF" },
            if state.ble_connected { "CONN" } else { "IDLE" }
        );
        for ch in state.ble_status.chars().take(12) {
            let _ = ble_s.push(ch);
        }
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            ble_s.as_str(),
            38.0,
            131.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    {
        let mut rtc_s: String<36> = String::new();
        let _ = write!(
            rtc_s,
            "RTC  : {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
            state.year,
            state.month.clamp(1, 12),
            state.day.clamp(1, 31),
            state.hour.min(23),
            state.minute.min(59),
            state.second.min(59),
        );
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            rtc_s.as_str(),
            38.0,
            145.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    {
        let mut dist_s: String<36> = String::new();
        let _ = write!(
            dist_s,
            "OPTIC: {} (d={:+}px)",
            state.distance_mode.label(),
            state.distance_mode.disparity_px()
        );
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            dist_s.as_str(),
            38.0,
            159.0,
            L_DIM,
            255,
            TextAlign::Left,
        )
        ?;
    }

    // Right Card: Sensors & Input
    draw_card_gpu(gpu, 276.0, 46.0, 238.0, 136.0, 8.0, 0, 0, 1.15, L_BORDER)?;
    draw_text_safe(
        gpu,
        GpuFont::Medium9x15Bold,
        "SENSORS & INPUT",
        288.0,
        53.0,
        L_BRIGHT,
        255,
        TextAlign::Left,
    )
    ?;
    stroke_line_safe(gpu, 286.0, 70.0, 504.0, 70.0, 1.0, false, L_FAINT, 255)?;

    let (temple_str, temple_luma) = if state.temple_open {
        ("TEMPLE: OPEN (ACTIVE)", L_BRIGHT)
    } else {
        ("TEMPLE: FOLDED (SLEEP)", L_DIM)
    };
    draw_text_safe(
        gpu,
        GpuFont::Small6x10,
        temple_str,
        288.0,
        78.0,
        temple_luma,
        255,
        TextAlign::Left,
    )
    ?;

    {
        let mut lux_s: String<24> = String::new();
        let _ = write!(lux_s, "LIGHT : {:>4} lux", state.light_lux);
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            lux_s.as_str(),
            288.0,
            94.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }
    let lux_pct = ((state.light_lux.min(1000) as u32) * 100 / 1000) as u8;
    draw_grad_progress_bar_gpu(gpu, 396.0, 95.0, 106.0, 8.0, lux_pct, 110, 240)?;

    {
        let mut crown_s: String<32> = String::new();
        let _ = write!(
            crown_s,
            "CROWN : pos={:+}  page={}/{}",
            state.crown_pos,
            (state.active_page % PAGE_COUNT) + 1,
            PAGE_COUNT
        );
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            crown_s.as_str(),
            288.0,
            110.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    {
        let mut pr_s: String<36> = String::new();
        let _ = pr_s.push_str("IMU P : ");
        fmt_signed_1dp(&mut pr_s, state.imu_pitch_deg);
        let _ = pr_s.push_str("  R: ");
        fmt_signed_1dp(&mut pr_s, state.imu_roll_deg);
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            pr_s.as_str(),
            288.0,
            126.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    {
        let mut yaw_s: String<32> = String::new();
        let _ = yaw_s.push_str("IMU Y : ");
        fmt_unsigned_1dp(&mut yaw_s, state.imu_yaw_deg);
        let _ = yaw_s.push_str(" deg");
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            yaw_s.as_str(),
            288.0,
            142.0,
            L_TEXT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    {
        let mut frame_s: String<36> = String::new();
        if state.fps_x10 > 0 {
            let _ = write!(
                frame_s,
                "FPS   : {}.{} ({}.{}ms)",
                state.fps_x10 / 10,
                state.fps_x10 % 10,
                state.frame_total_us / 1000,
                (state.frame_total_us % 1000) / 100
            );
        } else {
            let _ = write!(
                frame_s,
                "FRAME : gpu={}us pack={}us",
                state.gpu_last_us, state.gpu_last_pack_us
            );
        }
        draw_text_safe(
            gpu,
            GpuFont::Small6x10,
            frame_s.as_str(),
            288.0,
            158.0,
            L_BRIGHT,
            255,
            TextAlign::Left,
        )
        ?;
    }

    Ok(())
}
