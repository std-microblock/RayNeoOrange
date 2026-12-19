//! 4-bit grayscale (`Gray4`) strided framebuffers, viewport wrappers, and stereo drawing targets.

use core::cell::UnsafeCell;
use core::convert::Infallible;
use core::sync::atomic::{AtomicBool, Ordering};
use embedded_graphics_core::draw_target::DrawTarget;
use embedded_graphics_core::geometry::{OriginDimensions, Point, Size};
use embedded_graphics_core::pixelcolor::{Gray4, GrayColor};
use embedded_graphics_core::primitives::Rectangle;
use embedded_graphics_core::Pixel;

use crate::{
    Eye, MARGIN_LEFT_BYTES, MARGIN_LEFT_PX, MARGIN_RIGHT_BYTES, STRIDE, VIEWPORT_HEIGHT,
    VIEWPORT_WIDTH, VISIBLE_BYTES_PER_ROW,
};

/// Total backing buffer size in bytes for one eye (`304 * 220 = 66,880` bytes).
pub const CANVAS_BUFFER_BYTES: usize = STRIDE * VIEWPORT_HEIGHT;

/// Maximum horizontal shift in bytes supported by the left/right margins (`±16` bytes = `±32` px).
pub const MAX_HW_SHIFT_BYTES: i32 = MARGIN_LEFT_BYTES as i32;

/// Single-eye `540 x 220` 4-bit grayscale canvas backed by a 16-byte aligned `304`-byte strided buffer.
///
/// Memory layout per row (`304` bytes = `608` pixels):
/// - `bytes[0..16]`: left parallax / IMU X-shift margin (32 px)
/// - `bytes[16..286]`: active `540`-pixel viewport (`270` bytes, 2 pixels/byte, 16-byte aligned on every row!)
/// - `bytes[286..304]`: right parallax / IMU X-shift margin (36 px, 16-byte stride pad)
///
/// Within each byte, the **high nibble** (`bits 7..4`) is the left (even `x`) pixel and the
/// **low nibble** (`bits 3..0`) is the right (odd `x`) pixel, matching `IV654DSF` / `BesDisplay`.
///
/// **Stack safety**: A `Gray4Canvas` is ~65 KiB. Always allocate it in a `static` (or obtain
/// the crate's static [`StereoFramebuffer`] via [`take_stereo_buffers`]) rather than on the
/// 32 KiB Cortex-M55 stack.
#[repr(C, align(16))]
pub struct Gray4Canvas {
    buf: [u8; CANVAS_BUFFER_BYTES],
}

impl Gray4Canvas {
    /// Construct a zeroed (transparent black) canvas. Prefer `static` placement.
    pub const fn new() -> Self {
        Self {
            buf: [0u8; CANVAS_BUFFER_BYTES],
        }
    }

    /// Clear the entire buffer (including left/right parallax margins) to transparent black (`0`).
    #[inline]
    pub fn clear_black(&mut self) {
        self.buf.fill(0);
    }

    /// Fill the active `540 x 220` viewport with a uniform 4-bit luminance while keeping
    /// parallax margins black so hardware X-shifts never expose colored border artifacts.
    pub fn fill_viewport(&mut self, color: Gray4) {
        let luma = color.luma() & 0x0F;
        if luma == 0 {
            self.clear_black();
            return;
        }
        let packed = (luma << 4) | luma;
        for y in 0..VIEWPORT_HEIGHT {
            let row_start = y * STRIDE;
            self.buf[row_start..row_start + MARGIN_LEFT_BYTES].fill(0);
            self.buf[row_start + MARGIN_LEFT_BYTES
                ..row_start + MARGIN_LEFT_BYTES + VISIBLE_BYTES_PER_ROW]
                .fill(packed);
            self.buf[row_start + MARGIN_LEFT_BYTES + VISIBLE_BYTES_PER_ROW..row_start + STRIDE]
                .fill(0);
        }
    }

    /// Write a single pixel in logical viewport coordinates `x in 0..540`, `y in 0..220`.
    /// Out-of-bounds coordinates are silently clipped.
    #[inline]
    pub fn set_pixel(&mut self, x: i32, y: i32, luma: u8) {
        if x < 0 || x >= VIEWPORT_WIDTH as i32 || y < 0 || y >= VIEWPORT_HEIGHT as i32 {
            return;
        }
        let bx = (x as usize) + MARGIN_LEFT_PX;
        let idx = (y as usize) * STRIDE + (bx >> 1);
        let v = luma & 0x0F;
        if (bx & 1) == 0 {
            self.buf[idx] = (self.buf[idx] & 0x0F) | (v << 4);
        } else {
            self.buf[idx] = (self.buf[idx] & 0xF0) | v;
        }
    }

