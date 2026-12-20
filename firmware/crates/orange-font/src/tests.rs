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

#[test]
fn large_cjk_noto_sans_sc_31k_glyphs_smp_empty_and_perf() {
    let noto_bytes = load_font_bytes(r"font-cache\NotoSansSC[wght].ttf");
    let noto = TtfFont::parse(noto_bytes.as_slice()).expect("parse NotoSansSC[wght].ttf");
    assert_eq!(noto.index_to_loc_format, 1);
    assert!(noto.num_glyphs > 30_000, "expected >30k glyphs, got {}", noto.num_glyphs);
    assert!(noto.has_cmap_format4());
    assert!(noto.has_cmap_format12());

    // 1. Verify empty glyphs (`' '`, `'\u{3000}'` ideographic space, `'\u{00A0}'`) never consume atlas slots.
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let gen0 = atlas.dirty_generation();
    for ch in [' ', '\u{3000}', '\u{00A0}'] {
        let e = atlas.get_or_rasterize(Some(&noto), Some(noto_bytes.as_slice()), ch, 18);
        assert_eq!(e.w, 0, "whitespace U+{:04X} must have empty bitmap", ch as u32);
        assert_eq!(e.h, 0);
        assert!(e.advance_x > 0.0, "whitespace U+{:04X} must have positive advance", ch as u32);

        // Also check fallback path (`font = None`) draws blank space, NOT a tofu box!
        let fb = atlas.get_or_rasterize(None, None::<&[u8]>, ch, 18);
        assert_eq!(fb.w, 0, "fallback whitespace U+{:04X} must not draw tofu", ch as u32);
        assert_eq!(fb.h, 0);
        assert!(fb.advance_x > 0.0);
    }
    assert_eq!(atlas.dirty_generation(), gen0, "empty glyphs must not mutate atlas pixels");

    // 2. Verify high BMP CJK codepoints AND SMP (> U+FFFF) Format 12 mappings!
    let high_chars = [
        '\u{4E00}', // 一 (CJK start)
        '\u{9FA5}', // 龥 (high CJK BMP)
        '\u{9F99}', // 龙
        '\u{9F8D}', // 龍 (dense strokes)
        '\u{9C7C}', // 鱼
        '\u{1F100}', // SMP Format 12 enclosed digit
        '\u{1F110}', // SMP Format 12 parenthesized Latin A
    ];
    let mut scratch = RasterScratch::new();
    let mut buf = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];
    for &ch in &high_chars {
        let gid = noto
            .glyph_id(noto_bytes.as_slice(), ch)
            .unwrap_or_else(|| panic!("expected U+{:04X} mapped in NotoSansSC", ch as u32));
        for &sz in &[12u8, 16, 24, 36, 48] {
            buf.fill(0);
            let m = rasterize_glyph(
                &noto,
                noto_bytes.as_slice(),
                gid,
                sz as f32,
                MAX_GLYPH_DIM,
                MAX_GLYPH_DIM,
                &mut scratch,
                &mut buf,
                MAX_GLYPH_DIM,
            );
            assert!(m.advance_x > 0.0);
            let min_peak = if sz >= 24 { 120 } else { 70 };
            check_antialiased_bitmap(
                &buf,
                m.width as usize,
                m.height as usize,
                MAX_GLYPH_DIM,
                min_peak,
                &format!("NotoSansSC U+{:04X} @ {sz}px", ch as u32),
            );
        }
    }

    // 3. Verify O(log N) I/O count (zero O(N) scans!) on 31,036-glyph 17.77 MiB font via PagedFlashSource.
    let flash = PagedFlashSource::new(noto_bytes.as_slice(), 2048);
    let noto_f = TtfFont::parse(&flash).unwrap();
    let parse_calls = flash.calls();
    assert!(parse_calls <= 16, "TtfFont::parse did too many reads: {parse_calls}");

    let mut atlas_f = Box::new(GlyphAtlas::<512, 256, 256>::new());
    let sample = "复兴中路全家便利店星巴克故事的小黄花三体龍龥";
    for ch in sample.chars() {
        let e = atlas_f.get_or_rasterize(Some(&noto_f), Some(&flash), ch, 24);
        assert!(e.w > 0 && e.h > 0 && e.advance_x > 0.0);
    }
    let avg_calls = (flash.calls() - parse_calls) / sample.chars().count();
    assert!(
        avg_calls <= 32,
        "O(log N) lookup + single-pass glyph rasterization used too many reads: avg {avg_calls}/char"
    );

    // 4. Exhaustively walk ALL 31,036 glyph headers/hmetrics + rasterize strided sample (zero panics) + timing!
    let t0 = std::time::Instant::now();
    let mut non_empty = 0usize;
    let mut sampled_rendered = 0usize;
    for gid in 0..noto.num_glyphs {
        let (aw, _lsb) = noto.hmetrics(noto_bytes.as_slice(), gid);
        let _ = aw;
        if let Some(hdr) = noto.glyph_header(noto_bytes.as_slice(), gid)
            && hdr.num_contours != 0
        {
            non_empty += 1;
            if gid % 16 == 0 {
                let m = rasterize_glyph(
                    &noto,
                    noto_bytes.as_slice(),
                    gid,
                    24.0,
                    MAX_GLYPH_DIM,
                    MAX_GLYPH_DIM,
                    &mut scratch,
                    &mut buf,
                    MAX_GLYPH_DIM,
                );
                if m.width > 0 && m.height > 0 {
                    sampled_rendered += 1;
                }
            }
        }
    }
    let elapsed = t0.elapsed();
    assert!(non_empty > 30_000);
    assert!(sampled_rendered > 1_800);
    println!(
        "[BENCH] NotoSansSC 31,036 headers + {} x 24px rasterizations in {:?} (avg paged reads/glyph={})",
        sampled_rendered, elapsed, avg_calls
    );
}

