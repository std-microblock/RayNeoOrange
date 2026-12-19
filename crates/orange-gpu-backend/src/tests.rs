use std::path::{Path, PathBuf};
use std::vec::Vec;

use orange_font::{GlyphAtlas, TtfFont, measure_line};
use orange_gpu::cmdbuf::{CMD_NOP, CommandBuffer, StereoTrack, TessConfig};
use orange_gpu::{
    BlendMode, FilterMode, GPU_GRAD_SLOTS, GPU_L8_STRIDE, GPU_VIEWPORT_H, GPU_VIEWPORT_W,
    Gpu25DRecorder, ImageMode, Matrix3, SourceDesc, SourceFormat, SurfaceDesc, TargetFormat,
    compute_image_deltas, regs::state,
};
use orange_icons::{ALL_ICONS, Icon};
use orange_ui::{
    HitTable, ImuPointer, RectF, RenderBackend, StereoPainter, TextAlign, Tilt25D, VIEWPORT_CX,
    VIEWPORT_CY, VisualProps, depth, draw_center_focus_brackets, draw_minimal_battery,
    draw_progress_line, draw_ring_gauge, draw_status_pill_minimal, luma, widget_id,
};

use crate::{
    EDGE_FADE_WIDTH, EdgeFadeTex, Gc265Backend, GpuMaskTextures, RADIAL_MASK_BYTES,
    RADIAL_MASK_INNER_VAL, RADIAL_MASK_SIZE, RadialMaskTex,
};

const TARGET_ADDR: u32 = 0x2110_0000;
const ATLAS_ADDR: u32 = 0x2114_0000;
const RADIAL_ADDR: u32 = 0x2118_0000;
const EDGE_FADE_ADDR: u32 = 0x2118_1000;

fn find_font_file(rel_under_local: &str) -> PathBuf {
    let candidates = [
        Path::new(env!("CARGO_MANIFEST_DIR"))
            .join("../../../emulator/.local")
            .join(rel_under_local),
        PathBuf::from(r"D:\RayNeoOrange\emulator\.local").join(rel_under_local),
    ];
    for c in &candidates {
        if c.exists() {
            return c.clone();
        }
    }
    panic!(
        "Could not locate test font `{}` in {:?}",
        rel_under_local, candidates
    );
}

fn load_font_bytes(rel_under_local: &str) -> Vec<u8> {
    let p = find_font_file(rel_under_local);
    std::fs::read(&p).unwrap_or_else(|e| panic!("failed to read {}: {}", p.display(), e))
}

fn host_target() -> SurfaceDesc {
    SurfaceDesc {
        bus_addr: TARGET_ADDR,
        width: GPU_VIEWPORT_W as u16,
        height: GPU_VIEWPORT_H as u16,
        stride: GPU_L8_STRIDE as u32,
        format: TargetFormat::L8,
    }
}

fn dummy_font_src() -> SourceDesc {
    SourceDesc {
        bus_addr: ATLAS_ADDR,
        width: 512,
        height: 256,
        stride: 512,
        format: SourceFormat::A8,
        premultiplied: false,
    }
}

fn ramp_addrs() -> [u32; GPU_GRAD_SLOTS] {
    core::array::from_fn(|i| 0x2113_0000 + (i as u32) * 0x100)
}

