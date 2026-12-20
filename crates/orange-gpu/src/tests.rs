use core::f32::consts::{FRAC_PI_2, PI};

use crate::canvas::Gpu25DRecorder;
use crate::cmdbuf::{
    A8GlyphQuad, CMD_DATA, CMD_END, CMD_NOP, CMD_SEMAPHORE, CMD_STALL, CMD_STATE, CommandBuffer,
    TessConfig,
};
#[cfg(feature = "legacy-bitmap-font")]
use crate::font::{
    ASCII_GLYPH_COUNT, FONT_ATLAS_BYTES, FONT_ATLAS_HEIGHT, FONT_ATLAS_WIDTH, FontAtlas, GpuFont,
    TextAlign,
};
use crate::matrix::{Matrix3, compute_image_deltas};
use crate::pack::{DitherMode, pack_l8_to_gray4};
use crate::path::{
    PathBuf, VLC_OP_CLOSE, VLC_OP_CUBIC, VLC_OP_END, VLC_OP_LINE, VLC_OP_MOVE, VLC_OP_QUAD,
};
use crate::regs::{
    BlendMode, FillRule, FilterMode, GpuError, ImageMode, PathFormat, PatternPad, Quality, Rect,
    Rgba8, SourceDesc, SourceFormat, SurfaceDesc, TargetFormat, state,
};
use crate::{GPU_GRAD_SLOTS, GPU_L8_STRIDE, GPU_TESS_BYTES, GPU_VIEWPORT_H, GPU_VIEWPORT_W};

fn assert_approx(a: f32, b: f32, eps: f32) {
    assert!(
        (a - b).abs() <= eps,
        "expected {a} ~= {b} (diff = {}, eps = {eps})",
        (a - b).abs()
    );
}

/// Walk a GC265 command buffer validating 64-bit packet framing and returning every `(reg, val)` state write.
fn parse_state_writes(words: &[u32]) -> std::vec::Vec<(u32, u32)> {
    assert_eq!(words.len() % 2, 0, "command buffer must be QWORD-aligned");
    let mut writes = std::vec::Vec::new();
    let mut i = 0;
    while i < words.len() {
        let op = words[i];
        match op >> 28 {
            0 | 1 | 2 | 8 => {
                i += 2;
            }
            3 => {
                let n = ((op >> 16) & 0x0FFF) as usize;
                let base = op & 0xFFFF;
                assert!(i + 1 + n <= words.len(), "truncated STATE packet");
                for k in 0..n {
                    writes.push((base + k as u32, words[i + 1 + k]));
                }
                if (n & 1) == 0 {
                    assert_eq!(words[i + 1 + n], CMD_NOP, "even STATE packet must pad with NOP");
                }
                i += (n + 2) & !1;
            }
            4 => {
                let qwords = (op & 0x0FFF_FFFF) as usize;
                assert_eq!(words[i + 1], 0);
                i += 2 + qwords * 2;
                assert!(i <= words.len(), "truncated DATA packet");
            }
            other => panic!("unexpected opcode nibble {other:#x} at word {i}"),
        }
    }
    writes
}

// ============================================================================
// regs.rs tests
// ============================================================================

#[test]
fn test_rgba8_conversions() {
    let white = Rgba8::from_gray4(15);
    assert_eq!(white, Rgba8::new(255, 255, 255, 255));
    assert_eq!(white.to_abgr32(), 0xFFFF_FFFF);
    assert_eq!(white.to_abgr32_premul(), 0xFFFF_FFFF);
    assert_eq!(white.to_l8_clear_word(), 0xFF00_00FF);

    let half_gray = Rgba8::from_gray4_alpha(8, 128);
    assert_eq!(half_gray, Rgba8::new(136, 136, 136, 128));
    assert_eq!(half_gray.to_abgr32(), 0x8088_8888);
    // 136 * 128 / 255 = 68.26 -> 68 = 0x44
    assert_eq!(half_gray.to_abgr32_premul(), 0x8044_4444);
    assert_eq!(half_gray.to_l8_clear_word(), 0x8800_0088);

    let zero_alpha = Rgba8::from_gray_alpha(200, 0);
    assert_eq!(zero_alpha.to_abgr32_premul(), 0x0000_0000);
}

#[test]
fn test_rect_intersect() {
    let a = Rect::new(10, 20, 100, 50);
    let b = Rect::new(50, 40, 80, 60);
    assert_eq!(a.intersect(b), Some(Rect::new(50, 40, 60, 30)));
    assert_eq!(a.intersect(Rect::new(200, 200, 10, 10)), None);
    assert_eq!(a.intersect(Rect::new(10, 20, 0, 10)), None);
}

// ============================================================================
// matrix.rs tests
// ============================================================================

#[test]
fn test_matrix_affine_and_inverse() {
    let m = Matrix3::translate(120.0, 45.0)
        .mul(&Matrix3::rotate_deg(37.0))
        .mul(&Matrix3::scale(2.5, 0.75))
        .mul(&Matrix3::skew(0.2, -0.1));
    let inv = m.invert().expect("affine matrix must be invertible");
    let prod = m.mul(&inv);
    for r in 0..3 {
        for c in 0..3 {
            let expected = if r == c { 1.0 } else { 0.0 };
            assert_approx(prod.m[r][c], expected, 1e-5);
        }
    }

    let (tx, ty) = m.transform_point(15.0, -8.0);
    let (rx, ry) = inv.transform_point(tx, ty);
    assert_approx(rx, 15.0, 1e-4);
    assert_approx(ry, -8.0, 1e-4);
    assert!(!m.is_projective());

    // 90-degree rotation around pivot (100, 50)
    let rot = Matrix3::rotate_around(100.0, 50.0, 90.0);
    let (px, py) = rot.transform_point(110.0, 50.0);
    assert_approx(px, 100.0, 1e-4);
    assert_approx(py, 60.0, 1e-4);
}

#[test]
fn test_matrix_perspective_tilt_and_quad_homography() {
    // Zero tilt = identity
    let flat = Matrix3::perspective_tilt(270.0, 110.0, 0.0, 0.0, 0.0, 600.0);
    assert!(!flat.is_projective());
    let (x, y) = flat.transform_point(42.0, 99.0);
    assert_approx(x, 42.0, 1e-5);
    assert_approx(y, 99.0, 1e-5);

    // Non-zero pitch tilt projects top/bottom differently while keeping pivot fixed
    let tilted = Matrix3::perspective_tilt(270.0, 110.0, 0.35, 0.0, 0.0, 500.0);
    assert!(tilted.is_projective());
    let (cx, cy) = tilted.transform_point(270.0, 110.0);
    assert_approx(cx, 270.0, 1e-4);
    assert_approx(cy, 110.0, 1e-4);
    let (top_l_x, _) = tilted.transform_point(170.0, 30.0);
    let (bot_l_x, _) = tilted.transform_point(170.0, 190.0);
    // Perspective foreshortening makes one horizontal edge narrower than the other
    assert!((top_l_x - bot_l_x).abs() > 5.0);

    // Exact 4-point quad-to-quad homography
    let src = [(0.0, 0.0), (100.0, 0.0), (100.0, 60.0), (0.0, 60.0)];
    let dst = [(40.0, 20.0), (180.0, 25.0), (210.0, 110.0), (15.0, 105.0)];
    let h = Matrix3::quad_to_quad(src, dst).expect("valid trapezoid homography");
    assert!(h.is_projective());
    for i in 0..4 {
        let (dx, dy) = h.transform_point(src[i].0, src[i].1);
        assert_approx(dx, dst[i].0, 1e-3);
        assert_approx(dy, dst[i].1, 1e-3);
    }

    // Degenerate collinear destination quad must return None
    let bad = [(0.0, 0.0), (10.0, 0.0), (20.0, 0.0), (30.0, 0.0)];
    assert!(Matrix3::quad_to_quad(src, bad).is_none());
}

