use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};

use crate::*;

const TARGET_PHRASE: &str = "复兴中路 全家便利店 星巴克 故事的小黄花 三体 18:47";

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

/// Simulates a paged SPI NAND LittleFS file handle where each `read_at` returns
/// at most `page_limit` bytes and counts I/O operations.
struct PagedFlashSource<'a> {
    bytes: &'a [u8],
    page_limit: usize,
    read_calls: AtomicUsize,
    bytes_read: AtomicUsize,
}

impl<'a> PagedFlashSource<'a> {
    fn new(bytes: &'a [u8], page_limit: usize) -> Self {
        Self {
            bytes,
            page_limit,
            read_calls: AtomicUsize::new(0),
            bytes_read: AtomicUsize::new(0),
        }
    }

    fn calls(&self) -> usize {
        self.read_calls.load(Ordering::Relaxed)
    }

    fn total_bytes_read(&self) -> usize {
        self.bytes_read.load(Ordering::Relaxed)
    }
}

impl FontData for PagedFlashSource<'_> {
    fn len(&self) -> usize {
        self.bytes.len()
    }

    fn read_at(&self, offset: usize, out: &mut [u8]) -> usize {
        self.read_calls.fetch_add(1, Ordering::Relaxed);
        if offset >= self.bytes.len() || out.is_empty() {
            return 0;
        }
        let n = (self.bytes.len() - offset).min(out.len()).min(self.page_limit);
        out[..n].copy_from_slice(&self.bytes[offset..offset + n]);
        self.bytes_read.fetch_add(n, Ordering::Relaxed);
        n
    }
}

fn check_antialiased_bitmap(
    buf: &[u8],
    w: usize,
    h: usize,
    stride: usize,
    min_peak: u8,
    label: &str,
) {
    assert!(w > 0 && h > 0, "{label}: expected non-empty bitmap");
    let mut lit = 0usize;
    let mut mid_gray = 0usize;
    let mut max_val = 0u8;
    for y in 0..h {
        for x in 0..w {
            let v = buf[y * stride + x];
            if v > 0 {
                lit += 1;
            }
            if v > 0 && v < 255 {
                mid_gray += 1;
            }
            if v > max_val {
                max_val = v;
            }
        }
    }
    assert!(lit > 0, "{label}: bitmap had zero lit pixels");
    assert!(
        max_val >= min_peak,
        "{label}: expected foreground alpha (>= {min_peak}), got {max_val}"
    );
    assert!(
        mid_gray > 0,
        "{label}: expected smooth anti-aliased intermediate gray pixels (1..=254), got 0 (1-bit jagged)"
    );
}

#[test]
fn struct_footprints_and_alignment() {
    assert!(
        core::mem::size_of::<TtfFont>() <= 128,
        "TtfFont too large: {} bytes",
        core::mem::size_of::<TtfFont>()
    );
    assert_eq!(core::mem::align_of::<GlyphAtlas<512, 256, 256>>(), 64);
    assert_eq!(core::mem::align_of::<GlyphAtlas<512, 512, 512>>(), 64);

    let atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    assert_eq!(atlas.pixels().as_ptr() as usize % 64, 0);
    assert_eq!(atlas.width(), 512);
    assert_eq!(atlas.height(), 256);
    assert_eq!(atlas.stride(), 512);
    assert_eq!(atlas.pixels().len(), 512 * 256);
    assert!(atlas.small_capacity() >= 100);
    assert!(atlas.large_capacity() >= 16);
}