    /// Read a single pixel in logical viewport coordinates `x in 0..540`, `y in 0..220`.
    #[inline]
    pub fn get_pixel(&self, x: i32, y: i32) -> u8 {
        if x < 0 || x >= VIEWPORT_WIDTH as i32 || y < 0 || y >= VIEWPORT_HEIGHT as i32 {
            return 0;
        }
        let bx = (x as usize) + MARGIN_LEFT_PX;
        let idx = (y as usize) * STRIDE + (bx >> 1);
        if (bx & 1) == 0 {
            self.buf[idx] >> 4
        } else {
            self.buf[idx] & 0x0F
        }
    }

    /// Fast horizontal span fill in logical viewport coordinates (`x0..x1`, exclusive).
    #[inline]
    pub fn fill_hline(&mut self, y: i32, x0: i32, x1: i32, luma: u8) {
        if y < 0 || y >= VIEWPORT_HEIGHT as i32 {
            return;
        }
        let start = x0.max(0) as usize;
        let end = x1.min(VIEWPORT_WIDTH as i32).max(0) as usize;
        if start >= end {
            return;
        }
        let v = luma & 0x0F;
        let packed = (v << 4) | v;
        let row_base = (y as usize) * STRIDE;
        let mut bx = start + MARGIN_LEFT_PX;
        let bx_end = end + MARGIN_LEFT_PX;

        // Leading odd pixel (low nibble)
        if (bx & 1) != 0 {
            let idx = row_base + (bx >> 1);
            self.buf[idx] = (self.buf[idx] & 0xF0) | v;
            bx += 1;
        }

        // Interior aligned byte pairs
        let byte_start = bx >> 1;
        let byte_end = bx_end >> 1;
        if byte_start < byte_end {
            self.buf[row_base + byte_start..row_base + byte_end].fill(packed);
        }

        // Trailing even pixel (high nibble)
        if (bx_end & 1) != 0 {
            let idx = row_base + byte_end;
            self.buf[idx] = (self.buf[idx] & 0x0F) | (v << 4);
        }
    }

    /// Raw backing buffer (`STRIDE * VIEWPORT_HEIGHT` bytes).
    #[inline]
    pub fn as_bytes(&self) -> &[u8; CANVAS_BUFFER_BYTES] {
        &self.buf
    }

    /// Mutable raw backing buffer.
    #[inline]
    pub fn as_bytes_mut(&mut self) -> &mut [u8; CANVAS_BUFFER_BYTES] {
        &mut self.buf
    }

    /// Compute the starting row-0 byte offset for an LCDC scanout shifted horizontally
    /// by `shift_px` pixels (positive shifts the displayed image to the RIGHT).
    ///
    /// Because each byte holds 2 pixels, hardware pointer shifting has 2-pixel granularity
    /// (`shift_px / 2` bytes) and is clamped safely to the `±16`-byte (`±32` px) margins.
    #[inline]
    pub const fn scanout_byte_offset(shift_px: i16) -> usize {
        let shift_bytes = (shift_px as i32) / 2;
        let max_off = (MARGIN_LEFT_BYTES + MARGIN_RIGHT_BYTES) as i32;
        let off = (MARGIN_LEFT_BYTES as i32) - shift_bytes;
        if off < 0 {
            0
        } else if off > max_off {
            max_off as usize
        } else {
            off as usize
        }
    }

    /// Pointer to row 0 shifted for LCDC scanout with `shift_px` horizontal offset.
    #[inline]
    pub fn scanout_ptr(&self, shift_px: i16) -> *const u8 {
        let off = Self::scanout_byte_offset(shift_px);
        // SAFETY: `off <= MARGIN_LEFT_BYTES + MARGIN_RIGHT_BYTES == 32 < STRIDE`,
        // and scanning `VIEWPORT_HEIGHT` rows with stride `STRIDE` reads at most
        // `(VIEWPORT_HEIGHT - 1) * STRIDE + off + VISIBLE_BYTES_PER_ROW <= CANVAS_BUFFER_BYTES`.
        unsafe { self.buf.as_ptr().add(off) }
    }
}

impl Default for Gray4Canvas {
    fn default() -> Self {
        Self::new()
    }
}

impl OriginDimensions for Gray4Canvas {
    #[inline]
    fn size(&self) -> Size {
        Size::new(VIEWPORT_WIDTH as u32, VIEWPORT_HEIGHT as u32)
    }
}

impl DrawTarget for Gray4Canvas {
    type Color = Gray4;
    type Error = Infallible;

