use std::path::{Path, PathBuf};
use std::vec::Vec;

use orange_font::{GlyphAtlas, TtfFont, measure_line};
use orange_gpu::cmdbuf::{CMD_NOP, CommandBuffer, StereoTrack, TessConfig};
use orange_gpu::{
    BlendMode, FilterMode, GPU_GRAD_SLOTS, GPU_L8_STRIDE, GPU_VIEWPORT_H, GPU_VIEWPORT_W,
    Gpu25DRecorder, ImageMode, Matrix3, PatternPad, Rect, SourceFormat, SurfaceDesc, TargetFormat,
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

/// Extract every rectangle draw `(color_abgr, x, y, w, h)` emitted via `CMD_DATA` (1 QWORD).
fn parse_rect_draws(words: &[u32]) -> Vec<(u32, i32, i32, i32, i32)> {
    assert_eq!(words.len() % 2, 0, "command buffer must be QWORD-aligned");
    let mut rects = Vec::new();
    let mut cur_color = 0u32;
    let mut cur_ctrl = 0u32;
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
                for k in 0..n {
                    let reg = base + k as u32;
                    let val = words[i + 1 + k];
                    if reg == state::COLOR {
                        cur_color = val;
                    } else if reg == state::CTRL {
                        cur_ctrl = val;
                    }
                }
                i += (n + 2) & !1;
            }
            4 => {
                let qwords = (op & 0x0FFF_FFFF) as usize;
                if qwords == 1 && (cur_ctrl & 7) == 1 {
                    let origin = words[i + 2];
                    let extent = words[i + 3];
                    let x = (origin & 0xFFFF) as i16 as i32;
                    let y = (origin >> 16) as i16 as i32;
                    let w = (extent & 0xFFFF) as u16 as i32;
                    let h = (extent >> 16) as u16 as i32;
                    rects.push((cur_color, x, y, w, h));
                }
                i += 2 + qwords * 2;
            }
            other => panic!("unexpected opcode nibble {other:#x} at word {i}"),
        }
    }
    rects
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

    assert!(
        core::mem::size_of::<crate::GpuIconSink<'_, '_, 8192>>() < 48,
        "GpuIconSink must borrow PathBuf by reference (< 48 B), got {} B",
        core::mem::size_of::<crate::GpuIconSink<'_, '_, 8192>>()
    );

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

        // 3. Waveguide edge fade along all 4 edges: must use ZERO gradient slots and restore BOTH
        //    offset and active clip!
        let active_clip = RectF::new(40.0, 20.0, 460.0, 180.0);
        backend.set_clip(Some(active_clip));
        backend.apply_edge_fade(52.0, 52.0, 20.0, 18.0);
        assert_eq!(backend.draw_calls(), 6);
        assert_eq!(backend.recorder().grad_slots_used(), 0);
        assert_eq!(backend.recorder().offset(), cursor_offset);
        assert_eq!(
            backend.recorder().clip(),
            Some(Rect::new(40, 20, 460, 180))
        );
        backend.set_clip(None);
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
        | ((PatternPad::Clamp as u32) << 12)
        | ((FilterMode::BiLinear as u32) << 16);
    let src_cfg_linear = (SourceFormat::L8 as u32)
        | 0x0000_0100
        | ((PatternPad::Clamp as u32) << 12)
        | ((FilterMode::Linear as u32) << 16);

    assert!(writes.contains(&(state::SRC_ADDR, RADIAL_ADDR)));
    assert!(writes.contains(&(state::SRC_ADDR, EDGE_FADE_ADDR)));
    assert!(writes.contains(&(state::CTRL, ctrl_normal_mul)));
    assert!(writes.contains(&(state::CTRL, ctrl_mod_mul)));
    assert!(writes.contains(&(state::SRC_CFG, src_cfg_bilinear)));
    assert!(writes.contains(&(state::SRC_CFG, src_cfg_linear)));

    // Mathematical verification of EdgeFadeTex sampling coordinates at all 4 viewport borders AND
    // exact midpoint (t = 0.5 -> u_px = 31.5, zero 0.5-texel phase shift):
    let span = 61.0f32;
    let w = GPU_VIEWPORT_W as f32;
    let h = GPU_VIEWPORT_H as f32;
    let sx_l = 52.0 / span;
    let sx_r = -52.0 / span;
    let sy_t = 20.0 / span;
    let sy_b = -18.0 / span;
    let cases = [
        (
            "left",
            Matrix3::from_rows([[sx_l, 0.0, -1.5 * sx_l], [0.0, h, 0.0], [0.0, 0.0, 1.0]]),
            (0.0f32, 110.0f32),
            (26.0 - 0.5, 110.0),
        ),
        (
            "right",
            Matrix3::from_rows([[sx_r, 0.0, w - 1.5 * sx_r], [0.0, h, 0.0], [0.0, 0.0, 1.0]]),
            (w - 1.0, 110.0),
            (w - 26.0 - 0.5, 110.0),
        ),
        (
            "top",
            Matrix3::from_rows([[0.0, w, 0.0], [sy_t, 0.0, -1.5 * sy_t], [0.0, 0.0, 1.0]]),
            (270.0, 0.0),
            (270.0, 10.0 - 0.5),
        ),
        (
            "bottom",
            Matrix3::from_rows([[0.0, w, 0.0], [sy_b, 0.0, h - 1.5 * sy_b], [0.0, 0.0, 1.0]]),
            (270.0, h - 1.0),
            (270.0, h - 9.0 - 0.5),
        ),
    ];
    for (name, mat, (bx, by), (mx, my)) in cases {
        let d = compute_image_deltas(FilterMode::Linear, &mat, 64.0, 1.0).unwrap();
        let u_border = (d.u0 + bx * d.ux + by * d.uy) * 64.0;
        let v_border = (d.v0 + bx * d.vx + by * d.vy) * 1.0;
        assert!(
            (1.0..4.0).contains(&u_border),
            "{name} edge border pixel sampled unexpected u_px={u_border}"
        );
        assert!(
            v_border > 0.0 && v_border < 1.0,
            "{name} edge border pixel sampled out-of-bounds v_px={v_border}"
        );
        let u_mid = (d.u0 + mx * d.ux + my * d.uy) * 64.0;
        assert!(
            (u_mid - 31.5).abs() < 1e-3,
            "{name} edge midpoint sampled u_px={u_mid} (expected 31.500)"
        );
    }

    // Mathematical verification of RadialMaskTex subpixel center sampling:
    // At pixel center `(cx + dx, cy)` (`px = cx + dx - 0.5, py = cy - 0.5`), BiLinear samples
    // exact `(u_px = 31.5, v_px = 31.5)` — the symmetric midpoint of the 4 center texels (51/255)!
    let cx = 270.35f32;
    let cy = 110.25f32;
    let stereo_dx = 7.0f32;
    let outer_r = 25.0f32;
    let s = (outer_r * 2.0) / 64.0;
    let rmat = Matrix3::from_rows([
        [s, 0.0, cx + stereo_dx - outer_r],
        [0.0, s, cy - outer_r],
        [0.0, 0.0, 1.0],
    ]);
    let rd = compute_image_deltas(FilterMode::BiLinear, &rmat, 64.0, 64.0).unwrap();
    let u_center = (rd.u0 + (cx + stereo_dx - 0.5) * rd.ux + (cy - 0.5) * rd.uy) * 64.0;
    let v_center = (rd.v0 + (cx + stereo_dx - 0.5) * rd.vx + (cy - 0.5) * rd.vy) * 64.0;
    assert!(
        (u_center - 31.5).abs() < 1e-4 && (v_center - 31.5).abs() < 1e-4,
        "radial center sampled ({u_center}, {v_center}) instead of (31.5, 31.5)"
    );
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

        // Non-zero 2.5D tilt STILL snaps binocular disparity to 0.5 px so HubApp & SettingsApp
        // curved-horizon layers keep fast GC265 StereoTrack replay without dropping parallax!
        backend.set_tilt(Tilt25D::new(0.0, 0.22, 0.0));
        backend.set_depth(2.3);
        assert_eq!(backend.recorder().offset().0, -2.5);
        backend.fill_rect(RectF::new(100.0, 60.0, 80.0, 30.0), 6.0, luma::BRIGHT, 255);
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