#[test]
fn analytical_rasterizer_exact_area_geometry() {
    let mut scratch = RasterScratch::new();

    // 1. Subpixel-shifted 4x4 rectangle [1.25..5.25] x [1.0..5.0] in 8x8 grid.
    // Remember Rasterizer transforms (fx, fy) -> (fx*scale + ox, oy - fy*scale).
    // With scale = 1.0, ox = 0.0, oy = 8.0: fy = 8 - ry.
    let mut rast = Rasterizer::new(&mut scratch, 8, 8, 1.0, 0.0, 8.0);
    // Rectangle in Y-up: x in [1.25, 5.25], y in [3.0, 7.0] -> ry in [1.0, 5.0].
    rast.move_to(1.25, 7.0);
    rast.line_to(1.25, 3.0);
    rast.line_to(5.25, 3.0);
    rast.line_to(5.25, 7.0);
    rast.close();
    let mut out = [0u8; 64];
    rast.finish(&mut out, 8);

    // Row 0 and Row 5..7 must be 0.
    for x in 0..8 {
        assert_eq!(out[x], 0);
        assert_eq!(out[5 * 8 + x], 0);
    }
    // Rows 1..=4: x=0 -> 0, x=1 -> 0.75*255=191, x=2..4 -> 255, x=5 -> 0.25*255=64, x=6..7 -> 0.
    for y in 1..=4 {
        assert_eq!(out[y * 8], 0);
        assert!((out[y * 8 + 1] as i32 - 191).abs() <= 1, "got {}", out[y * 8 + 1]);
        assert_eq!(out[y * 8 + 2], 255);
        assert_eq!(out[y * 8 + 3], 255);
        assert_eq!(out[y * 8 + 4], 255);
        assert!((out[y * 8 + 5] as i32 - 64).abs() <= 1, "got {}", out[y * 8 + 5]);
        assert_eq!(out[y * 8 + 6], 0);
    }

    // 2. Right triangle covering exact half of a 10x10 square -> total area = 50.0 px.
    let mut rast = Rasterizer::new(&mut scratch, 10, 10, 1.0, 0.0, 10.0);
    rast.move_to(0.0, 10.0);
    rast.line_to(10.0, 0.0);
    rast.line_to(10.0, 10.0);
    rast.close();
    let mut tri = [0u8; 100];
    rast.finish(&mut tri, 10);
    let area: f32 = tri.iter().map(|&v| v as f32 / 255.0).sum();
    assert!((area - 50.0).abs() < 0.25, "expected triangle area ~50.0, got {area}");
    // Diagonal pixels (i, i) should be ~50% coverage (~128).
    for i in 0..10 {
        assert!((tri[i * 10 + i] as i32 - 128).abs() <= 1);
    }
}

#[test]
fn parse_real_ttf_fonts_and_error_handling() {
    // Error cases
    assert_eq!(TtfFont::parse(&[][..]).unwrap_err(), TtfError::Truncated);
    assert_eq!(
        TtfFont::parse(&b"OTTO\0\x01\0\0\0\0\0\0"[..]).unwrap_err(),
        TtfError::InvalidSfnt
    );

    // SourceHanSansCN_Regular.ttf (long 32-bit loca, Format 4 cmap, CJK + ASCII)
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).expect("parse SourceHanSansCN_Regular.ttf");
    assert_eq!(sh.units_per_em, 1000);
    assert_eq!(sh.index_to_loc_format, 1);
    assert_eq!(sh.num_glyphs, 1461);
    assert!(sh.has_cmap_format4());
    assert!(sh.ascent > 0 && sh.descent < 0);

    // RobotoCondensed-Light.ttf (short 16-bit loca, Format 4 cmap, simple + composite Latin glyphs)
    let rc_bytes = load_font_bytes(r"fonts\RobotoCondensed-Light.ttf");
    let rc = TtfFont::parse(rc_bytes.as_slice()).expect("parse RobotoCondensed-Light.ttf");
    assert_eq!(rc.units_per_em, 2048);
    assert_eq!(rc.index_to_loc_format, 0);
    assert_eq!(rc.num_glyphs, 256);
    assert!(rc.has_cmap_format4());
    for ch in "18:47RayNeo".chars() {
        assert!(rc.glyph_id(rc_bytes.as_slice(), ch).is_some(), "missing {ch}");
    }
}