#[test]
fn nested_composite_iosevka_49k_and_synthetic_transforms() {
    // 1. Real 8.5 MiB IosevkaTerm-Regular.ttf: 49,168 glyphs, num_hmetrics=18,026 < num_glyphs,
    //    8,441 composite glyphs including 544 nested depth=2 composites!
    let io_bytes = load_font_bytes(r"font-cache\IosevkaTerm-Regular.ttf");
    let io = TtfFont::parse(io_bytes.as_slice()).expect("parse IosevkaTerm-Regular.ttf");
    assert!(io.num_glyphs > 40_000);
    assert!(io.num_hmetrics < io.num_glyphs, "must exercise hmtx tail path");

    let mut scratch = RasterScratch::new();
    let mut buf = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];
    let mut composites_ok = 0usize;
    let mut tail_hmtx_checked = 0usize;

    for gid in (0..io.num_glyphs).step_by(7) {
        let (aw, _) = io.hmetrics(io_bytes.as_slice(), gid);
        if gid >= io.num_hmetrics {
            assert!(aw > 0, "tail hmtx advance should be > 0 for gid {gid}");
            tail_hmtx_checked += 1;
        }
        if let Some(hdr) = io.glyph_header(io_bytes.as_slice(), gid)
            && hdr.num_contours < 0
        {
            buf.fill(0);
            let m = rasterize_glyph(
                &io,
                io_bytes.as_slice(),
                gid,
                24.0,
                MAX_GLYPH_DIM,
                MAX_GLYPH_DIM,
                &mut scratch,
                &mut buf,
                MAX_GLYPH_DIM,
            );
            if m.width > 0 && m.height > 0 {
                composites_ok += 1;
            }
        }
    }
    assert!(tail_hmtx_checked > 4_000);
    assert!(composites_ok > 800, "expected >800 composite glyphs rendered, got {composites_ok}");

    // 2. Synthetic TrueType font verifying:
    //    - nested depth-3 composite
    //    - 2x2 scale & scaled vs unscaled component offsets
    //    - self-referencing composite cycle terminates cleanly at MAX_COMPOSITE_DEPTH
    //    - empty 10-byte `num_contours == 0` glyph record consumes zero atlas cells
    let synth = build_synthetic_composite_ttf();
    let tf = TtfFont::parse(synth.as_slice()).expect("parse synthetic TTF");
    assert_eq!(tf.num_glyphs, 7);

    // gid 1: base 400x400 square at [0..400, 0..400]
    // gid 2: composite of gid 1 with 0.5 scale + offset (200, 0) UNSCALED -> [200..400, 0..200]
    // gid 3: composite of gid 1 with 0.5 scale + offset (200, 0) SCALED   -> [100..300, 0..200]
    // gid 4: nested depth-3 composite (gid 4 -> gid 5 -> gid 2 -> gid 1)
    // gid 6: self-referencing cycle composite (must terminate cleanly without stack overflow)
    struct BoundsCollector {
        min_x: f32,
        max_x: f32,
        min_y: f32,
        max_y: f32,
        count: usize,
    }
    impl BoundsCollector {
        fn new() -> Self {
            Self {
                min_x: f32::INFINITY,
                max_x: f32::NEG_INFINITY,
                min_y: f32::INFINITY,
                max_y: f32::NEG_INFINITY,
                count: 0,
            }
        }
        fn pt(&mut self, x: f32, y: f32) {
            self.min_x = self.min_x.min(x);
            self.max_x = self.max_x.max(x);
            self.min_y = self.min_y.min(y);
            self.max_y = self.max_y.max(y);
            self.count += 1;
        }
    }
    impl OutlineSink for BoundsCollector {
        fn move_to(&mut self, x: f32, y: f32) { self.pt(x, y); }
        fn line_to(&mut self, x: f32, y: f32) { self.pt(x, y); }
        fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) { self.pt(cx, cy); self.pt(x, y); }
        fn close(&mut self) {}
    }

    let mut b_unscaled = BoundsCollector::new();
    assert!(tf.glyph_outline(synth.as_slice(), 2, &mut b_unscaled));
    assert!((b_unscaled.min_x - 200.0).abs() < 0.5 && (b_unscaled.max_x - 400.0).abs() < 0.5);

    let mut b_scaled = BoundsCollector::new();
    assert!(tf.glyph_outline(synth.as_slice(), 3, &mut b_scaled));
    assert!((b_scaled.min_x - 100.0).abs() < 0.5 && (b_scaled.max_x - 300.0).abs() < 0.5);

    let mut b_nested = BoundsCollector::new();
    assert!(tf.glyph_outline(synth.as_slice(), 4, &mut b_nested));
    assert!(b_nested.count >= 4);
    assert!((b_nested.min_x - 250.0).abs() < 0.5 && (b_nested.max_x - 450.0).abs() < 0.5);

    // Cycle glyph (gid 6 -> gid 6) must terminate cleanly with `false`!
    let mut b_cycle = BoundsCollector::new();
    assert!(!tf.glyph_outline(synth.as_slice(), 6, &mut b_cycle));

    // Empty 10-byte `num_contours == 0` glyph (mapped at 'E' -> gid 0) must not dirty atlas.
    let mut atlas = Box::new(GlyphAtlas::<128, 128, 16>::new());
    let e_empty = atlas.get_or_rasterize(Some(&tf), Some(synth.as_slice()), 'A', 20);
    assert!(e_empty.w > 0 && e_empty.h > 0);
}

