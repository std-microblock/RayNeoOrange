//! Pre-baked 64-byte-aligned `L8` overlay textures for Vivante `GC265` hardware compositing:
//!
//! - [`RadialMaskTex`] (`64 × 64` `L8`, `4,096 B`): smooth radial dimming halo used by
//!   `RenderBackend::apply_radial_dim` (`0.20` at center -> `1.00` outside `r >= 0.94`)
//!   blitted via `FilterMode::BiLinear` + `BlendMode::Multiply`.
//! - [`EdgeFadeTex`] (`64 × 1` `L8`, `64 B`): 1D smoothstep border fade ramp used by
//!   `RenderBackend::apply_edge_fade` for all 4 waveguide edges with zero `GPU_GRAD_SLOTS`
//!   usage via `FilterMode::Linear` + `BlendMode::Multiply`.
//! - [`GpuMaskTextures`] (`4,160 B`): combined `.bss`-friendly 64-byte-aligned bundle.

use libm::{hypotf, roundf};
use orange_gpu::{SourceDesc, SourceFormat};

/// Dimension (width and height in pixels) of [`RadialMaskTex`].
pub const RADIAL_MASK_SIZE: usize = 64;

/// Total size in bytes of [`RadialMaskTex`] (`64 × 64 = 4,096` B).
pub const RADIAL_MASK_BYTES: usize = RADIAL_MASK_SIZE * RADIAL_MASK_SIZE;

/// Normalized inner core radius (`r <= 0.06`) held at peak dimming [`RADIAL_MASK_INNER_VAL`].
pub const RADIAL_MASK_INNER_R: f32 = 0.06;

/// Normalized outer falloff radius (`r >= 0.94`) held at full transmittance (`255`).
pub const RADIAL_MASK_OUTER_R: f32 = 0.94;

/// Pre-baked center transmittance factor (`0.20` = `51 / 255`).
pub const RADIAL_MASK_INNER_FACTOR: f32 = 0.20;

/// Pre-baked center pixel luminance value (`round(0.20 * 255) = 51`).
pub const RADIAL_MASK_INNER_VAL: u8 = 51;

/// Width in pixels of [`EdgeFadeTex`] (`64` bytes = 1 Cortex-M55 D-cache line).
pub const EDGE_FADE_WIDTH: usize = 64;

/// Height in pixels of [`EdgeFadeTex`] (`1` row).
pub const EDGE_FADE_HEIGHT: usize = 1;

/// Usable ramp texel span inside [`EdgeFadeTex`] (`texel 1 = 0` .. `texel 62 = 255`,
/// with `texel 0 = 0` dark guard and `texel 63 = 255` light guard).
pub(crate) const EDGE_FADE_RAMP_SPAN: f32 = (EDGE_FADE_WIDTH - 3) as f32;

/// Pre-baked 64-byte-aligned `64 × 64` `L8` radial dimming texture (`4 KiB`).
///
/// Center pixels (`r <= 0.06`) store `51` (`20%` transmittance), transitioning smoothly
/// via cubic Hermite smoothstep to `255` (`100%` unchanged) for `r >= 0.94`. Because the
/// entire 2-pixel outer perimeter is `255`, hardware `FilterMode::BiLinear` +
/// `PatternPad::Color` (`0, 0`) + `BlendMode::Multiply` on an `L8` target evaluates to an
/// exact `1.0 × dst` no-op along the outer quad boundary with zero edge seam.
///
/// Zero-initialized by [`Self::new`] so static instances live in `.bss` (zero flash bloat);
/// call [`Self::populate`] once during startup.
#[repr(C, align(64))]
pub struct RadialMaskTex {
    pixels: [u8; RADIAL_MASK_BYTES],
}

impl Default for RadialMaskTex {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl RadialMaskTex {
    /// Construct a zeroed `RadialMaskTex` suitable for `static` `.bss` placement.
    #[inline]
    pub const fn new() -> Self {
        Self {
            pixels: [0u8; RADIAL_MASK_BYTES],
        }
    }

    /// Construct and immediately populate a `RadialMaskTex` (convenient for host tests).
    pub fn new_populated() -> Self {
        let mut tex = Self::new();
        tex.populate();
        tex
    }

    /// Populate the smooth `64 × 64` `L8` radial dimming profile (`51` center .. `255` outer).
    pub fn populate(&mut self) {
        let half = (RADIAL_MASK_SIZE as f32) * 0.5;
        let inv_half = 1.0 / half;
        let span = RADIAL_MASK_OUTER_R - RADIAL_MASK_INNER_R;
        let inv_span = 1.0 / span;
        let min_v = RADIAL_MASK_INNER_VAL as f32;
        let range_v = 255.0 - min_v;

        for y in 0..RADIAL_MASK_SIZE {
            let dy = ((y as f32) + 0.5 - half) * inv_half;
            let row_off = y * RADIAL_MASK_SIZE;
            for x in 0..RADIAL_MASK_SIZE {
                let dx = ((x as f32) + 0.5 - half) * inv_half;
                let r = hypotf(dx, dy);
                let val = if r <= RADIAL_MASK_INNER_R {
                    RADIAL_MASK_INNER_VAL
                } else if r >= RADIAL_MASK_OUTER_R {
                    255
                } else {
                    let t = (r - RADIAL_MASK_INNER_R) * inv_span;
                    let smooth = t * t * (3.0 - 2.0 * t);
                    roundf(min_v + range_v * smooth).clamp(min_v, 255.0) as u8
                };
                self.pixels[row_off + x] = val;
            }
        }
    }

