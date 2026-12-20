//! High-fidelity host PC software [`RenderBackend`] rasterizer for RayNeoOrange OS.
//!
//! Renders into a `540 × 220` `L8` waveguide luminance canvas with:
//! - Exact stereoscopic horizontal disparity (`dx = eye_sign * depth_px * parallax_scale`)
//! - Axis-aligned scissor clipping (`set_clip`)
//! - Analytical SDF anti-aliasing for rounded rects, circles, circular arcs, lines, polylines,
//!   and linear gradients
//! - Exact analytical area-coverage non-zero winding scanline rasterizer for arbitrary polygons
//!   and Bézier vector icons (`orange_icons::emit_icon` + `TransformSink`) with single-pass
//!   per-icon coverage compositing (zero stroke-overlap double blending)
//! - Real TrueType CJK rendering via `orange_font::GlyphAtlas<512, 512, 512>` + `TtfFont`
//!   (`NotoSansSC[wght].ttf` / `SourceHanSansCN_Regular.ttf`), bilinear subpixel glyph sampling,
//!   and true per-pixel horizontal brightness sweep gradients (`draw_text_sweep`)
//! - Exact multiplicative radial dimming (`apply_radial_dim`) and waveguide edge fade
//!   (`apply_edge_fade`)

use std::f32::consts::TAU;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};

use orange_font::{GlyphAtlas, TtfFont, char_advance, fallback_line_height, measure_line};
use orange_icons::{Icon, IconSink, TransformSink};
use orange_ui::{RectF, RenderBackend, TextAlign, Tilt25D};

/// Physical waveguide viewport width in pixels (`540`).
pub const CANVAS_W: usize = 540;

/// Physical waveguide viewport height in pixels (`220`).
pub const CANVAS_H: usize = 220;

/// Total pixel count in one monochrome waveguide eye buffer (`540 × 220 = 118,800`).
pub const CANVAS_LEN: usize = CANVAS_W * CANVAS_H;

/// Default candidate paths probed automatically when loading the CJK TrueType font.
pub const DEFAULT_FONT_CANDIDATES: &[&str] = &[
    r"D:\RayNeoOrange\emulator\.local\font-cache\NotoSansSC[wght].ttf",
    r"D:\RayNeoOrange\emulator\.local\fonts\SourceHanSansCN_Regular.ttf",
    r"D:\RayNeoOrange\emulator\.local\font-cache\SourceHanSansCN_Regular.ttf",
    r"emulator\.local\font-cache\NotoSansSC[wght].ttf",
    r"emulator\.local\fonts\SourceHanSansCN_Regular.ttf",
    r"..\emulator\.local\font-cache\NotoSansSC[wght].ttf",
    r"..\emulator\.local\fonts\SourceHanSansCN_Regular.ttf",
    r"..\..\emulator\.local\font-cache\NotoSansSC[wght].ttf",
    r"..\..\emulator\.local\fonts\SourceHanSansCN_Regular.ttf",
];

/// Shared parsed TrueType font handle (17+ MB font bytes cached once across all simulator runs/tests).
#[derive(Clone)]
pub struct LoadedFont {
    pub ttf: TtfFont,
    pub data: Arc<Vec<u8>>,
    pub optical_center_em: f32,
    pub path: PathBuf,
}

static DEFAULT_FONT_CACHE: OnceLock<Option<LoadedFont>> = OnceLock::new();

/// Load and parse a TrueType font from `path`, computing its optical vertical center ratio.
pub fn load_ttf_from_path(path: &Path) -> Result<LoadedFont, String> {
    let bytes = fs::read(path).map_err(|e| format!("failed to read {}: {e}", path.display()))?;
    let ttf = TtfFont::parse(bytes.as_slice())
        .map_err(|e| format!("failed to parse TTF {}: {e:?}", path.display()))?;
    let optical_center_em = compute_optical_center_em(&ttf, bytes.as_slice());
    Ok(LoadedFont {
        ttf,
        data: Arc::new(bytes),
        optical_center_em,
        path: path.to_path_buf(),
    })
}

/// Load the default workspace CJK TrueType font (cached in process memory via `OnceLock`).
pub fn load_default_ttf() -> Option<LoadedFont> {
    DEFAULT_FONT_CACHE
        .get_or_init(|| {
            for candidate in DEFAULT_FONT_CANDIDATES {
                let p = Path::new(candidate);
                if p.is_file()
                    && let Ok(loaded) = load_ttf_from_path(p)
                {
                    return Some(loaded);
                }
            }
            None
        })
        .clone()
}

/// Compute the font's optical vertical center offset above baseline in `em` units so
/// `baseline_y = center_y + optical_center_em * size_px` centers both CJK ideographs and
/// digits symmetrically on icons and layout centerlines.
fn compute_optical_center_em(ttf: &TtfFont, data: &[u8]) -> f32 {
    let upem = (ttf.units_per_em.max(1)) as f32;
    let mut sum = 0.0f32;
    let mut count = 0u32;
    for ch in ['中', '0', 'H'] {
        if let Some(gid) = ttf.glyph_id(data, ch)
            && let Some(bbox) = ttf.glyph_bbox(data, gid)
            && bbox.y_max > bbox.y_min
        {
            sum += 0.5 * ((bbox.y_min as f32) + (bbox.y_max as f32)) / upem;
            count += 1;
        }
    }
    if count > 0 {
        (sum / (count as f32)).clamp(0.25, 0.50)
    } else {
        let fallback = 0.5 * ((ttf.ascent as f32) + (ttf.descent as f32)) / upem;
        fallback.clamp(0.25, 0.50)
    }
}

/// Software 2.5D stereoscopic rasterizer implementing [`orange_ui::RenderBackend`]
/// over a `540 × 220` `L8` canvas + real `orange-font` `512 × 512` `A8` glyph atlas.
pub struct SoftBackend {
    pixels: Vec<u8>,
    atlas: Box<GlyphAtlas<512, 512, 512>>,
    font: Option<LoadedFont>,
    eye_sign: f32,
    parallax_scale: f32,
    depth_px: f32,
    tilt: Tilt25D,
    clip: Option<RectF>,
}

impl Default for SoftBackend {
    fn default() -> Self {
        Self::new()
    }
}

impl SoftBackend {
    /// Construct a new [`SoftBackend`] auto-loading the default CJK TrueType font if available.
    pub fn new() -> Self {
        Self::with_loaded_font(load_default_ttf())
    }

    /// Construct a [`SoftBackend`] using a specific TTF path (or auto-detect when `None`).
    pub fn with_font_path(path: Option<&Path>) -> Result<Self, String> {
        let font = match path {
            Some(p) => Some(load_ttf_from_path(p)?),
            None => load_default_ttf(),
        };
        Ok(Self::with_loaded_font(font))
    }

    /// Construct a [`SoftBackend`] using only the built-in ASCII fallback bitmaps (no TTF).
    pub fn without_font() -> Self {
        Self::with_loaded_font(None)
    }

    /// Construct a [`SoftBackend`] with an explicit optional [`LoadedFont`].
    pub fn with_loaded_font(font: Option<LoadedFont>) -> Self {
        Self {
            pixels: vec![0u8; CANVAS_LEN],
            atlas: Box::new(GlyphAtlas::new()),
            font,
            eye_sign: 0.0,
            parallax_scale: 1.0,
            depth_px: 0.0,
            tilt: Tilt25D::ZERO,
            clip: None,
        }
    }