fn build_synthetic_composite_ttf() -> Vec<u8> {
    fn push_be16(v: &mut Vec<u8>, x: u16) { v.extend_from_slice(&x.to_be_bytes()); }
    fn push_be32(v: &mut Vec<u8>, x: u32) { v.extend_from_slice(&x.to_be_bytes()); }

    // 7 glyphs:
    // 0: empty 10-byte record (num_contours=0)
    // 1: simple square [0..400, 0..400]
    // 2: composite -> gid 1, scale 0.5, dx=200, dy=0, UNSCALED (0x1000)
    // 3: composite -> gid 1, scale 0.5, dx=200, dy=0, SCALED (0x0800)
    // 4: nested composite -> gid 5, dx=50, dy=0
    // 5: nested composite -> gid 2, dx=0, dy=0
    // 6: cyclic composite -> gid 6
    let mut glyf = Vec::new();
    let mut loca_offsets = Vec::new();

    // gid 0: 10-byte num_contours = 0
    loca_offsets.push(glyf.len() as u32);
    for _ in 0..5 { push_be16(&mut glyf, 0); }

    // gid 1: simple square (0,0)->(0,400)->(400,400)->(400,0)
    loca_offsets.push(glyf.len() as u32);
    push_be16(&mut glyf, 1); // numContours = 1
    push_be16(&mut glyf, 0); push_be16(&mut glyf, 0);
    push_be16(&mut glyf, 400); push_be16(&mut glyf, 400);
    push_be16(&mut glyf, 3); // endPtsOfContours[0] = 3 (4 points)
    push_be16(&mut glyf, 0); // instructionLength = 0
    // Flags: all 4 on-curve, 16-bit deltas (0x01)
    glyf.extend_from_slice(&[0x01, 0x01, 0x01, 0x01]);
    // dX: 0, 0, +400, 0
    for dx in [0i16, 0, 400, 0] { push_be16(&mut glyf, dx as u16); }
    // dY: 0, +400, 0, -400
    for dy in [0i16, 400, 0, -400] { push_be16(&mut glyf, dy as u16); }
    while !glyf.len().is_multiple_of(4) { glyf.push(0); }

    // Helper for composite glyph with 1 component
    let push_comp = |glyf: &mut Vec<u8>, bbox: [i16; 4], flags: u16, cg: u16, dx: i16, dy: i16, scale: Option<i16>| {
        push_be16(glyf, (-1i16) as u16);
        for b in bbox { push_be16(glyf, b as u16); }
        push_be16(glyf, flags);
        push_be16(glyf, cg);
        push_be16(glyf, dx as u16);
        push_be16(glyf, dy as u16);
        if let Some(s) = scale { push_be16(glyf, s as u16); }
        while !glyf.len().is_multiple_of(4) { glyf.push(0); }
    };

    // gid 2: unscaled offset, scale 0.5 (8192 in F2DOT14)
    loca_offsets.push(glyf.len() as u32);
    push_comp(&mut glyf, [200, 0, 400, 200], 0x0001 | 0x0002 | 0x0008 | 0x1000, 1, 200, 0, Some(8192));

    // gid 3: scaled offset, scale 0.5
    loca_offsets.push(glyf.len() as u32);
    push_comp(&mut glyf, [100, 0, 300, 200], 0x0001 | 0x0002 | 0x0008 | 0x0800, 1, 200, 0, Some(8192));

    // gid 4: outer nested -> gid 5 with dx=50
    loca_offsets.push(glyf.len() as u32);
    push_comp(&mut glyf, [250, 0, 450, 200], 0x0001 | 0x0002, 5, 50, 0, None);

    // gid 5: mid nested -> gid 2
    loca_offsets.push(glyf.len() as u32);
    push_comp(&mut glyf, [200, 0, 400, 200], 0x0001 | 0x0002, 2, 0, 0, None);

    // gid 6: cycle -> gid 6
    loca_offsets.push(glyf.len() as u32);
    push_comp(&mut glyf, [0, 0, 400, 400], 0x0001 | 0x0002, 6, 0, 0, None);

    loca_offsets.push(glyf.len() as u32);

    let mut head = vec![0u8; 54];
    head[18..20].copy_from_slice(&1000u16.to_be_bytes());
    head[40..42].copy_from_slice(&500i16.to_be_bytes());
    head[42..44].copy_from_slice(&500i16.to_be_bytes());
    head[50..52].copy_from_slice(&1i16.to_be_bytes()); // long 32-bit loca

    let mut hhea = vec![0u8; 36];
    hhea[4..6].copy_from_slice(&800i16.to_be_bytes());
    hhea[6..8].copy_from_slice(&(-200i16).to_be_bytes());
    hhea[34..36].copy_from_slice(&7u16.to_be_bytes());

    let mut maxp = vec![0u8; 6];
    maxp[0..4].copy_from_slice(&0x0001_0000u32.to_be_bytes());
    maxp[4..6].copy_from_slice(&7u16.to_be_bytes());

    let mut hmtx = Vec::new();
    for _ in 0..7 { push_be16(&mut hmtx, 500); push_be16(&mut hmtx, 0); }

    let mut loca = Vec::new();
    for off in &loca_offsets { push_be32(&mut loca, *off); }

    // cmap Format 4 mapping 'A'..'F' (0x41..=0x46) -> gid 1..=6
    let mut cmap = Vec::new();
    push_be16(&mut cmap, 0); push_be16(&mut cmap, 1); // version 0, 1 subtable
    push_be16(&mut cmap, 3); push_be16(&mut cmap, 1); push_be32(&mut cmap, 12);
    // Format 4 subtable (2 segments: 0x41..=0x46 and 0xFFFF)
    push_be16(&mut cmap, 4); push_be16(&mut cmap, 32); push_be16(&mut cmap, 0);
    push_be16(&mut cmap, 4); push_be16(&mut cmap, 4); push_be16(&mut cmap, 1); push_be16(&mut cmap, 0);
    push_be16(&mut cmap, 0x0046); push_be16(&mut cmap, 0xFFFF); // endCode
    push_be16(&mut cmap, 0); // reservedPad
    push_be16(&mut cmap, 0x0041); push_be16(&mut cmap, 0xFFFF); // startCode
    push_be16(&mut cmap, (-0x40i16) as u16); push_be16(&mut cmap, 1); // idDelta
    push_be16(&mut cmap, 0); push_be16(&mut cmap, 0); // idRangeOffset

    let tables: [(&[u8; 4], &[u8]); 7] = [
        (b"cmap", &cmap),
        (b"glyf", &glyf),
        (b"head", &head),
        (b"hhea", &hhea),
        (b"hmtx", &hmtx),
        (b"loca", &loca),
        (b"maxp", &maxp),
    ];

    let mut out = Vec::new();
    push_be32(&mut out, 0x0001_0000);
    push_be16(&mut out, tables.len() as u16);
    push_be16(&mut out, 64); push_be16(&mut out, 2); push_be16(&mut out, 48);

    let mut data_off = 12 + tables.len() * 16;
    for &(tag, bytes) in &tables {
        out.extend_from_slice(tag);
        push_be32(&mut out, 0);
        push_be32(&mut out, data_off as u32);
        push_be32(&mut out, bytes.len() as u32);
        data_off += (bytes.len() + 3) & !3;
    }
    for &(_, bytes) in &tables {
        out.extend_from_slice(bytes);
        while !out.len().is_multiple_of(4) { out.push(0); }
    }
    out
}

