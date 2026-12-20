//! Top-layer Notification Toast Overlay (`0x15` channel).
//!
//! RayNeoOrange OS intentionally has **no Notification Center**: incoming notifications
//! glide cleanly down from the top optical edge (`y: -58.0 -> 6.0`) with
//! [`SpringPreset::Snappy`] on [`depth::ELEVATED`], show a de-cardified minimal bar with
//! vector app icon, sender, and 1-line preview, and automatically slide back out after
//! `ttl_ms` (default `4.5 s`).

use heapless::String;
use orange_anim::{Spring1D, SpringPreset, clamp01, lerp};
use orange_protocol::notify::NotificationToast;
use orange_ui::{
    RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, VIEWPORT_CX, VisualProps, depth,
    luma,
};

use crate::power::notify_kind_icon;

/// Resting off-screen top Y coordinate (`-58.0 px`).
pub const TOAST_HIDDEN_Y: f32 = -58.0;

/// Visible settled top Y coordinate (`6.0 px`).
pub const TOAST_VISIBLE_Y: f32 = 6.0;

/// Default toast display lifetime when `ttl_ms == 0` (`4.5 s`).
pub const DEFAULT_TOAST_TTL_S: f32 = 4.5;

/// Toast pill dimensions in logical waveguide space (`388 × 44 px`).
pub const TOAST_W: f32 = 388.0;
pub const TOAST_H: f32 = 44.0;

/// Logical pixel pitch for each 1-bit pixel of a 16×16 monochrome app icon (`16 × 1.5 = 24 px`).
pub const TOAST_ICON_PIXEL_PITCH: f32 = 1.5;

/// Side length (in source pixels) of an incoming 1-bit monochrome app icon bitmap.
const TOAST_ICON_GRID: usize = 16;

/// Horizontal inset (from each side of the toast pill) for the bottom TTL progress hairline.
const PROGRESS_LINE_INSET_X: f32 = 16.0;

/// Top-layer notification banner overlay with spring drop-in and automatic TTL dismissal.
#[derive(Debug, Clone)]
pub struct ToastOverlay {
    active: Option<NotificationToast>,
    /// True while the toast is being presented (false once sliding out or empty).
    presenting: bool,
    /// Vertical spring driving `TOAST_HIDDEN_Y (-58.0) <-> TOAST_VISIBLE_Y (6.0)`.
    y_spring: Spring1D,
    /// Remaining display time in seconds while `presenting == true`.
    remaining_s: f32,
    /// Initial TTL in seconds (used to draw subtle remaining-time hairline).
    total_ttl_s: f32,
    /// ID of the most recently nod-acknowledged toast (useful for telemetry/tests).
    last_acknowledged_id: Option<u32>,
}

impl Default for ToastOverlay {
    fn default() -> Self {
        Self::new()
    }
}

impl ToastOverlay {
    /// Construct an empty, hidden [`ToastOverlay`].
    pub const fn new() -> Self {
        Self {
            active: None,
            presenting: false,
            y_spring: Spring1D::new(TOAST_HIDDEN_Y, SpringPreset::Snappy),
            remaining_s: 0.0,
            total_ttl_s: DEFAULT_TOAST_TTL_S,
            last_acknowledged_id: None,
        }
    }

    /// Pop down a new [`NotificationToast`] from the top edge (`-58 px -> 6 px`).
    pub fn show(&mut self, toast: NotificationToast) {
        let ttl_s = if toast.ttl_ms == 0 {
            DEFAULT_TOAST_TTL_S
        } else {
            (toast.ttl_ms as f32) * 0.001
        };
        let was_hidden = !self.is_visible();
        self.active = Some(toast);
        self.presenting = true;
        self.total_ttl_s = ttl_s;
        self.remaining_s = ttl_s;
        if was_hidden {
            self.y_spring.snap(TOAST_HIDDEN_Y);
        }
        self.y_spring.set_target(TOAST_VISIBLE_Y);
    }

    /// Dismiss the currently displayed toast if its `id` matches.
    pub fn dismiss_by_id(&mut self, id: u32) -> bool {
        if let Some(ref cur) = self.active
            && cur.id == id
        {
            self.start_hide();
            return true;
        }
        false
    }