    /// Read-only slice of the `540 × 220` `L8` luminance framebuffer.
    #[inline]
    pub fn pixels(&self) -> &[u8] {
        &self.pixels
    }

    /// Clone the current `540 × 220` `L8` framebuffer (e.g. for stereo Left/Right capture).
    #[inline]
    pub fn snapshot_l8(&self) -> Vec<u8> {
        self.pixels.clone()
    }

    /// Returns `true` if a TrueType CJK font is currently mounted.
    #[inline]
    pub fn has_ttf(&self) -> bool {
        self.font.is_some()
    }

    /// Path of the mounted TrueType font, if any.
    #[inline]
    pub fn font_path(&self) -> Option<&Path> {
        self.font.as_ref().map(|f| f.path.as_path())
    }

    /// Shared access to the internal `512 × 512` `A8` [`GlyphAtlas`].
    #[inline]
    pub fn atlas(&self) -> &GlyphAtlas<512, 512, 512> {
        &self.atlas
    }

    /// Number of pixels with non-zero luminance (`> 0`).
    pub fn non_zero_pixels(&self) -> usize {
        self.pixels.iter().filter(|&&v| v > 0).count()
    }

    /// Number of pixels with luminance `>= min_luma`.
    pub fn bright_pixels(&self, min_luma: u8) -> usize {
        self.pixels.iter().filter(|&&v| v >= min_luma).count()
    }

    /// Maximum luminance present anywhere in the current framebuffer.
    pub fn max_luma(&self) -> u8 {
        self.pixels.iter().copied().max().unwrap_or(0)
    }

    /// Currently active horizontal stereoscopic shift `dx = eye_sign * depth_px * parallax_scale`.
    #[inline]
    pub fn stereo_dx(&self) -> f32 {
        self.eye_sign * self.depth_px * self.parallax_scale
    }

    /// Active integer clip bounds `(x0, y0, x1, y1)` clamped to `[0..540, 0..220]`.
    #[inline]
    fn clip_bounds(&self) -> (i32, i32, i32, i32) {
        match self.clip {
            None => (0, 0, CANVAS_W as i32, CANVAS_H as i32),
            Some(r) => {
                if r.is_empty() {
                    return (0, 0, 0, 0);
                }
                let x0 = (r.x.floor() as i32).clamp(0, CANVAS_W as i32);
                let y0 = (r.y.floor() as i32).clamp(0, CANVAS_H as i32);
                let x1 = (r.right().ceil() as i32).clamp(0, CANVAS_W as i32);
                let y1 = (r.bottom().ceil() as i32).clamp(0, CANVAS_H as i32);
                (x0, y0, x1, y1)
            }
        }
    }