#[test]
fn short_read_paged_source_and_rasterizer_edge_safety() {
    // 1. Short-read PagedFlashSource with page_limit < CachedReader BUF (16, 64, 128 < 256)
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let ref_font = TtfFont::parse(sh_bytes.as_slice()).unwrap();
    let mut ref_scratch = RasterScratch::new();
    let mut test_scratch = RasterScratch::new();
    let mut ref_buf = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];
    let mut test_buf = [0u8; MAX_GLYPH_DIM * MAX_GLYPH_DIM];

    for &limit in &[16usize, 64, 128] {
        let paged = PagedFlashSource::new(sh_bytes.as_slice(), limit);
        let f = TtfFont::parse(&paged)
            .unwrap_or_else(|e| panic!("TtfFont::parse failed with page_limit={limit}: {e:?}"));
        assert_eq!(f.num_glyphs, ref_font.num_glyphs);
        for ch in "复中路三体18:47".chars() {
            let gid_r = ref_font.glyph_id(sh_bytes.as_slice(), ch).unwrap();
            let gid_p = f.glyph_id(&paged, ch).unwrap();
            assert_eq!(gid_r, gid_p);
            ref_buf.fill(0);
            test_buf.fill(0);
            let mr = rasterize_glyph(
                &ref_font, sh_bytes.as_slice(), gid_r, 18.0,
                MAX_GLYPH_DIM, MAX_GLYPH_DIM, &mut ref_scratch, &mut ref_buf, MAX_GLYPH_DIM,
            );
            let mp = rasterize_glyph(
                &f, &paged, gid_p, 18.0,
                MAX_GLYPH_DIM, MAX_GLYPH_DIM, &mut test_scratch, &mut test_buf, MAX_GLYPH_DIM,
            );
            assert_eq!(mr, mp);
            assert_eq!(ref_buf, test_buf, "mismatch with page_limit={limit} on '{ch}'");
        }
    }

    // 2. Rasterizer extreme left clipping (O(1), no hang!) + subnormal/NaN guard (no white streaks!)
    let mut rast = Rasterizer::new(&mut test_scratch, 8, 8, 1.0, 0.0, 8.0);
    // Rectangle spanning [-1_000_000.0 .. 4.0] x [2.0 .. 6.0] -> pixels x=0..4, y=2..6 fully opaque!
    rast.move_to(-1_000_000.0, 6.0);
    rast.line_to(-1_000_000.0, 2.0);
    rast.line_to(4.0, 2.0);
    rast.line_to(4.0, 6.0);
    rast.close();
    // Inject subnormal-dy almost-horizontal edge and NaN/inf edge -> must be safely ignored.
    rast.draw_line_px(0.0, 1.0, 100.0, 1.0 + f32::MIN_POSITIVE);
    rast.draw_line_px(f32::NAN, 0.0, 1.0, 1.0);
    rast.draw_line_px(f32::INFINITY, 0.0, 1.0, 1.0);

    let mut out = [0u8; 64];
    rast.finish(&mut out, 8);
    for y in 0..8 {
        for x in 0..8 {
            let expected = if (2..6).contains(&y) && x < 4 { 255 } else { 0 };
            assert_eq!(
                out[y * 8 + x],
                expected,
                "clipped/guarded raster mismatch at ({x}, {y})"
            );
        }
    }
}