#[test]
fn test_compute_image_deltas_exact_stock_formulas() {
    let sw = 64.0f32;
    let sh = 32.0f32;
    let id = Matrix3::identity();

    // Point filter: pixel (i, j) maps to (i + 0.5) / sw, (j + 0.5) / sh
    let dp = compute_image_deltas(FilterMode::Point, &id, sw, sh).unwrap();
    assert_approx(dp.u0 * sw, 0.5, 1e-6);
    assert_approx(dp.v0 * sh, 0.5, 1e-6);
    assert_approx(dp.w0, 1.0, 1e-6);
    assert_approx(dp.ux * sw, 1.0, 1e-6);
    assert_approx(dp.vy * sh, 1.0, 1e-6);

    // Linear filter (1D horizontal): -0.5 shift on U only, V stays at +0.5
    let dl = compute_image_deltas(FilterMode::Linear, &id, sw, sh).unwrap();
    assert_approx(dl.u0 * sw, 0.0, 1e-6);
    assert_approx(dl.v0 * sh, 0.5, 1e-6);

    // BiLinear filter (2D): -0.5 shift on both U and V
    let db = compute_image_deltas(FilterMode::BiLinear, &id, sw, sh).unwrap();
    assert_approx(db.u0 * sw, 0.0, 1e-6);
    assert_approx(db.v0 * sh, 0.0, 1e-6);

    // Gaussian matches Point branch per Stock 0x10477930
    let dg = compute_image_deltas(FilterMode::Gaussian, &id, sw, sh).unwrap();
    assert_eq!(dg, dp);

    // Projective verification: evaluate hardware formula at transformed center of source
    let src = [(0.0, 0.0), (sw, 0.0), (sw, sh), (0.0, sh)];
    let dst = [(12.0, 8.0), (140.0, 14.0), (156.0, 90.0), (4.0, 84.0)];
    let h = Matrix3::quad_to_quad(src, dst).unwrap();
    let d_proj = compute_image_deltas(FilterMode::Point, &h, sw, sh).unwrap();
    let (cx, cy) = h.transform_point(sw * 0.5, sh * 0.5);
    let i = cx - 0.5;
    let j = cy - 0.5;
    let w = d_proj.w0 + i * d_proj.wx + j * d_proj.wy;
    let u_px = (d_proj.u0 + i * d_proj.ux + j * d_proj.uy) * sw / w;
    let v_px = (d_proj.v0 + i * d_proj.vx + j * d_proj.vy) * sh / w;
    assert_approx(u_px, sw * 0.5, 1e-3);
    assert_approx(v_px, sh * 0.5, 1e-3);
}

// ============================================================================
// path.rs tests
// ============================================================================

#[test]
fn test_path_vlc_encoding_and_bounds() {
    let mut p = PathBuf::<64>::new();
    p.move_to(10.0, 20.0)
        .line_to(50.0, 20.0)
        .quad_to(60.0, 35.0, 50.0, 50.0)
        .cubic_to(35.0, 60.0, 25.0, 60.0, 10.0, 50.0)
        .close()
        .finish();
    assert!(!p.is_overflowed());
    assert!(p.is_finished());
    // Calling finish() twice is idempotent
    let len_before = p.len_words();
    p.finish();
    assert_eq!(p.len_words(), len_before);

    let w = p.as_words();
    assert_eq!(w[0], VLC_OP_MOVE);
    assert_eq!(w[1], 10.0f32.to_bits());
    assert_eq!(w[2], 20.0f32.to_bits());
    assert_eq!(w[3], VLC_OP_LINE);
    assert_eq!(w[6], VLC_OP_QUAD);
    assert_eq!(w[11], VLC_OP_CUBIC);
    assert_eq!(w[18], VLC_OP_CLOSE);
    assert_eq!(w[19], VLC_OP_END);
    assert_eq!(w.len(), 20);

    let b = p.bounds().unwrap();
    assert_approx(b.min_x, 10.0, 1e-6);
    assert_approx(b.min_y, 20.0, 1e-6);
    assert_approx(b.max_x, 60.0, 1e-6);
    assert_approx(b.max_y, 60.0, 1e-6);
}

#[test]
fn test_path_primitives_and_overflow_safety() {
    let mut p = PathBuf::<256>::new();
    p.add_rounded_rect_stroke(10.0, 20.0, 100.0, 60.0, 12.0, 3.0)
        .finish();
    assert!(!p.is_overflowed());
    let b = p.bounds().unwrap();
    assert_approx(b.min_x, 10.0, 1e-5);
    assert_approx(b.min_y, 20.0, 1e-5);
    assert_approx(b.max_x, 110.0, 1e-5);
    assert_approx(b.max_y, 80.0, 1e-5);

    p.clear();
    p.add_circle_stroke(100.0, 80.0, 30.0, 4.0).finish();
    assert!(!p.is_overflowed());
    let b = p.bounds().unwrap();
    assert_approx(b.min_x, 68.0, 1e-4);
    assert_approx(b.max_x, 132.0, 1e-4);
    assert_approx(b.min_y, 48.0, 1e-4);
    assert_approx(b.max_y, 112.0, 1e-4);

    p.clear();
    p.add_arc_stroke(50.0, 50.0, 20.0, 0.0, FRAC_PI_2, 4.0).finish();
    assert!(!p.is_overflowed());
    assert!(p.len_words() > 10);

    p.clear();
    p.add_line_stroke(0.0, 0.0, 40.0, 0.0, 6.0, true).finish();
    assert!(!p.is_overflowed());
    let b = p.bounds().unwrap();
    assert_approx(b.min_x, -3.0, 1e-4);
    assert_approx(b.max_x, 43.0, 1e-4);
    assert_approx(b.min_y, -3.0, 1e-4);
    assert_approx(b.max_y, 3.0, 1e-4);

    p.clear();
    p.add_polyline_stroke(&[(0.0, 0.0), (20.0, 10.0), (40.0, 0.0)], 2.0, true)
        .finish();
    assert!(!p.is_overflowed());

    p.clear();
    p.add_beveled_segment(10.0, 20.0, 30.0, 6.0, true).finish();
    assert!(!p.is_overflowed());
    let b = p.bounds().unwrap();
    assert_approx(b.min_x, 10.0, 1e-5);
    assert_approx(b.max_x, 40.0, 1e-5);
    assert_approx(b.min_y, 20.0, 1e-5);
    assert_approx(b.max_y, 26.0, 1e-5);

    // Overflowing tiny PathBuf never panics and marks overflowed()
    let mut tiny = PathBuf::<4>::new();
    tiny.add_rect(0.0, 0.0, 10.0, 10.0).finish();
    assert!(tiny.is_overflowed());
}

// ============================================================================
// cmdbuf.rs tests
// ============================================================================