    /// Acknowledge and smoothly dismiss the visible toast (triggered by `NodConfirm`).
    ///
    /// Returns the acknowledged toast ID if a banner was actively presenting.
    pub fn acknowledge(&mut self) -> Option<u32> {
        if !self.presenting {
            return None;
        }
        let id = self.active.as_ref().map(|t| t.id);
        self.last_acknowledged_id = id;
        self.start_hide();
        id
    }

    /// Begin smoothly sliding the active toast out (`6.0 -> -58.0`).
    pub fn start_hide(&mut self) {
        self.presenting = false;
        self.remaining_s = 0.0;
        if self.y_spring.value() <= TOAST_HIDDEN_Y + 0.5 {
            self.y_spring.snap(TOAST_HIDDEN_Y);
            self.active = None;
        } else {
            self.y_spring.set_target(TOAST_HIDDEN_Y);
        }
    }

    /// Immediately clear and hide any toast with zero animation (`ShakeSleep` / hard power cut).
    pub fn clear_immediate(&mut self) {
        self.active = None;
        self.presenting = false;
        self.remaining_s = 0.0;
        self.y_spring.snap(TOAST_HIDDEN_Y);
    }

    /// Advance the toast TTL timer and vertical spring by `dt_s` seconds.
    pub fn tick(&mut self, dt_s: f32) {
        if !dt_s.is_finite() || dt_s <= 0.0 {
            return;
        }
        if self.presenting {
            self.remaining_s -= dt_s;
            if self.remaining_s <= 0.0 {
                self.start_hide();
            }
        }
        self.y_spring.step(dt_s);
        if !self.presenting && self.y_spring.value() <= TOAST_HIDDEN_Y + 0.5 {
            self.y_spring.snap(TOAST_HIDDEN_Y);
            self.active = None;
        } else if self.y_spring.is_settled(Spring1D::DEFAULT_EPS) {
            self.y_spring.snap(self.y_spring.target());
            if !self.presenting {
                self.active = None;
            }
        }
    }

    /// Returns `true` if a toast is actively presenting and eligible for `NodConfirm` dismissal.
    #[inline]
    pub const fn is_presenting(&self) -> bool {
        self.presenting && self.active.is_some()
    }