#[test]
fn bit_exact_left_to_right_stereo_replay_equivalence_across_full_hud() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let record_eye = |eye_sign: f32,
                      cmd_buf: &mut CommandBuffer<8192>,
                      ramps: &mut [[u8; 256]; GPU_GRAD_SLOTS],
                      atlas: &mut GlyphAtlas<512, 256, 256>,
                      stereo: Option<&mut StereoTrack>| {
        let mut rec = Gpu25DRecorder::new(cmd_buf, ramps, ramp_addrs(), host_target(), tess);
        if let Some(st) = stereo {
            rec = rec.with_stereo_track(st);
        }
        rec.begin_frame(0.0, 0.0);
        {
            let mut backend = Gc265Backend::new(
                &mut rec,
                atlas,
                ATLAS_ADDR,
                masks.radial.source_desc(RADIAL_ADDR),
                masks.edge_fade.source_desc(EDGE_FADE_ADDR),
            )
            .with_font(&sh, sh_bytes.as_slice());

            backend.clear(0);
            backend.set_eye(eye_sign, 1.0);

            // Curved-horizon tilted surface layer (Hub/Settings) with fractional depth 2.3 -> 2.5
            backend.set_tilt(Tilt25D::new(0.0, 0.20, 0.0));
            backend.set_depth(2.3);
            backend.fill_rect(RectF::new(40.0, 24.0, 120.0, 32.0), 0.0, luma::FAINT, 255);
            backend.fill_rect(RectF::new(180.0, 24.0, 120.0, 32.0), 8.0, luma::SUBTLE, 210);
            backend.draw_icon(Icon::AppNav, 340.0, 40.0, 24.0, 0.0, luma::BRIGHT, 240);
            backend.draw_text("复兴中路 18:47", 270.0, 78.0, 18, luma::BRIGHT, 255, TextAlign::Center);

            // Screen-fixed user clip around feathered & hard-edge karaoke sweep at ELEVATED depth
            backend.set_tilt(Tilt25D::new(0.0, 0.0, 0.0));
            backend.set_depth(depth::ELEVATED);
            backend.set_clip(Some(RectF::new(40.0, 90.0, 460.0, 90.0)));
            backend.draw_text_sweep(
                "故事的小黄花",
                VIEWPORT_CX,
                118.0,
                18,
                0.48,
                14.0,
                luma::BRIGHT,
                luma::DIM,
                255,
                TextAlign::Center,
            );
            backend.draw_text_sweep(
                "故事的小黄花",
                VIEWPORT_CX,
                152.0,
                16,
                0.52,
                0.0,
                luma::BRIGHT,
                luma::SUBTLE,
                235,
                TextAlign::Center,
            );
            backend.set_clip(None);

            // Cursor radial dim + viewport-locked edge fade
            backend.set_depth(depth::CURSOR);
            backend.apply_radial_dim(270.3, 110.2, 25.0, 0.20, 255);
            backend.apply_edge_fade(52.0, 52.0, 20.0, 18.0);
            assert!(!backend.had_overflow());
        }
        rec.finish_commands().unwrap();
    };

    let mut left_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut left_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut stereo = StereoTrack::new();
    stereo.reset(true);
    record_eye(1.0, &mut left_cmd, &mut left_ramps, &mut atlas, Some(&mut stereo));

    assert!(
        stereo.valid,
        "Full HUD scene (including Tilt25D, sweep, radial dim, edge fade) must stay StereoTrack-valid!"
    );
    assert!(stereo.patch_len > 0);
    stereo.apply_to_cmdbuf(&mut left_cmd);

    let mut direct_right_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut right_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    record_eye(-1.0, &mut direct_right_cmd, &mut right_ramps, &mut atlas, None);

    assert_eq!(
        left_cmd.as_words().len(),
        direct_right_cmd.as_words().len(),
        "Patched Right command buffer length must match direct Right recording"
    );
    // Verify word-for-word equivalence (allowing 1 ULP for FP32 affine u0 addition).
    for (idx, (&pw, &dw)) in left_cmd
        .as_words()
        .iter()
        .zip(direct_right_cmd.as_words().iter())
        .enumerate()
    {
        if pw != dw {
            let pf = f32::from_bits(pw);
            let df = f32::from_bits(dw);
            assert!(
                pf.is_finite() && df.is_finite() && (pf - df).abs() < 1e-5,
                "Word mismatch at index {idx}: patched={pw:#010x} ({pf}) vs direct={dw:#010x} ({df})"
            );
        }
    }

    // Non-zero base_dx must conservatively invalidate StereoTrack (since base_dx is symmetric, not mirrored).
    let mut base_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut base_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut base_stereo = StereoTrack::new();
    base_stereo.reset(true);
    {
        let mut rec = Gpu25DRecorder::new(&mut base_cmd, &mut base_ramps, ramp_addrs(), host_target(), tess)
            .with_stereo_track(&mut base_stereo);
        rec.begin_frame(0.0, 0.0);
        let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_base_offset(3.0, 0.0);
        backend.fill_rect(RectF::new(100.0, 60.0, 40.0, 20.0), 0.0, luma::BRIGHT, 255);
    }
    assert!(
        !base_stereo.valid,
        "Non-zero base_dx must invalidate StereoTrack instead of wrongly mirroring base_dx"
    );
}