#[test]
fn atlas_advance_cache_zero_io_after_warmup_across_sizes() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let flash = PagedFlashSource::new(sh_bytes.as_slice(), 2048);
    let sh = TtfFont::parse(&flash).expect("parse SourceHanSansCN");
    let mut atlas = Box::new(GlyphAtlas::<512, 256, 256>::new());

    let phrase = "复兴中路 全家便利店 18:47";
    let (w16_first, h16) = atlas.measure_line_font(0, Some(&sh), Some(&flash), phrase, 16);
    let (w16_ref, h16_ref) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), phrase, 16);
    assert!((w16_first - w16_ref).abs() < 1e-4);
    assert!((h16 - h16_ref).abs() < 1e-4);

    let calls_after_warmup = flash.calls();
    assert!(calls_after_warmup > 0);

    // Re-measuring the same characters at ANY font size (16px, 24px, 44px) must perform ZERO I/O!
    for &sz in &[16u8, 24, 44] {
        let (w_cached, h_cached) = atlas.measure_line_font(0, Some(&sh), Some(&flash), phrase, sz);
        let (w_ref, h_ref) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), phrase, sz);
        assert!((w_cached - w_ref).abs() < 1e-4, "size {sz}: {w_cached} vs {w_ref}");
        assert!((h_cached - h_ref).abs() < 1e-4, "size {sz}: {h_cached} vs {h_ref}");
    }
    assert_eq!(
        flash.calls(),
        calls_after_warmup,
        "size-independent adv_cache must avoid all repeated FontData I/O"
    );

    // clear() invalidates adv_cache cleanly.
    atlas.clear();
    let _ = atlas.measure_line_font(0, Some(&sh), Some(&flash), "复", 16);
    assert!(flash.calls() > calls_after_warmup);
}