#[test]
fn test_tess_config_exact_stock_formula() {
    let cfg = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);
    assert_eq!(cfg.ts_size_b, 1024);
    assert_eq!(cfg.ts_size_a, 28_672);
    assert_eq!(cfg.total_bytes, GPU_TESS_BYTES as u32);
    assert_eq!(cfg.tess_w_h, 2); // 544 & 0x7F = 32 != 0 -> 64-wide

    let cfg_128 = TessConfig::for_dimensions(256, 32);
    assert_eq!(cfg_128.tess_w_h, 3); // 256 & 0x7F == 0 -> 128-wide
    assert_eq!(cfg_128.total_bytes, 0x2000); // clamped to minimum 8 KiB
}

#[test]
fn test_cmdbuf_packets_and_recovery_flush() {
    let mut cb = CommandBuffer::<64>::new();
    cb.encode_recovery_flush().unwrap();
    assert_eq!(
        cb.as_words(),
        &[
            CMD_STATE | (1 << 16) | state::FLUSH,
            0x11,
            CMD_SEMAPHORE | 0x07,
            0,
            CMD_STALL | 0x07,
            0,
            CMD_END,
            0
        ]
    );
    assert_eq!(cb.units(), 4);

    // Test odd/even state batch NOP padding
    cb.reset();
    cb.push_states(state::DST_CFG, &[6, 0x2110_0000, 576, (220 << 16) | 540])
        .unwrap();
    assert_eq!(cb.len_words(), 6);
    assert_eq!(cb.as_words()[5], CMD_NOP);

    cb.push_states(state::IMG_BASE_U, &[1, 2, 3]).unwrap();
    assert_eq!(cb.len_words(), 10); // 1 header + 3 vals = 4 words (no NOP)

    cb.push_path_data(&[VLC_OP_MOVE, 0, 0, VLC_OP_END]).unwrap();
    assert_eq!(cb.as_words()[10], CMD_DATA | 2);
    assert_eq!(cb.len_words(), 16);

    // Odd word count path pads to QWORD boundary with VLC_OP_END (0)
    cb.push_path_data(&[VLC_OP_MOVE, 0, 0]).unwrap();
    assert_eq!(cb.as_words()[16], CMD_DATA | 2);
    assert_eq!(cb.as_words()[21], VLC_OP_END);
    assert_eq!(cb.len_words(), 22);
}

#[test]
fn test_cmdbuf_draw_path_gradient_clear_blit() {
    let target = SurfaceDesc {
        bus_addr: 0x2110_0000,
        width: 540,
        height: 220,
        stride: 576,
        format: TargetFormat::L8,
    };
    let tess = TessConfig::for_dimensions(540, 220);
    let mut cb = CommandBuffer::<512>::new();

    // 1. Init tessellation
    cb.encode_init_tessellation(0x2112_0000, &tess).unwrap();
    let init_writes = parse_state_writes(cb.as_words());
    assert!(init_writes.contains(&(state::TESS_BASE1, 0x2112_0000)));
    assert!(init_writes.contains(&(state::TESS_SIZE1, 28_672)));
    assert!(init_writes.contains(&(state::TESS_BASE2, 0x2112_0000 + 28_672)));
    assert!(init_writes.contains(&(state::TESS_SIZE2, 1024)));
    assert!(init_writes.contains(&(state::COLOR_KEY7, 0)));

    // 2. Full clear (op = 4, L8 Y|(Y<<24))
    cb.reset();
    cb.encode_clear(&target, Rgba8::from_gray_alpha(0x80, 255), None)
        .unwrap();
    let clr_writes = parse_state_writes(cb.as_words());
    assert!(clr_writes.contains(&(state::CTRL, 4)));
    assert!(clr_writes.contains(&(state::COLOR, 0x8000_0080)));
    assert!(clr_writes.contains(&(state::FLUSH, 0x11)));

    // 3. Partial rect clear (op = 1)
    cb.reset();
    cb.encode_clear(
        &target,
        Rgba8::from_gray_alpha(0x40, 255),
        Some(Rect::new(10, 20, 30, 40)),
    )
    .unwrap();
    let sub_writes = parse_state_writes(cb.as_words());
    assert!(sub_writes.contains(&(state::CTRL, 1)));

    // 4. Solid vector path draw
    cb.reset();
    let mut path = PathBuf::<32>::new();
    path.add_rect(10.0, 20.0, 100.0, 50.0).finish();
    let drew = cb
        .encode_draw_path(
            &target,
            &tess,
            &path,
            &Matrix3::translate(5.0, 10.0),
            0xFFFF_FFFF,
            FillRule::EvenOdd,
            Quality::High16x,
            BlendMode::SrcOver,
            None,
        )
        .unwrap();
    assert!(drew);
    let draw_writes = parse_state_writes(cb.as_words());
    assert!(draw_writes.contains(&(state::CTRL, 2 | (1 << 8))));
    let expected_path_cfg = (Quality::High16x as u32)
        | ((FillRule::EvenOdd as u32) << 4)
        | ((PathFormat::Fp32 as u32) << 20)
        | (1 << 24)
        | (1 << 25);
    assert!(draw_writes.contains(&(state::PATH_CFG, expected_path_cfg)));
    assert!(draw_writes.contains(&(state::PATH_SCALE, 1.0f32.to_bits())));
    assert!(draw_writes.contains(&(state::PATH_BIAS, 0.0f32.to_bits())));
    assert!(draw_writes.contains(&(state::FLUSH, 0x0001_1000)));
    assert!(draw_writes.contains(&(state::TESS_BLOCKS, 448)));
    assert!(draw_writes.contains(&(state::TESS_ORIGIN, (30 << 16) | 15)));
    assert!(draw_writes.contains(&(state::TESS_SIZE, (50 << 16) | 100)));
    assert_eq!(draw_writes.last().copied(), Some((state::PATH_CFG, 0)));

    // Off-screen path skips cleanly without emitting commands
    cb.reset();
    let off = cb
        .encode_draw_path(
            &target,
            &tess,
            &path,
            &Matrix3::translate(600.0, 0.0),
            0xFFFF_FFFF,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
            None,
        )
        .unwrap();
    assert!(!off);
    assert_eq!(cb.len_words(), 0);

    // 5. Linear gradient draw checks PAINT_TYPE=1 (1<<24), IMAGE_MODE=1 (1<<12)
    cb.reset();
    let ramp = SourceDesc {
        bus_addr: 0x2113_0000,
        width: 256,
        height: 1,
        stride: 256,
        format: SourceFormat::L8,
        premultiplied: true,
    };
    let grad_mat = Matrix3::scale(100.0 / 256.0, 1.0);
    let drew_grad = cb
        .encode_draw_linear_gradient(
            &target,
            &tess,
            &path,
            &Matrix3::identity(),
            &ramp,
            &grad_mat,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
            None,
        )
        .unwrap();
    assert!(drew_grad);
    let grad_writes = parse_state_writes(cb.as_words());
    assert!(grad_writes.contains(&(state::CTRL, 2 | (1 << 8) | (1 << 12) | (1 << 24))));
    assert!(grad_writes.contains(&(state::SRC_CFG, 0x0001_1100)));

    // 6. Blit checks rgb2l8 (bit 31) and src_premul (bit 24)
    cb.reset();
    let bgra_src = SourceDesc {
        bus_addr: 0x2114_0000,
        width: 64,
        height: 64,
        stride: 256,
        format: SourceFormat::Bgra8888,
        premultiplied: false,
    };
    let blitted = cb
        .encode_blit(
            &target,
            &bgra_src,
            Rect::new(0, 0, 64, 64),
            &Matrix3::perspective_tilt(32.0, 32.0, 0.25, 0.0, 0.1, 400.0),
            0xFFFF_FFFF,
            ImageMode::Normal,
            FilterMode::BiLinear,
            PatternPad::Color,
            BlendMode::SrcOver,
            None,
        )
        .unwrap();
    assert!(blitted);
    let blit_writes = parse_state_writes(cb.as_words());
    let expected_src_cfg = (SourceFormat::Bgra8888 as u32)
        | 0x100
        | ((FilterMode::BiLinear as u32) << 16)
        | (1 << 24)
        | (1 << 31);
    assert!(blit_writes.contains(&(state::SRC_CFG, expected_src_cfg)));

    // A8 atlas -> L8 target must NOT set rgb2l8 (bit 31), MUST set src_premul (bit 24) when !premultiplied
    cb.reset();
    let a8_src = SourceDesc {
        bus_addr: 0x2115_0000,
        width: 512,
        height: 90,
        stride: 512,
        format: SourceFormat::A8,
        premultiplied: false,
    };
    cb.encode_blit(
        &target,
        &a8_src,
        Rect::new(0, 0, 10, 20),
        &Matrix3::translate(20.0, 30.0),
        0xFFFF_FFFF,
        ImageMode::Multiply,
        FilterMode::Point,
        PatternPad::Color,
        BlendMode::SrcOver,
        None,
    )
    .unwrap();
    let a8_writes = parse_state_writes(cb.as_words());
    let expected_a8_cfg = (SourceFormat::A8 as u32) | 0x100 | (1 << 24);
    assert!(a8_writes.contains(&(state::SRC_CFG, expected_a8_cfg)));

    // Transactional overflow check: small cmdbuf remains unchanged on overflow
    let mut small = CommandBuffer::<20>::new();
    small.push_state(state::GLOBAL_ALPHA, 0).unwrap();
    let before = small.len_words();
    assert_eq!(
        small.encode_draw_path(
            &target,
            &tess,
            &path,
            &Matrix3::identity(),
            0xFFFF_FFFF,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
            None,
        ),
        Err(GpuError::CmdBufferOverflow)
    );
    assert_eq!(small.len_words(), before);
}