/// Walk a GC265 command buffer validating 64-bit QWORD framing and returning every `(reg, val)` write.
fn parse_state_writes(words: &[u32]) -> Vec<(u32, u32)> {
    assert_eq!(words.len() % 2, 0, "command buffer must be QWORD-aligned");
    let mut writes = Vec::new();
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
                    assert_eq!(
                        words[i + 1 + n],
                        CMD_NOP,
                        "even STATE packet must pad with NOP"
                    );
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

#[test]
fn textures_alignment_footprint_and_profiles() {
    assert_eq!(core::mem::align_of::<RadialMaskTex>(), 64);
    assert_eq!(core::mem::size_of::<RadialMaskTex>(), RADIAL_MASK_BYTES);
    assert_eq!(RADIAL_MASK_BYTES, 4096);

    assert_eq!(core::mem::align_of::<EdgeFadeTex>(), 64);
    assert_eq!(core::mem::size_of::<EdgeFadeTex>(), EDGE_FADE_WIDTH);
    assert_eq!(EDGE_FADE_WIDTH, 64);

    assert_eq!(core::mem::align_of::<GpuMaskTextures>(), 64);
    assert_eq!(core::mem::size_of::<GpuMaskTextures>(), 4096 + 64);

    let bundle = Box::new(GpuMaskTextures::new_populated());
    assert_eq!(bundle.radial.as_ptr() as usize % 64, 0);
    assert_eq!(bundle.edge_fade.as_ptr() as usize % 64, 0);

    // Radial mask profile checks
    let rpx = bundle.radial.as_bytes();
    assert_eq!(rpx.len(), RADIAL_MASK_BYTES);

    // Center 4 pixels (r = sqrt(0.5^2 + 0.5^2) / 32 = 0.022 <= 0.06) must be exact 51 (20%)
    for &(x, y) in &[(31usize, 31usize), (31, 32), (32, 31), (32, 32)] {
        assert_eq!(
            rpx[y * RADIAL_MASK_SIZE + x],
            RADIAL_MASK_INNER_VAL,
            "center ({x},{y}) should be {RADIAL_MASK_INNER_VAL}"
        );
    }

    // Outer 2-pixel ring around all 4 edges must be exact 255 (seam-free bilinear multiply)
    for y in 0..RADIAL_MASK_SIZE {
        for x in 0..RADIAL_MASK_SIZE {
            if x <= 1 || x >= RADIAL_MASK_SIZE - 2 || y <= 1 || y >= RADIAL_MASK_SIZE - 2 {
                assert_eq!(
                    rpx[y * RADIAL_MASK_SIZE + x],
                    255,
                    "border ({x},{y}) must be 255"
                );
            }
        }
    }

    // Monotonic non-decreasing outward along +X radius from center with smooth intermediates
    let mut prev = rpx[32 * RADIAL_MASK_SIZE + 32];
    let mut intermediates = 0usize;
    for x in 32..RADIAL_MASK_SIZE {
        let v = rpx[32 * RADIAL_MASK_SIZE + x];
        assert!(v >= prev, "radial mask non-monotonic at x={x}: {v} < {prev}");
        if v > RADIAL_MASK_INNER_VAL && v < 255 {
            intermediates += 1;
        }
        prev = v;
    }
    assert!(
        intermediates >= 20,
        "expected smooth radial transition, got only {intermediates} intermediate steps"
    );

    let r_desc = bundle.radial.source_desc(RADIAL_ADDR);
    assert_eq!(r_desc.bus_addr, RADIAL_ADDR);
    assert_eq!(r_desc.width, 64);
    assert_eq!(r_desc.height, 64);
    assert_eq!(r_desc.stride, 64);
    assert_eq!(r_desc.format, SourceFormat::L8);

    // Edge fade ramp profile checks
    let epx = bundle.edge_fade.as_bytes();
    assert_eq!(epx[0], 0);
    assert_eq!(epx[1], 0);
    assert_eq!(epx[62], 255);
    assert_eq!(epx[63], 255);
    let mut e_prev = 0u8;
    let mut e_mid = 0usize;
    for (i, &v) in epx.iter().enumerate() {
        assert!(v >= e_prev, "edge fade non-monotonic at i={i}: {v} < {e_prev}");
        if v > 0 && v < 255 {
            e_mid += 1;
        }
        e_prev = v;
    }
    assert!(e_mid >= 50, "expected smooth edge ramp, got {e_mid}");

    let e_desc = bundle.edge_fade.source_desc(EDGE_FADE_ADDR);
    assert_eq!(e_desc.bus_addr, EDGE_FADE_ADDR);
    assert_eq!(e_desc.width, 64);
    assert_eq!(e_desc.height, 1);
    assert_eq!(e_desc.stride, 64);
    assert_eq!(e_desc.format, SourceFormat::L8);

    println!(
        "Footprints: RadialMaskTex={} B (align {}), EdgeFadeTex={} B (align {}), GpuMaskTextures={} B, Gc265Backend={} B, GpuIconSink={} B",
        core::mem::size_of::<RadialMaskTex>(),
        core::mem::align_of::<RadialMaskTex>(),
        core::mem::size_of::<EdgeFadeTex>(),
        core::mem::align_of::<EdgeFadeTex>(),
        core::mem::size_of::<GpuMaskTextures>(),
        core::mem::size_of::<Gc265Backend<'_, '_, [u8], 512, 256, 256, 8192>>(),
        core::mem::size_of::<crate::GpuIconSink<'_, '_, 8192>>(),
    );
}

#[test]
fn render_all_48_icons_and_rotations_with_zero_overflow() {
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    // 1. Verify EVERY single one of the 48 icons individually (unrotated & rotated) emits
    //    valid non-empty GPU commands with zero path or command-buffer overflow.
    for &icon in ALL_ICONS {
        for &rot in &[0.0f32, 0.45f32] {
            let mut rec = Gpu25DRecorder::new(
                &mut cmd_buf,
                &mut ramps,
                ramp_addrs(),
                host_target(),
                tess,
                dummy_font_src(),
            );
            rec.begin_frame(0.0, 0.0);
            {
                let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
                    &mut rec,
                    &mut atlas,
                    ATLAS_ADDR,
                    masks.radial.source_desc(RADIAL_ADDR),
                    masks.edge_fade.source_desc(EDGE_FADE_ADDR),
                );
                backend.draw_icon(icon, VIEWPORT_CX, VIEWPORT_CY, 28.0, rot, luma::BRIGHT, 220);
                assert!(
                    !backend.had_overflow(),
                    "icon `{}` (rot={rot}) overflowed",
                    icon.name()
                );
                assert!(
                    backend.draw_calls() > 0,
                    "icon `{}` (rot={rot}) emitted 0 draw calls",
                    icon.name()
                );
            }
            rec.finish_commands().unwrap();
            let _ = parse_state_writes(rec.cmd_buf().as_words());
        }
    }

    // 2. Render all 48 icons across batches of 12 (realistic multi-icon HUD density per frame).
    for (batch_idx, chunk) in ALL_ICONS.chunks(12).enumerate() {
        let mut rec = Gpu25DRecorder::new(
            &mut cmd_buf,
            &mut ramps,
            ramp_addrs(),
            host_target(),
            tess,
            dummy_font_src(),
        );
        rec.begin_frame(0.0, 0.0);

        {
            let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
                &mut rec,
                &mut atlas,
                ATLAS_ADDR,
                masks.radial.source_desc(RADIAL_ADDR),
                masks.edge_fade.source_desc(EDGE_FADE_ADDR),
            );
            backend.clear(0);
            for (i, &icon) in chunk.iter().enumerate() {
                let col = (i % 6) as f32;
                let row = (i / 6) as f32;
                let cx = 54.0 + col * 86.0;
                let cy = 62.0 + row * 96.0;
                let rot = if i % 3 == 0 { 0.45 } else { 0.0 };
                let alpha = if i % 2 == 0 { 255 } else { 190 };
                backend.draw_icon(icon, cx, cy, 26.0, rot, luma::BRIGHT, alpha);
            }
            assert!(
                !backend.had_overflow(),
                "icon batch {batch_idx} overflowed cmd_buf"
            );
        }

        assert!(rec.draw_calls() > chunk.len() as u16);
        rec.finish_commands().unwrap();
        let writes = parse_state_writes(rec.cmd_buf().as_words());
        assert!(!writes.is_empty());
    }
}