#[test]
fn streaming_paged_flash_reader_matches_slice_byte_for_byte() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let slice: &[u8] = &sh_bytes;
    let flash = PagedFlashSource::new(slice, 128);

    let f_slice = TtfFont::parse(slice).unwrap();
    let f_flash = TtfFont::parse(&flash).unwrap();
    assert_eq!(f_slice.units_per_em, f_flash.units_per_em);
    assert_eq!(f_slice.num_glyphs, f_flash.num_glyphs);

    let mut scratch_a = RasterScratch::new();
    let mut scratch_b = RasterScratch::new();
    let mut buf_a = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];
    let mut buf_b = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];

    for ch in "复中路全便利星克事的小三体18:47".chars() {
        let gid_a = f_slice.glyph_id(slice, ch).expect("present in subset");
        let gid_b = f_flash.glyph_id(&flash, ch).expect("present in subset");
        assert_eq!(gid_a, gid_b);
        assert_eq!(f_slice.hmetrics(slice, gid_a), f_flash.hmetrics(&flash, gid_b));

        buf_a.fill(0);
        buf_b.fill(0);
        let ma = rasterize_glyph(
            &f_slice,
            slice,
            gid_a,
            24.0,
            MAX_GLYPH_DIM,
            MAX_GLYPH_DIM,
            &mut scratch_a,
            &mut buf_a,
            MAX_GLYPH_DIM,
        );
        let mb = rasterize_glyph(
            &f_flash,
            &flash,
            gid_b,
            24.0,
            MAX_GLYPH_DIM,
            MAX_GLYPH_DIM,
            &mut scratch_b,
            &mut buf_b,
            MAX_GLYPH_DIM,
        );
        assert_eq!(ma, mb);
        assert_eq!(buf_a, buf_b);
    }

    // Streaming reader must read only a small fraction of the 329 KiB font file!
    assert!(flash.calls() > 0);
    assert!(
        flash.total_bytes_read() < sh_bytes.len() / 2,
        "streaming reader read too much: {} / {} bytes",
        flash.total_bytes_read(),
        sh_bytes.len()
    );
}

#[test]
fn rasterize_source_han_sans_cn_all_sizes_and_composite_roboto() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();
    let mut scratch = RasterScratch::new();
    let mut buf = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];

    // Verify all sizes 12, 14, 16, 18, 24, 36, 48 px on glyphs present in SourceHanSansCN_Regular.ttf.
    let present_in_subset: Vec<char> = TARGET_PHRASE
        .chars()
        .filter(|&c| c != ' ' && sh.glyph_id(sh_bytes.as_slice(), c).is_some())
        .collect();
    assert!(
        present_in_subset.len() >= 18,
        "expected >= 18 chars from target phrase in SourceHanSansCN subset, got {}",
        present_in_subset.len()
    );

    for &size_px in &[12u8, 14, 16, 18, 24, 36, 48] {
        for &ch in &present_in_subset {
            let gid = sh.glyph_id(sh_bytes.as_slice(), ch).unwrap();
            buf.fill(0);
            let m = rasterize_glyph(
                &sh,
                sh_bytes.as_slice(),
                gid,
                size_px as f32,
                MAX_GLYPH_DIM,
                MAX_GLYPH_DIM,
                &mut scratch,
                &mut buf,
                MAX_GLYPH_DIM,
            );
            assert!(m.advance_x > 0.0);
            check_antialiased_bitmap(
                &buf,
                m.width as usize,
                m.height as usize,
                MAX_GLYPH_DIM,
                128,
                &format!("SourceHanSansCN '{ch}' @ {size_px}px"),
            );
        }
    }

    // Verify composite glyphs in RobotoCondensed-Light.ttf (which has 78 composite glyphs, e.g. accented Latin).
    let rc_bytes = load_font_bytes(r"fonts\RobotoCondensed-Light.ttf");
    let rc = TtfFont::parse(rc_bytes.as_slice()).unwrap();

    // Find glyphs in RobotoCondensed whose `glyf` header has numberOfContours < 0 (composite).
    let mut composite_tested = 0usize;
    for cp in 0x00C0u32..=0x017Fu32 {
        let Some(ch) = char::from_u32(cp) else { continue };
        let Some(gid) = rc.glyph_id(rc_bytes.as_slice(), ch) else {
            continue;
        };
        buf.fill(0);
        let m = rasterize_glyph(
            &rc,
            rc_bytes.as_slice(),
            gid,
            24.0,
            MAX_GLYPH_DIM,
            MAX_GLYPH_DIM,
            &mut scratch,
            &mut buf,
            MAX_GLYPH_DIM,
        );
        if m.width > 0 && m.height > 0 {
            check_antialiased_bitmap(
                &buf,
                m.width as usize,
                m.height as usize,
                MAX_GLYPH_DIM,
                128,
                &format!("RobotoCondensed composite '{ch}' (gid {gid}) @ 24px"),
            );
            composite_tested += 1;
        }
    }
    assert!(
        composite_tested >= 20,
        "expected >= 20 accented/composite glyphs in RobotoCondensed-Light.ttf, got {composite_tested}"
    );

    // Also test hero clock digits "18:47" in RobotoCondensed at 16, 24, 36, 46 px.
    for &size_px in &[16u8, 24, 36, 46] {
        for ch in "18:47".chars() {
            let gid = rc.glyph_id(rc_bytes.as_slice(), ch).unwrap();
            buf.fill(0);
            let m = rasterize_glyph(
                &rc,
                rc_bytes.as_slice(),
                gid,
                size_px as f32,
                MAX_GLYPH_DIM,
                MAX_GLYPH_DIM,
                &mut scratch,
                &mut buf,
                MAX_GLYPH_DIM,
            );
            check_antialiased_bitmap(
                &buf,
                m.width as usize,
                m.height as usize,
                MAX_GLYPH_DIM,
                128,
                &format!("RobotoCondensed '{ch}' @ {size_px}px"),
            );
        }
    }
}