    #[inline]
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        for Pixel(Point { x, y }, color) in pixels {
            self.set_pixel(x, y, color.luma());
        }
        Ok(())
    }

    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
        let x0 = area.top_left.x;
        let y0 = area.top_left.y;
        let x1 = x0.saturating_add(area.size.width as i32);
        let y1 = y0.saturating_add(area.size.height as i32);

        let cy0 = y0.max(0);
        let cy1 = y1.min(VIEWPORT_HEIGHT as i32);
        if cy0 >= cy1 || x0 >= x1 {
            return Ok(());
        }
        let luma = color.luma();
        for y in cy0..cy1 {
            self.fill_hline(y, x0, x1, luma);
        }
        Ok(())
    }

    #[inline]
    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.fill_viewport(color);
        Ok(())
    }
}

/// Pair of left-eye and right-eye `Gray4Canvas` buffers for full stereoscopic rendering.
///
/// Total size: `2 * 66,440 = 132,880` bytes (~129.8 KiB), placed in DTCM `.bss`.
#[repr(C, align(16))]
pub struct StereoFramebuffer {
    pub left: Gray4Canvas,
    pub right: Gray4Canvas,
}

impl StereoFramebuffer {
    /// Construct a zeroed stereo framebuffer pair. Prefer `static` placement or
    /// [`take_stereo_buffers`].
    pub const fn new() -> Self {
        Self {
            left: Gray4Canvas::new(),
            right: Gray4Canvas::new(),
        }
    }

    /// Clear both eye canvases to transparent black.
    #[inline]
    pub fn clear_black(&mut self) {
        self.left.clear_black();
        self.right.clear_black();
    }
}

impl Default for StereoFramebuffer {
    fn default() -> Self {
        Self::new()
    }
}

struct StaticStereoCell(UnsafeCell<StereoFramebuffer>);

// SAFETY: Access is uniquely handed out at most once via `take_stereo_buffers()` using an
// atomic compare-exchange.
unsafe impl Sync for StaticStereoCell {}

static STEREO_FB: StaticStereoCell = StaticStereoCell(UnsafeCell::new(StereoFramebuffer::new()));
static STEREO_FB_TAKEN: AtomicBool = AtomicBool::new(false);

/// Acquire the crate-owned static [`StereoFramebuffer`] in DTCM (returns `Some` once).
///
/// Using this helper avoids allocating ~130 KiB on the 32 KiB Cortex-M55 stack.
pub fn take_stereo_buffers() -> Option<&'static mut StereoFramebuffer> {
    if STEREO_FB_TAKEN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        // SAFETY: Atomic guard guarantees unique mutable access for `'static`.
        Some(unsafe { &mut *STEREO_FB.0.get() })
    } else {
        None
    }
}

/// `DrawTarget` wrapper over a [`Gray4Canvas`] that applies an `(dx, dy)` IMU anti-shake offset
/// and an optional binocular depth offset (`depth_px`).
pub struct ViewportCanvas<'a> {
    canvas: &'a mut Gray4Canvas,
    dx: i32,
    dy: i32,
}

impl<'a> ViewportCanvas<'a> {
    /// Create a viewport wrapper with explicit `(dx, dy)` translation in pixels.
    #[inline]
    pub fn new(canvas: &'a mut Gray4Canvas, dx: i32, dy: i32) -> Self {
        Self { canvas, dx, dy }
    }

    /// Create a viewport wrapper for `eye` combining IMU stabilization `(dx, dy)` and
    /// per-layer binocular disparity `depth_px`.
    ///
    /// Positive `depth_px` brings the layer **closer** to the wearer (nasal convergence:
    /// `+depth_px` on [`Eye::Left`], `-depth_px` on [`Eye::Right`]).
    #[inline]
    pub fn for_eye(canvas: &'a mut Gray4Canvas, eye: Eye, dx: i32, dy: i32, depth_px: i32) -> Self {
        let eye_dx = match eye {
            Eye::Left => dx.saturating_add(depth_px),
            Eye::Right => dx.saturating_sub(depth_px),
        };
        Self {
            canvas,
            dx: eye_dx,
            dy,
        }
    }

    /// Current effective `(dx, dy)` offset applied to drawn coordinates.
    #[inline]
    pub const fn offset(&self) -> (i32, i32) {
        (self.dx, self.dy)
    }

    /// Access the underlying [`Gray4Canvas`].
    #[inline]
    pub fn inner_mut(&mut self) -> &mut Gray4Canvas {
        self.canvas
    }
}

impl OriginDimensions for ViewportCanvas<'_> {
    #[inline]
    fn size(&self) -> Size {
        Size::new(VIEWPORT_WIDTH as u32, VIEWPORT_HEIGHT as u32)
    }
}