#[test]
fn render_chinese_text_and_roboto_with_real_ttf_and_verify_a8_cmdbuf() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).expect("parse SourceHanSansCN_Regular.ttf");
    let rc_bytes = load_font_bytes(r"fonts\RobotoCondensed-Light.ttf");
    let rc = TtfFont::parse(rc_bytes.as_slice()).expect("parse RobotoCondensed-Light.ttf");

    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut rec = Gpu25DRecorder::new(
        &mut cmd_buf,
        &mut ramps,
        ramp_addrs(),
        host_target(),
        tess,
        dummy_font_src(),
    );
    rec.begin_frame(0.0, 0.0);

    let gen_after_first: u32;
    {
        let mut backend = Gc265Backend::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());

        let phrase = "复兴中路 18:47";
        assert_eq!(
            backend.measure_text(phrase, 18),
            measure_line(Some(&sh), Some(sh_bytes.as_slice()), phrase, 18)
        );

        backend.clear(0);
        backend.draw_text(phrase, VIEWPORT_CX, 64.0, 18, luma::BRIGHT, 255, TextAlign::Center);
        backend.draw_text(phrase, 40.0, 110.0, 18, luma::TEXT, 220, TextAlign::Left);

        // Switch to RobotoCondensed on font_id = 1 in the SAME GlyphAtlas!
        backend.set_font_id(1);
        backend.set_font(Some(&rc), Some(rc_bytes.as_slice()));
        backend.draw_text("18:47", VIEWPORT_CX, 162.0, 36, luma::BRIGHT, 255, TextAlign::Center);

        assert!(!backend.had_overflow());
        assert!(backend.atlas().dirty_generation() > 0);
        // Second pass of "复兴中路 18:47" must have hit cached entries.
        assert!(backend.atlas().cache_hits() >= 9);
        gen_after_first = backend.atlas().dirty_generation();
    }

    assert!(rec.draw_calls() >= 20, "expected >= 20 draw calls, got {}", rec.draw_calls());
    rec.finish_commands().unwrap();

    // Validate exact GC265 A8 + BiLinear + ImageMode::Multiply + SrcOver encoding!
    let writes = parse_state_writes(rec.cmd_buf().as_words());
    let expected_a8_cfg = (SourceFormat::A8 as u32)
        | 0x0000_0100
        | ((FilterMode::BiLinear as u32) << 16)
        | (1u32 << 24); // src_premul=1, rgb2l8=0
    let expected_text_ctrl = 1
        | ((BlendMode::SrcOver as u32) << 8)
        | ((ImageMode::Multiply as u32) << 12);

    assert!(writes.contains(&(state::SRC_ADDR, ATLAS_ADDR)));
    assert!(writes.contains(&(state::SRC_CFG, expected_a8_cfg)));
    assert!(writes.contains(&(state::CTRL, expected_text_ctrl)));
    assert!(writes.contains(&(state::COLOR, 0xFFFF_FFFF)));
    assert!(gen_after_first >= 12);
}