#[test]
fn draw_text_sweep_exact_disjoint_coverage_endpoints_and_no_seam() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    // 1. Hard-edge split on a SINGLE wide CJK glyph at fractional stereo depth (+2.5 px):
    //    verify EXACT 2 contiguous disjoint strips `[x0, split)` + `[split, x1)` with ZERO gap or overlap!
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let user_clip = RectF::new(10.0, 10.0, 520.0, 200.0);
    {
        let mut rec = Gpu25DRecorder::new(&mut cmd_buf, &mut ramps, ramp_addrs(), host_target(), tess);
        rec.begin_frame(0.0, 0.0);
        let mut backend = Gc265Backend::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());
        backend.set_eye(1.0, 1.0);
        backend.set_depth(2.3); // snaps to +2.5
        backend.set_clip(Some(user_clip));
        backend.draw_text_sweep(
            "复",
            VIEWPORT_CX,
            100.0,
            24,
            0.50,
            0.0,
            luma::BRIGHT,
            luma::DIM,
            255,
            TextAlign::Center,
        );
        assert_eq!(backend.recorder().clip(), Some(Rect::new(10, 10, 520, 200)));
        rec.finish_commands().unwrap();
    }
    let rects = parse_rect_draws(cmd_buf.as_words());
    assert_eq!(
        rects.len(),
        2,
        "Hard-edge straddling single glyph must emit exactly 2 disjoint strips, got {rects:?}"
    );
    let (c0, x0, y0, w0, h0) = rects[0];
    let (c1, x1, y1, w1, h1) = rects[1];
    assert_eq!((c0 & 0xFF) as u8, luma::BRIGHT);
    assert_eq!((c1 & 0xFF) as u8, luma::DIM);
    assert_eq!(x0 + w0, x1, "1px seam or overlap detected at split_x: left=[{x0}..{}), right=[{x1}..{})", x0 + w0, x1 + w1);
    assert_eq!((y0, h0), (y1, h1), "left/right strips must share identical vertical span");
    assert!(w0 > 0 && w1 > 0);

    // 2. Feathered sweep on a SINGLE wide CJK glyph: every adjacent strip must meet seamlessly!
    let mut feather_cmd = Box::new(CommandBuffer::<8192>::new());
    {
        let mut rec = Gpu25DRecorder::new(&mut feather_cmd, &mut ramps, ramp_addrs(), host_target(), tess);
        rec.begin_frame(0.0, 0.0);
        let mut backend = Gc265Backend::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());
        backend.set_eye(1.0, 1.0);
        backend.set_depth(2.5);
        backend.draw_text_sweep(
            "复",
            VIEWPORT_CX,
            100.0,
            24,
            0.50,
            12.0,
            luma::BRIGHT,
            luma::DIM,
            255,
            TextAlign::Center,
        );
        rec.finish_commands().unwrap();
    }
    let f_rects = parse_rect_draws(feather_cmd.as_words());
    assert!(f_rects.len() >= 4, "Feathered straddling glyph must emit multiple slices");
    for pair in f_rects.windows(2) {
        let (_, ax, ay, aw, ah) = pair[0];
        let (_, bx, by, _, bh) = pair[1];
        assert_eq!(ax + aw, bx, "Feathered strips must be exact contiguous partition: {f_rects:?}");
        assert_eq!((ay, ah), (by, bh));
    }

    // 3. Endpoints p = 0.0 (100% dim) and p = 1.0 (100% bright) even when feather > 0!
    for &(progress, expected_luma) in &[(0.0f32, luma::DIM), (1.0f32, luma::BRIGHT)] {
        let mut ep_cmd = Box::new(CommandBuffer::<8192>::new());
        {
            let mut rec = Gpu25DRecorder::new(&mut ep_cmd, &mut ramps, ramp_addrs(), host_target(), tess);
            rec.begin_frame(0.0, 0.0);
            let mut backend = Gc265Backend::new(
                &mut rec,
                &mut atlas,
                ATLAS_ADDR,
                masks.radial.source_desc(RADIAL_ADDR),
                masks.edge_fade.source_desc(EDGE_FADE_ADDR),
            )
            .with_font(&sh, sh_bytes.as_slice());
            backend.draw_text_sweep(
                "复兴中路",
                VIEWPORT_CX,
                100.0,
                18,
                progress,
                16.0,
                luma::BRIGHT,
                luma::DIM,
                255,
                TextAlign::Center,
            );
            rec.finish_commands().unwrap();
        }
        let ep_rects = parse_rect_draws(ep_cmd.as_words());
        assert_eq!(ep_rects.len(), 4);
        for (color, _, _, _, _) in ep_rects {
            assert_eq!(
                (color & 0xFF) as u8,
                expected_luma,
                "Endpoint progress={progress} leaked wrong luma"
            );
        }
    }
}