impl DrawTarget for ViewportCanvas<'_> {
    type Color = Gray4;
    type Error = Infallible;

    #[inline]
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        let dx = self.dx;
        let dy = self.dy;
        for Pixel(Point { x, y }, color) in pixels {
            self.canvas
                .set_pixel(x.saturating_add(dx), y.saturating_add(dy), color.luma());
        }
        Ok(())
    }

    #[inline]
    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
        let shifted = Rectangle::new(
            Point::new(
                area.top_left.x.saturating_add(self.dx),
                area.top_left.y.saturating_add(self.dy),
            ),
            area.size,
        );
        self.canvas.fill_solid(&shifted, color)
    }

    #[inline]
    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.canvas.fill_viewport(color);
        Ok(())
    }
}

/// Dual-eye `DrawTarget` that renders every primitive onto BOTH `left` and `right`
/// [`Gray4Canvas`]es simultaneously with IMU anti-shake `(dx, dy)` and stereoscopic
/// per-layer `depth_px` (`+depth_px` left, `-depth_px` right).
pub struct StereoCanvas<'a> {
    left: &'a mut Gray4Canvas,
    right: &'a mut Gray4Canvas,
    dx: i32,
    dy: i32,
    depth_px: i32,
}

impl<'a> StereoCanvas<'a> {
    /// Create a dual-eye drawing target at stabilization offset `(dx, dy)` and depth `depth_px`.
    #[inline]
    pub fn new(
        left: &'a mut Gray4Canvas,
        right: &'a mut Gray4Canvas,
        dx: i32,
        dy: i32,
        depth_px: i32,
    ) -> Self {
        Self {
            left,
            right,
            dx,
            dy,
            depth_px,
        }
    }

    /// Update the active binocular depth plane in pixels (`> 0` floats closer to the wearer).
    #[inline]
    pub fn set_depth(&mut self, depth_px: i32) {
        self.depth_px = depth_px;
    }

    /// Current binocular depth offset in pixels.
    #[inline]
    pub const fn depth(&self) -> i32 {
        self.depth_px
    }

    /// Borrow a temporary sub-view at a different `depth_px` without dropping `self`.
    #[inline]
    pub fn layer(&mut self, depth_px: i32) -> StereoCanvas<'_> {
        StereoCanvas {
            left: self.left,
            right: self.right,
            dx: self.dx,
            dy: self.dy,
            depth_px,
        }
    }

    /// Borrow a single-eye [`ViewportCanvas`] at the current offset and depth.
    #[inline]
    pub fn eye_viewport(&mut self, eye: Eye) -> ViewportCanvas<'_> {
        match eye {
            Eye::Left => ViewportCanvas::for_eye(self.left, Eye::Left, self.dx, self.dy, self.depth_px),
            Eye::Right => {
                ViewportCanvas::for_eye(self.right, Eye::Right, self.dx, self.dy, self.depth_px)
            }
        }
    }
}

impl OriginDimensions for StereoCanvas<'_> {
    #[inline]
    fn size(&self) -> Size {
        Size::new(VIEWPORT_WIDTH as u32, VIEWPORT_HEIGHT as u32)
    }
}

impl DrawTarget for StereoCanvas<'_> {
    type Color = Gray4;
    type Error = Infallible;

    #[inline]
    fn draw_iter<I>(&mut self, pixels: I) -> Result<(), Self::Error>
    where
        I: IntoIterator<Item = Pixel<Self::Color>>,
    {
        let ldx = self.dx.saturating_add(self.depth_px);
        let rdx = self.dx.saturating_sub(self.depth_px);
        let dy = self.dy;
        for Pixel(Point { x, y }, color) in pixels {
            let luma = color.luma();
            let py = y.saturating_add(dy);
            self.left.set_pixel(x.saturating_add(ldx), py, luma);
            self.right.set_pixel(x.saturating_add(rdx), py, luma);
        }
        Ok(())
    }

    #[inline]
    fn fill_solid(&mut self, area: &Rectangle, color: Self::Color) -> Result<(), Self::Error> {
        let ldx = self.dx.saturating_add(self.depth_px);
        let rdx = self.dx.saturating_sub(self.depth_px);
        let dy = self.dy;
        let lrect = Rectangle::new(
            Point::new(area.top_left.x.saturating_add(ldx), area.top_left.y.saturating_add(dy)),
            area.size,
        );
        let rrect = Rectangle::new(
            Point::new(area.top_left.x.saturating_add(rdx), area.top_left.y.saturating_add(dy)),
            area.size,
        );
        self.left.fill_solid(&lrect, color)?;
        self.right.fill_solid(&rrect, color)
    }

    #[inline]
    fn clear(&mut self, color: Self::Color) -> Result<(), Self::Error> {
        self.left.fill_viewport(color);
        self.right.fill_viewport(color);
        Ok(())
    }
}