#[test]
fn draw_text_sweep_subcharacter_slicing_and_clip_restoration() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let mut stereo = StereoTrack::new();
    stereo.reset(true);
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut rec = Gpu25DRecorder::new(
        &mut cmd_buf,
        &mut ramps,
        ramp_addrs(),
        host_target(),
        tess,
        dummy_font_src(),
    )
    .with_stereo_track(&mut stereo);
    rec.begin_frame(0.0, 0.0);

    let lyric = "复兴中路 18:47";
    let non_space = lyric.chars().filter(|&c| c != ' ').count() as u16;
    let user_clip = RectF::new(20.0, 40.0, 500.0, 140.0);

    {
        let mut backend = Gc265Backend::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());

        backend.set_eye(1.0, 1.0);
        backend.set_depth(depth::ELEVATED);
        backend.set_clip(Some(user_clip));

        // Mid-line feathered sweep: straddling glyph must split into multiple micro-slices!
        backend.draw_text_sweep(
            lyric,
            VIEWPORT_CX,
            100.0,
            20,
            0.42,
            14.0,
            luma::BRIGHT,
            luma::DIM,
            255,
            TextAlign::Center,
        );
        let calls_mid = backend.draw_calls();
        assert!(
            calls_mid > non_space,
            "expected straddling character micro-slicing (> {non_space} calls), got {calls_mid}"
        );

        // User clip must be faithfully restored after sub-character slicing!
        assert_eq!(
            backend.recorder().clip(),
            Some(orange_gpu::Rect::new(20, 40, 500, 140))
        );

        // Hard-edge sweep (feather = 0.0) and endpoints (0.0 / 1.0)
        backend.draw_text_sweep(
            lyric,
            VIEWPORT_CX,
            135.0,
            16,
            0.50,
            0.0,
            luma::BRIGHT,
            luma::SUBTLE,
            240,
            TextAlign::Center,
        );
        backend.draw_text_sweep(
            lyric,
            VIEWPORT_CX,
            60.0,
            14,
            0.0,
            10.0,
            luma::BRIGHT,
            luma::DIM,
            255,
            TextAlign::Center,
        );
        backend.draw_text_sweep(
            lyric,
            VIEWPORT_CX,
            160.0,
            14,
            1.0,
            10.0,
            luma::BRIGHT,
            luma::DIM,
            255,
            TextAlign::Center,
        );

        assert!(!backend.had_overflow());
    }

    rec.finish_commands().unwrap();
    let writes = parse_state_writes(rec.cmd_buf().as_words());

    // Confirm bright, dim, AND intermediate smoothly-interpolated luminance COLOR values were emitted!
    let mut saw_bright = false;
    let mut saw_dim = false;
    let mut saw_intermediate = false;
    for &(reg, val) in &writes {
        if reg == state::COLOR {
            let l = (val & 0xFF) as u8;
            if l == luma::BRIGHT {
                saw_bright = true;
            } else if l == luma::DIM {
                saw_dim = true;
            } else if l > luma::DIM && l < luma::BRIGHT {
                saw_intermediate = true;
            }
        }
    }
    assert!(saw_bright, "missing bright_luma in draw_text_sweep");
    assert!(saw_dim, "missing dim_luma in draw_text_sweep");
    assert!(
        saw_intermediate,
        "expected smoothly interpolated interior luminance steps in draw_text_sweep"
    );
    assert!(
        stereo.valid,
        "StereoTrack should stay valid across sub-character sweep slicing!"
    );
}

