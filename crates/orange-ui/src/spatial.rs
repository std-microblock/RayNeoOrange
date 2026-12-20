//! Spatial virtual canvas camera, 2.5D curved-screen projection, and optical center reticle.
//!
//! Powers the RayNeoOrange Spatial Hub and large virtual canvases where apps and cards live
//! on a virtual 2.5D cylindrical horizon that pans smoothly via IMU head rotation or optical
//! crown stepping.

use orange_anim::{Spring1D, Spring2D, SpringPreset, clamp, clamp01, lerp, smoothstep};

use crate::backend::{
    RectF, RenderBackend, StereoPainter, Tilt25D, VIEWPORT_CX, VIEWPORT_CY, VIEWPORT_H, VIEWPORT_W,
    VisualProps, depth,
};
use crate::pointer::{ImuDeadzone, wrap_deg_180};

/// Projected screen-space transform and optical attributes of a spatial canvas item.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialItemTransform {
    /// Projected screen X coordinate in logical waveguide pixels (`0..=540`).
    pub screen_x: f32,
    /// Projected screen Y coordinate in logical waveguide pixels (`0..=220`).
    pub screen_y: f32,
    /// Effective scale factor combining focus pop-in and peripheral cylindrical foreshortening.
    pub scale: f32,
    /// Binocular optical depth plane (`depth::CHROME..=depth::HOVER`).
    pub depth: f32,
    /// Normalized item opacity (`0.0` when clipped past viewport edge, up to `1.0` at center).
    pub opacity: f32,
    /// Inward-facing 2.5D perspective yaw angle in radians (`0.0` at optical center).
    pub yaw_tilt: f32,
    /// Combined normalized focus weight in `0.0..=1.0`.
    pub focus_01: f32,
}

impl SpatialItemTransform {
    /// Returns `true` if the projected item has visible opacity above the culling threshold.
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.opacity > 0.01
    }

    /// Convert this spatial projection into a composable [`VisualProps`] layer anchored at
    /// `(screen_x, screen_y)`.
    ///
    /// Items drawing in local coordinates centered around `(0.0, 0.0)` can wrap their paint
    /// calls in `painter.with_layer(tr.to_visual_props(), |p| ...)`.
    #[inline]
    pub const fn to_visual_props(&self) -> VisualProps {
        VisualProps {
            depth: self.depth,
            opacity: self.opacity,
            offset_x: self.screen_x,
            offset_y: self.screen_y,
            scale: self.scale,
            tilt: Tilt25D::new(0.0, self.yaw_tilt, 0.0),
        }
    }
}

/// Smooth 2D spring-damped camera panning over a large spatial virtual canvas.
///
/// The camera position `(pan_x, pan_y)` represents the virtual-world point currently centered
/// at the waveguide optical center `(270.0, 110.0)`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SpatialCamera {
    /// Smooth 2D spring driving camera pan `(pan_x, pan_y)` in virtual canvas coordinates.
    pan: Spring2D,
    /// IMU reference yaw angle (degrees) mapped to world origin `x = 0`.
    yaw_origin_deg: f32,
    /// IMU reference pitch angle (degrees) mapped to world origin `y = 0`.
    pitch_origin_deg: f32,
    /// Horizontal pan gain in canvas pixels per degree of head yaw.
    yaw_px_per_deg: f32,
    /// Vertical pan gain in canvas pixels per degree of head pitch.
    pitch_px_per_deg: f32,
    /// Optional world-space pan bounds clamping camera targets.
    bounds: Option<RectF>,
    /// Hysteretic angular micro-deadzone preventing MEMS noise from waking the GPU.
    deadzone: ImuDeadzone,
    /// Guard preventing double-ticking the deadzone settle timer within the same frame.
    deadzone_ticked: bool,
    /// Virtual cylinder radius (px) governing 2.5D curved-screen projection & yaw tilt.
    pub curve_radius: f32,
    /// Horizontal half-span beyond which items smoothly fade to `0.0` (edge clip).
    pub max_visible_x: f32,
    /// Vertical half-span beyond which items smoothly fade to `0.0` (edge clip).
    pub max_visible_y: f32,
    /// World radius around camera center contributing optical focus proximity.
    pub focus_radius: f32,
}