#[test]
fn rasterize_full_target_phrase_and_cmap_format12_on_noto_sans_sc() {
    let noto_bytes = load_font_bytes(r"font-cache\NotoSansSC[wght].ttf");
    let noto = TtfFont::parse(noto_bytes.as_slice()).expect("parse NotoSansSC[wght].ttf");
    assert!(noto.has_cmap_format4());
    assert!(noto.has_cmap_format12());

    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());

    // Every single character of the full target phrase must map identically via Format 4 and Format 12,
    // and every non-space glyph must produce smooth anti-aliased A8 coverage!
    for &size_px in &[14u8, 18, 24, 36] {
        for ch in TARGET_PHRASE.chars() {
            let gid12 = noto
                .glyph_id_format12(noto_bytes.as_slice(), ch as u32)
                .unwrap_or_else(|| panic!("Format 12 missing '{ch}'"));
            let gid4 = noto
                .glyph_id_format4(noto_bytes.as_slice(), ch as u16)
                .unwrap_or_else(|| panic!("Format 4 missing '{ch}'"));
            assert_eq!(gid12, gid4, "Format 4 vs Format 12 mismatch on '{ch}'");

            let entry = atlas.get_or_rasterize(Some(&noto), Some(noto_bytes.as_slice()), ch, size_px);
            assert!(entry.advance_x > 0.0);
            if ch == ' ' {
                assert_eq!(entry.w, 0);
                assert_eq!(entry.h, 0);
            } else {
                let off = entry.atlas_y as usize * atlas.stride() + entry.atlas_x as usize;
                // NotoSansSC[wght].ttf default glyf master is weight 100 (Thin), so 14px stems are ~0.5px wide.
                let min_peak = if size_px >= 24 { 128 } else { 80 };
                check_antialiased_bitmap(
                    &atlas.pixels()[off..],
                    entry.w as usize,
                    entry.h as usize,
                    atlas.stride(),
                    min_peak,
                    &format!("NotoSansSC '{ch}' @ {size_px}px"),
                );
            }
        }
    }
}