#[test]
fn radial_dim_and_edge_fade_use_zero_grad_slots_and_preserve_stereo_track() {
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let mut stereo = StereoTrack::new();
    stereo.reset(true);
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut rec = Gpu25DRecorder::new(
        &mut cmd_buf,
        &mut ramps,
        ramp_addrs(),
        host_target(),
        tess,
        dummy_font_src(),
    )
    .with_stereo_track(&mut stereo);
    rec.begin_frame(0.0, 0.0);

    {
        let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        );

        backend.set_eye(1.0, 1.0);
        backend.set_depth(depth::CURSOR);
        let cursor_offset = backend.recorder().offset();
        assert_eq!(cursor_offset, (7.0, 0.0));

        // 1. Full-strength radial dimming halo (`ImageMode::Normal` + `BlendMode::Multiply`)
        backend.apply_radial_dim(VIEWPORT_CX, VIEWPORT_CY, 25.0, 0.20, 255);
        // 2. Modulated radial dimming halo (`ImageMode::Multiply` + `BlendMode::Multiply`)
        backend.apply_radial_dim(180.0, 95.0, 40.0, 0.45, 190);
        assert_eq!(backend.draw_calls(), 2);

        // 3. Waveguide edge fade along all 4 edges: must use ZERO gradient slots and restore offset!
        backend.apply_edge_fade(52.0, 52.0, 20.0, 18.0);
        assert_eq!(backend.draw_calls(), 6);
        assert_eq!(backend.recorder().grad_slots_used(), 0);
        assert_eq!(backend.recorder().offset(), cursor_offset);
        assert!(!backend.had_overflow());
    }

    rec.finish_commands().unwrap();
    let writes = parse_state_writes(rec.cmd_buf().as_words());
    assert!(
        stereo.valid,
        "radial dim + edge fade must keep StereoTrack valid for zero-CPU Right-eye replay!"
    );
    let ctrl_normal_mul = 1
        | ((BlendMode::Multiply as u32) << 8)
        | ((ImageMode::Normal as u32) << 12);
    let ctrl_mod_mul = 1
        | ((BlendMode::Multiply as u32) << 8)
        | ((ImageMode::Multiply as u32) << 12);
    let src_cfg_bilinear = (SourceFormat::L8 as u32)
        | 0x0000_0100
        | ((FilterMode::BiLinear as u32) << 16);
    let src_cfg_linear = (SourceFormat::L8 as u32)
        | 0x0000_0100
        | ((FilterMode::Linear as u32) << 16);

    assert!(writes.contains(&(state::SRC_ADDR, RADIAL_ADDR)));
    assert!(writes.contains(&(state::SRC_ADDR, EDGE_FADE_ADDR)));
    assert!(writes.contains(&(state::CTRL, ctrl_normal_mul)));
    assert!(writes.contains(&(state::CTRL, ctrl_mod_mul)));
    assert!(writes.contains(&(state::SRC_CFG, src_cfg_bilinear)));
    assert!(writes.contains(&(state::SRC_CFG, src_cfg_linear)));

    // Mathematical verification of EdgeFadeTex sampling coordinates at all 4 viewport borders:
    // Every border pixel must sample `u_px >= 0.5` (never out-of-bounds PadColor) and `v_px in (0, 1)`.
    let span = 61.0f32;
    let w = GPU_VIEWPORT_W as f32;
    let h = GPU_VIEWPORT_H as f32;
    let cases = [
        ("left", Matrix3::from_rows([[52.0 / span, 0.0, -52.0 / span], [0.0, h, 0.0], [0.0, 0.0, 1.0]]), 0.0, 110.0),
        ("right", Matrix3::from_rows([[-52.0 / span, 0.0, w + 52.0 / span], [0.0, h, 0.0], [0.0, 0.0, 1.0]]), w - 1.0, 110.0),
        ("top", Matrix3::from_rows([[0.0, w, 0.0], [20.0 / span, 0.0, -20.0 / span], [0.0, 0.0, 1.0]]), 270.0, 0.0),
        ("bottom", Matrix3::from_rows([[0.0, w, 0.0], [-18.0 / span, 0.0, h + 18.0 / span], [0.0, 0.0, 1.0]]), 270.0, h - 1.0),
    ];
    for (name, mat, px, py) in cases {
        let d = compute_image_deltas(FilterMode::Linear, &mat, 64.0, 1.0).unwrap();
        let u_px = (d.u0 + px * d.ux + py * d.uy) * 64.0;
        let v_px = (d.v0 + px * d.vx + py * d.vy) * 1.0;
        assert!(
            (0.5..4.0).contains(&u_px),
            "{name} edge border pixel sampled unexpected u_px={u_px}"
        );
        assert!(
            v_px > 0.0 && v_px < 1.0,
            "{name} edge border pixel sampled out-of-bounds v_px={v_px}"
        );
    }
}