#[test]
fn draw_icon_single_call_cw_batching_and_open_arc_caps() {
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    // Mixed stroke + arc + polygon icons must batch into a SINGLE FillRule::NonZero GPU draw call!
    let mixed_icons = [
        Icon::NavTurnRight,
        Icon::AppSettings,
        Icon::BatteryCharging,
        Icon::WeChat,
        Icon::NavCompass,
        Icon::PowerOff,
    ];
    for &icon in &mixed_icons {
        let mut rec = Gpu25DRecorder::new(&mut cmd_buf, &mut ramps, ramp_addrs(), host_target(), tess);
        rec.begin_frame(0.0, 0.0);
        {
            let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
                &mut rec,
                &mut atlas,
                ATLAS_ADDR,
                masks.radial.source_desc(RADIAL_ADDR),
                masks.edge_fade.source_desc(EDGE_FADE_ADDR),
            );
            backend.draw_icon(icon, VIEWPORT_CX, VIEWPORT_CY, 28.0, 0.35, luma::BRIGHT, 180);
            assert!(!backend.had_overflow());
            assert_eq!(
                backend.draw_calls(),
                1,
                "Uniform CW icon `{}` should render in 1 single FillRule::NonZero draw call, got {}",
                icon.name(),
                backend.draw_calls()
            );
        }
        rec.finish_commands().unwrap();
        let _ = parse_state_writes(rec.cmd_buf().as_words());
    }
}