// ============================================================================
// font.rs tests
// ============================================================================

#[cfg(feature = "legacy-bitmap-font")]
#[test]
fn test_font_atlas_populate_and_metrics() {
    assert_eq!(FONT_ATLAS_WIDTH, 512);
    assert_eq!(FONT_ATLAS_HEIGHT, 120);
    assert_eq!(FONT_ATLAS_BYTES, 61_440);
    assert_eq!(ASCII_GLYPH_COUNT, 95);

    let mut atlas = FontAtlas::new();
    atlas.populate();
    let bytes = atlas.as_bytes();

    for font in [
        GpuFont::Small6x10,
        GpuFont::Medium9x15Bold,
        GpuFont::Large10x20,
    ] {
        let (cw, ch) = FontAtlas::char_metrics(font);
        assert!(cw > 0 && ch > 0);
        // Verify all 95 printable glyphs stay strictly within atlas bounds with a 1px zero guard band
        for code in 0x20u8..=0x7Eu8 {
            let (gx, gy, gw, gh) = FontAtlas::glyph_rect(font, code as char);
            assert_eq!((gw, gh), (cw, ch));
            assert!(gx >= 1 && gy >= 1);
            assert!((gx + gw + 1) as usize <= FONT_ATLAS_WIDTH);
            assert!((gy + gh + 1) as usize <= FONT_ATLAS_HEIGHT);

            let pad = FontAtlas::glyph_padded_src_rect(font, code as char);
            assert_eq!(pad, Rect::new(gx as i32 - 1, gy as i32 - 1, gw as i32 + 2, gh as i32 + 2));

            // Guard perimeter around every glyph must be 0x00 for bleed-free BiLinear subpixel sampling
            let top = (gy as usize - 1) * FONT_ATLAS_WIDTH;
            let bot = (gy as usize + gh as usize) * FONT_ATLAS_WIDTH;
            for x in (gx as usize - 1)..=(gx as usize + gw as usize) {
                assert_eq!(bytes[top + x], 0, "top guard non-zero for {font:?} code={code}");
                assert_eq!(bytes[bot + x], 0, "bot guard non-zero for {font:?} code={code}");
            }
            for y in (gy as usize)..(gy as usize + gh as usize) {
                let row = y * FONT_ATLAS_WIDTH;
                assert_eq!(bytes[row + gx as usize - 1], 0, "left guard non-zero for {font:?} code={code}");
                assert_eq!(bytes[row + gx as usize + gw as usize], 0, "right guard non-zero for {font:?} code={code}");
            }
        }

        // Space (' ') must be completely empty
        let (sx, sy, sw, sh) = FontAtlas::glyph_rect(font, ' ');
        let mut space_on = 0usize;
        for row in sy..(sy + sh) {
            for col in sx..(sx + sw) {
                if bytes[row as usize * FONT_ATLAS_WIDTH + col as usize] != 0 {
                    space_on += 1;
                }
            }
        }
        assert_eq!(space_on, 0, "space glyph must have 0 lit pixels");

        // Visible glyphs ('A', '0', 'M', '~') must have lit opaque (0xFF) pixels
        for sample in ['A', '0', 'M', '~'] {
            let (gx, gy, gw, gh) = FontAtlas::glyph_rect(font, sample);
            let mut lit = 0usize;
            for row in gy..(gy + gh) {
                for col in gx..(gx + gw) {
                    let v = bytes[row as usize * FONT_ATLAS_WIDTH + col as usize];
                    assert!(v == 0 || v == 0xFF);
                    if v == 0xFF {
                        lit += 1;
                    }
                }
            }
            assert!(lit > 4, "glyph '{sample}' in {font:?} should have lit pixels");
        }
    }

    assert_eq!(GpuFont::Large10x20.measure_text("12:34"), (50, 20));
    assert_eq!(
        FontAtlas::glyph_rect(GpuFont::Small6x10, '€'),
        FontAtlas::glyph_rect(GpuFont::Small6x10, '?')
    );
}

// ============================================================================
// pack.rs tests
// ============================================================================