#[test]
fn stereo_snapping_all_vector_primitives_gradient_fallback_and_stereo_replay() {
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let mut stereo = StereoTrack::new();
    stereo.reset(true);
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut rec = Gpu25DRecorder::new(
        &mut cmd_buf,
        &mut ramps,
        ramp_addrs(),
        host_target(),
        tess,
        dummy_font_src(),
    )
    .with_stereo_track(&mut stereo);
    rec.begin_frame(0.0, 0.0);

    {
        let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        );

        backend.clear(0);

        // StereoTrack optimization: fractional depth `5.8` snaps to `6.0` (0.5px step) when flat!
        backend.set_eye(1.0, 1.0);
        backend.set_depth(depth::HOVER); // 5.8 -> snaps to 6.0
        assert_eq!(backend.recorder().offset().0, 6.0);

        backend.set_depth(2.3); // 2.3 -> snaps to 2.5 (-2 * 2.5 = -5 exact integer!)
        assert_eq!(backend.recorder().offset().0, 2.5);

        backend.fill_rect(RectF::new(24.0, 20.0, 90.0, 34.0), 0.0, luma::FAINT, 255);
        backend.fill_rect(RectF::new(24.0, 62.0, 90.0, 34.0), 8.0, luma::SUBTLE, 200);
        backend.stroke_rect(RectF::new(24.0, 62.0, 90.0, 34.0), 8.0, 1.5, luma::TEXT, 255);
        backend.fill_circle(160.0, 80.0, 16.0, luma::DIM, 230);
        backend.stroke_circle(160.0, 80.0, 22.0, 2.0, luma::BRIGHT, 255);
        backend.stroke_arc(220.0, 80.0, 20.0, -1.57, 4.2, 2.5, luma::BRIGHT, 255);
        backend.stroke_line(30.0, 120.0, 220.0, 120.0, 1.5, true, luma::TEXT, 255);
        backend.stroke_line(30.0, 130.0, 220.0, 130.0, 1.0, false, luma::DIM, 200);
        backend.fill_poly(
            &[(260.0, 50.0), (290.0, 90.0), (240.0, 90.0)],
            luma::TEXT,
            240,
        );
        backend.stroke_polyline(
            &[(300.0, 50.0), (330.0, 75.0), (315.0, 105.0), (290.0, 85.0)],
            1.8,
            true,
            luma::BRIGHT,
            255,
        );

        // Emit more linear gradients than `GPU_GRAD_SLOTS` (8): extra gradients must fall back
        // cleanly to solid fill WITHOUT setting `had_overflow()`!
        for i in 0..(GPU_GRAD_SLOTS + 4) {
            let x = 30.0 + (i as f32) * 38.0;
            let r = RectF::new(x, 150.0, 32.0, 24.0);
            backend.fill_linear_grad_rect(
                r,
                5.0,
                (r.x, r.y),
                (r.x, r.bottom()),
                luma::FAINT,
                luma::BRIGHT,
                if i % 2 == 0 { 255 } else { 0 },
                if i % 2 == 0 { 255 } else { 140 },
            );
        }
        assert_eq!(backend.recorder().grad_slots_used(), GPU_GRAD_SLOTS);
        assert!(!backend.had_overflow());

        // Verify Right eye `-1.0` produces mirrored negative offset.
        backend.set_eye(-1.0, 1.0);
        backend.set_depth(depth::ELEVATED);
        assert_eq!(backend.recorder().offset().0, -4.0);

        // Non-zero 2.5D tilt disables 0.5px snapping for continuous subpixel perspective placement.
        backend.set_tilt(Tilt25D::new(0.0, 0.22, 0.0));
        backend.set_depth(2.3);
        assert!((backend.recorder().offset().0 - (-2.3)).abs() < 1e-5);
    }

    assert!(rec.draw_calls() >= (11 + GPU_GRAD_SLOTS + 4) as u16);
    rec.finish_commands().unwrap();

    // Verify Left->Right zero-CPU stereo command buffer patching succeeds cleanly!
    assert!(stereo.valid);
    assert!(stereo.patch_len > 0);
    stereo.apply_to_cmdbuf(&mut cmd_buf);
    let _ = parse_state_writes(cmd_buf.as_words());
}