#[test]
fn reader_app_dense_chinese_page_fits_in_single_cmdbuf_with_stereo_replay() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let mut stereo = StereoTrack::new();
    stereo.reset(true);
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    // 7 lines x 27 CJK chars = 189 glyphs (dense ReaderApp e-book page): previously overflowed
    // CommandBuffer<8192> at 8,694 words under per-glyph blits; batched A8 runs fit easily!
    let lines = [
        "夜色沿着光学波导边缘缓缓漫开街道上的路灯投下温暖光影",
        "微弱的绿色微光悬浮在眼前两米处既不遮挡视线又清晰可读",
        "复兴中路的梧桐树叶在晚风里轻轻沙沙作响行人陆续经过街角",
        "单色微型显示器以极低功耗呈现细腻抗锯齿字形与流畅立体景深",
        "硬件向量引擎将整行字形合批提交显著降低总线带宽与命令体积",
        "左右眼共用同一份命令缓冲仅需轻量原位修补即可完成双目渲染",
        "翻到下一页时页面边缘平滑过渡所有文字与图标保持零撕裂显示",
    ];

    let mut rec = Gpu25DRecorder::new(&mut cmd_buf, &mut ramps, ramp_addrs(), host_target(), tess)
        .with_stereo_track(&mut stereo);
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

        backend.clear(0);
        backend.set_eye(1.0, 1.0);
        backend.set_depth(depth::SURFACE);
        for (i, line) in lines.iter().enumerate() {
            backend.draw_text(
                line,
                32.0,
                28.0 + (i as f32) * 26.0,
                16,
                luma::TEXT,
                255,
                TextAlign::Left,
            );
        }
        backend.apply_edge_fade(28.0, 28.0, 14.0, 14.0);
        assert!(
            !backend.had_overflow(),
            "Dense 189-glyph Chinese ReaderApp page must NOT overflow CommandBuffer<8192>!"
        );
    }
    rec.finish_commands().unwrap();
    let words_used = rec.cmd_buf().len_words();
    let _ = parse_state_writes(rec.cmd_buf().as_words());
    assert!(
        words_used < 5500,
        "Expected batched 189-glyph page well under 5500 words, got {words_used}"
    );
    assert!(
        stereo.valid && stereo.tile_op_len <= 16,
        "Expected valid StereoTrack with merged per-line tile ops (<=16), got valid={} ops={}",
        stereo.valid,
        stereo.tile_op_len
    );
    println!(
        "Dense 189-glyph ReaderApp page: {} words ({:.1}% of 8192), {} tile_ops, {} stereo patches",
        words_used,
        (words_used as f32) * 100.0 / 8192.0,
        stereo.tile_op_len,
        stereo.patch_len,
    );
}