#[test]
fn test_pack_l8_to_gray4_none_and_bayer2x2() {
    // 8x4 test with 2-byte left and right margins (stride = 2 + 4 + 2 = 8)
    let mut l8 = [0u8; 8 * 4];
    let mut g4 = [0xFFu8; 8 * 4]; // pre-fill with 0xFF to prove margins get cleared!

    // Row 0: [0x10, 0x20, 0x30, 0x40, 0xA0, 0xB0, 0xE0, 0xF0]
    for (x, v) in [0x10u8, 0x20, 0x30, 0x40, 0xA0, 0xB0, 0xE0, 0xF0]
        .iter()
        .enumerate()
    {
        l8[x] = *v;
    }
    pack_l8_to_gray4(&l8, 8, &mut g4, 8, 2, 8, 4, DitherMode::None);
    assert_eq!(&g4[0..2], &[0, 0]);
    assert_eq!(&g4[2..6], &[0x12, 0x34, 0xAB, 0xEF]);
    assert_eq!(&g4[6..8], &[0, 0]);

    // Bayer 2x2: pure black stays 0, pure white stays 15, luma=8 yields exact 50% checkerboard
    l8.fill(8);
    g4.fill(0xAA);
    pack_l8_to_gray4(&l8, 8, &mut g4, 8, 2, 8, 4, DitherMode::Bayer2x2);
    // Even rows: [0, 8] -> (8+0)>>4 = 0, (8+8)>>4 = 1 => 0x01
    // Odd  rows: [12, 4] -> (8+12)>>4 = 1, (8+4)>>4 = 0 => 0x10
    assert_eq!(&g4[2..6], &[0x01, 0x01, 0x01, 0x01]);
    assert_eq!(&g4[8 + 2..8 + 6], &[0x10, 0x10, 0x10, 0x10]);
    assert_eq!(&g4[0..2], &[0, 0]);
    assert_eq!(&g4[6..8], &[0, 0]);

    // Pure black = 0 must never produce noise under Bayer2x2 or Round
    l8.fill(0);
    pack_l8_to_gray4(&l8, 8, &mut g4, 8, 2, 8, 4, DitherMode::Bayer2x2);
    assert!(g4.iter().all(|&b| b == 0));

    // Round mode: exact native 16-level per-pixel rounding (zero halftone dots on flat fills)
    for v in 0u8..=255u8 {
        let expected = ((v as u32 * 15 + 127) / 255) as u8;
        let expected_byte = (expected << 4) | expected;
        let row_in = [v; 8];
        let mut row_out = [0xAAu8; 8];
        pack_l8_to_gray4(&row_in, 8, &mut row_out, 8, 2, 8, 1, DitherMode::Round);
        assert_eq!(&row_out[0..2], &[0, 0]);
        assert_eq!(
            &row_out[2..6],
            &[expected_byte; 4],
            "DitherMode::Round mismatch at luma={v}"
        );
        assert_eq!(&row_out[6..8], &[0, 0]);
    }

    // Full 540x220 production viewport size (576 stride -> 302 stride, 16B margins)
    let mut full_l8 = std::vec![0u8; GPU_L8_STRIDE * GPU_VIEWPORT_H];
    let mut full_g4 = std::vec![0xFFu8; 302 * GPU_VIEWPORT_H];
    for y in 0..GPU_VIEWPORT_H {
        for x in 0..GPU_VIEWPORT_W {
            full_l8[y * GPU_L8_STRIDE + x] = ((x + y) & 0xFF) as u8;
        }
    }
    for mode in [DitherMode::None, DitherMode::Round, DitherMode::Bayer2x2] {
        full_g4.fill(0xFF);
        pack_l8_to_gray4(
            &full_l8,
            GPU_L8_STRIDE,
            &mut full_g4,
            302,
            16,
            GPU_VIEWPORT_W,
            GPU_VIEWPORT_H,
            mode,
        );
        for y in 0..GPU_VIEWPORT_H {
            let row = &full_g4[y * 302..(y + 1) * 302];
            assert!(row[..16].iter().all(|&b| b == 0));
            assert!(row[286..302].iter().all(|&b| b == 0));
        }
    }
}

// ============================================================================
// canvas.rs (Gpu25DRecorder) tests
// ============================================================================