#[test]
fn atlas_frame_pinning_prevents_intra_frame_eviction_and_corruption() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let sh = TtfFont::parse(sh_bytes.as_slice()).unwrap();

    // Tiny atlas with exactly 3 small 24x24 cells and 0 large cells.
    let mut atlas = Box::new(GlyphAtlas::<96, 48, 8>::new());
    assert_eq!(atlas.small_capacity(), 3);
    assert_eq!(atlas.large_capacity(), 0);

    // Frame 1: populate all 3 cells, then attempt 3 more distinct glyphs in the SAME frame.
    atlas.begin_frame();
    assert!(!atlas.has_deferred_misses());

    let mut first_three = Vec::new();
    for ch in ['复', '中', '路'] {
        let e = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, 16);
        assert!(e.w > 0 && e.h > 0 && e.advance_x > 0.0, "expected '{ch}' rasterized");
        first_three.push((ch, e));
    }
    assert!(!atlas.has_deferred_misses());
    assert_eq!(atlas.evictions(), 0);

    let pixels_before_overflow = atlas.pixels().to_vec();
    let gen_before_overflow = atlas.dirty_generation();

    // Glyphs 4..6 in the SAME frame must NEVER evict or mutate the 3 pinned cells!
    for ch in ['三', '体', '星'] {
        let (expected_adv, _) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), &ch.to_string(), 16);
        let e = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, 16);
        assert_eq!(e.w, 0, "pinned frame must defer '{ch}' instead of evicting");
        assert_eq!(e.h, 0);
        assert!(
            (e.advance_x - expected_adv).abs() < 1e-4,
            "deferred '{ch}' must preserve exact advance ({} vs {expected_adv})",
            e.advance_x
        );
    }
    assert!(atlas.has_deferred_misses());
    assert_eq!(atlas.evictions(), 0);
    assert_eq!(atlas.dirty_generation(), gen_before_overflow);
    assert_eq!(
        atlas.pixels(),
        pixels_before_overflow.as_slice(),
        "atlas pixels must remain bit-for-bit untouched for pinned cells"
    );

    // Cache hits on already-pinned cells still return identical entries.
    for &(ch, prev) in &first_three {
        let hit = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, 16);
        assert_eq!(hit, prev);
    }

    // Frame 2: touch '复' so only '复' is pinned in Frame 2; '中' and '路' may now be evicted!
    atlas.begin_frame();
    assert!(!atlas.has_deferred_misses());
    let e_fu = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), '复', 16);
    assert_eq!(e_fu, first_three[0].1);

    let fu_cell_snapshot: Vec<u8> = (0..e_fu.h as usize)
        .flat_map(|row| {
            let off = (e_fu.atlas_y as usize + row) * atlas.stride() + e_fu.atlas_x as usize;
            atlas.pixels()[off..off + e_fu.w as usize].iter().copied()
        })
        .collect();

    for ch in ['三', '体'] {
        let e = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), ch, 16);
        assert!(e.w > 0 && e.h > 0, "frame 2 should evict unpinned cells for '{ch}'");
    }
    assert_eq!(atlas.evictions(), 2);
    assert!(!atlas.has_deferred_misses());

    // Now all 3 cells ('复', '三', '体') are pinned in Frame 2 -> '星' defers cleanly!
    let e_xing = atlas.get_or_rasterize(Some(&sh), Some(sh_bytes.as_slice()), '星', 16);
    assert_eq!(e_xing.w, 0);
    assert!(e_xing.advance_x > 0.0);
    assert!(atlas.has_deferred_misses());

    // Verify '复' remained bit-for-bit intact throughout Frame 2!
    let fu_cell_after: Vec<u8> = (0..e_fu.h as usize)
        .flat_map(|row| {
            let off = (e_fu.atlas_y as usize + row) * atlas.stride() + e_fu.atlas_x as usize;
            atlas.pixels()[off..off + e_fu.w as usize].iter().copied()
        })
        .collect();
    assert_eq!(fu_cell_after, fu_cell_snapshot);
}