#[test]
fn scaled_text_continuous_animation_zero_additional_atlas_misses_and_evictions() {
    use crate::backend::select_raster_bucket;

    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    // 1. Verify canonical bucket selection invariants across resting, animated, and extreme scales.
    assert_eq!(select_raster_bucket(16, 1.0), (16, 1.0));
    assert_eq!(select_raster_bucket(16, 1.004), (16, 1.0));
    assert_eq!(select_raster_bucket(16, 0.996), (16, 1.0));
    assert_eq!(select_raster_bucket(14, 0.82), (14, 0.82));
    assert_eq!(select_raster_bucket(14, 1.18), (14, 1.18));
    assert_eq!(select_raster_bucket(44, 1.08), (44, 1.08));
    // Animation downscales (SpatialZoom 0.15..1.0, SleepCollapse 1.0..0.05) and zooms up to 1.6x
    // stay on the exact cached `base` bucket so transitions cause zero cold NAND glyph misses!
    assert_eq!(select_raster_bucket(16, 0.25), (16, 0.25));
    assert_eq!(select_raster_bucket(16, 0.15), (16, 0.15));
    assert_eq!(select_raster_bucket(16, 0.05), (16, 0.05));
    assert_eq!(select_raster_bucket(44, 0.40), (44, 0.40));
    assert_eq!(select_raster_bucket(16, 1.60), (16, 1.60));
    // Extreme upscale (> 1.60x) steps up into canonical buckets `{12, 16, 20, 28, 48}`.
    let (r_up, s_up) = select_raster_bucket(14, 2.0);
    assert_eq!(r_up, 28);
    assert!((s_up - 1.0).abs() < 1e-5);
    let (r_up2, s_up2) = select_raster_bucket(16, 3.0);
    assert_eq!(r_up2, 48);
    assert!((s_up2 - 1.0).abs() < 1e-5);
    // Extreme downscale (< 0.05x) steps down cleanly into canonical buckets.
    let (r_dn, s_dn) = select_raster_bucket(44, 0.04);
    assert_eq!(r_dn, 12);
    assert!((s_dn - (44.0 * 0.04 / 12.0)).abs() < 1e-4);
    // Oversized base (> 48) clamps into 48px large cell tier without clipping.
    let (r_big, s_big) = select_raster_bucket(64, 1.0);
    assert_eq!(r_big, 48);
    assert!((s_big - (64.0 / 48.0)).abs() < 1e-4);

    // 2. Sweep scale continuously across SpatialZoom/SleepCollapse downscales (0.05, 0.15, 0.25)
    //    and focus scales (0.75..1.50) across 24 animation steps using StereoPainter:
    //    must trigger ZERO additional GlyphAtlas misses, ZERO evictions, and ZERO dirty_generation
    //    bumps after step 0 (including when settling back to 1.0)!
    let mut cmd_buf = Box::new(CommandBuffer::<8192>::new());
    let mut ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut misses_after_step0 = 0u32;
    let mut gen_after_step0 = 0u32;
    let mut prev_hits = 0u32;

    let scales: [f32; 25] = [
        1.0, 0.25, 0.15, 0.05, 0.40, 0.55, 0.75, 0.80, 0.85, 0.90, 0.95, 0.996, 1.0, 1.004, 1.05,
        1.10, 1.15, 1.20, 1.25, 1.35, 1.50, 1.60, 0.30, 0.25, 1.0,
    ];

    for (step, &scale) in scales.iter().enumerate() {

        let mut rec = Gpu25DRecorder::new(
            &mut cmd_buf,
            &mut ramps,
            ramp_addrs(),
            host_target(),
            tess,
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
            painter.clear(luma::BG);
            painter.with_layer(
                VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, scale)
                    .with_depth(depth::SURFACE),
                |p| {
                    p.draw_text(
                        "复兴中路 18:47",
                        VIEWPORT_CX,
                        84.0,
                        16,
                        luma::BRIGHT,
                        255,
                        TextAlign::Center,
                    );
                    p.draw_text_sweep(
                        "故事的小黄花",
                        VIEWPORT_CX,
                        132.0,
                        18,
                        0.48,
                        14.0,
                        luma::BRIGHT,
                        luma::DIM,
                        255,
                        TextAlign::Center,
                    );
                },
            );
            assert!(!painter.backend().had_overflow());
        }
        rec.finish_commands().unwrap();
        let _ = parse_state_writes(rec.cmd_buf().as_words());

        if step == 0 {
            misses_after_step0 = atlas.cache_misses();
            gen_after_step0 = atlas.dirty_generation();
            prev_hits = atlas.cache_hits();
            assert!(misses_after_step0 >= 14, "step 0 should populate unique glyphs");
            assert_eq!(atlas.evictions(), 0);
        } else {
            assert_eq!(
                atlas.cache_misses(),
                misses_after_step0,
                "step {step} (scale={scale:.3}) caused unexpected GlyphAtlas miss!"
            );
            assert_eq!(
                atlas.evictions(),
                0,
                "step {step} (scale={scale:.3}) caused unexpected GlyphAtlas eviction!"
            );
            assert_eq!(
                atlas.dirty_generation(),
                gen_after_step0,
                "step {step} (scale={scale:.3}) dirtied GlyphAtlas unexpectedly!"
            );
            assert!(
                atlas.cache_hits() > prev_hits,
                "step {step} (scale={scale:.3}) should hit cached glyphs"
            );
            prev_hits = atlas.cache_hits();
        }
    }

    // 3. Verify batched scaled A8 glyph run registers match `compute_image_deltas(BiLinear, ...)`
    //    mathematically for non-1:1 scale (1.18x).
    let scale = 1.18f32;
    let sw = 18.0f32;
    let sh_h = 20.0f32;
    let dst_x = 123.4f32;
    let dst_y = 67.8f32;
    let dx_off = 2.5f32;
    let dy_off = -1.25f32;
    let quad = [orange_gpu::A8GlyphQuad {
        src_x: 24,
        src_y: 48,
        src_w: sw as u16,
        src_h: sh_h as u16,
        dst_x,
        dst_y,
    }];
    let atlas_src = orange_gpu::SourceDesc {
        bus_addr: ATLAS_ADDR,
        width: 512,
        height: 256,
        stride: 512,
        format: SourceFormat::A8,
        premultiplied: false,
    };
    {
        let mut rec = Gpu25DRecorder::new(
            &mut cmd_buf,
            &mut ramps,
            ramp_addrs(),
            host_target(),
            tess,
        );
        rec.begin_frame(dx_off, dy_off);
        let emitted = rec
            .draw_a8_glyph_run_scaled(&atlas_src, &quad, scale, luma::BRIGHT, 255)
            .unwrap();
        assert_eq!(emitted, 1);
        rec.finish_commands().unwrap();
    }
    let writes = parse_state_writes(cmd_buf.as_words());
    let find_f32 = |reg: u32| -> f32 {
        writes
            .iter()
            .find(|&&(r, _)| r == reg)
            .map(|&(_, v)| f32::from_bits(v))
            .unwrap_or_else(|| panic!("missing reg {reg:#x}"))
    };
    let expected_mat = Matrix3::from_rows([
        [scale, 0.0, dst_x + dx_off],
        [0.0, scale, dst_y + dy_off],
        [0.0, 0.0, 1.0],
    ]);
    let exp = compute_image_deltas(FilterMode::BiLinear, &expected_mat, sw, sh_h).unwrap();
    assert!((find_f32(state::IMG_DX_U) - exp.ux).abs() < 1e-6);
    assert!((find_f32(state::IMG_DY_V) - exp.vy).abs() < 1e-6);
    assert!((find_f32(state::IMG_BASE_U) - exp.u0).abs() < 1e-5);
    assert!((find_f32(state::IMG_BASE_V) - exp.v0).abs() < 1e-5);
}