#[test]
fn test_gpu_25d_recorder_full_frame_flow() {
    let mut cmd_buf = CommandBuffer::<4096>::new();
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let ramp_addrs: [u32; GPU_GRAD_SLOTS] =
        core::array::from_fn(|i| 0x2113_0000 + (i as u32) * 0x100);
    let target = SurfaceDesc {
        bus_addr: 0x2110_0000,
        width: 540,
        height: 220,
        stride: 576,
        format: TargetFormat::L8,
    };
    let tess = TessConfig::for_dimensions(540, 220);

    let rec = Gpu25DRecorder::new(&mut cmd_buf, &mut ramps, ramp_addrs, target, tess);
    #[cfg(feature = "legacy-bitmap-font")]
    let rec = rec.with_font_source(SourceDesc {
        bus_addr: 0x2114_0000,
        width: FONT_ATLAS_WIDTH as u16,
        height: FONT_ATLAS_HEIGHT as u16,
        stride: FONT_ATLAS_WIDTH as u32,
        format: SourceFormat::A8,
        premultiplied: false,
    });
    let mut rec = rec;
    rec.begin_frame(4.35, -2.65);
    assert_approx(rec.offset().0, 4.35, 1e-6);
    assert_approx(rec.offset().1, -2.65, 1e-6);
    rec.clear(0).unwrap();
    rec.fill_rounded_rect(20.0, 20.0, 200.0, 80.0, 12.0, 60, 255)
        .unwrap();
    rec.stroke_rounded_rect(20.0, 20.0, 200.0, 80.0, 12.0, 2.0, 255, 255)
        .unwrap();
    rec.fill_circle(350.0, 100.0, 30.0, 180, 200).unwrap();
    rec.stroke_arc(350.0, 100.0, 42.0, -FRAC_PI_2, PI, 4.0, 255, 255)
        .unwrap();
    rec.stroke_line(10.0, 180.0, 500.0, 180.0, 2.0, true, 140, 255)
        .unwrap();
    rec.fill_triangle(450.0, 40.0, 480.0, 90.0, 420.0, 90.0, 220, 255)
        .unwrap();

    // Linear gradient fills all 4 ramp slots cleanly; 5th returns CmdBufferOverflow until flushed
    let mut gp = PathBuf::<32>::new();
    gp.add_rect(0.0, 0.0, 120.0, 30.0).finish();
    for slot in 0..GPU_GRAD_SLOTS {
        rec.fill_path_linear_gradient(
            &gp,
            &Matrix3::translate(10.0, 120.0),
            (0.0, 0.0),
            (120.0, 0.0),
            0,
            255,
            255,
            255,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
        .unwrap();
        assert_eq!(rec.grad_slots_used(), slot + 1);
    }
    assert_eq!(
        rec.fill_path_linear_gradient(
            &gp,
            &Matrix3::translate(10.0, 120.0),
            (0.0, 0.0),
            (120.0, 0.0),
            0,
            255,
            255,
            255,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        ),
        Err(GpuError::CmdBufferOverflow)
    );

    // Axis-aligned and 2.5D perspective text (legacy bitmap font feature)
    #[cfg(feature = "legacy-bitmap-font")]
    {
        rec.draw_text(
            GpuFont::Medium9x15Bold,
            "HUD 2.5D",
            270.0,
            24.0,
            255,
            255,
            TextAlign::Center,
        )
        .unwrap();
        let tilt = Matrix3::translate(200.0, 140.0)
            .mul(&Matrix3::perspective_tilt(40.0, 10.0, 0.2, 0.05, -0.1, 450.0));
        rec.draw_text_transformed(GpuFont::Large10x20, "TILT", &tilt, 255, 220)
            .unwrap();
    }

    // Batched A8 glyph run (TrueType streaming atlas path)
    let a8_atlas = SourceDesc {
        bus_addr: 0x2114_0000,
        width: 512,
        height: 256,
        stride: 512,
        format: SourceFormat::A8,
        premultiplied: false,
    };
    let quads = [
        A8GlyphQuad { src_x: 0, src_y: 0, src_w: 18, src_h: 18, dst_x: 100.0, dst_y: 40.0 },
        A8GlyphQuad { src_x: 24, src_y: 0, src_w: 18, src_h: 18, dst_x: 118.0, dst_y: 40.0 },
        A8GlyphQuad { src_x: 48, src_y: 0, src_w: 12, src_h: 18, dst_x: 136.0, dst_y: 40.0 },
    ];
    assert_eq!(rec.draw_a8_glyph_run(&a8_atlas, &quads, 255, 255).unwrap(), 3);

    rec.finish_commands().unwrap();
    assert!(rec.draw_calls() >= 18);
    // Validate entire recorded command buffer packet framing
    let writes = parse_state_writes(rec.cmd_buf().as_words());
    assert!(!writes.is_empty());
    // Ramp 0 must smoothly span 0..=255
    assert_eq!(ramps[0][0], 0);
    assert_eq!(ramps[0][128], 128);
    assert_eq!(ramps[0][255], 255);
}

#[test]
fn test_stereo_patch_exact_equivalence_and_tiled_pack() {
    use crate::cmdbuf::StereoTrack;
    use crate::pack::pack_l8_to_gray4_tiled;

    let target = SurfaceDesc {
        bus_addr: 0x2110_0000,
        width: 540,
        height: 220,
        stride: 576,
        format: TargetFormat::L8,
    };
    let tess = TessConfig::for_dimensions(540, 220);
    let a8_atlas = SourceDesc {
        bus_addr: 0x2114_0000,
        width: 512,
        height: 256,
        stride: 512,
        format: SourceFormat::A8,
        premultiplied: false,
    };
    let quads = [
        A8GlyphQuad { src_x: 0, src_y: 0, src_w: 18, src_h: 18, dst_x: 100.0, dst_y: 60.0 },
        A8GlyphQuad { src_x: 24, src_y: 0, src_w: 18, src_h: 18, dst_x: 118.0, dst_y: 60.0 },
        A8GlyphQuad { src_x: 48, src_y: 0, src_w: 14, src_h: 18, dst_x: 136.0, dst_y: 60.0 },
    ];
    let ramp_addrs: [u32; GPU_GRAD_SLOTS] =
        core::array::from_fn(|i| 0x2113_0000 + (i as u32) * 0x100);

    // Record Left eye (+dx) with StereoTrack, then patch in-place to Right eye (-dx)
    let mut cmd_patched = CommandBuffer::<4096>::new();
    let mut ramps_l = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut track = StereoTrack::new();
    track.reset(true);
    {
        let rec = Gpu25DRecorder::new(
            &mut cmd_patched,
            &mut ramps_l,
            ramp_addrs,
            target,
            tess,
        )
        .with_stereo_track(&mut track);
        #[cfg(feature = "legacy-bitmap-font")]
        let mut rec = rec.with_font_source(SourceDesc {
            bus_addr: 0x2114_0000,
            width: FONT_ATLAS_WIDTH as u16,
            height: FONT_ATLAS_HEIGHT as u16,
            stride: FONT_ATLAS_WIDTH as u32,
            format: SourceFormat::A8,
            premultiplied: false,
        });
        #[cfg(not(feature = "legacy-bitmap-font"))]
        let mut rec = rec;

        rec.begin_frame(0.0, 0.0);
        rec.clear(0).unwrap();
        rec.set_offset(4.0, 0.0);
        rec.set_clip(Some(Rect::new(16, 20, 508, 180)));
        rec.fill_rect(30.0, 40.0, 120.0, 8.0, 255, 255).unwrap();
        rec.stroke_rounded_rect(28.0, 46.0, 266.0, 134.0, 10.0, 1.25, 187, 255)
            .unwrap();
        rec.draw_a8_glyph_run(&a8_atlas, &quads, 255, 255).unwrap();
        #[cfg(feature = "legacy-bitmap-font")]
        rec.draw_text(
            GpuFont::Small6x10,
            "60.0 FPS",
            100.0,
            60.0,
            255,
            255,
            TextAlign::Left,
        )
        .unwrap();
        let mut gp = PathBuf::<32>::new();
        gp.add_rect(40.0, 100.0, 100.0, 10.0).finish();
        rec.fill_path_linear_gradient(
            &gp,
            &Matrix3::identity(),
            (40.0, 100.0),
            (140.0, 100.0),
            68,
            255,
            255,
            255,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
        .unwrap();
        rec.finish_commands().unwrap();
    }
    assert!(track.valid);
    assert!(track.patch_len > 0);
    track.apply_to_cmdbuf(&mut cmd_patched);

    // Record Right eye (-dx) directly from scratch and compare every command word!
    let mut cmd_direct = CommandBuffer::<4096>::new();
    let mut ramps_r = [[0u8; 256]; GPU_GRAD_SLOTS];
    {
        let rec = Gpu25DRecorder::new(
            &mut cmd_direct,
            &mut ramps_r,
            ramp_addrs,
            target,
            tess,
        );
        #[cfg(feature = "legacy-bitmap-font")]
        let mut rec = rec.with_font_source(SourceDesc {
            bus_addr: 0x2114_0000,
            width: FONT_ATLAS_WIDTH as u16,
            height: FONT_ATLAS_HEIGHT as u16,
            stride: FONT_ATLAS_WIDTH as u32,
            format: SourceFormat::A8,
            premultiplied: false,
        });
        #[cfg(not(feature = "legacy-bitmap-font"))]
        let mut rec = rec;

        rec.begin_frame(0.0, 0.0);
        rec.clear(0).unwrap();
        rec.set_offset(-4.0, 0.0);
        rec.set_clip(Some(Rect::new(16, 20, 508, 180)));
        rec.fill_rect(30.0, 40.0, 120.0, 8.0, 255, 255).unwrap();
        rec.stroke_rounded_rect(28.0, 46.0, 266.0, 134.0, 10.0, 1.25, 187, 255)
            .unwrap();
        rec.draw_a8_glyph_run(&a8_atlas, &quads, 255, 255).unwrap();
        #[cfg(feature = "legacy-bitmap-font")]
        rec.draw_text(
            GpuFont::Small6x10,
            "60.0 FPS",
            100.0,
            60.0,
            255,
            255,
            TextAlign::Left,
        )
        .unwrap();
        let mut gp = PathBuf::<32>::new();
        gp.add_rect(40.0, 100.0, 100.0, 10.0).finish();
        rec.fill_path_linear_gradient(
            &gp,
            &Matrix3::identity(),
            (40.0, 100.0),
            (140.0, 100.0),
            68,
            255,
            255,
            255,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
        .unwrap();
        rec.finish_commands().unwrap();
    }
    assert_eq!(cmd_patched.len_words(), cmd_direct.len_words());
    for (idx, (&pw, &dw)) in cmd_patched
        .as_words()
        .iter()
        .zip(cmd_direct.as_words().iter())
        .enumerate()
    {
        if pw != dw {
            let pf = f32::from_bits(pw);
            let df = f32::from_bits(dw);
            assert!(
                (pf - df).abs() < 1e-5,
                "word {} mismatch: patched=0x{:08X} ({}) vs direct=0x{:08X} ({})",
                idx,
                pw,
                pf,
                dw,
                df
            );
        }
    }

    // Verify pack_l8_to_gray4_tiled matches full pack_l8_to_gray4 bit-for-bit across all 220 rows,
    // on BOTH 16-byte aligned production stride (304) and unaligned fallback stride (302),
    // including right-edge tiles 32 (`512..528`) & 33 (`528..540`) and ghost-clearing!
    for stride in [304usize, 302usize] {
        let mut l8 = vec![0u8; GPU_L8_STRIDE * GPU_VIEWPORT_H];
        let mut cur_tiles = [0u64; GPU_VIEWPORT_H];
        let mut prev_tiles = [crate::ALL_TILES_MASK; GPU_VIEWPORT_H];
        let mut g4_tiled = vec![0u8; stride * GPU_VIEWPORT_H];
        let mut g4_ref = vec![0u8; stride * GPU_VIEWPORT_H];

        // Frame 1: draw across left, middle, and right-edge tiles 32 & 33 on even & odd rows
        for y in [0usize, 1, 55, 56, 219] {
            for x in [0usize, 1, 15, 16, 31, 32, 269, 270, 512, 513, 527, 528, 538, 539] {
                l8[y * GPU_L8_STRIDE + x] = ((y * 17 + x * 31) & 0xFF) as u8;
                cur_tiles[y] |= 1u64 << (x >> 4);
            }
        }
        pack_l8_to_gray4_tiled(
            &l8,
            GPU_L8_STRIDE,
            &mut g4_tiled,
            stride,
            16,
            GPU_VIEWPORT_W,
            GPU_VIEWPORT_H,
            DitherMode::Round,
            &cur_tiles,
            &mut prev_tiles,
        );
        pack_l8_to_gray4(
            &l8,
            GPU_L8_STRIDE,
            &mut g4_ref,
            stride,
            16,
            GPU_VIEWPORT_W,
            GPU_VIEWPORT_H,
            DitherMode::Round,
        );
        assert_eq!(g4_tiled, g4_ref, "mismatch for stride {}", stride);

        // Frame 2: erase everything -> must clear stale pixels cleanly with zero ghosting
        l8.fill(0);
        let empty_tiles = [0u64; GPU_VIEWPORT_H];
        pack_l8_to_gray4_tiled(
            &l8,
            GPU_L8_STRIDE,
            &mut g4_tiled,
            stride,
            16,
            GPU_VIEWPORT_W,
            GPU_VIEWPORT_H,
            DitherMode::Round,
            &empty_tiles,
            &mut prev_tiles,
        );
        assert!(g4_tiled.iter().all(|&b| b == 0));
        assert!(prev_tiles.iter().all(|&m| m == 0));
    }
}

/// Compute signed shoelace area (2× area) of a closed VLC path contour in Y-down screen space.
/// Positive (`> 0`) = clockwise (CW), matching `add_rect` and `add_circle`.
fn signed_area_vlc(words: &[u32]) -> f32 {
    let mut pts = std::vec::Vec::new();
    let mut i = 0;
    while i < words.len() {
        match words[i] {
            VLC_OP_END | VLC_OP_CLOSE => i += 1,
            VLC_OP_MOVE | VLC_OP_LINE => {
                pts.push((f32::from_bits(words[i + 1]), f32::from_bits(words[i + 2])));
                i += 3;
            }
            VLC_OP_QUAD => {
                pts.push((f32::from_bits(words[i + 3]), f32::from_bits(words[i + 4])));
                i += 5;
            }
            VLC_OP_CUBIC => {
                // Sample midpoint & endpoint so cubic caps reflect true winding
                let (x0, y0) = *pts.last().unwrap();
                let c1x = f32::from_bits(words[i + 1]);
                let c1y = f32::from_bits(words[i + 2]);
                let c2x = f32::from_bits(words[i + 3]);
                let c2y = f32::from_bits(words[i + 4]);
                let ex = f32::from_bits(words[i + 5]);
                let ey = f32::from_bits(words[i + 6]);
                let mx = 0.125 * x0 + 0.375 * c1x + 0.375 * c2x + 0.125 * ex;
                let my = 0.125 * y0 + 0.375 * c1y + 0.375 * c2y + 0.125 * ey;
                pts.push((mx, my));
                pts.push((ex, ey));
                i += 7;
            }
            other => panic!("unexpected VLC op {other:#x}"),
        }
    }
    let mut area2 = 0.0f32;
    for k in 0..pts.len() {
        let (x0, y0) = pts[k];
        let (x1, y1) = pts[(k + 1) % pts.len()];
        area2 += x0 * y1 - x1 * y0;
    }
    area2
}

#[test]
fn test_line_and_arc_stroke_cw_winding() {
    let mut p = PathBuf::<192>::new();
    p.add_rect(0.0, 0.0, 20.0, 10.0).finish();
    assert!(signed_area_vlc(p.as_words()) > 0.0, "add_rect must be CW (+)");

    p.clear();
    p.add_line_stroke(0.0, 0.0, 20.0, 0.0, 4.0, false).finish();
    assert!(
        signed_area_vlc(p.as_words()) > 0.0,
        "butt-cap add_line_stroke must be CW (+) in Y-down"
    );

    p.clear();
    p.add_line_stroke(0.0, 0.0, 20.0, 12.0, 4.0, true).finish();
    assert!(
        signed_area_vlc(p.as_words()) > 0.0,
        "round-cap add_line_stroke must be CW (+) in Y-down"
    );

    p.clear();
    p.add_arc_stroke(50.0, 50.0, 20.0, 0.0, FRAC_PI_2, 4.0).finish();
    let flat_arc_area = signed_area_vlc(p.as_words());
    assert!(
        flat_arc_area > 0.0,
        "positive add_arc_stroke must be CW (+)"
    );

    p.clear();
    p.add_arc_stroke(50.0, 50.0, 20.0, FRAC_PI_2, -FRAC_PI_2, 4.0)
        .finish();
    assert!(
        signed_area_vlc(p.as_words()) > 0.0,
        "negative-sweep add_arc_stroke must normalize to CW (+)"
    );

    p.clear();
    p.add_arc_stroke_capped(50.0, 50.0, 20.0, 0.0, FRAC_PI_2, 4.0, true)
        .finish();
    let capped_arc_area = signed_area_vlc(p.as_words());
    assert!(
        capped_arc_area > flat_arc_area,
        "round-capped add_arc_stroke_capped must be strictly CW (+) and larger than flat-capped ({capped_arc_area} vs {flat_arc_area})"
    );

    p.clear();
    p.add_arc_stroke_capped(50.0, 50.0, 20.0, FRAC_PI_2, -FRAC_PI_2, 4.0, true)
        .finish();
    assert!(
        signed_area_vlc(p.as_words()) > flat_arc_area,
        "negative-sweep round-capped add_arc_stroke_capped must normalize to CW (+)"
    );
}

#[test]
fn test_stereo_track_edge_and_clip_invalidation() {
    use crate::cmdbuf::StereoTrack;

    let target = SurfaceDesc {
        bus_addr: 0x2110_0000,
        width: 540,
        height: 220,
        stride: 576,
        format: TargetFormat::L8,
    };
    let tess = TessConfig::for_dimensions(540, 220);
    let ramp_addrs: [u32; GPU_GRAD_SLOTS] =
        core::array::from_fn(|i| 0x2113_0000 + (i as u32) * 0x100);
    let src = SourceDesc {
        bus_addr: 0x2118_0000,
        width: 64,
        height: 64,
        stride: 64,
        format: SourceFormat::L8,
        premultiplied: true,
    };

    // 1. Partially edge-clipped blit, path, linear gradient, glyph run, and opaque fill_rect
    //    (visible in BOTH eyes) MUST stay StereoTrack-valid (`R1`) AND match direct Right-eye
    //    command recording word-for-word (patching BOTH origin.x AND width/size)!
    let a8_atlas = SourceDesc {
        bus_addr: 0x2114_0000,
        width: 512,
        height: 256,
        stride: 512,
        format: SourceFormat::A8,
        premultiplied: false,
    };
    let clipped_quads = [
        A8GlyphQuad { src_x: 0, src_y: 0, src_w: 20, src_h: 18, dst_x: -6.0, dst_y: 120.0 },
        A8GlyphQuad { src_x: 24, src_y: 0, src_w: 20, src_h: 18, dst_x: 526.0, dst_y: 120.0 },
    ];
    let record_edge_clipped = |dx: f32,
                               cmd: &mut CommandBuffer<1024>,
                               ramps: &mut [[u8; 256]; GPU_GRAD_SLOTS],
                               stereo: Option<&mut StereoTrack>| {
        let mut rec = Gpu25DRecorder::new(cmd, ramps, ramp_addrs, target, tess);
        if let Some(st) = stereo {
            rec = rec.with_stereo_track(st);
        }
        rec.begin_frame(dx, 0.0);
        // Right-edge clipped blit (507..540 in L, 493..540 in R)
        rec.blit_25d(
            &src,
            Rect::new(0, 0, 64, 64),
            &Matrix3::translate(500.0, 40.0),
            255,
            255,
            ImageMode::Normal,
            FilterMode::BiLinear,
            BlendMode::SrcOver,
        )
        .unwrap();
        // Left-edge clipped vector path (-13..47 in L, -27..33 in R)
        rec.fill_rounded_rect(-20.0, 20.0, 60.0, 30.0, 6.0, 200, 255)
            .unwrap();
        // Right-edge clipped opaque integer fill_rect
        rec.fill_rect(510.0, 70.0, 60.0, 12.0, 220, 255).unwrap();
        // Left-edge clipped linear gradient path
        let mut gp = PathBuf::<32>::new();
        gp.add_rect(-18.0, 90.0, 64.0, 14.0).finish();
        rec.fill_path_linear_gradient(
            &gp,
            &Matrix3::identity(),
            (-18.0, 90.0),
            (46.0, 90.0),
            80,
            255,
            255,
            255,
            FillRule::NonZero,
            Quality::High16x,
            BlendMode::SrcOver,
        )
        .unwrap();
        // Edge-straddling TrueType glyph run (clipped on both left and right edges)
        rec.draw_a8_glyph_run(&a8_atlas, &clipped_quads, 255, 255)
            .unwrap();
        // Edge-fade Multiply blit + dark scrim must NOT pollute cur_tiles!
        rec.set_offset(0.0, 0.0);
        rec.blit_25d(
            &src,
            Rect::new(0, 0, 64, 64),
            &Matrix3::translate(0.0, 150.0),
            255,
            255,
            ImageMode::Normal,
            FilterMode::Linear,
            BlendMode::Multiply,
        )
        .unwrap();
        rec.fill_rounded_rect(0.0, 150.0, 64.0, 64.0, 4.0, 0, 180)
            .unwrap();
        rec.finish_commands().unwrap();
    };

    let mut cmd_patched = CommandBuffer::<1024>::new();
    let mut ramps_l = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut track = StereoTrack::new();
    track.reset(true);
    record_edge_clipped(7.0, &mut cmd_patched, &mut ramps_l, Some(&mut track));
    assert!(
        track.valid,
        "partially clipped primitives visible in both eyes must stay StereoTrack-valid!"
    );
    // Rows 150..214 only received BlendMode::Multiply and luma=0 dark scrim -> must stay clean (0)!
    for y in 150..214 {
        assert_eq!(
            track.cur_tiles[y], 0,
            "Multiply mask and black scrim must not mark row {y} dirty"
        );
    }
    track.apply_to_cmdbuf(&mut cmd_patched);
    // Right-eye dirty tiles must cover the expanded right-edge span (493..540 on row 50)
    // and left-edge span (0..33 on row 25)!
    assert_ne!(track.cur_tiles[50] & (1u64 << (493 >> 4)), 0);
    assert_ne!(track.cur_tiles[25] & 1u64, 0);
    for y in 150..214 {
        assert_eq!(track.cur_tiles[y], 0);
    }

    let mut cmd_direct = CommandBuffer::<1024>::new();
    let mut ramps_r = [[0u8; 256]; GPU_GRAD_SLOTS];
    record_edge_clipped(-7.0, &mut cmd_direct, &mut ramps_r, None);
    assert_eq!(cmd_patched.len_words(), cmd_direct.len_words());
    for (idx, (&pw, &dw)) in cmd_patched
        .as_words()
        .iter()
        .zip(cmd_direct.as_words().iter())
        .enumerate()
    {
        if pw != dw {
            let pf = f32::from_bits(pw);
            let df = f32::from_bits(dw);
            assert!(
                pf.is_finite() && df.is_finite() && (pf - df).abs() < 1e-5,
                "edge-clipped word {idx} mismatch: patched=0x{pw:08X} ({pf}) vs direct=0x{dw:08X} ({df})"
            );
        }
    }

    // 1b. Blit visible in Left eye (+7 -> 0..3) but completely culled in Right eye (-7 -> -14..-11)
    //     MUST invalidate StereoTrack!
    let mut cmd = CommandBuffer::<512>::new();
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    track.reset(true);
    {
        let mut rec = Gpu25DRecorder::new(&mut cmd, &mut ramps, ramp_addrs, target, tess)
            .with_stereo_track(&mut track);
        rec.begin_frame(7.0, 0.0);
        rec.blit_25d(
            &src,
            Rect::new(0, 0, 10, 10),
            &Matrix3::translate(-14.0, 40.0),
            255,
            255,
            ImageMode::Normal,
            FilterMode::BiLinear,
            BlendMode::SrcOver,
        )
        .unwrap();
    }
    assert!(
        !track.valid,
        "left-visible but right-culled blit must invalidate StereoTrack"
    );

    // 1c. Verify compute_dirty_row_span returns tight even-aligned bounds across cur | prev_l | prev_r
    let mut cur_t = [0u64; GPU_VIEWPORT_H];
    let mut prev_l = [0u64; GPU_VIEWPORT_H];
    let mut prev_r = [0u64; GPU_VIEWPORT_H];
    assert_eq!(crate::compute_dirty_row_span(&cur_t, &prev_l, &prev_r), (0, 2));
    cur_t[41] = 1;
    prev_l[180] = 1;
    prev_r[43] = 1;
    assert_eq!(
        crate::compute_dirty_row_span(&cur_t, &prev_l, &prev_r),
        (40, 142)
    );

    // 2. Shape culled off right edge in Left eye (+6 -> 542..562) that becomes visible in Right eye
    //    (-6 -> 530..550) MUST invalidate StereoTrack!
    cmd.reset();
    track.reset(true);
    {
        let mut rec = Gpu25DRecorder::new(&mut cmd, &mut ramps, ramp_addrs, target, tess)
            .with_stereo_track(&mut track);
        rec.begin_frame(6.0, 0.0);
        rec.fill_circle(546.0, 100.0, 10.0, 255, 255).unwrap();
    }
    assert!(
        !track.valid,
        "left-culled but right-visible circle must invalidate StereoTrack"
    );

    // 3. Vertically clipped shape that stays strictly inside screen-fixed horizontal clip bounds
    //    in BOTH eyes MUST remain valid for fast stereo replay!
    cmd.reset();
    track.reset(true);
    {
        let mut rec = Gpu25DRecorder::new(&mut cmd, &mut ramps, ramp_addrs, target, tess)
            .with_stereo_track(&mut track);
        rec.begin_frame(4.0, 0.0);
        rec.set_clip(Some(Rect::new(20, 40, 500, 140)));
        rec.fill_circle(270.0, 42.0, 12.0, 255, 255).unwrap();
    }
    assert!(
        track.valid,
        "vertically clipped shape within horizontal clip bounds must stay valid for stereo replay"
    );
}