impl Default for SpatialCamera {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl SpatialCamera {
    /// Default horizontal IMU pan sensitivity (`14.0 px / deg`).
    pub const DEFAULT_YAW_PX_PER_DEG: f32 = 14.0;
    /// Default vertical IMU pan sensitivity (`10.0 px / deg`).
    pub const DEFAULT_PITCH_PX_PER_DEG: f32 = 10.0;
    /// Default 2.5D curved horizon cylinder radius (`520.0 px`).
    pub const DEFAULT_CURVE_RADIUS: f32 = 520.0;
    /// Default horizontal visibility clip half-span (`VIEWPORT_W * 0.58`).
    pub const DEFAULT_MAX_VISIBLE_X: f32 = VIEWPORT_W * 0.58;
    /// Default vertical visibility clip half-span (`VIEWPORT_H * 0.65`).
    pub const DEFAULT_MAX_VISIBLE_Y: f32 = VIEWPORT_H * 0.65;
    /// Default center-focus proximity radius (`110.0 px`).
    pub const DEFAULT_FOCUS_RADIUS: f32 = 110.0;

    /// Construct a [`SpatialCamera`] resting at world origin `(0.0, 0.0)`.
    pub const fn new() -> Self {
        Self::with_preset(SpringPreset::Gentle)
    }

    /// Construct a [`SpatialCamera`] using an explicit [`SpringPreset`].
    pub const fn with_preset(preset: SpringPreset) -> Self {
        Self {
            pan: Spring2D::new(0.0, 0.0, preset),
            yaw_origin_deg: 0.0,
            pitch_origin_deg: 0.0,
            yaw_px_per_deg: Self::DEFAULT_YAW_PX_PER_DEG,
            pitch_px_per_deg: Self::DEFAULT_PITCH_PX_PER_DEG,
            bounds: None,
            deadzone: ImuDeadzone::new(),
            deadzone_ticked: false,
            curve_radius: Self::DEFAULT_CURVE_RADIUS,
            max_visible_x: Self::DEFAULT_MAX_VISIBLE_X,
            max_visible_y: Self::DEFAULT_MAX_VISIBLE_Y,
            focus_radius: Self::DEFAULT_FOCUS_RADIUS,
        }
    }

    /// Set or clear world-space pan bounds clamping future targets.
    #[inline]
    pub fn set_bounds(&mut self, bounds: Option<RectF>) {
        self.bounds = bounds;
    }

    /// Configure IMU pan gain in canvas pixels per degree of yaw and pitch.
    pub fn set_sensitivity(&mut self, yaw_px_per_deg: f32, pitch_px_per_deg: f32) {
        if yaw_px_per_deg.is_finite() && yaw_px_per_deg > 0.0 {
            self.yaw_px_per_deg = yaw_px_per_deg;
        }
        if pitch_px_per_deg.is_finite() && pitch_px_per_deg > 0.0 {
            self.pitch_px_per_deg = pitch_px_per_deg;
        }
    }

    /// Override the pan spring physics preset.
    #[inline]
    pub fn set_preset(&mut self, preset: SpringPreset) {
        self.pan.set_preset(preset);
    }

    /// Zero the IMU orientation reference so `(yaw_deg, pitch_deg)` corresponds to the
    /// current pan target without causing a jump.
    pub fn recenter_imu(&mut self, yaw_deg: f32, pitch_deg: f32) {
        let (tx, ty) = self.pan.target();
        if yaw_deg.is_finite() && self.yaw_px_per_deg > 0.0 {
            self.yaw_origin_deg = wrap_deg_180(yaw_deg + tx / self.yaw_px_per_deg);
        }
        if pitch_deg.is_finite() && self.pitch_px_per_deg > 0.0 {
            self.pitch_origin_deg = pitch_deg + ty / self.pitch_px_per_deg;
        }
        self.deadzone.reset(yaw_deg, pitch_deg);
        self.deadzone_ticked = false;
    }