#[test]
fn atlas_guard_band_invariant_and_dirty_generation() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());

    assert_eq!(atlas.dirty_generation(), 0);

    let mut entries = Vec::new();
    // Populate small bucket (16px) and large bucket (36px).
    for ch in TARGET_PHRASE.chars() {
        if ch == ' ' {
            continue;
        }
        let gen_before = atlas.dirty_generation();
        let e16 = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, 16);
        let gen_after = atlas.dirty_generation();
        assert!(gen_after >= gen_before);
        entries.push((ch, 16u8, e16));
    }
    for ch in "18:47复中路三体".chars() {
        let e36 = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, 36);
        entries.push((ch, 36u8, e36));
    }

    // Re-querying cached entries must NOT increment dirty_generation and must increment cache_hits.
    let gen_steady = atlas.dirty_generation();
    let hits_before = atlas.cache_hits();
    for &(ch, sz, prev) in &entries {
        let again = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, sz);
        assert_eq!(again, prev);
    }
    assert_eq!(atlas.dirty_generation(), gen_steady);
    assert_eq!(atlas.cache_hits(), hits_before + entries.len() as u32);

    // Check 1-pixel transparent 0x00 guard band around ALL 4 sides + 4 corners of EVERY cached glyph!
    let px = atlas.pixels();
    let stride = atlas.stride();
    for &(ch, sz, e) in &entries {
        if e.w == 0 || e.h == 0 {
            continue;
        }
        let x0 = e.atlas_x as usize;
        let y0 = e.atlas_y as usize;
        let w = e.w as usize;
        let h = e.h as usize;
        assert!(x0 >= 1 && y0 >= 1, "glyph '{ch}'@{sz} lacks top/left border");
        assert!(x0 + w < atlas.width() && y0 + h < atlas.height());

        // Top and bottom 1 px border (including diagonal corners).
        for x in (x0 - 1)..=(x0 + w) {
            assert_eq!(
                px[(y0 - 1) * stride + x],
                0,
                "top guard band polluted for '{ch}'@{sz} at ({x}, {})",
                y0 - 1
            );
            assert_eq!(
                px[(y0 + h) * stride + x],
                0,
                "bottom guard band polluted for '{ch}'@{sz} at ({x}, {})",
                y0 + h
            );
        }
        // Left and right 1 px border.
        for y in y0..(y0 + h) {
            assert_eq!(
                px[y * stride + (x0 - 1)],
                0,
                "left guard band polluted for '{ch}'@{sz} at ({}, {y})",
                x0 - 1
            );
            assert_eq!(
                px[y * stride + (x0 + w)],
                0,
                "right guard band polluted for '{ch}'@{sz} at ({}, {y})",
                x0 + w
            );
        }
    }
}

#[test]
fn atlas_lru_eviction_and_full_hash_table_stress() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    // Tiny 12-slot atlas where small_cap + large_cap == SLOTS (100% hash table occupancy!).
    let mut atlas = Box::new(GlyphAtlas::<128, 128, 12>::new());
    assert_eq!(atlas.capacity(), 12);
    assert!(atlas.small_capacity() > 0 && atlas.large_capacity() > 0);

    // Collect 60 valid non-space characters from the font + ASCII.
    let mut chars = Vec::new();
    for c in '!'..='~' {
        chars.push(c);
    }
    for c in "复中路全便利星克事的小三体".chars() {
        chars.push(c);
    }

    // Stress both small (16px) and large (32px) buckets with hundreds of inserts/evictions.
    for round in 0..3 {
        for (i, &ch) in chars.iter().enumerate() {
            let sz = if i % 5 == 0 { 32u8 } else { 16u8 };
            let e = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, sz);
            assert!(e.w > 0 && e.h > 0, "round {round} ch '{ch}'@{sz} empty");

            // Touch a hot small glyph ('中') and hot large glyph ('8') repeatedly so Clock keeps them.
            let hot_s = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), '中', 16);
            let hot_l = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), '8', 32);
            assert!(hot_s.w > 0 && hot_l.w > 0);
        }
    }

    assert!(
        atlas.evictions() > 150,
        "expected heavy LRU eviction activity, got {}",
        atlas.evictions()
    );
    assert!(
        atlas.cache_hits() > 100,
        "expected hot glyphs to hit cache, got {}",
        atlas.cache_hits()
    );

    // Verify a freshly rasterized glyph still produces exact pixels after heavy eviction.
    let e_post = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), '路', 16);
    let off = e_post.atlas_y as usize * atlas.stride() + e_post.atlas_x as usize;
    check_antialiased_bitmap(
        &atlas.pixels()[off..],
        e_post.w as usize,
        e_post.h as usize,
        atlas.stride(),
        128,
        "post-eviction '路'@16",
    );

    // Verify clear() resets state cleanly.
    let gen_before_clear = atlas.dirty_generation();
    atlas.clear();
    assert_eq!(atlas.cache_hits(), 0);
    assert_eq!(atlas.cache_misses(), 0);
    assert_eq!(atlas.evictions(), 0);
    assert_eq!(atlas.dirty_generation(), gen_before_clear.wrapping_add(1));
    assert!(atlas.pixels().iter().all(|&b| b == 0));
}