#[test]
fn stereo_painter_end_to_end_scene_and_graceful_cmdbuf_overflow() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    // 1. Full end-to-end StereoPainter scene with ImuPointer, widgets, Chinese text, icons & fades
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut rec = Gpu25DRecorder::new(
        &mut cmd_buf,
        &mut ramps,
        ramp_addrs(),
        host_target(),
        tess,
        dummy_font_src(),
    );
    rec.begin_frame(0.0, 0.0);

    {
        let mut backend = Gc265Backend::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());

        let mut painter = StereoPainter::new(&mut backend);
        painter.set_eye(1.0, 1.0);
        painter.clear(luma::BG);

        painter.with_depth(depth::SURFACE, |p| {
            draw_status_pill_minimal(
                p,
                RectF::new(190.0, 14.0, 160.0, 28.0),
                Some(Icon::AppNav),
                "复兴中路",
                14,
                0.85,
                255,
            );
            draw_ring_gauge(p, 96.0, 110.0, 28.0, 3.0, 0.72, luma::SUBTLE, luma::BRIGHT, 255);
            draw_minimal_battery(p, 470.0, 18.0, 34.0, 14.0, 84, true, luma::TEXT, 255);
            draw_progress_line(p, 160.0, 186.0, 220.0, 0.58, 2.2, luma::SUBTLE, luma::BRIGHT, 255);
            p.draw_text_sweep(
                "故事的小黄花 18:47",
                VIEWPORT_CX,
                148.0,
                16,
                0.55,
                16.0,
                luma::BRIGHT,
                luma::DIM,
                255,
                TextAlign::Center,
            );
        });

        painter.with_layer(
            VisualProps::IDENTITY.with_depth(depth::ELEVATED).with_opacity(0.92),
            |p| {
                draw_center_focus_brackets(p, 140.0, 86.0, luma::TEXT, 220);
            },
        );

        let mut hits = HitTable::<8>::new();
        hits.push(
            widget_id!("nav_pill"),
            RectF::new(190.0, 14.0, 160.0, 28.0),
            depth::SURFACE,
            0.45,
        );
        let mut ptr = ImuPointer::new();
        ptr.set_enabled(true);
        ptr.snap_to(250.0, 28.0);
        ptr.update_with_raw_pos(250.0, 28.0, 0.016, &hits);
        ptr.draw(&mut painter);

        painter.apply_edge_fade(52.0, 52.0, 20.0, 18.0);
        assert!(!painter.backend().had_overflow());
    }

    assert!(rec.draw_calls() >= 25);
    rec.finish_commands().unwrap();
    let _ = parse_state_writes(rec.cmd_buf().as_words());

    // 2. Tiny command buffer overflow absorption: must NEVER panic and MUST set `had_overflow()`!
    let mut tiny_cmd = CommandBuffer::<64>::new();
    let mut rec_tiny = Gpu25DRecorder::new(
        &mut tiny_cmd,
        &mut ramps,
        ramp_addrs(),
        host_target(),
        tess,
        dummy_font_src(),
    );
    rec_tiny.begin_frame(0.0, 0.0);

    {
        let mut backend = Gc265Backend::new(
            &mut rec_tiny,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());

        backend.clear(0);
        backend.fill_circle(100.0, 100.0, 30.0, luma::BRIGHT, 255);
        backend.draw_icon(Icon::AppSettings, 270.0, 110.0, 32.0, 0.0, luma::BRIGHT, 255);
        backend.draw_text("复兴中路 18:47", 40.0, 160.0, 18, luma::BRIGHT, 255, TextAlign::Left);
        backend.apply_radial_dim(270.0, 110.0, 25.0, 0.20, 255);
        backend.apply_edge_fade(52.0, 52.0, 20.0, 18.0);
        assert!(
            backend.had_overflow(),
            "tiny CommandBuffer<64> must trigger graceful overflow flag"
        );
        backend.clear_overflow();
        assert!(!backend.had_overflow());
    }
    // Finish reserve (16 words) guarantees `finish_commands()` STILL succeeds cleanly!
    rec_tiny.finish_commands().unwrap();
}