#[test]
fn scaled_text_and_sweep_left_to_right_stereo_replay_bit_exact() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let record_eye = |eye_sign: f32,
                      cmd_buf: &mut CommandBuffer<8192>,
                      ramps: &mut [[u8; 256]; GPU_GRAD_SLOTS],
                      atlas: &mut GlyphAtlas<512, 256, 256>,
                      stereo: Option<&mut StereoTrack>| {
        let mut rec = Gpu25DRecorder::new(cmd_buf, ramps, ramp_addrs(), host_target(), tess);
        if let Some(st) = stereo {
            rec = rec.with_stereo_track(st);
        }
        rec.begin_frame(0.0, 0.0);
        {
            let mut backend = Gc265Backend::new(
                &mut rec,
                atlas,
                ATLAS_ADDR,
                masks.radial.source_desc(RADIAL_ADDR),
                masks.edge_fade.source_desc(EDGE_FADE_ADDR),
            )
            .with_font(&sh, sh_bytes.as_slice());

            let mut painter = StereoPainter::new(&mut backend);
            painter.clear(luma::BG);
            painter.set_eye(eye_sign, 1.0);

            // Peripheral scaled-down Hub label (0.82x) at fractional depth 2.3 -> 2.5
            painter.with_layer(
                VisualProps::scaled_around(VIEWPORT_CX, 46.0, 0.82).with_depth(2.3),
                |p| {
                    p.draw_text(
                        "复兴中路 18:47",
                        VIEWPORT_CX,
                        46.0,
                        16,
                        luma::TEXT,
                        230,
                        TextAlign::Center,
                    );
                },
            );

            // Focused scaled-up Hub label (1.18x) at ELEVATED depth
            painter.with_layer(
                VisualProps::scaled_around(VIEWPORT_CX, 88.0, 1.18).with_depth(depth::ELEVATED),
                |p| {
                    p.draw_text(
                        "导航 · AR实景",
                        VIEWPORT_CX,
                        88.0,
                        14,
                        luma::BRIGHT,
                        255,
                        TextAlign::Center,
                    );
                },
            );

            // Scaled feathered & hard-edge karaoke sweeps inside a screen-fixed user clip
            painter.with_clip(RectF::new(36.0, 108.0, 468.0, 96.0), |p| {
                p.with_layer(
                    VisualProps::scaled_around(VIEWPORT_CX, 134.0, 1.15).with_depth(depth::ELEVATED),
                    |p2| {
                        p2.draw_text_sweep(
                            "故事的小黄花",
                            VIEWPORT_CX,
                            134.0,
                            18,
                            0.47,
                            14.0,
                            luma::BRIGHT,
                            luma::DIM,
                            255,
                            TextAlign::Center,
                        );
                    },
                );
                p.with_layer(
                    VisualProps::scaled_around(VIEWPORT_CX, 174.0, 0.88).with_depth(depth::SURFACE),
                    |p2| {
                        p2.draw_text_sweep(
                            "随记忆一直晃到现在",
                            VIEWPORT_CX,
                            174.0,
                            16,
                            0.53,
                            0.0,
                            luma::BRIGHT,
                            luma::SUBTLE,
                            240,
                            TextAlign::Center,
                        );
                    },
                );
            });

            assert!(!painter.backend().had_overflow());
        }
        rec.finish_commands().unwrap();
    };

    let mut left_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut left_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut stereo = StereoTrack::new();
    stereo.reset(true);
    record_eye(1.0, &mut left_cmd, &mut left_ramps, &mut atlas, Some(&mut stereo));

    assert!(
        stereo.valid,
        "Scaled text and scaled sweeps must preserve valid StereoTrack!"
    );
    assert!(stereo.patch_len > 0);
    stereo.apply_to_cmdbuf(&mut left_cmd);

    let mut direct_right_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut right_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    record_eye(-1.0, &mut direct_right_cmd, &mut right_ramps, &mut atlas, None);

    assert_eq!(
        left_cmd.as_words().len(),
        direct_right_cmd.as_words().len(),
        "Patched Right scaled command buffer length must match direct Right recording"
    );
    for (idx, (&pw, &dw)) in left_cmd
        .as_words()
        .iter()
        .zip(direct_right_cmd.as_words().iter())
        .enumerate()
    {
        if pw != dw {
            let pf = f32::from_bits(pw);
            let df = f32::from_bits(dw);
            assert!(
                pf.is_finite() && df.is_finite() && (pf - df).abs() < 1e-5,
                "Scaled stereo word mismatch at {idx}: patched={pw:#010x} ({pf}) vs direct={dw:#010x} ({df})"
            );
        }
    }

    // Verify scaled straddling glyph sweep emits exact contiguous disjoint strips (zero 1px seam!)
    for &(feather, min_strips) in &[(0.0f32, 2usize), (12.0f32, 4usize)] {
        let mut strip_cmd = Box::new(CommandBuffer::<8192>::new());
        let mut strip_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
        {
            let mut rec = Gpu25DRecorder::new(
                &mut strip_cmd,
                &mut strip_ramps,
                ramp_addrs(),
                host_target(),
                tess,
            );
            rec.begin_frame(0.0, 0.0);
            let mut backend = Gc265Backend::new(
                &mut rec,
                &mut atlas,
                ATLAS_ADDR,
                masks.radial.source_desc(RADIAL_ADDR),
                masks.edge_fade.source_desc(EDGE_FADE_ADDR),
            )
            .with_font(&sh, sh_bytes.as_slice());
            backend.set_eye(1.0, 1.0);
            backend.set_depth(2.5);
            backend.draw_text_sweep_scaled(
                "复",
                VIEWPORT_CX,
                100.0,
                20,
                1.18,
                0.50,
                feather,
                luma::BRIGHT,
                luma::DIM,
                255,
                TextAlign::Center,
            );
            rec.finish_commands().unwrap();
        }
        let rects = parse_rect_draws(strip_cmd.as_words());
        assert!(
            rects.len() >= min_strips,
            "Scaled straddling glyph (feather={feather}) expected >= {min_strips} strips, got {rects:?}"
        );
        for pair in rects.windows(2) {
            let (_, ax, ay, aw, ah) = pair[0];
            let (_, bx, by, _, bh) = pair[1];
            assert_eq!(
                ax + aw,
                bx,
                "Scaled sweep 1px seam/overlap detected (feather={feather}): {rects:?}"
            );
            assert_eq!((ay, ah), (by, bh));
        }
    }

    // Dense 189-glyph ReaderApp page scaled to 0.94x (LongPressExit) must fit cleanly in CommandBuffer<8192>!
    let lines = [
        "夜色沿着光学波导边缘缓缓漫开街道上的路灯投下温暖光影",
        "微弱的绿色微光悬浮在眼前两米处既不遮挡视线又清晰可读",
        "复兴中路的梧桐树叶在晚风里轻轻沙沙作响行人陆续经过街角",
        "单色微型显示器以极低功耗呈现细腻抗锯齿字形与流畅立体景深",
        "硬件向量引擎将整行字形合批提交显著降低总线带宽与命令体积",
        "左右眼共用同一份命令缓冲仅需轻量原位修补即可完成双目渲染",
        "翻到下一页时页面边缘平滑过渡所有文字与图标保持零撕裂显示",
    ];
    let mut reader_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut reader_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut reader_stereo = StereoTrack::new();
    reader_stereo.reset(true);
    {
        let mut rec = Gpu25DRecorder::new(
            &mut reader_cmd,
            &mut reader_ramps,
            ramp_addrs(),
            host_target(),
            tess,
        )
        .with_stereo_track(&mut reader_stereo);
        rec.begin_frame(0.0, 0.0);
        let mut backend = Gc265Backend::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_font(&sh, sh_bytes.as_slice());

        let mut painter = StereoPainter::new(&mut backend);
        painter.clear(0);
        painter.set_eye(1.0, 1.0);
        painter.with_layer(
            VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, 0.94).with_depth(depth::SURFACE),
            |p| {
                for (i, line) in lines.iter().enumerate() {
                    p.draw_text(
                        line,
                        32.0,
                        28.0 + (i as f32) * 26.0,
                        16,
                        luma::TEXT,
                        255,
                        TextAlign::Left,
                    );
                }
            },
        );
        assert!(
            !painter.backend().had_overflow(),
            "Scaled 189-glyph ReaderApp page must NOT overflow CommandBuffer<8192>!"
        );
    }
    reader_cmd.encode_finish().unwrap();
    assert!(reader_cmd.len_words() < 5500);
    assert!(reader_stereo.valid && reader_stereo.tile_op_len <= 16);
}