#[test]
fn ascii_fallback_and_automatic_ttf_upgrade() {
    let mut atlas = Box::new(GlyphAtlas::<256, 128, 64>::new());

    // Render crisp ASCII text with NO TTF mounted (`font = None, data = None`).
    for &sz in &[10u8, 12, 16, 28] {
        for ch in "RayNeo 18:47!".chars() {
            let e = atlas.get_or_rasterize(None, None::<&[u8]>, ch, sz);
            assert!(e.advance_x > 0.0);
            if ch == ' ' {
                assert_eq!(e.w, 0);
            } else {
                assert!(e.w > 0 && e.h > 0, "fallback '{ch}'@{sz} empty");
                let off = e.atlas_y as usize * atlas.stride() + e.atlas_x as usize;
                let mut lit = 0;
                for y in 0..e.h as usize {
                    for x in 0..e.w as usize {
                        if atlas.pixels()[off + y * atlas.stride() + x] > 0 {
                            lit += 1;
                        }
                    }
                }
                assert!(lit > 0, "fallback '{ch}'@{sz} had 0 lit pixels");
            }
        }
    }

    // Now mount a TTF onto the SAME atlas without calling clear() -> must upgrade to smooth AA TTF!
    let rc_bytes = load_font_bytes(r"fonts\RobotoCondensed-Light.ttf");
    let rc = TtfFont::parse(rc_bytes.as_slice()).unwrap();
    let e_ttf = atlas.get_or_rasterize(Some(&rc), Some(rc_bytes.as_slice()), '8', 28);
    let off = e_ttf.atlas_y as usize * atlas.stride() + e_ttf.atlas_x as usize;
    check_antialiased_bitmap(
        &atlas.pixels()[off..],
        e_ttf.w as usize,
        e_ttf.h as usize,
        atlas.stride(),
        128,
        "upgraded TTF '8'@28",
    );
}

#[test]
fn utf8_measure_and_cjk_aware_line_wrapping() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    // 1. measure_line with TTF and with fallback
    let (w_ttf, h_ttf) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), "三体 18:47", 16);
    assert!(w_ttf > 50.0 && w_ttf < 120.0, "unexpected width {w_ttf}");
    assert!(h_ttf > 16.0 && h_ttf < 32.0, "unexpected height {h_ttf}");

    let (w_fb, h_fb) = measure_line(None, None::<&[u8]>, "18:47", 16);
    assert_eq!(w_fb, 40.0); // 5 * 8 px
    assert_eq!(h_fb, 16.0);

    // 2. Pure CJK character-boundary wrapping
    let cjk = "复兴中路全家便利店星巴克故事的小黄花三体";
    let wrapped: heapless::Vec<&str, 16> =
        wrap_text(Some(&sh), Some(sh_bytes.as_slice()), cjk, 16, 80.0);
    assert!(wrapped.len() >= 4, "expected >= 4 wrapped CJK lines, got {:?}", wrapped);
    let rejoined: String = wrapped.iter().copied().collect();
    assert_eq!(rejoined, cjk);
    for line in &wrapped {
        let (lw, _) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), line, 16);
        assert!(
            lw <= 80.0 + 0.01,
            "wrapped CJK line `{line}` width {lw} exceeded 80.0"
        );
    }

    // 3. Mixed CJK + ASCII spaces + English words: keep English words unbroken when they fit.
    let mixed = "在 Starbucks 喝咖啡 18:47";
    let mixed_lines = wrap_text::<8, _>(Some(&sh), Some(sh_bytes.as_slice()), mixed, 16, 96.0);
    assert!(mixed_lines.len() >= 2, "got {:?}", mixed_lines);
    assert!(
        mixed_lines.iter().any(|l| l.contains("Starbucks")),
        "English word `Starbucks` was split across lines: {:?}",
        mixed_lines
    );
    for line in &mixed_lines {
        let (lw, _) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), line, 16);
        assert!(lw <= 96.0 + 0.01, "line `{line}` width {lw} > 96.0");
    }

    // 4. Explicit newlines (\n and \r\n) + empty lines
    let multi = "第一行\n\n第三行\r\n第四行";
    let multi_lines = wrap_text::<8, _>(Some(&sh), Some(sh_bytes.as_slice()), multi, 16, 200.0);
    assert_eq!(multi_lines.as_slice(), &["第一行", "", "第三行", "第四行"]);

    // 5. MAX_LINES cap & degenerate inputs (must never panic or infinite-loop)
    let capped = wrap_text::<2, _>(Some(&sh), Some(sh_bytes.as_slice()), cjk, 16, 48.0);
    assert_eq!(capped.len(), 2);

    let empty = wrap_text::<4, _>(None, None::<&[u8]>, "", 16, 100.0);
    assert!(empty.is_empty());

    let zero_w = wrap_text::<8, _>(None, None::<&[u8]>, "ABCDE", 16, 0.0);
    assert_eq!(zero_w.as_slice(), &["A", "B", "C", "D", "E"]);
}