    /// Intersect an arbitrary floating-point bounding box with viewport & active scissor clip.
    #[inline]
    fn clipped_bbox(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> (i32, i32, i32, i32) {
        let (cx0, cy0, cx1, cy1) = self.clip_bounds();
        if cx0 >= cx1 || cy0 >= cy1 {
            return (0, 0, 0, 0);
        }
        let x0 = (min_x.floor() as i32).max(cx0);
        let y0 = (min_y.floor() as i32).max(cy0);
        let x1 = (max_x.ceil() as i32).min(cx1);
        let y1 = (max_y.ceil() as i32).min(cy1);
        if x0 >= x1 || y0 >= y1 {
            (0, 0, 0, 0)
        } else {
            (x0, y0, x1, y1)
        }
    }

    /// Check exact subpixel scissor containment when a clip rectangle is active.
    #[inline]
    fn point_in_clip(&self, x: f32, y: f32) -> bool {
        match self.clip {
            None => true,
            Some(r) => x >= r.x && x <= r.right() && y >= r.y && y <= r.bottom(),
        }
    }

    /// Porter-Duff `SrcOver` luminance composite on the `L8` framebuffer.
    #[inline]
    fn blend_pixel(&mut self, px: i32, py: i32, luma: f32, alpha_01: f32, cov: f32) {
        let eff_a = (alpha_01 * cov).clamp(0.0, 1.0);
        if eff_a <= 1e-4 {
            return;
        }
        let idx = (py as usize) * CANVAS_W + (px as usize);
        let dst = self.pixels[idx] as f32;
        let out = luma * eff_a + dst * (1.0 - eff_a);
        self.pixels[idx] = out.round().clamp(0.0, 255.0) as u8;
    }

    /// Compute the baseline Y coordinate corresponding to vertical-center anchor `y`
    /// for glyphs rasterized at `raster_px` and scaled by `blit_scale`.
    #[inline]
    fn baseline_y_scaled(&self, y: f32, raster_px: u8, blit_scale: f32) -> f32 {
        let sz = raster_px.max(1);
        if let Some(ref f) = self.font {
            y + f.optical_center_em * (sz as f32) * blit_scale
        } else {
            y + fallback_line_height(sz) * 0.35 * blit_scale
        }
    }

    /// Blit one cached `A8` glyph from `self.atlas` at floating-point `(gx, gy)` with
    /// uniform `blit_scale`, bilinear subpixel sampling, and an optional horizontal brightness sweep.
    #[allow(clippy::too_many_arguments)]
    fn blit_glyph_scaled(
        &mut self,
        atlas_x: u16,
        atlas_y: u16,
        w: u8,
        h: u8,
        gx: f32,
        gy: f32,
        blit_scale: f32,
        alpha: u8,
        sweep: Option<SweepParams>,
        solid_luma: u8,
    ) {
        if w == 0
            || h == 0
            || atlas_x == 0
            || atlas_y == 0
            || alpha == 0
            || !blit_scale.is_finite()
            || blit_scale <= 1e-4
        {
            return;
        }
        let stereo_dx = self.stereo_dx();
        let sgx = gx + stereo_dx;
        let sgy = gy;
        let gw = (w as f32) * blit_scale;
        let gh = (h as f32) * blit_scale;
        let inv_scale = 1.0 / blit_scale;
        let pad = blit_scale.max(1.0);

        let (x0, y0, x1, y1) =
            self.clipped_bbox(sgx - pad, sgy - pad, sgx + gw + pad, sgy + gh + pad);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let alpha_01 = (alpha as f32) / 255.0;
        let atlas_w = self.atlas.stride();
        let ax = atlas_x as i32;
        let ay = atlas_y as i32;
        let iw = w as i32;
        let ih = h as i32;

        // Read directly from atlas pixels; `self.atlas` is immutable during this blit.
        let atlas_pixels = self.atlas.pixels();
        let clip = self.clip;

        for py in y0..y1 {
            let fy_center = (py as f32) + 0.5;
            if let Some(c) = clip
                && (fy_center < c.y || fy_center > c.bottom())
            {
                continue;
            }
            let v = (fy_center - sgy) * inv_scale - 0.5;
            let iv = v.floor() as i32;
            let fv = v - (iv as f32);
            let row_off = (py as usize) * CANVAS_W;

            for px in x0..x1 {
                let fx_center = (px as f32) + 0.5;
                if let Some(c) = clip
                    && (fx_center < c.x || fx_center > c.right())
                {
                    continue;
                }
                let u = (fx_center - sgx) * inv_scale - 0.5;
                let iu = u.floor() as i32;
                let fu = u - (iu as f32);

                let s00 = sample_glyph(atlas_pixels, atlas_w, ax, ay, iw, ih, iu, iv);
                let s10 = sample_glyph(atlas_pixels, atlas_w, ax, ay, iw, ih, iu + 1, iv);
                let s01 = sample_glyph(atlas_pixels, atlas_w, ax, ay, iw, ih, iu, iv + 1);
                let s11 = sample_glyph(atlas_pixels, atlas_w, ax, ay, iw, ih, iu + 1, iv + 1);

                let top = s00 + (s10 - s00) * fu;
                let bot = s01 + (s11 - s01) * fu;
                let raw_cov = top + (bot - top) * fv;
                if raw_cov <= 1e-4 {
                    continue;
                }
                // Light-on-dark optical stem contrast boost (counteracts dark-air erosion
                // on thin NotoSansSC strokes while keeping 0.0 -> 0.0 and 1.0 -> 1.0 exact).
                let cov = raw_cov.powf(0.62);

                let pix_luma = match sweep {
                    None => solid_luma as f32,
                    Some(sw) => {
                        let lx = fx_center - stereo_dx;
                        sw.eval_luma(lx)
                    }
                };

                let eff_a = (alpha_01 * cov).clamp(0.0, 1.0);
                let idx = row_off + (px as usize);
                let dst = self.pixels[idx] as f32;
                let out = pix_luma * eff_a + dst * (1.0 - eff_a);
                self.pixels[idx] = out.round().clamp(0.0, 255.0) as u8;
            }
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct SweepParams {
    sweep_x: f32,
    half_f: f32,
    inv_feather: f32,
    bright_luma: f32,
    dim_luma: f32,
}

impl SweepParams {
    #[inline]
    fn eval_luma(self, lx: f32) -> f32 {
        if self.inv_feather <= 0.0 {
            if lx <= self.sweep_x {
                self.bright_luma
            } else {
                self.dim_luma
            }
        } else {
            let t = clamp01((lx - (self.sweep_x - self.half_f)) * self.inv_feather);
            let smooth = t * t * (3.0 - 2.0 * t);
            self.bright_luma + (self.dim_luma - self.bright_luma) * smooth
        }
    }
}

#[inline]
#[allow(clippy::too_many_arguments)]
fn sample_glyph(
    atlas_pixels: &[u8],
    atlas_w: usize,
    ax: i32,
    ay: i32,
    iw: i32,
    ih: i32,
    ix: i32,
    iy: i32,
) -> f32 {
    if ix < 0 || iy < 0 || ix >= iw || iy >= ih {
        0.0
    } else {
        let gx = (ax + ix) as usize;
        let gy = (ay + iy) as usize;
        (atlas_pixels[gy * atlas_w + gx] as f32) * (1.0 / 255.0)
    }
}

impl RenderBackend for SoftBackend {
    fn clear(&mut self, luma: u8) {
        self.pixels.fill(luma);
    }

    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.eye_sign = sanitize(eye_sign);
        self.parallax_scale = sanitize(parallax_scale);
    }

    fn set_depth(&mut self, depth_px: f32) {
        self.depth_px = sanitize(depth_px);
    }

    fn set_clip(&mut self, clip: Option<RectF>) {
        self.clip = clip;
    }

    fn set_tilt(&mut self, tilt: Tilt25D) {
        self.tilt = tilt;
    }

    fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8) {
        if alpha == 0 || r.is_empty() {
            return;
        }
        let dx = self.stereo_dx();
        let rx = r.x + dx;
        let ry = r.y;
        let hx = r.w * 0.5;
        let hy = r.h * 0.5;
        let cx = rx + hx;
        let cy = ry + hy;
        let rad = sanitize_nonneg(radius).min(hx.min(hy));
        let (x0, y0, x1, y1) = self.clipped_bbox(rx - 1.0, ry - 1.0, rx + r.w + 1.0, ry + r.h + 1.0);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let sd = sd_rounded_rect(x - cx, y - cy, hx, hy, rad);
                let cov = clamp01(0.5 - sd);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    fn stroke_rect(&mut self, r: RectF, radius: f32, stroke_w: f32, luma: u8, alpha: u8) {
        if alpha == 0 || r.is_empty() || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let dx = self.stereo_dx();
        let rx = r.x + dx;
        let ry = r.y;
        let hx = r.w * 0.5;
        let hy = r.h * 0.5;
        let cx = rx + hx;
        let cy = ry + hy;
        let rad = sanitize_nonneg(radius).min(hx.min(hy));
        let half_w = stroke_w * 0.5;
        let pad = half_w + 1.5;
        let (x0, y0, x1, y1) = self.clipped_bbox(rx - pad, ry - pad, rx + r.w + pad, ry + r.h + pad);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let sd = sd_rounded_rect(x - cx, y - cy, hx, hy, rad).abs();
                let cov = stroke_cov(sd, half_w);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn fill_linear_grad_rect(
        &mut self,
        r: RectF,
        radius: f32,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
    ) {
        if (alpha0 == 0 && alpha1 == 0) || r.is_empty() {
            return;
        }
        let dx = self.stereo_dx();
        let rx = r.x + dx;
        let ry = r.y;
        let hx = r.w * 0.5;
        let hy = r.h * 0.5;
        let cx = rx + hx;
        let cy = ry + hy;
        let rad = sanitize_nonneg(radius).min(hx.min(hy));

        let gx0 = p0.0 + dx;
        let gy0 = p0.1;
        let vx = (p1.0 + dx) - gx0;
        let vy = p1.1 - gy0;
        let len2 = vx * vx + vy * vy;
        let valid_axis = len2.is_finite() && len2 > 1e-6;
        let inv_len2 = if valid_axis { 1.0 / len2 } else { 0.0 };

        let (x0, y0, x1, y1) = self.clipped_bbox(rx - 1.0, ry - 1.0, rx + r.w + 1.0, ry + r.h + 1.0);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let l0 = luma0 as f32;
        let l1 = luma1 as f32;
        let a0 = (alpha0 as f32) / 255.0;
        let a1 = (alpha1 as f32) / 255.0;

        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let sd = sd_rounded_rect(x - cx, y - cy, hx, hy, rad);
                let cov = clamp01(0.5 - sd);
                if cov <= 0.0 {
                    continue;
                }
                let t = if valid_axis {
                    clamp01(((x - gx0) * vx + (y - gy0) * vy) * inv_len2)
                } else {
                    0.5
                };
                let luma_f = l0 + (l1 - l0) * t;
                let alpha_01 = a0 + (a1 - a0) * t;
                if alpha_01 > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        if alpha == 0 || !r.is_finite() || r <= 0.0 {
            return;
        }
        let scx = cx + self.stereo_dx();
        let scy = cy;
        let pad = r + 1.5;
        let (x0, y0, x1, y1) = self.clipped_bbox(scx - pad, scy - pad, scx + pad, scy + pad);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            let dy = y - scy;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let sd = (x - scx).hypot(dy) - r;
                let cov = clamp01(0.5 - sd);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32, luma: u8, alpha: u8) {
        if alpha == 0 || !r.is_finite() || r <= 0.0 || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let scx = cx + self.stereo_dx();
        let scy = cy;
        let half_w = stroke_w * 0.5;
        let pad = r + half_w + 1.5;
        let (x0, y0, x1, y1) = self.clipped_bbox(scx - pad, scy - pad, scx + pad, scy + pad);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            let dy = y - scy;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let d = ((x - scx).hypot(dy) - r).abs();
                let cov = stroke_cov(d, half_w);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) {
        if alpha == 0
            || !r.is_finite()
            || r <= 0.0
            || !stroke_w.is_finite()
            || stroke_w <= 0.0
            || !sweep_rad.is_finite()
            || sweep_rad.abs() < 1e-4
        {
            return;
        }
        if sweep_rad.abs() >= TAU - 1e-4 {
            self.stroke_circle(cx, cy, r, stroke_w, luma, alpha);
            return;
        }

        let (start, sweep) = if sweep_rad < 0.0 {
            (start_rad + sweep_rad, -sweep_rad)
        } else {
            (start_rad, sweep_rad)
        };

        let scx = cx + self.stereo_dx();
        let scy = cy;
        let half_w = stroke_w * 0.5;
        let pad = r + half_w + 1.5;
        let (x0, y0, x1, y1) = self.clipped_bbox(scx - pad, scy - pad, scx + pad, scy + pad);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let p0x = scx + r * start.cos();
        let p0y = scy + r * start.sin();
        let end = start + sweep;
        let p1x = scx + r * end.cos();
        let p1y = scy + r * end.sin();

        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;

        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            let vy = y - scy;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let vx = x - scx;
                let dist = dist_to_arc(x, y, vx, vy, r, start, sweep, p0x, p0y, p1x, p1y);
                let cov = stroke_cov(dist, half_w);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        round_caps: bool,
        luma: u8,
        alpha: u8,
    ) {
        if alpha == 0 || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let dx_s = self.stereo_dx();
        let ax = x0 + dx_s;
        let ay = y0;
        let bx = x1 + dx_s;
        let by = y1;

        let vx = bx - ax;
        let vy = by - ay;
        let len2 = vx * vx + vy * vy;
        if len2 < 1e-8 {
            if round_caps {
                self.fill_circle(x0, y0, stroke_w * 0.5, luma, alpha);
            }
            return;
        }

        let len = len2.sqrt();
        let tx = vx / len;
        let ty = vy / len;
        let half_w = stroke_w * 0.5;
        let pad = half_w + 1.5;
        let (ix0, iy0, ix1, iy1) = self.clipped_bbox(
            ax.min(bx) - pad,
            ay.min(by) - pad,
            ax.max(bx) + pad,
            ay.max(by) + pad,
        );
        if ix0 >= ix1 || iy0 >= iy1 {
            return;
        }

        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        for py in iy0..iy1 {
            let y = (py as f32) + 0.5;
            for px in ix0..ix1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let cov = line_segment_cov(x, y, ax, ay, tx, ty, len, half_w, round_caps);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    fn fill_poly(&mut self, pts: &[(f32, f32)], luma: u8, alpha: u8) {
        if alpha == 0 || pts.len() < 3 {
            return;
        }
        let dx_s = self.stereo_dx();
        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(px, py) in pts {
            if !px.is_finite() || !py.is_finite() {
                return;
            }
            let sx = px + dx_s;
            min_x = min_x.min(sx);
            min_y = min_y.min(py);
            max_x = max_x.max(sx);
            max_y = max_y.max(py);
        }

        let (x0, y0, x1, y1) = self.clipped_bbox(min_x, min_y, max_x, max_y);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let mut rast = EdgeRasterizer::new(x0, y0, (x1 - x0) as usize, (y1 - y0) as usize);
        let n = pts.len();
        for i in 0..n {
            let a = pts[i];
            let b = pts[(i + 1) % n];
            rast.add_edge(a.0 + dx_s, a.1, b.0 + dx_s, b.1);
        }

        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        let w = (x1 - x0) as usize;
        let h = (y1 - y0) as usize;
        for row in 0..h {
            let py = y0 + (row as i32);
            let fy = (py as f32) + 0.5;
            let mut winding = 0.0f32;
            let base = row * (w + 1);
            for col in 0..w {
                winding += rast.acc[base + col];
                let cov = winding.abs().min(1.0);
                if cov > 1e-4 {
                    let px = x0 + (col as i32);
                    let fx = (px as f32) + 0.5;
                    if self.point_in_clip(fx, fy) {
                        self.blend_pixel(px, py, luma_f, alpha_01, cov);
                    }
                }
            }
        }
    }

    fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) {
        if alpha == 0 || pts.len() < 2 || !stroke_w.is_finite() || stroke_w <= 0.0 {
            return;
        }
        let dx_s = self.stereo_dx();
        let half_w = stroke_w * 0.5;
        let pad = half_w + 1.5;

        let mut min_x = f32::INFINITY;
        let mut min_y = f32::INFINITY;
        let mut max_x = f32::NEG_INFINITY;
        let mut max_y = f32::NEG_INFINITY;
        for &(px, py) in pts {
            if !px.is_finite() || !py.is_finite() {
                return;
            }
            let sx = px + dx_s;
            min_x = min_x.min(sx);
            min_y = min_y.min(py);
            max_x = max_x.max(sx);
            max_y = max_y.max(py);
        }

        let (x0, y0, x1, y1) = self.clipped_bbox(min_x - pad, min_y - pad, max_x + pad, max_y + pad);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        // Precompute segment geometry for single-pass min-distance union (zero vertex double-blending!).
        let seg_count = if closed && pts.len() >= 3 {
            pts.len()
        } else {
            pts.len() - 1
        };
        let mut segs = Vec::with_capacity(seg_count);
        for i in 0..seg_count {
            let a = pts[i];
            let b = pts[(i + 1) % pts.len()];
            let ax = a.0 + dx_s;
            let ay = a.1;
            let bx = b.0 + dx_s;
            let by = b.1;
            let vx = bx - ax;
            let vy = by - ay;
            let len2 = vx * vx + vy * vy;
            if len2 > 1e-8 {
                let len = len2.sqrt();
                segs.push((ax, ay, vx / len, vy / len, len));
            }
        }
        if segs.is_empty() {
            return;
        }

        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let mut best_d = f32::INFINITY;
                for &(ax, ay, tx, ty, len) in &segs {
                    let d = dist_to_segment(x, y, ax, ay, tx, ty, len);
                    if d < best_d {
                        best_d = d;
                    }
                }
                let cov = stroke_cov(best_d, half_w);
                if cov > 0.0 {
                    self.blend_pixel(px, py, luma_f, alpha_01, cov);
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_icon(
        &mut self,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        rot_rad: f32,
        luma: u8,
        alpha: u8,
    ) {
        if alpha == 0 || !size.is_finite() || size <= 0.0 {
            return;
        }
        let scx = cx + self.stereo_dx();
        let scy = cy;
        let rot = sanitize(rot_rad);
        let bound_r = size * 0.92 + 3.0;
        let (x0, y0, x1, y1) =
            self.clipped_bbox(scx - bound_r, scy - bound_r, scx + bound_r, scy + bound_r);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let mut sink = SoftIconSink::new(x0, y0, (x1 - x0) as usize, (y1 - y0) as usize);
        {
            let mut xf = TransformSink::rotated(&mut sink, scx, scy, size, rot);
            orange_icons::emit_icon(icon, &mut xf);
        }
        sink.flush_fill();

        let luma_f = luma as f32;
        let alpha_01 = (alpha as f32) / 255.0;
        let w = sink.w;
        for row in 0..sink.h {
            let py = y0 + (row as i32);
            let fy = (py as f32) + 0.5;
            for col in 0..w {
                let cov = sink.mask[row * w + col];
                if cov > 1e-4 {
                    let px = x0 + (col as i32);
                    let fx = (px as f32) + 0.5;
                    if self.point_in_clip(fx, fy) {
                        self.blend_pixel(px, py, luma_f, alpha_01, cov);
                    }
                }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.draw_text_scaled(text, x, y, size_px, 1.0, luma, alpha, align);
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_scaled(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        base_size_px: u8,
        scale: f32,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        if alpha == 0 || text.is_empty() || base_size_px == 0 || !scale.is_finite() || scale <= 0.0
        {
            return;
        }
        let (raster_px, blit_scale) = select_raster_bucket(base_size_px, scale);
        let start_x = match align {
            TextAlign::Left => x,
            TextAlign::Center => {
                let (w, _) = self.measure_text(text, raster_px);
                x - (w * blit_scale) * 0.5
            }
            TextAlign::Right => {
                let (w, _) = self.measure_text(text, raster_px);
                x - (w * blit_scale)
            }
        };
        let baseline_y = self.baseline_y_scaled(y, raster_px, blit_scale);
        let mut pen_x = start_x;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == ' ' || ch == '\u{00A0}' || ch == '\u{3000}' {
                let (ttf_ref, data_ref) = match self.font {
                    Some(ref f) => (Some(&f.ttf), Some(f.data.as_slice())),
                    None => (None, None),
                };
                pen_x += char_advance(ttf_ref, data_ref, ch, raster_px) * blit_scale;
                continue;
            }
            let entry = {
                let (ttf_ref, data_ref) = match self.font {
                    Some(ref f) => (Some(&f.ttf), Some(f.data.as_slice())),
                    None => (None, None),
                };
                self.atlas.get_or_rasterize(ttf_ref, data_ref, ch, raster_px)
            };
            if entry.w > 0 && entry.h > 0 {
                let gx = pen_x + (entry.bearing_x as f32) * blit_scale;
                let gy = baseline_y - (entry.bearing_y as f32) * blit_scale;
                self.blit_glyph_scaled(
                    entry.atlas_x,
                    entry.atlas_y,
                    entry.w,
                    entry.h,
                    gx,
                    gy,
                    blit_scale,
                    alpha,
                    None,
                    luma,
                );
            }
            pen_x += entry.advance_x * blit_scale;
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_sweep(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.draw_text_sweep_scaled(
            text,
            x,
            y,
            size_px,
            1.0,
            progress_01,
            feather_px,
            bright_luma,
            dim_luma,
            alpha,
            align,
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn draw_text_sweep_scaled(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        base_size_px: u8,
        scale: f32,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        if alpha == 0 || text.is_empty() || base_size_px == 0 || !scale.is_finite() || scale <= 0.0
        {
            return;
        }
        let p = clamp01(progress_01);
        if bright_luma == dim_luma || p >= 1.0 {
            self.draw_text_scaled(text, x, y, base_size_px, scale, bright_luma, alpha, align);
            return;
        }
        if p <= 0.0 {
            self.draw_text_scaled(text, x, y, base_size_px, scale, dim_luma, alpha, align);
            return;
        }

        let (raster_px, blit_scale) = select_raster_bucket(base_size_px, scale);
        let (raw_line_w, _) = self.measure_text(text, raster_px);
        let line_w = raw_line_w * blit_scale;
        if line_w <= 0.0 {
            return;
        }
        let line_left = match align {
            TextAlign::Left => x,
            TextAlign::Center => x - line_w * 0.5,
            TextAlign::Right => x - line_w,
        };
        let feather = sanitize_nonneg(feather_px);
        let sweep = SweepParams {
            sweep_x: line_left + line_w * p,
            half_f: feather * 0.5,
            inv_feather: if feather > 1e-3 { 1.0 / feather } else { 0.0 },
            bright_luma: bright_luma as f32,
            dim_luma: dim_luma as f32,
        };

        let baseline_y = self.baseline_y_scaled(y, raster_px, blit_scale);
        let mut pen_x = line_left;

        for ch in text.chars() {
            if ch == '\r' || ch == '\n' {
                continue;
            }
            if ch == ' ' || ch == '\u{00A0}' || ch == '\u{3000}' {
                let (ttf_ref, data_ref) = match self.font {
                    Some(ref f) => (Some(&f.ttf), Some(f.data.as_slice())),
                    None => (None, None),
                };
                pen_x += char_advance(ttf_ref, data_ref, ch, raster_px) * blit_scale;
                continue;
            }
            let entry = {
                let (ttf_ref, data_ref) = match self.font {
                    Some(ref f) => (Some(&f.ttf), Some(f.data.as_slice())),
                    None => (None, None),
                };
                self.atlas.get_or_rasterize(ttf_ref, data_ref, ch, raster_px)
            };
            if entry.w > 0 && entry.h > 0 {
                let gx = pen_x + (entry.bearing_x as f32) * blit_scale;
                let gy = baseline_y - (entry.bearing_y as f32) * blit_scale;
                self.blit_glyph_scaled(
                    entry.atlas_x,
                    entry.atlas_y,
                    entry.w,
                    entry.h,
                    gx,
                    gy,
                    blit_scale,
                    alpha,
                    Some(sweep),
                    bright_luma,
                );
            }
            pen_x += entry.advance_x * blit_scale;
        }
    }

    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        if size_px == 0 {
            return (0.0, 0.0);
        }
        let (ttf_ref, data_ref) = match self.font {
            Some(ref f) => (Some(&f.ttf), Some(f.data.as_slice())),
            None => (None, None),
        };
        measure_line(ttf_ref, data_ref, text, size_px)
    }

    fn apply_radial_dim(&mut self, cx: f32, cy: f32, outer_r: f32, inner_factor: f32, alpha: u8) {
        if alpha == 0
            || !cx.is_finite()
            || !cy.is_finite()
            || !outer_r.is_finite()
            || outer_r <= 0.0
        {
            return;
        }
        let inner = clamp01(inner_factor);
        if inner >= 0.999 {
            return;
        }
        let scx = cx + self.stereo_dx();
        let scy = cy;
        let (x0, y0, x1, y1) =
            self.clipped_bbox(scx - outer_r, scy - outer_r, scx + outer_r, scy + outer_r);
        if x0 >= x1 || y0 >= y1 {
            return;
        }

        let inv_r = 1.0 / outer_r;
        let alpha_01 = (alpha as f32) / 255.0;
        const INNER_R_NORM: f32 = 0.06;
        const OUTER_R_NORM: f32 = 0.94;
        const INV_SPAN: f32 = 1.0 / (OUTER_R_NORM - INNER_R_NORM);

        for py in y0..y1 {
            let y = (py as f32) + 0.5;
            let dy = y - scy;
            let row_off = (py as usize) * CANVAS_W;
            for px in x0..x1 {
                let x = (px as f32) + 0.5;
                if !self.point_in_clip(x, y) {
                    continue;
                }
                let r_norm = (x - scx).hypot(dy) * inv_r;
                if r_norm >= OUTER_R_NORM {
                    continue;
                }
                let mask = if r_norm <= INNER_R_NORM {
                    inner
                } else {
                    let t = (r_norm - INNER_R_NORM) * INV_SPAN;
                    let smooth = t * t * (3.0 - 2.0 * t);
                    inner + (1.0 - inner) * smooth
                };
                let factor = 1.0 + (mask - 1.0) * alpha_01;
                let idx = row_off + (px as usize);
                let dst = self.pixels[idx];
                if dst > 0 {
                    self.pixels[idx] = ((dst as f32) * factor).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }

    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        let w = CANVAS_W as f32;
        let h = CANVAS_H as f32;
        let left = sanitize_nonneg(left).min(w);
        let right = sanitize_nonneg(right).min(w);
        let top = sanitize_nonneg(top).min(h);
        let bottom = sanitize_nonneg(bottom).min(h);
        if left <= 0.0 && right <= 0.0 && top <= 0.0 && bottom <= 0.0 {
            return;
        }

        for py in 0..CANVAS_H {
            let y = (py as f32) + 0.5;
            let mut fy = 1.0f32;
            if top > 0.0 && y < top {
                let t = clamp01(y / top);
                fy *= t * t * (3.0 - 2.0 * t);
            }
            if bottom > 0.0 && (h - y) < bottom {
                let t = clamp01((h - y) / bottom);
                fy *= t * t * (3.0 - 2.0 * t);
            }

            let row_off = py * CANVAS_W;
            for px in 0..CANVAS_W {
                let dst = self.pixels[row_off + px];
                if dst == 0 {
                    continue;
                }
                let x = (px as f32) + 0.5;
                let mut f = fy;
                if left > 0.0 && x < left {
                    let t = clamp01(x / left);
                    f *= t * t * (3.0 - 2.0 * t);
                }
                if right > 0.0 && (w - x) < right {
                    let t = clamp01((w - x) / right);
                    f *= t * t * (3.0 - 2.0 * t);
                }
                if f < 0.9999 {
                    self.pixels[row_off + px] = ((dst as f32) * f).round().clamp(0.0, 255.0) as u8;
                }
            }
        }
    }
}

// ============================================================================
// Analytical SDF & Scanline Area-Coverage Helpers
// ============================================================================

/// Canonical glyph rasterization buckets matching `Gc265Backend` and fitting cleanly inside
/// `GlyphAtlas`'s `24×24` (`12, 16, 20`) and `48×48` (`28, 48`) cell tiers.
const CANONICAL_RASTER_BUCKETS: [u8; 5] = [12, 16, 20, 28, 48];

/// Select `(raster_px, blit_scale)` matching hardware `Gc265Backend` so smooth scale animations
/// reuse cached glyphs without thrashing `GlyphAtlas`.
#[inline]
fn select_raster_bucket(base_size_px: u8, scale: f32) -> (u8, f32) {
    let base = base_size_px.max(1);
    if (scale - 1.0).abs() <= 0.005 && base <= 48 {
        return (base, 1.0);
    }
    if (0.55..=1.50).contains(&scale) && base <= 48 {
        return (base, scale);
    }
    let eff_px = (base as f32) * scale;
    let mut raster_px = CANONICAL_RASTER_BUCKETS[CANONICAL_RASTER_BUCKETS.len() - 1];
    for &bucket in &CANONICAL_RASTER_BUCKETS {
        if eff_px <= (bucket as f32) * 1.25 {
            raster_px = bucket;
            break;
        }
    }
    (raster_px, eff_px / (raster_px as f32))
}

#[inline]
fn sanitize(v: f32) -> f32 {
    if v.is_finite() { v } else { 0.0 }
}

#[inline]
fn sanitize_nonneg(v: f32) -> f32 {
    if v.is_finite() && v > 0.0 { v } else { 0.0 }
}

#[inline]
fn clamp01(v: f32) -> f32 {
    if !v.is_finite() || v <= 0.0 {
        0.0
    } else if v >= 1.0 {
        1.0
    } else {
        v
    }
}

/// Exact 1D pixel box-filter coverage for a stroke of half-width `half_w` at distance `d >= 0`.
#[inline]
fn stroke_cov(d: f32, half_w: f32) -> f32 {
    let hi = (d + 0.5).min(half_w);
    let lo = (d - 0.5).max(-half_w);
    (hi - lo).clamp(0.0, 1.0)
}

/// Signed distance from `(px, py)` (relative to center) to a rounded box `(2*hx, 2*hy, r)`.
#[inline]
fn sd_rounded_rect(px: f32, py: f32, hx: f32, hy: f32, r: f32) -> f32 {
    let qx = px.abs() - (hx - r);
    let qy = py.abs() - (hy - r);
    qx.max(0.0).hypot(qy.max(0.0)) + qx.max(qy).min(0.0) - r
}

/// Euclidean distance from `(x, y)` to line segment starting at `(ax, ay)` with unit tangent
/// `(tx, ty)` and length `len`.
#[inline]
fn dist_to_segment(x: f32, y: f32, ax: f32, ay: f32, tx: f32, ty: f32, len: f32) -> f32 {
    let rx = x - ax;
    let ry = y - ay;
    let proj = (rx * tx + ry * ty).clamp(0.0, len);
    let ex = rx - proj * tx;
    let ey = ry - proj * ty;
    ex.hypot(ey)
}

/// Analytical anti-aliased coverage for a line segment with either round or butt caps.
#[inline]
#[allow(clippy::too_many_arguments)]
fn line_segment_cov(
    x: f32,
    y: f32,
    ax: f32,
    ay: f32,
    tx: f32,
    ty: f32,
    len: f32,
    half_w: f32,
    round_caps: bool,
) -> f32 {
    if round_caps {
        let d = dist_to_segment(x, y, ax, ay, tx, ty, len);
        stroke_cov(d, half_w)
    } else {
        let rx = x - ax;
        let ry = y - ay;
        let along = rx * tx + ry * ty;
        let perp = (rx * (-ty) + ry * tx).abs();
        let sd_along = (along - len * 0.5).abs() - len * 0.5;
        let cov_along = clamp01(0.5 - sd_along);
        if cov_along <= 0.0 {
            0.0
        } else {
            cov_along * stroke_cov(perp, half_w)
        }
    }
}

/// Exact Euclidean distance from `(x, y)` to a clockwise circular arc `(r, start, sweep)`
/// in Y-down screen space with precomputed endpoints `(p0x, p0y)` and `(p1x, p1y)`.
#[inline]
#[allow(clippy::too_many_arguments)]
fn dist_to_arc(
    x: f32,
    y: f32,
    vx: f32,
    vy: f32,
    r: f32,
    start: f32,
    sweep: f32,
    p0x: f32,
    p0y: f32,
    p1x: f32,
    p1y: f32,
) -> f32 {
    let ang = vy.atan2(vx);
    let rel = (ang - start).rem_euclid(TAU);
    if rel <= sweep {
        (vx.hypot(vy) - r).abs()
    } else {
        let d0 = (x - p0x).hypot(y - p0y);
        let d1 = (x - p1x).hypot(y - p1y);
        d0.min(d1)
    }
}

/// Analytical signed-area scanline coverage rasterizer (non-zero winding).
struct EdgeRasterizer {
    origin_x: f32,
    origin_y: f32,
    w: usize,
    h: usize,
    acc: Vec<f32>,
}

impl EdgeRasterizer {
    fn new(x0: i32, y0: i32, w: usize, h: usize) -> Self {
        Self {
            origin_x: x0 as f32,
            origin_y: y0 as f32,
            w,
            h,
            acc: vec![0.0f32; (w + 1) * h],
        }
    }

    fn clear(&mut self) {
        self.acc.fill(0.0);
    }

    fn add_edge(&mut self, ax: f32, ay: f32, bx: f32, by: f32) {
        if self.w == 0 || self.h == 0 {
            return;
        }
        let x0 = ax - self.origin_x;
        let y0 = ay - self.origin_y;
        let x1 = bx - self.origin_x;
        let y1 = by - self.origin_y;

        if (y1 - y0).abs() < 1e-7 {
            return;
        }
        let (dir, tx, ty, bx, by) = if y1 > y0 {
            (1.0f32, x0, y0, x1, y1)
        } else {
            (-1.0f32, x1, y1, x0, y0)
        };

        let h_f = self.h as f32;
        if by <= 0.0 || ty >= h_f {
            return;
        }

        let inv_dy = 1.0 / (by - ty);
        let dx_per_y = (bx - tx) * inv_dy;

        let row_start = (ty.floor() as i32).max(0) as usize;
        let row_end = ((by.ceil() as i32).min(self.h as i32)).max(0) as usize;
        let w_f = self.w as f32;
        let stride = self.w + 1;

        for row in row_start..row_end {
            let rf = row as f32;
            let ry0 = ty.max(rf);
            let ry1 = by.min(rf + 1.0);
            let dy = ry1 - ry0;
            if dy <= 1e-7 {
                continue;
            }
            let rx0 = tx + (ry0 - ty) * dx_per_y;
            let rx1 = tx + (ry1 - ty) * dx_per_y;
            let signed_dy = dir * dy;
            let row_off = row * stride;

            let sx0 = rx0.min(rx1);
            let sx1 = rx0.max(rx1);

            if sx1 <= 0.0 {
                self.acc[row_off] += signed_dy;
                continue;
            }
            if sx0 >= w_f {
                continue;
            }

            let span_x = sx1 - sx0;
            if span_x < 1e-6 {
                // Nearly vertical segment inside a single column.
                let xm_global = 0.5 * (sx0 + sx1);
                let c = (xm_global.floor() as i32).clamp(0, (self.w as i32) - 1) as usize;
                let xm = (xm_global - (c as f32)).clamp(0.0, 1.0);
                self.acc[row_off + c] += signed_dy * (1.0 - xm);
                self.acc[row_off + c + 1] += signed_dy * xm;
                continue;
            }

            let inv_dx = 1.0 / span_x;
            if sx0 < 0.0 {
                let f_left = ((0.0 - sx0) * inv_dx).clamp(0.0, 1.0);
                self.acc[row_off] += signed_dy * f_left;
            }

            let col_start = (sx0.floor() as i32).max(0) as usize;
            let col_end = (sx1.floor() as i32).clamp(0, (self.w as i32) - 1) as usize;
            for c in col_start..=col_end {
                let cf = c as f32;
                let px0 = sx0.max(cf);
                let px1 = sx1.min(cf + 1.0);
                if px1 > px0 {
                    let f = (px1 - px0) * inv_dx;
                    let sub_dy = signed_dy * f;
                    let xm = (0.5 * (px0 + px1) - cf).clamp(0.0, 1.0);
                    self.acc[row_off + c] += sub_dy * (1.0 - xm);
                    self.acc[row_off + c + 1] += sub_dy * xm;
                }
            }
        }
    }
}

/// Local single-pass coverage-mask [`IconSink`] implementing analytical SDF strokes and
/// exact area-coverage Bézier fills so icons composite cleanly without overlap double-blending.
struct SoftIconSink {
    x0: i32,
    y0: i32,
    w: usize,
    h: usize,
    mask: Vec<f32>,
    rast: EdgeRasterizer,
    has_fill_edges: bool,
    cur_x: f32,
    cur_y: f32,
    start_x: f32,
    start_y: f32,
    has_subpath: bool,
}

impl SoftIconSink {
    fn new(x0: i32, y0: i32, w: usize, h: usize) -> Self {
        Self {
            x0,
            y0,
            w,
            h,
            mask: vec![0.0f32; w * h],
            rast: EdgeRasterizer::new(x0, y0, w, h),
            has_fill_edges: false,
            cur_x: 0.0,
            cur_y: 0.0,
            start_x: 0.0,
            start_y: 0.0,
            has_subpath: false,
        }
    }

    #[inline]
    fn max_cov(&mut self, col: usize, row: usize, cov: f32) {
        let idx = row * self.w + col;
        if cov > self.mask[idx] {
            self.mask[idx] = cov;
        }
    }

    #[inline]
    fn local_bbox(&self, min_x: f32, min_y: f32, max_x: f32, max_y: f32) -> (usize, usize, usize, usize) {
        let lx0 = ((min_x.floor() as i32) - self.x0).clamp(0, self.w as i32) as usize;
        let ly0 = ((min_y.floor() as i32) - self.y0).clamp(0, self.h as i32) as usize;
        let lx1 = ((max_x.ceil() as i32) - self.x0).clamp(0, self.w as i32) as usize;
        let ly1 = ((max_y.ceil() as i32) - self.y0).clamp(0, self.h as i32) as usize;
        (lx0, ly0, lx1, ly1)
    }

    fn flush_fill(&mut self) {
        if self.has_subpath {
            self.rast.add_edge(self.cur_x, self.cur_y, self.start_x, self.start_y);
            self.has_subpath = false;
        }
        if !self.has_fill_edges {
            return;
        }
        let stride = self.w + 1;
        for row in 0..self.h {
            let mut winding = 0.0f32;
            let base = row * stride;
            for col in 0..self.w {
                winding += self.rast.acc[base + col];
                let cov = winding.abs().min(1.0);
                if cov > 1e-4 {
                    self.max_cov(col, row, cov);
                }
            }
        }
        self.rast.clear();
        self.has_fill_edges = false;
    }
}

impl IconSink for SoftIconSink {
    fn begin_fill(&mut self) {
        self.flush_fill();
    }

    fn move_to(&mut self, x: f32, y: f32) {
        if self.has_subpath {
            self.rast.add_edge(self.cur_x, self.cur_y, self.start_x, self.start_y);
        }
        self.cur_x = x;
        self.cur_y = y;
        self.start_x = x;
        self.start_y = y;
        self.has_subpath = true;
    }

    fn line_to(&mut self, x: f32, y: f32) {
        if !self.has_subpath {
            self.move_to(x, y);
            return;
        }
        self.rast.add_edge(self.cur_x, self.cur_y, x, y);
        self.cur_x = x;
        self.cur_y = y;
        self.has_fill_edges = true;
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        let (x0, y0) = (self.cur_x, self.cur_y);
        const STEPS: usize = 12;
        let mut px = x0;
        let mut py = y0;
        for i in 1..=STEPS {
            let t = (i as f32) / (STEPS as f32);
            let mt = 1.0 - t;
            let nx = mt * mt * x0 + 2.0 * mt * t * cx + t * t * x;
            let ny = mt * mt * y0 + 2.0 * mt * t * cy + t * t * y;
            self.rast.add_edge(px, py, nx, ny);
            px = nx;
            py = ny;
        }
        self.cur_x = x;
        self.cur_y = y;
        self.has_fill_edges = true;
    }

    fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        let (x0, y0) = (self.cur_x, self.cur_y);
        const STEPS: usize = 16;
        let mut px = x0;
        let mut py = y0;
        for i in 1..=STEPS {
            let t = (i as f32) / (STEPS as f32);
            let mt = 1.0 - t;
            let mt2 = mt * mt;
            let t2 = t * t;
            let nx = mt2 * mt * x0 + 3.0 * mt2 * t * c1x + 3.0 * mt * t2 * c2x + t2 * t * x;
            let ny = mt2 * mt * y0 + 3.0 * mt2 * t * c1y + 3.0 * mt * t2 * c2y + t2 * t * y;
            self.rast.add_edge(px, py, nx, ny);
            px = nx;
            py = ny;
        }
        self.cur_x = x;
        self.cur_y = y;
        self.has_fill_edges = true;
    }

    fn close(&mut self) {
        if self.has_subpath {
            self.rast.add_edge(self.cur_x, self.cur_y, self.start_x, self.start_y);
            self.cur_x = self.start_x;
            self.cur_y = self.start_y;
            self.has_subpath = false;
            self.has_fill_edges = true;
        }
    }

    fn end_fill(&mut self) {
        self.flush_fill();
    }

    fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        if !w.is_finite() || w <= 0.0 {
            return;
        }
        let half_w = w * 0.5;
        let vx = x1 - x0;
        let vy = y1 - y0;
        let len2 = vx * vx + vy * vy;
        if len2 < 1e-8 {
            self.fill_circle(x0, y0, half_w);
            return;
        }
        let len = len2.sqrt();
        let tx = vx / len;
        let ty = vy / len;
        let pad = half_w + 1.5;
        let (c0, r0, c1, r1) =
            self.local_bbox(x0.min(x1) - pad, y0.min(y1) - pad, x0.max(x1) + pad, y0.max(y1) + pad);
        for row in r0..r1 {
            let y = ((self.y0 + row as i32) as f32) + 0.5;
            for col in c0..c1 {
                let x = ((self.x0 + col as i32) as f32) + 0.5;
                let d = dist_to_segment(x, y, x0, y0, tx, ty, len);
                let cov = stroke_cov(d, half_w);
                if cov > 0.0 {
                    self.max_cov(col, row, cov);
                }
            }
        }
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, w: f32) {
        if !r.is_finite() || r <= 0.0 || !w.is_finite() || w <= 0.0 {
            return;
        }
        let half_w = w * 0.5;
        let pad = r + half_w + 1.5;
        let (c0, r0, c1, r1) = self.local_bbox(cx - pad, cy - pad, cx + pad, cy + pad);
        for row in r0..r1 {
            let y = ((self.y0 + row as i32) as f32) + 0.5;
            let dy = y - cy;
            for col in c0..c1 {
                let x = ((self.x0 + col as i32) as f32) + 0.5;
                let d = ((x - cx).hypot(dy) - r).abs();
                let cov = stroke_cov(d, half_w);
                if cov > 0.0 {
                    self.max_cov(col, row, cov);
                }
            }
        }
    }

    fn stroke_arc(&mut self, cx: f32, cy: f32, r: f32, start_rad: f32, sweep_rad: f32, w: f32) {
        if !r.is_finite()
            || r <= 0.0
            || !w.is_finite()
            || w <= 0.0
            || !sweep_rad.is_finite()
            || sweep_rad.abs() < 1e-4
        {
            return;
        }
        if sweep_rad.abs() >= TAU - 1e-4 {
            self.stroke_circle(cx, cy, r, w);
            return;
        }
        let (start, sweep) = if sweep_rad < 0.0 {
            (start_rad + sweep_rad, -sweep_rad)
        } else {
            (start_rad, sweep_rad)
        };
        let half_w = w * 0.5;
        let pad = r + half_w + 1.5;
        let (c0, r0, c1, r1) = self.local_bbox(cx - pad, cy - pad, cx + pad, cy + pad);
        let p0x = cx + r * start.cos();
        let p0y = cy + r * start.sin();
        let end = start + sweep;
        let p1x = cx + r * end.cos();
        let p1y = cy + r * end.sin();
        for row in r0..r1 {
            let y = ((self.y0 + row as i32) as f32) + 0.5;
            let vy = y - cy;
            for col in c0..c1 {
                let x = ((self.x0 + col as i32) as f32) + 0.5;
                let vx = x - cx;
                let d = dist_to_arc(x, y, vx, vy, r, start, sweep, p0x, p0y, p1x, p1y);
                let cov = stroke_cov(d, half_w);
                if cov > 0.0 {
                    self.max_cov(col, row, cov);
                }
            }
        }
    }

    fn stroke_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32, w: f32) {
        if rw <= 0.0 || rh <= 0.0 || !w.is_finite() || w <= 0.0 {
            return;
        }
        let hx = rw * 0.5;
        let hy = rh * 0.5;
        let cx = x + hx;
        let cy = y + hy;
        let rad = sanitize_nonneg(r).min(hx.min(hy));
        let half_w = w * 0.5;
        let pad = half_w + 1.5;
        let (c0, r0, c1, r1) = self.local_bbox(x - pad, y - pad, x + rw + pad, y + rh + pad);
        for row in r0..r1 {
            let py = ((self.y0 + row as i32) as f32) + 0.5;
            for col in c0..c1 {
                let px = ((self.x0 + col as i32) as f32) + 0.5;
                let d = sd_rounded_rect(px - cx, py - cy, hx, hy, rad).abs();
                let cov = stroke_cov(d, half_w);
                if cov > 0.0 {
                    self.max_cov(col, row, cov);
                }
            }
        }
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32) {
        if !r.is_finite() || r <= 0.0 {
            return;
        }
        let pad = r + 1.5;
        let (c0, r0, c1, r1) = self.local_bbox(cx - pad, cy - pad, cx + pad, cy + pad);
        for row in r0..r1 {
            let y = ((self.y0 + row as i32) as f32) + 0.5;
            let dy = y - cy;
            for col in c0..c1 {
                let x = ((self.x0 + col as i32) as f32) + 0.5;
                let sd = (x - cx).hypot(dy) - r;
                let cov = clamp01(0.5 - sd);
                if cov > 0.0 {
                    self.max_cov(col, row, cov);
                }
            }
        }
    }

    fn fill_rounded_rect(&mut self, x: f32, y: f32, rw: f32, rh: f32, r: f32) {
        if rw <= 0.0 || rh <= 0.0 {
            return;
        }
        let hx = rw * 0.5;
        let hy = rh * 0.5;
        let cx = x + hx;
        let cy = y + hy;
        let rad = sanitize_nonneg(r).min(hx.min(hy));
        let (c0, r0, c1, r1) = self.local_bbox(x - 1.0, y - 1.0, x + rw + 1.0, y + rh + 1.0);
        for row in r0..r1 {
            let py = ((self.y0 + row as i32) as f32) + 0.5;
            for col in c0..c1 {
                let px = ((self.x0 + col as i32) as f32) + 0.5;
                let sd = sd_rounded_rect(px - cx, py - cy, hx, hy, rad);
                let cov = clamp01(0.5 - sd);
                if cov > 0.0 {
                    self.max_cov(col, row, cov);
                }
            }
        }
    }
}