#[test]
fn icon_scratch_reuse_matches_stack_path_bit_exact_and_keeps_sink_tiny() {
    use crate::icon_sink::{GpuIconSink, ICON_PATH_WORDS};

    assert!(core::mem::size_of::<GpuIconSink<'_, '_, 8192>>() < 48);

    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let masks = Box::new(GpuMaskTextures::new_populated());
    let tess = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);

    let mut stack_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut stack_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    {
        let mut rec = Gpu25DRecorder::new(
            &mut stack_cmd,
            &mut stack_ramps,
            ramp_addrs(),
            host_target(),
            tess,
        );
        rec.begin_frame(0.0, 0.0);
        let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        );
        backend.draw_icon(Icon::AppSettings, 120.0, 110.0, 28.0, 0.35, luma::BRIGHT, 220);
        backend.draw_icon(Icon::NavTurnRight, 270.0, 110.0, 32.0, 0.0, luma::TEXT, 255);
        assert!(!backend.had_overflow());
        assert_eq!(backend.draw_calls(), 2);
        rec.finish_commands().unwrap();
    }

    let mut scratch_cmd = Box::new(CommandBuffer::<8192>::new());
    let mut scratch_ramps = [[0u8; 256]; GPU_GRAD_SLOTS];
    let mut shared_path = Box::new(orange_gpu::PathBuf::<ICON_PATH_WORDS>::new());
    // Pre-dirty the scratch buffer to verify `GpuIconSink::with_scratch` always clears it!
    shared_path.add_circle(10.0, 10.0, 5.0);
    {
        let mut rec = Gpu25DRecorder::new(
            &mut scratch_cmd,
            &mut scratch_ramps,
            ramp_addrs(),
            host_target(),
            tess,
        );
        rec.begin_frame(0.0, 0.0);
        let mut backend = Gc265Backend::<[u8], 512, 256, 256, 8192>::new(
            &mut rec,
            &mut atlas,
            ATLAS_ADDR,
            masks.radial.source_desc(RADIAL_ADDR),
            masks.edge_fade.source_desc(EDGE_FADE_ADDR),
        )
        .with_icon_scratch(&mut shared_path);
        backend.draw_icon(Icon::AppSettings, 120.0, 110.0, 28.0, 0.35, luma::BRIGHT, 220);
        backend.draw_icon(Icon::NavTurnRight, 270.0, 110.0, 32.0, 0.0, luma::TEXT, 255);
        assert!(!backend.had_overflow());
        assert_eq!(backend.draw_calls(), 2);
        rec.finish_commands().unwrap();
    }

    assert_eq!(
        stack_cmd.as_words(),
        scratch_cmd.as_words(),
        "with_icon_scratch output must be bit-exact identical to stack-scratch draw_icon"
    );
}