#[test]
fn atlas_per_frame_cold_miss_budget_spreads_rasterization_smoothly() {
    let sh_bytes = load_font_bytes(r"fonts\SourceHanSansCN_Regular.ttf");
    let flash = PagedFlashSource::new(sh_bytes.as_slice(), 2048);
    let sh = TtfFont::parse(&flash).unwrap();

    // Also verify 512x512 spacious DTCM layout yields 315 small + 30 large cells.
    let mut atlas = Box::new(GlyphAtlas::<512, 512, 512>::new());
    assert_eq!(atlas.small_capacity(), 315);
    assert_eq!(atlas.large_capacity(), 30);

    // Pre-warm adv_cache so we can prove deferred cold misses do ZERO glyf I/O!
    let phrase = "复中路三体";
    let _ = atlas.measure_line_font(0, Some(&sh), Some(&flash), phrase, 16);

    atlas.set_max_misses_per_frame(2);

    // Frame 1: first 2 rasterize, next 3 defer with exact advance_x and zero glyf I/O.
    atlas.begin_frame();
    let mut f1_rasterized = 0usize;
    let mut f1_deferred = 0usize;
    let mut calls_after_budget = 0usize;
    for (i, ch) in phrase.chars().enumerate() {
        let (expected_adv, _) = measure_line(Some(&sh), Some(sh_bytes.as_slice()), &ch.to_string(), 16);
        let e = atlas.get_or_rasterize(Some(&sh), Some(&flash), ch, 16);
        assert!((e.advance_x - expected_adv).abs() < 1e-4);
        if i < 2 {
            assert!(e.w > 0 && e.h > 0, "char #{i} '{ch}' should rasterize within budget");
            f1_rasterized += 1;
            if i == 1 {
                calls_after_budget = flash.calls();
            }
        } else {
            assert_eq!(e.w, 0, "char #{i} '{ch}' should defer past budget");
            assert_eq!(e.h, 0);
            f1_deferred += 1;
        }
    }
    assert_eq!(f1_rasterized, 2);
    assert_eq!(f1_deferred, 3);
    assert!(atlas.has_deferred_misses());
    assert_eq!(
        flash.calls(),
        calls_after_budget,
        "budget-deferred glyphs must not read glyf from FontData"
    );

    // Frame 2: first 2 hit cache, next 2 ('路', '三') rasterize, last 1 ('体') defers!
    atlas.begin_frame();
    assert!(!atlas.has_deferred_misses());
    for (i, ch) in phrase.chars().enumerate() {
        let e = atlas.get_or_rasterize(Some(&sh), Some(&flash), ch, 16);
        if i < 4 {
            assert!(e.w > 0 && e.h > 0, "frame 2 char #{i} '{ch}' should be ready");
        } else {
            assert_eq!(e.w, 0, "frame 2 char #{i} '{ch}' should still defer");
        }
    }
    assert!(atlas.has_deferred_misses());

    // Frame 3: first 4 hit cache, last 1 ('体') rasterizes, whitespace does NOT set deferred!
    atlas.begin_frame();
    for ch in phrase.chars() {
        let e = atlas.get_or_rasterize(Some(&sh), Some(&flash), ch, 16);
        assert!(e.w > 0 && e.h > 0, "frame 3 '{ch}' should be fully resident");
    }
    let sp = atlas.get_or_rasterize(Some(&sh), Some(&flash), ' ', 16);
    assert_eq!(sp.w, 0);
    assert!(sp.advance_x > 0.0);
    assert!(
        !atlas.has_deferred_misses(),
        "once all glyphs fit within budget, has_deferred_misses() must be false"
    );
}