    /// Returns `true` while the toast is visible on screen (presenting OR sliding out).
    ///
    /// Includes frame 0 right after [`Self::show`] (when `presenting == true` even while
    /// `y_spring` is still at [`TOAST_HIDDEN_Y`]) so inbound notifications reliably wake the
    /// display from `PowerState::Off`.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.active.is_some()
            && (self.presenting || self.y_spring.value() > TOAST_HIDDEN_Y + 0.5)
    }

    /// Remaining presentation lifetime in seconds while presenting (`0.0` once hiding or idle).
    #[inline]
    pub const fn remaining_s(&self) -> f32 {
        self.remaining_s
    }

    /// Current logical pixel width of the bottom remaining-TTL countdown hairline.
    #[inline]
    pub fn progress_bar_width(&self) -> f32 {
        if !self.presenting || self.total_ttl_s <= 0.0 || self.remaining_s <= 0.0 {
            return 0.0;
        }
        let frac = clamp01(self.remaining_s / self.total_ttl_s);
        lerp(0.0, TOAST_W - PROGRESS_LINE_INSET_X * 2.0, frac)
    }

    /// Returns `true` while the toast is visibly moving (slide-in / slide-out spring) OR
    /// actively counting down its bottom TTL progress hairline.
    ///
    /// Returns `false` the instant the toast is hidden (`!self.is_visible()`), allowing the
    /// shell to immediately return to zero-power clock-gated idle.
    #[inline]
    pub fn is_animating(&self) -> bool {
        if !self.is_visible() {
            return false;
        }
        !self.y_spring.is_settled(Spring1D::DEFAULT_EPS)
            || (self.presenting && self.total_ttl_s > 0.0 && self.remaining_s > 0.0)
    }

    /// Current vertical top coordinate `y` (`-58.0..=6.0`).
    #[inline]
    pub const fn current_y(&self) -> f32 {
        self.y_spring.value()
    }

    /// Normalized visibility in `[0.0, 1.0]` (`0.0` at `-58 px`, `1.0` at `6 px`).
    #[inline]
    pub fn visibility_01(&self) -> f32 {
        clamp01((self.y_spring.value() - TOAST_HIDDEN_Y) / (TOAST_VISIBLE_Y - TOAST_HIDDEN_Y))
    }

    /// Borrow the active toast payload, if any.
    #[inline]
    pub const fn active_toast(&self) -> Option<&NotificationToast> {
        self.active.as_ref()
    }

    /// ID of the most recently acknowledged toast, if any.
    #[inline]
    pub const fn last_acknowledged_id(&self) -> Option<u32> {
        self.last_acknowledged_id
    }

    /// Contribute toast state into [`StateHasher`] for power-saving dirty tracking.
    pub fn state_hash(&self, h: &mut StateHasher) {
        h.write_bool(self.is_visible());
        h.write_bool(self.presenting);
        if let Some(ref t) = self.active {
            h.write_u32(t.id);
            h.write_u8(t.app.to_u8());
            h.write_str(t.sender.as_str());
            h.write_str(t.preview.as_str());
            if let Some(ref bits) = t.icon_16x16 {
                h.write_bool(true);
                h.write_bytes(bits);
            } else {
                h.write_bool(false);
            }
        } else {
            h.write_u32(0);
        }
        h.write_f32_quantized(self.y_spring.value(), 0.25);
        if self.presenting && self.total_ttl_s > 0.0 {
            // Quarter-pixel quantization (`bar_w_q4`) so every 60 Hz shrink step of the
            // bottom countdown progress hairline triggers a crisp redraw.
            h.write_f32_quantized(self.progress_bar_width(), 0.25);
        }
    }

    /// Render the minimal de-cardified top toast pill on [`depth::ELEVATED`].
    pub fn render<B: RenderBackend>(&self, painter: &mut StereoPainter<'_, B>) {
        let Some(ref toast) = self.active else {
            return;
        };
        let vis = self.visibility_01();
        if vis <= 0.005 {
            return;
        }

        let y = self.y_spring.value();
        let rect = RectF::new(VIEWPORT_CX - TOAST_W * 0.5, y, TOAST_W, TOAST_H);

        let layer = VisualProps::IDENTITY
            .with_depth(depth::ELEVATED)
            .with_opacity(vis);

        painter.with_layer(layer, |p| {
            // Crisp dark matte backdrop padded around the toast bounds so underlying
            // Quick Panel headers ("快捷控制") or dense Reader text never bleed through, while
            // biased slightly upward (`y - 5.0`, bottom `y + h + 3.0`) to leave crisp breathing
            // room above Quick Panel's top icon row (layer opacity scales alpha by `vis`).
            let matte_rect = RectF::new(rect.x - 4.0, rect.y - 5.0, rect.w + 8.0, rect.h + 8.0);
            p.fill_rect(matte_rect, 15.0, luma::BG, 232);

            // Soft dark-to-whisper waveguide scrim pill (no heavy thick border box!)
            p.fill_rect(rect, 12.0, luma::BG, 232);
            p.fill_linear_grad_rect(
                rect,
                12.0,
                (rect.x, rect.y),
                (rect.x, rect.bottom()),
                luma::FAINT,
                luma::BG,
                56,
                16,
            );

            // Subtle upper optical hairline
            p.stroke_line(
                rect.x + 16.0,
                rect.y + 0.5,
                rect.right() - 16.0,
                rect.y + 0.5,
                1.0,
                true,
                luma::SUBTLE,
                145,
            );

            // Source app icon on left: render real 16×16 monochrome app bitmap using merged
            // horizontal `fill_rect` runs when available (and non-empty), else fall back to
            // the built-in `NotifyAppKind` vector icon.
            let icon_cx = rect.x + 24.0;
            let icon_cy = rect.y + rect.h * 0.5;
            if let Some(ref bits) = toast.icon_16x16
                && bits.iter().any(|&b| b != 0)
            {
                draw_bitmap_icon_16x16(
                    p,
                    bits,
                    icon_cx,
                    icon_cy,
                    TOAST_ICON_PIXEL_PITCH,
                    luma::BRIGHT,
                    255,
                );
            } else {
                let icon = notify_kind_icon(toast.app);
                p.draw_icon(icon, icon_cx, icon_cy, 19.0, 0.0, luma::BRIGHT, 255);
            }

            // Sender (top row) + 1-line preview (bottom row)
            let text_x = rect.x + 44.0;
            let max_text_w = rect.w - 58.0;

            let sender_line = truncate_to_width(p, toast.sender.as_str(), 12, max_text_w);
            p.draw_text(
                sender_line.as_str(),
                text_x,
                rect.y + 14.0,
                12,
                luma::BRIGHT,
                250,
                TextAlign::Left,
            );

            let preview_line = truncate_to_width(p, toast.preview.as_str(), 12, max_text_w);
            p.draw_text(
                preview_line.as_str(),
                text_x,
                rect.y + 30.0,
                12,
                luma::TEXT,
                235,
                TextAlign::Left,
            );

            // Minimal remaining-TTL progress hairline along bottom edge (whisper-soft alpha so it
            // stays gracefully separated from Quick Panel's top icon row).
            if self.presenting && self.total_ttl_s > 0.0 {
                let cur_w = self.progress_bar_width();
                if cur_w > 1.0 {
                    let cx = rect.x + rect.w * 0.5;
                    let ly = rect.bottom() - 1.5;
                    p.stroke_line(
                        cx - cur_w * 0.5,
                        ly,
                        cx + cur_w * 0.5,
                        ly,
                        1.0,
                        true,
                        luma::DIM,
                        115,
                    );
                }
            }
        });
    }
}