#[test]
fn exhaustive_all_shipping_font_glyphs_and_visual_sanity() {
    // Exhaustively decode and rasterize EVERY glyph in SourceHanSansCN_Regular.ttf (1461 glyphs)
    // and RobotoCondensed-Light.ttf (256 glyphs, including all 78 composites) to guarantee zero panics.
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();
    let rc_bytes = load_font_bytes(r"fonts\RobotoCondensed-Light.ttf");
    let rc = TtfFont::parse(rc_bytes.as_slice()).unwrap();

    let mut scratch = RasterScratch::new();
    let mut buf = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];

    let mut sh_rendered = 0usize;
    for gid in 0..sh.num_glyphs {
        let m = rasterize_glyph(
            &sh,
            sh_bytes.as_slice(),
            gid,
            18.0,
            MAX_GLYPH_DIM,
            MAX_GLYPH_DIM,
            &mut scratch,
            &mut buf,
            MAX_GLYPH_DIM,
        );
        if m.width > 0 && m.height > 0 {
            sh_rendered += 1;
        }
    }
    assert!(sh_rendered >= 1450, "expected >= 1450 rendered CJK glyphs, got {sh_rendered}");

    let mut rc_rendered = 0usize;
    for gid in 0..rc.num_glyphs {
        let m = rasterize_glyph(
            &rc,
            rc_bytes.as_slice(),
            gid,
            24.0,
            MAX_GLYPH_DIM,
            MAX_GLYPH_DIM,
            &mut scratch,
            &mut buf,
            MAX_GLYPH_DIM,
        );
        if m.width > 0 && m.height > 0 {
            rc_rendered += 1;
        }
    }
    assert!(rc_rendered >= 230, "expected >= 230 rendered Roboto glyphs, got {rc_rendered}");

    // Print footprints and visual grayscale preview when run with --nocapture.
    println!(
        "Footprints: TtfFont={} B, GlyphEntry={} B, RasterScratch={} B, Atlas<512,256,256>={} B (small={}, large={}), Atlas<512,512,512>={} B",
        core::mem::size_of::<TtfFont>(),
        core::mem::size_of::<GlyphEntry>(),
        core::mem::size_of::<RasterScratch>(),
        core::mem::size_of::<GlyphAtlas<512, 256, 256>>(),
        GlyphAtlas::<512, 256, 256>::new().small_capacity(),
        GlyphAtlas::<512, 256, 256>::new().large_capacity(),
        core::mem::size_of::<GlyphAtlas<512, 512, 512>>(),
    );

    const RAMP: &[u8] = b" .:-=+*#%@";
    for &(ch, sz) in &[('复', 18u8), ('路', 18u8), ('8', 24u8)] {
        let gid = sh.glyph_id(sh_bytes.as_slice(), ch).unwrap();
        buf.fill(0);
        let m = rasterize_glyph(
            &sh,
            sh_bytes.as_slice(),
            gid,
            sz as f32,
            MAX_GLYPH_DIM,
            MAX_GLYPH_DIM,
            &mut scratch,
            &mut buf,
            MAX_GLYPH_DIM,
        );
        println!("--- '{ch}' @ {sz}px ({}x{}, bx={}, by={}, adv={:.1}) ---", m.width, m.height, m.bearing_x, m.bearing_y, m.advance_x);
        for y in 0..m.height as usize {
            let mut row = String::with_capacity(m.width as usize);
            for x in 0..m.width as usize {
                let v = buf[y * MAX_GLYPH_DIM + x] as usize;
                let idx = (v * (RAMP.len() - 1) + 127) / 255;
                row.push(RAMP[idx] as char);
            }
            println!("|{row}|");
        }
    }
}