    /// Build a GC265 [`SourceDesc`] referencing this `64 × 64` `L8` texture at `bus_addr`.
    #[inline]
    pub const fn source_desc(&self, bus_addr: u32) -> SourceDesc {
        Self::source_desc_for_addr(bus_addr)
    }

    /// Build a GC265 [`SourceDesc`] for a `RadialMaskTex` residing at GPU bus address `bus_addr`.
    #[inline]
    pub const fn source_desc_for_addr(bus_addr: u32) -> SourceDesc {
        SourceDesc {
            bus_addr,
            width: RADIAL_MASK_SIZE as u16,
            height: RADIAL_MASK_SIZE as u16,
            stride: RADIAL_MASK_SIZE as u32,
            format: SourceFormat::L8,
            premultiplied: true,
        }
    }

    /// Read-only view of the raw `64 × 64` `L8` texels.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.pixels
    }

    /// Raw pointer to the 64-byte-aligned pixel buffer.
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.pixels.as_ptr()
    }
}

/// Pre-baked 64-byte-aligned `64 × 1` `L8` waveguide edge-fade ramp (`64 B`, 1 cache line).
///
/// Layout:
/// - `pixels[0] = 0`: dark guard texel placed just outside the physical viewport border so
///   `FilterMode::Linear` + `PatternPad::Color` never samples out-of-bounds transparency on
///   the dark edge even for fade widths `> 64 px`.
/// - `pixels[1] = 0` .. `pixels[62] = 255`: smoothstep cubic luminance ramp from pure black
///   (waveguide air) at the border to `255` (100% unchanged) inward.
/// - `pixels[63] = 255`: bright guard texel ensuring seamless `1.0 × dst` falloff into the
///   interior viewport with zero seam and zero `GPU_GRAD_SLOTS` consumption.
#[repr(C, align(64))]
pub struct EdgeFadeTex {
    pixels: [u8; EDGE_FADE_WIDTH],
}

impl Default for EdgeFadeTex {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl EdgeFadeTex {
    /// Construct a zeroed `EdgeFadeTex` suitable for `static` `.bss` placement.
    #[inline]
    pub const fn new() -> Self {
        Self {
            pixels: [0u8; EDGE_FADE_WIDTH],
        }
    }

    /// Construct and immediately populate an `EdgeFadeTex` (convenient for host tests).
    pub fn new_populated() -> Self {
        let mut tex = Self::new();
        tex.populate();
        tex
    }

    /// Populate the smooth `64 × 1` `L8` black-to-white edge-fade ramp.
    pub fn populate(&mut self) {
        self.pixels[0] = 0;
        self.pixels[1] = 0;
        let inv_span = 1.0 / EDGE_FADE_RAMP_SPAN;
        for i in 2..(EDGE_FADE_WIDTH - 1) {
            let t = ((i - 1) as f32) * inv_span;
            let smooth = t * t * (3.0 - 2.0 * t);
            self.pixels[i] = roundf(smooth * 255.0).clamp(0.0, 255.0) as u8;
        }
        self.pixels[EDGE_FADE_WIDTH - 2] = 255;
        self.pixels[EDGE_FADE_WIDTH - 1] = 255;
    }

    /// Build a GC265 [`SourceDesc`] referencing this `64 × 1` `L8` ramp at `bus_addr`.
    #[inline]
    pub const fn source_desc(&self, bus_addr: u32) -> SourceDesc {
        Self::source_desc_for_addr(bus_addr)
    }

    /// Build a GC265 [`SourceDesc`] for an `EdgeFadeTex` residing at GPU bus address `bus_addr`.
    #[inline]
    pub const fn source_desc_for_addr(bus_addr: u32) -> SourceDesc {
        SourceDesc {
            bus_addr,
            width: EDGE_FADE_WIDTH as u16,
            height: EDGE_FADE_HEIGHT as u16,
            stride: EDGE_FADE_WIDTH as u32,
            format: SourceFormat::L8,
            premultiplied: true,
        }
    }

    /// Read-only view of the raw `64 × 1` `L8` texels.
    #[inline]
    pub fn as_bytes(&self) -> &[u8] {
        &self.pixels
    }

    /// Raw pointer to the 64-byte-aligned pixel buffer.
    #[inline]
    pub fn as_ptr(&self) -> *const u8 {
        self.pixels.as_ptr()
    }
}

/// Combined 64-byte-aligned `.bss` bundle of [`RadialMaskTex`] (`4,096 B`) and
/// [`EdgeFadeTex`] (`64 B`), totaling `4,160 B`.
#[repr(C, align(64))]
pub struct GpuMaskTextures {
    pub radial: RadialMaskTex,
    pub edge_fade: EdgeFadeTex,
}

impl Default for GpuMaskTextures {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl GpuMaskTextures {
    /// Construct a zeroed bundle suitable for `static` `.bss` placement.
    #[inline]
    pub const fn new() -> Self {
        Self {
            radial: RadialMaskTex::new(),
            edge_fade: EdgeFadeTex::new(),
        }
    }

    /// Construct and immediately populate both textures.
    pub fn new_populated() -> Self {
        let mut bundle = Self::new();
        bundle.populate();
        bundle
    }

    /// Populate both [`Self::radial`] and [`Self::edge_fade`].
    pub fn populate(&mut self) {
        self.radial.populate();
        self.edge_fade.populate();
    }
}