    /// Update the camera pan target from IMU head orientation `(yaw_deg, pitch_deg)` (with
    /// ±180° yaw wrapping and a hysteretic angular micro-deadzone) and advance the 2D pan spring
    /// by `dt` seconds.
    ///
    /// Follows `orange-imu` right-handed head coordinates: `+yaw_deg` (head left) pans left (`-x`)
    /// and `+pitch_deg` (head up) pans up (`-y`).
    pub fn update_from_imu(&mut self, yaw_deg: f32, pitch_deg: f32, dt: f32) -> (f32, f32) {
        let (fyaw, fpitch, updated) = self.deadzone.filter(yaw_deg, pitch_deg, dt);
        if updated || (dt.is_finite() && dt > 0.0) {
            self.deadzone_ticked = true;
        }
        if updated {
            let dyaw = wrap_deg_180(fyaw - self.yaw_origin_deg);
            let dpitch = fpitch - self.pitch_origin_deg;
            let un_x = -dyaw * self.yaw_px_per_deg;
            let un_y = -dpitch * self.pitch_px_per_deg;
            let (tx, ty) = self.clamp_world(un_x, un_y);
            // Edge-clamped dynamic re-anchoring ("撞边即贴锚，回头即动"):
            // When head rotation overshoots a virtual-canvas boundary, slide the IMU origin
            // right up against that edge so reversing head motion immediately pans back off
            // the wall with zero dead-zone backlash.
            if tx != un_x && self.yaw_px_per_deg > 0.0 {
                self.yaw_origin_deg = wrap_deg_180(fyaw + tx / self.yaw_px_per_deg);
            }
            if ty != un_y && self.pitch_px_per_deg > 0.0 {
                self.pitch_origin_deg = fpitch + ty / self.pitch_px_per_deg;
            }
            self.pan.set_target(tx, ty);
        }
        self.pan.step(dt)
    }

    /// Smoothly pan the camera to center world coordinate `(x, y)` (for Crown stepping or
    /// magnetic snap toward the nearest spatial item).
    pub fn focus_on(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let (tx, ty) = self.clamp_world(x, y);
        self.pan.set_target(tx, ty);
    }

    /// Immediately snap camera pan and target to `(x, y)` with zero velocity.
    pub fn snap_to(&mut self, x: f32, y: f32) {
        if !x.is_finite() || !y.is_finite() {
            return;
        }
        let (cx, cy) = self.clamp_world(x, y);
        self.pan.snap(cx, cy);
    }

    /// Advance the 2D pan spring by `dt` seconds without modifying the current target.
    #[inline]
    pub fn step(&mut self, dt: f32) -> (f32, f32) {
        if self.deadzone_ticked {
            self.deadzone_ticked = false;
        } else {
            self.deadzone.tick_quiet(dt);
        }
        self.pan.step(dt)
    }

    /// Returns `true` when the IMU deadzone filter is currently in fine-tracking (moving) mode.
    #[inline]
    pub const fn is_imu_moving(&self) -> bool {
        self.deadzone.is_moving()
    }

    /// Current smoothed camera pan `(pan_x, pan_y)`.
    #[inline]
    pub const fn pan(&self) -> (f32, f32) {
        self.pan.value()
    }

    /// Current camera target `(target_x, target_y)`.
    #[inline]
    pub const fn target(&self) -> (f32, f32) {
        self.pan.target()
    }

    /// Returns `true` while the camera pan spring is still moving.
    #[inline]
    pub fn is_active(&self) -> bool {
        !self.pan.is_settled(Spring1D::DEFAULT_EPS)
    }

    /// Return the index of the spatial anchor in `items` closest to the current camera pan.
    pub fn nearest_index(&self, items: &[(f32, f32)]) -> Option<usize> {
        let (px, py) = self.pan.value();
        let mut best: Option<(usize, f32)> = None;
        for (idx, &(wx, wy)) in items.iter().enumerate() {
            if !wx.is_finite() || !wy.is_finite() {
                continue;
            }
            let d = libm::hypotf(wx - px, wy - py);
            if best.is_none_or(|(_, best_d)| d < best_d) {
                best = Some((idx, d));
            }
        }
        best.map(|(i, _)| i)
    }

    /// Magnetically focus the nearest spatial anchor in `items` if it lies within `max_dist`
    /// world pixels of the current camera pan. Returns the snapped item index, if any.
    pub fn snap_to_nearest(&mut self, items: &[(f32, f32)], max_dist: f32) -> Option<usize> {
        let idx = self.nearest_index(items)?;
        let (px, py) = self.pan.value();
        let (wx, wy) = items[idx];
        if libm::hypotf(wx - px, wy - py) <= max_dist {
            self.focus_on(wx, wy);
            Some(idx)
        } else {
            None
        }
    }