/// Render a 16×16 1-bit row-major MSB-first monochrome app icon bitmap centered at `(cx, cy)`
/// using merged horizontal `fill_rect` runs (zero texture/atlas overhead).
fn draw_bitmap_icon_16x16<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    bits: &[u8; 32],
    cx: f32,
    cy: f32,
    pitch: f32,
    luma_val: u8,
    alpha: u8,
) {
    let side = (TOAST_ICON_GRID as f32) * pitch;
    let origin_x = cx - side * 0.5;
    let origin_y = cy - side * 0.5;

    for y in 0..TOAST_ICON_GRID {
        let row_bits = u16::from_be_bytes([bits[y * 2], bits[y * 2 + 1]]);
        if row_bits == 0 {
            continue;
        }
        let ry = origin_y + (y as f32) * pitch;
        let mut x = 0usize;
        while x < TOAST_ICON_GRID {
            while x < TOAST_ICON_GRID && (row_bits & (0x8000u16 >> x)) == 0 {
                x += 1;
            }
            if x >= TOAST_ICON_GRID {
                break;
            }
            let x0 = x;
            while x < TOAST_ICON_GRID && (row_bits & (0x8000u16 >> x)) != 0 {
                x += 1;
            }
            let run_rect = RectF::new(
                origin_x + (x0 as f32) * pitch,
                ry,
                ((x - x0) as f32) * pitch,
                pitch,
            );
            painter.fill_rect(run_rect, 0.0, luma_val, alpha);
        }
    }
}

/// Zero-allocation UTF-8 char-boundary truncation fitting within `max_w` logical pixels.
fn truncate_to_width<B: RenderBackend>(
    painter: &StereoPainter<'_, B>,
    text: &str,
    size_px: u8,
    max_w: f32,
) -> String<128> {
    let mut out: String<128> = String::new();
    let (full_w, _) = painter.measure_text(text, size_px);
    if full_w <= max_w {
        for ch in text.chars() {
            if out.push(ch).is_err() {
                break;
            }
        }
        return out;
    }

    let (ell_w, _) = painter.measure_text("…", size_px);
    let budget = (max_w - ell_w).max(0.0);
    for ch in text.chars() {
        let mut candidate = out.clone();
        if candidate.push(ch).is_err() {
            break;
        }
        let (cw, _) = painter.measure_text(candidate.as_str(), size_px);
        if cw > budget {
            break;
        }
        out = candidate;
    }
    let _ = out.push('…');
    out
}