    /// Project a virtual-canvas item at `(wx, wy)` with retained focus spring `focus_spring`
    /// (`0.0..=1.0`) into screen space with 2.5D curved-screen pull-in, distance fade,
    /// binocular depth pop-out, and edge clipping.
    pub fn project_item(&self, wx: f32, wy: f32, focus_spring: f32) -> SpatialItemTransform {
        let (pan_x, pan_y) = self.pan.value();
        let dx = wx - pan_x;
        let dy = wy - pan_y;

        let radius = if self.curve_radius > 10.0 {
            self.curve_radius
        } else {
            Self::DEFAULT_CURVE_RADIUS
        };

        // 2.5D cylindrical projection: linear near optical center, gently curved & tilted at edges.
        let theta = clamp(dx / radius, -1.15, 1.15);
        let curved_x = radius * libm::sinf(theta);
        let sag_z = 1.0 - libm::cosf(theta);
        let yaw_tilt = -theta * 0.65;

        let screen_x = VIEWPORT_CX + curved_x;
        let screen_y = VIEWPORT_CY + dy * (1.0 - 0.12 * sag_z);

        // Combine center proximity with the explicit focus spring (0..=1).
        let dist = libm::hypotf(dx, dy);
        let prox = 1.0 - smoothstep(0.0, self.focus_radius, dist);
        let f = clamp01(focus_spring);
        let focus_01 = clamp01(0.35 * prox + 0.65 * f);

        // Soft edge fade + clip outside max_visible bounds.
        let ax = libm::fabsf(dx);
        let ay = libm::fabsf(dy);
        let fade_x = 1.0 - smoothstep(self.max_visible_x * 0.72, self.max_visible_x, ax);
        let fade_y = 1.0 - smoothstep(self.max_visible_y * 0.72, self.max_visible_y, ay);
        let dist_fade = fade_x * fade_y;
        let opacity = clamp01(dist_fade * lerp(0.55, 1.0, focus_01));

        // 2.5D scale pull-in + binocular depth pop-out for focused center items.
        let curve_scale = 1.0 - 0.16 * sag_z;
        let scale = lerp(0.88, 1.14, focus_01) * curve_scale;
        let raw_depth = lerp(depth::SURFACE, depth::HOVER, focus_01) - sag_z * 2.5;
        let item_depth = if raw_depth < depth::CHROME {
            depth::CHROME
        } else {
            raw_depth
        };

        SpatialItemTransform {
            screen_x,
            screen_y,
            scale,
            depth: item_depth,
            opacity,
            yaw_tilt,
            focus_01,
        }
    }

    #[inline]
    fn clamp_world(&self, x: f32, y: f32) -> (f32, f32) {
        if let Some(b) = self.bounds {
            (clamp(x, b.x, b.right()), clamp(y, b.y, b.bottom()))
        } else {
            (x, y)
        }
    }
}

/// Draw a minimal, de-cardified optical corner reticle centered in the waveguide viewport
/// (`(270.0, 110.0)`) framing an area of size `w × h`.
pub fn draw_center_focus_brackets<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    w: f32,
    h: f32,
    luma: u8,
    alpha: u8,
) {
    let min_side = if w < h { w } else { h };
    let arm = clamp(min_side * 0.22, 6.0, 16.0);
    draw_focus_brackets_at(painter, VIEWPORT_CX, VIEWPORT_CY, w, h, arm, 1.5, luma, alpha);
}

/// Draw minimal optical corner focus brackets centered at `(cx, cy)` with dimensions `w × h`,
/// corner arm length `arm_len`, and hairline width `stroke_w`.
#[allow(clippy::too_many_arguments)]
pub fn draw_focus_brackets_at<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cx: f32,
    cy: f32,
    w: f32,
    h: f32,
    arm_len: f32,
    stroke_w: f32,
    luma: u8,
    alpha: u8,
) {
    if w <= 0.0 || h <= 0.0 || arm_len <= 0.0 || alpha == 0 {
        return;
    }
    let hw = w * 0.5;
    let hh = h * 0.5;
    let arm = clamp(arm_len, 1.0, if hw < hh { hw } else { hh });

    let x0 = cx - hw;
    let x1 = cx + hw;
    let y0 = cy - hh;
    let y1 = cy + hh;

    // Top-left L-bracket
    let tl = [(x0, y0 + arm), (x0, y0), (x0 + arm, y0)];
    painter.stroke_polyline(&tl, stroke_w, false, luma, alpha);

    // Top-right L-bracket
    let tr = [(x1 - arm, y0), (x1, y0), (x1, y0 + arm)];
    painter.stroke_polyline(&tr, stroke_w, false, luma, alpha);

    // Bottom-right L-bracket
    let br = [(x1, y1 - arm), (x1, y1), (x1 - arm, y1)];
    painter.stroke_polyline(&br, stroke_w, false, luma, alpha);

    // Bottom-left L-bracket
    let bl = [(x0 + arm, y1), (x0, y1), (x0, y1 - arm)];
    painter.stroke_polyline(&bl, stroke_w, false, luma, alpha);
}
