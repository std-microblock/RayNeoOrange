//! Interactive hit-testing table and subpixel radial IMU pointer for RayNeoOrange OS.
//!
//! By default [`ImuPointer::enabled`] is `false` — the floating head-tracked pointer is
//! activated ONLY on Quick Panel or apps that explicitly opt into `AppCapabilities::IMU_POINTER`.
//! When active, it filters IMU head orientation through a 2D harmonic spring, applies
//! gentle magnetic pull toward the hovered [`HitTarget`] center, dims the background
//! beneath the cursor with a subpixel radial mask (`outer_r = 25.0`, `inner_factor = 0.20`),
//! renders a crisp inner optical ring (`r = 7.2`, `stroke = 1.6`, center dot `1.4`) on
//! [`depth::CURSOR`], and exposes [`ImuPointer::hover_factor`] for simultaneous parallax
//! lift and luminance glow on hovered widgets.

use orange_anim::{AnimBank, AnimId, Spring1D, Spring2D, SpringPreset, clamp, clamp01, lerp};

use crate::backend::{
    RectF, RenderBackend, StereoPainter, VIEWPORT_CX, VIEWPORT_CY, VIEWPORT_H, VIEWPORT_W,
    VisualProps, depth, luma,
};

/// Angular micro-deadzone breakout threshold (degrees) while stationary.
///
/// MEMS gyro/accelerometer jitter below this threshold is ignored so static scenes stay
/// completely quiet and [`crate::dirty::DirtyTracker`] keeps GPU & display clocks powered down.
pub const IMU_DEADZONE_WAKE_DEG: f32 = 0.28;

/// Fine angular tracking threshold (degrees) while head motion is actively underway.
pub const IMU_DEADZONE_TRACK_DEG: f32 = 0.06;

/// Continuous quiet duration (`300 ms`) with angular delta below [`IMU_DEADZONE_TRACK_DEG`]
/// required before re-entering the stationary deadzone.
pub const IMU_DEADZONE_SETTLE_S: f32 = 0.30;

/// Wrap an angular value or delta in degrees into `[-180.0, 180.0)` (mapping non-finite inputs
/// to `0.0`).
///
/// Use this whenever subtracting two IMU yaw angles (`wrap_deg_180(yaw_deg - origin_yaw)`) so
/// crossing the `±180°` seam never causes a `360°` cursor or camera jump.
#[inline]
pub fn wrap_deg_180(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut wrapped = libm::fmodf(deg + 180.0, 360.0);
    if wrapped < 0.0 {
        wrapped += 360.0;
    }
    let out = wrapped - 180.0;
    if out >= 180.0 { out - 360.0 } else { out }
}

/// Hysteretic 2-axis angular micro-deadzone filter shared by [`ImuPointer`] and
/// [`crate::spatial::SpatialCamera`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct ImuDeadzone {
    settled_yaw_deg: f32,
    settled_pitch_deg: f32,
    moving: bool,
    quiet_s: f32,
}

impl ImuDeadzone {
    #[inline]
    pub const fn new() -> Self {
        Self {
            settled_yaw_deg: 0.0,
            settled_pitch_deg: 0.0,
            moving: false,
            quiet_s: 0.0,
        }
    }

    #[inline]
    pub const fn is_moving(&self) -> bool {
        self.moving
    }

    /// Re-anchor the deadzone filter to `(yaw_deg, pitch_deg)` in stationary mode.
    pub fn reset(&mut self, yaw_deg: f32, pitch_deg: f32) {
        if yaw_deg.is_finite() {
            self.settled_yaw_deg = wrap_deg_180(yaw_deg);
        }
        if pitch_deg.is_finite() {
            self.settled_pitch_deg = pitch_deg;
        }
        self.moving = false;
        self.quiet_s = 0.0;
    }

    /// Advance the stationary-settle timer by `dt_s` without changing the settled pose.
    pub fn tick_quiet(&mut self, dt_s: f32) {
        if self.moving && dt_s.is_finite() && dt_s > 0.0 {
            self.quiet_s += dt_s;
            if self.quiet_s >= IMU_DEADZONE_SETTLE_S {
                self.moving = false;
                self.quiet_s = 0.0;
            }
        }
    }

    /// Filter an incoming IMU `(yaw_deg, pitch_deg)` sample with hysteresis.
    ///
    /// Returns `(filtered_yaw_deg, filtered_pitch_deg, updated)`:
    /// - Stationary: ignores deltas `< 0.28°` from the last settled pose; breaks out at `>= 0.28°`.
    /// - Moving: tracks smoothly down to `0.06°`, returning to stationary after `300 ms` quiet.
    pub fn filter(&mut self, yaw_deg: f32, pitch_deg: f32, dt_s: f32) -> (f32, f32, bool) {
        let yaw = if yaw_deg.is_finite() {
            wrap_deg_180(yaw_deg)
        } else {
            self.settled_yaw_deg
        };
        let pitch = if pitch_deg.is_finite() {
            pitch_deg
        } else {
            self.settled_pitch_deg
        };

        let dyaw = wrap_deg_180(yaw - self.settled_yaw_deg);
        let dpitch = pitch - self.settled_pitch_deg;
        let delta = libm::hypotf(dyaw, dpitch);

        let threshold = if self.moving {
            IMU_DEADZONE_TRACK_DEG
        } else {
            IMU_DEADZONE_WAKE_DEG
        };

        if delta >= threshold {
            self.settled_yaw_deg = yaw;
            self.settled_pitch_deg = pitch;
            self.moving = true;
            self.quiet_s = 0.0;
            (self.settled_yaw_deg, self.settled_pitch_deg, true)
        } else {
            self.tick_quiet(dt_s);
            (self.settled_yaw_deg, self.settled_pitch_deg, false)
        }
    }
}

/// Stable 64-bit interactive widget identifier compatible with [`AnimId`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
#[repr(transparent)]
pub struct WidgetId(pub u64);

impl WidgetId {
    /// Construct a [`WidgetId`] directly from an [`AnimId`].
    #[inline]
    pub const fn from_anim_id(id: AnimId) -> Self {
        Self(id.0)
    }

    /// Convert this [`WidgetId`] into a matching [`AnimId`].
    #[inline]
    pub const fn to_anim_id(self) -> AnimId {
        AnimId(self.0)
    }

    /// Compute a compile-time or runtime [`WidgetId`] from a UTF-8 key via FNV-1a.
    #[inline]
    pub const fn from_str(s: &str) -> Self {
        Self(AnimId::from_str(s).0)
    }

    /// Compute an indexed [`WidgetId`] for repeated list/grid widgets.
    #[inline]
    pub const fn indexed(base: &str, index: u32) -> Self {
        Self(AnimId::indexed(base, index).0)
    }

    /// Mix an index into an existing [`WidgetId`].
    #[inline]
    pub const fn with_index(self, index: u32) -> Self {
        Self(self.to_anim_id().with_index(index).0)
    }

    /// Mix a sub-tag string into an existing [`WidgetId`].
    #[inline]
    pub const fn with_tag(self, tag: &str) -> Self {
        Self(self.to_anim_id().with_tag(tag).0)
    }

    /// Return the raw 64-bit hash value.
    #[inline]
    pub const fn raw(self) -> u64 {
        self.0
    }
}

impl From<AnimId> for WidgetId {
    #[inline]
    fn from(id: AnimId) -> Self {
        Self(id.0)
    }
}

impl From<WidgetId> for AnimId {
    #[inline]
    fn from(id: WidgetId) -> Self {
        AnimId(id.0)
    }
}

/// Construct a [`WidgetId`] at compile time (for string literals) or runtime.
#[macro_export]
macro_rules! widget_id {
    ($key:literal) => {
        const { $crate::pointer::WidgetId::from_str($key) }
    };
    ($key:literal, $index:expr) => {
        const { $crate::pointer::WidgetId::from_str($key) }.with_index(($index) as u32)
    };
    ($key:expr) => {
        $crate::pointer::WidgetId::from_str($key)
    };
    ($key:expr, $index:expr) => {
        $crate::pointer::WidgetId::indexed($key, ($index) as u32)
    };
}

/// Interactive hit-test region registered during layout or painting.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HitTarget {
    /// Unique identifier for this interactive widget.
    pub id: WidgetId,
    /// Screen-space bounding box in logical waveguide pixels.
    pub rect: RectF,
    /// Binocular optical depth plane of this widget (higher floats closer and wins overlap).
    pub depth: f32,
    /// Magnetic cursor attraction strength in `0.0..=1.0` (`0.0` = free, `1.0` = center lock).
    pub magnet_strength: f32,
}

impl HitTarget {
    /// Default subtle magnetic attraction toward the target center (`0.45`).
    pub const DEFAULT_MAGNET: f32 = 0.45;

    const EMPTY: Self = Self {
        id: WidgetId(0),
        rect: RectF::ZERO,
        depth: 0.0,
        magnet_strength: 0.0,
    };

    /// Construct a new [`HitTarget`] with default magnetic attraction (`0.45`).
    #[inline]
    pub const fn new(id: WidgetId, rect: RectF, depth: f32) -> Self {
        Self {
            id,
            rect,
            depth,
            magnet_strength: Self::DEFAULT_MAGNET,
        }
    }

    /// Return a copy with explicit `magnet_strength` (`0.0..=1.0`).
    #[inline]
    pub fn with_magnet(mut self, magnet_strength: f32) -> Self {
        self.magnet_strength = clamp01(magnet_strength);
        self
    }
}

/// Zero-allocation fixed-capacity interactive hit-target registry.
///
/// Widgets register their screen-space bounds each frame via [`HitTable::register`] or
/// [`HitTable::push`]. Re-registering the same [`WidgetId`] updates it in-place, making
/// dual-eye stereoscopic render passes completely idempotent.
#[derive(Debug, Clone)]
pub struct HitTable<const N: usize = 32> {
    entries: [HitTarget; N],
    len: usize,
}

impl<const N: usize> Default for HitTable<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> HitTable<N> {
    /// Construct an empty [`HitTable`] in `const` context.
    #[inline]
    pub const fn new() -> Self {
        Self {
            entries: [HitTarget::EMPTY; N],
            len: 0,
        }
    }

    /// Clear all registered hit targets at the start of a frame.
    #[inline]
    pub fn clear(&mut self) {
        self.len = 0;
    }

    /// Number of currently registered targets.
    #[inline]
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Returns `true` if no targets are registered.
    #[inline]
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Maximum target capacity `N`.
    #[inline]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// View all currently registered targets in registration order.
    #[inline]
    pub fn as_slice(&self) -> &[HitTarget] {
        &self.entries[..self.len]
    }

    /// Register (or update in-place if `target.id` already exists) an interactive [`HitTarget`].
    ///
    /// Returns `false` if the target rectangle is empty or the table is at capacity `N`.
    pub fn register(&mut self, mut target: HitTarget) -> bool {
        if target.rect.is_empty() {
            return false;
        }
        target.magnet_strength = clamp01(target.magnet_strength);
        for entry in &mut self.entries[..self.len] {
            if entry.id == target.id {
                *entry = target;
                return true;
            }
        }
        if self.len >= N {
            return false;
        }
        self.entries[self.len] = target;
        self.len += 1;
        true
    }

    /// Convenience helper to register a hit target from individual fields.
    #[inline]
    pub fn push(&mut self, id: WidgetId, rect: RectF, depth: f32, magnet_strength: f32) -> bool {
        self.register(HitTarget {
            id,
            rect,
            depth,
            magnet_strength,
        })
    }

    /// Look up a registered target by its [`WidgetId`].
    #[inline]
    pub fn find_by_id(&self, id: WidgetId) -> Option<&HitTarget> {
        self.entries[..self.len].iter().find(|t| t.id == id)
    }

    /// Hit-test screen point `(x, y)` against all registered targets.
    ///
    /// When multiple targets overlap, the target with greater optical `depth` (closer to the
    /// wearer) wins; ties are broken in favor of the later-registered (topmost) target.
    pub fn hit_test(&self, x: f32, y: f32) -> Option<&HitTarget> {
        if !x.is_finite() || !y.is_finite() {
            return None;
        }
        let mut best: Option<&HitTarget> = None;
        for target in &self.entries[..self.len] {
            if target.rect.contains(x, y) {
                match best {
                    None => best = Some(target),
                    Some(prev) if target.depth >= prev.depth => best = Some(target),
                    Some(_) => {}
                }
            }
        }
        best
    }

    /// Find the nearest registered target whose boundary lies within `max_dist` pixels of `(x, y)`.
    pub fn nearest(&self, x: f32, y: f32, max_dist: f32) -> Option<&HitTarget> {
        if !x.is_finite() || !y.is_finite() || !max_dist.is_finite() || max_dist < 0.0 {
            return None;
        }
        let mut best: Option<(&HitTarget, f32)> = None;
        for target in &self.entries[..self.len] {
            let d = target.rect.distance_to_point(x, y);
            if d <= max_dist {
                match best {
                    None => best = Some((target, d)),
                    Some((prev, prev_d))
                        if d < prev_d - 1e-4
                            || (libm::fabsf(d - prev_d) <= 1e-4
                                && target.depth >= prev.depth) =>
                    {
                        best = Some((target, d));
                    }
                    Some(_) => {}
                }
            }
        }
        best.map(|(t, _)| t)
    }
}

/// Head-tracked subpixel radial IMU pointer with 2D spring smoothing, magnetic target pull,
/// and per-widget hover spring animation support.
///
/// Starts with [`Self::enabled`] = `false` by default and should only be enabled on
/// Quick Panel or apps that explicitly request `AppCapabilities::IMU_POINTER`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImuPointer {
    /// Whether the floating IMU pointer is active (`false` by default).
    pub enabled: bool,
    /// Un-magnetized viewport pointer coordinate `(x, y)`.
    raw_pos: (f32, f32),
    /// Smooth 2D damped spring driving the rendered cursor position.
    cursor: Spring2D,
    /// Currently hovered [`WidgetId`], if any.
    hovered: Option<WidgetId>,
    /// IMU reference yaw angle (degrees) mapped to viewport center `x`.
    yaw_origin_deg: f32,
    /// IMU reference pitch angle (degrees) mapped to viewport center `y`.
    pitch_origin_deg: f32,
    /// Horizontal cursor sensitivity in pixels per degree of head yaw.
    yaw_px_per_deg: f32,
    /// Vertical cursor sensitivity in pixels per degree of head pitch.
    pitch_px_per_deg: f32,
    /// Viewport edge padding keeping the cursor ring comfortably visible.
    margin_x: f32,
    margin_y: f32,
    /// Hysteretic angular micro-deadzone preventing MEMS noise from waking the GPU.
    deadzone: ImuDeadzone,
    /// Guard preventing double-ticking the deadzone settle timer within the same frame.
    deadzone_ticked: bool,
    /// Subpixel radial dimming outer radius (`25.0 px`).
    pub outer_dim_r: f32,
    /// Subpixel radial dimming center transmittance factor (`0.20`).
    pub inner_dim_factor: f32,
    /// Crisp inner reticle ring radius (`7.2 px`).
    pub ring_r: f32,
    /// Crisp inner reticle ring stroke width (`1.6 px`).
    pub ring_stroke: f32,
    /// Central optical dot radius (`1.4 px`).
    pub dot_r: f32,
}

impl Default for ImuPointer {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl ImuPointer {
    /// Default outer radius of the subpixel radial dimming halo (`25.0 px`).
    pub const DEFAULT_OUTER_DIM_R: f32 = 25.0;
    /// Default center luminance retention factor for radial dimming (`0.20`).
    pub const DEFAULT_INNER_DIM_FACTOR: f32 = 0.20;
    /// Default inner cursor ring radius (`7.2 px`).
    pub const DEFAULT_RING_R: f32 = 7.2;
    /// Default inner cursor ring stroke width (`1.6 px`).
    pub const DEFAULT_RING_STROKE: f32 = 1.6;
    /// Default center dot radius (`1.4 px`).
    pub const DEFAULT_DOT_R: f32 = 1.4;
    /// Default horizontal head-yaw gain (`18.0 px / deg`).
    pub const DEFAULT_YAW_PX_PER_DEG: f32 = 18.0;
    /// Default vertical head-pitch gain (`11.0 px / deg`).
    pub const DEFAULT_PITCH_PX_PER_DEG: f32 = 11.0;

    /// Construct a new [`ImuPointer`] centered in the viewport with `enabled = false`.
    pub const fn new() -> Self {
        Self {
            enabled: false,
            raw_pos: (VIEWPORT_CX, VIEWPORT_CY),
            cursor: Spring2D::new(VIEWPORT_CX, VIEWPORT_CY, SpringPreset::Snappy),
            hovered: None,
            yaw_origin_deg: 0.0,
            pitch_origin_deg: 0.0,
            yaw_px_per_deg: Self::DEFAULT_YAW_PX_PER_DEG,
            pitch_px_per_deg: Self::DEFAULT_PITCH_PX_PER_DEG,
            margin_x: 12.0,
            margin_y: 12.0,
            deadzone: ImuDeadzone::new(),
            deadzone_ticked: false,
            outer_dim_r: Self::DEFAULT_OUTER_DIM_R,
            inner_dim_factor: Self::DEFAULT_INNER_DIM_FACTOR,
            ring_r: Self::DEFAULT_RING_R,
            ring_stroke: Self::DEFAULT_RING_STROKE,
            dot_r: Self::DEFAULT_DOT_R,
        }
    }

    /// Enable or disable the IMU pointer; disabling immediately clears hover state.
    pub fn set_enabled(&mut self, enabled: bool) {
        self.enabled = enabled;
        if !enabled {
            self.hovered = None;
        }
    }

    /// Re-center the IMU pointer origin to the wearer's current head pose `(yaw_deg, pitch_deg)`
    /// and snap the cursor cleanly to the viewport center.
    pub fn recenter(&mut self, yaw_deg: f32, pitch_deg: f32) {
        if yaw_deg.is_finite() {
            self.yaw_origin_deg = wrap_deg_180(yaw_deg);
        }
        if pitch_deg.is_finite() {
            self.pitch_origin_deg = pitch_deg;
        }
        self.raw_pos = (VIEWPORT_CX, VIEWPORT_CY);
        self.cursor.snap(VIEWPORT_CX, VIEWPORT_CY);
        self.deadzone.reset(yaw_deg, pitch_deg);
        self.deadzone_ticked = false;
    }

    /// Re-anchor the IMU origin so the wearer's current head pose `(yaw_deg, pitch_deg)` maps
    /// cleanly to screen coordinate `(screen_x, screen_y)` (clamped to viewport margins).
    ///
    /// Preserves the cursor spring's current position so it glides smoothly toward `(screen_x,
    /// screen_y)` while ensuring subsequent `ImuMotion` packets continue seamlessly from that
    /// anchor instead of snapping the cursor back to an older IMU origin (e.g. after Quick Panel
    /// `CrownRotate` focus stepping).
    pub fn set_anchor_pos(
        &mut self,
        yaw_deg: f32,
        pitch_deg: f32,
        screen_x: f32,
        screen_y: f32,
    ) {
        let (cx, cy) = self.clamp_to_viewport(screen_x, screen_y);
        if yaw_deg.is_finite() && self.yaw_px_per_deg > 0.0 {
            self.yaw_origin_deg = wrap_deg_180(yaw_deg + (cx - VIEWPORT_CX) / self.yaw_px_per_deg);
        }
        if pitch_deg.is_finite() && self.pitch_px_per_deg > 0.0 {
            self.pitch_origin_deg = pitch_deg + (cy - VIEWPORT_CY) / self.pitch_px_per_deg;
        }
        self.raw_pos = (cx, cy);
        self.deadzone.reset(yaw_deg, pitch_deg);
        self.deadzone_ticked = false;
    }

    /// Configure head-tracking gain in pixels per degree for yaw and pitch.
    pub fn set_sensitivity(&mut self, yaw_px_per_deg: f32, pitch_px_per_deg: f32) {
        if yaw_px_per_deg.is_finite() && yaw_px_per_deg > 0.0 {
            self.yaw_px_per_deg = yaw_px_per_deg;
        }
        if pitch_px_per_deg.is_finite() && pitch_px_per_deg > 0.0 {
            self.pitch_px_per_deg = pitch_px_per_deg;
        }
    }

    /// Override the cursor spring physics preset (default [`SpringPreset::Snappy`]).
    #[inline]
    pub fn set_spring_preset(&mut self, preset: SpringPreset) {
        self.cursor.set_preset(preset);
    }

    /// Snap the cursor immediately to `(x, y)` (clamped to viewport margins).
    pub fn snap_to(&mut self, x: f32, y: f32) {
        let (cx, cy) = self.clamp_to_viewport(x, y);
        self.raw_pos = (cx, cy);
        self.cursor.snap(cx, cy);
    }

    /// Update pointer position from IMU Euler angles `(yaw_deg, pitch_deg)`, applying ±180°
    /// yaw wrapping and a hysteretic angular micro-deadzone, then run hit-testing against `hits`,
    /// apply magnetic pull toward any hovered target center, and advance the 2D cursor spring by
    /// `dt` seconds.
    ///
    /// Follows `orange-imu` right-handed head coordinates: `+yaw_deg` (head left) moves cursor
    /// left (`-x`) and `+pitch_deg` (head up) moves cursor up (`-y`).
    pub fn update_from_imu<const N: usize>(
        &mut self,
        yaw_deg: f32,
        pitch_deg: f32,
        dt: f32,
        hits: &HitTable<N>,
    ) -> Option<WidgetId> {
        if !self.enabled {
            self.hovered = None;
            return None;
        }

        let (fyaw, fpitch, updated) = self.deadzone.filter(yaw_deg, pitch_deg, dt);
        if updated || (dt.is_finite() && dt > 0.0) {
            self.deadzone_ticked = true;
        }

        let (raw_x, raw_y) = if updated {
            let dyaw = wrap_deg_180(fyaw - self.yaw_origin_deg);
            let dpitch = fpitch - self.pitch_origin_deg;
            let un_x = VIEWPORT_CX - dyaw * self.yaw_px_per_deg;
            let un_y = VIEWPORT_CY - dpitch * self.pitch_px_per_deg;
            let (cx, cy) = self.clamp_to_viewport(un_x, un_y);
            // Edge-clamped dynamic re-anchoring ("撞边即贴锚，回头即动"):
            // When head rotation overshoots any viewport edge, slide the IMU origin along with
            // the head so reversing direction immediately moves the pointer back into the
            // viewport with zero dead-zone backlash.
            if cx != un_x && self.yaw_px_per_deg > 0.0 {
                self.yaw_origin_deg =
                    wrap_deg_180(fyaw + (cx - VIEWPORT_CX) / self.yaw_px_per_deg);
            }
            if cy != un_y && self.pitch_px_per_deg > 0.0 {
                self.pitch_origin_deg = fpitch + (cy - VIEWPORT_CY) / self.pitch_px_per_deg;
            }
            (cx, cy)
        } else {
            self.raw_pos
        };
        self.update_with_raw_pos_inner(raw_x, raw_y, dt, hits)
    }

    /// Update pointer position from an explicit screen-space input coordinate `(raw_x, raw_y)`
    /// (useful for desktop simulator mouse input and deterministic unit tests).
    pub fn update_with_raw_pos<const N: usize>(
        &mut self,
        raw_x: f32,
        raw_y: f32,
        dt: f32,
        hits: &HitTable<N>,
    ) -> Option<WidgetId> {
        if self.deadzone_ticked {
            self.deadzone_ticked = false;
        } else {
            self.deadzone.tick_quiet(dt);
        }
        self.update_with_raw_pos_inner(raw_x, raw_y, dt, hits)
    }

    fn update_with_raw_pos_inner<const N: usize>(
        &mut self,
        raw_x: f32,
        raw_y: f32,
        dt: f32,
        hits: &HitTable<N>,
    ) -> Option<WidgetId> {
        if !self.enabled {
            self.hovered = None;
            return None;
        }

        let (rx, ry) = self.clamp_to_viewport(raw_x, raw_y);
        self.raw_pos = (rx, ry);

        if let Some(target) = hits.hit_test(rx, ry) {
            self.hovered = Some(target.id);
            let m = clamp01(target.magnet_strength);
            let (tcx, tcy) = target.rect.center();
            let tx = lerp(rx, tcx, m);
            let ty = lerp(ry, tcy, m);
            self.cursor.set_target(tx, ty);
        } else {
            self.hovered = None;
            self.cursor.set_target(rx, ry);
        }

        self.cursor.step(dt);
        if dt.is_finite() && dt > 0.0 && self.cursor.is_settled(Spring1D::DEFAULT_EPS) {
            let (tx, ty) = self.cursor.target();
            self.cursor.snap(tx, ty);
        }
        self.hovered
    }

    /// Returns `true` when the IMU deadzone filter is currently in fine-tracking (moving) mode.
    #[inline]
    pub const fn is_imu_moving(&self) -> bool {
        self.deadzone.is_moving()
    }

    /// Current spring-smoothed cursor position `(x, y)` in viewport coordinates.
    #[inline]
    pub const fn position(&self) -> (f32, f32) {
        self.cursor.value()
    }

    /// Current un-magnetized raw pointer position `(x, y)`.
    #[inline]
    pub const fn raw_position(&self) -> (f32, f32) {
        self.raw_pos
    }

    /// Currently hovered [`WidgetId`], or `None` when disabled or over empty space.
    #[inline]
    pub const fn hovered(&self) -> Option<WidgetId> {
        if self.enabled { self.hovered } else { None }
    }

    /// Returns `true` when the pointer is enabled and currently hovering `id`.
    #[inline]
    pub fn is_hovered(&self, id: WidgetId) -> bool {
        self.enabled && self.hovered == Some(id)
    }

    /// Returns `true` while the pointer is enabled and its 2D spring is still moving.
    #[inline]
    pub fn is_active(&self) -> bool {
        self.enabled && !self.cursor.is_settled(Spring1D::DEFAULT_EPS)
    }

    /// Return a smooth `0.0..=1.0` spring hover factor for `id` stored inside `anim`.
    ///
    /// Use this value to drive **simultaneous hover parallax lift + luminance glow** on
    /// interactive widgets (see [`Self::hover_visual_props`] and [`Self::hover_luma`]).
    pub fn hover_factor<const M: usize>(&self, anim: &mut AnimBank<M>, id: WidgetId) -> f32 {
        let key = id.to_anim_id().with_tag("imu_hover");
        let target = if self.is_hovered(id) { 1.0 } else { 0.0 };
        clamp01(anim.spring_from(key, 0.0, target, SpringPreset::Snappy))
    }

    /// Compute [`VisualProps`] combining hover binocular parallax lift (`base_depth -> depth::HOVER`)
    /// and subtle optical scale-up (`1.00 -> 1.06`) around widget center `(cx, cy)`.
    #[inline]
    pub fn hover_visual_props(
        hover_01: f32,
        base_depth: f32,
        cx: f32,
        cy: f32,
    ) -> VisualProps {
        let h = clamp01(hover_01);
        let scale = lerp(1.0, 1.06, h);
        let target_depth = lerp(base_depth, depth::HOVER, h);
        VisualProps::scaled_around(cx, cy, scale).with_depth(target_depth)
    }

    /// Compute smoothly boosted luminance for a hovered widget (`base_luma -> active_luma`).
    #[inline]
    pub fn hover_luma(hover_01: f32, base_luma: u8, active_luma: u8) -> u8 {
        luma::lerp_luma(base_luma, active_luma, hover_01)
    }

    /// Render the subpixel radial dimming halo and crisp optical cursor ring on [`depth::CURSOR`].
    ///
    /// No-op when [`Self::enabled`] is `false`.
    pub fn draw<B: RenderBackend>(&self, painter: &mut StereoPainter<'_, B>) {
        if !self.enabled {
            return;
        }
        let (cx, cy) = self.cursor.value();
        let ring_luma = if self.hovered.is_some() {
            luma::BRIGHT
        } else {
            luma::TEXT
        };

        painter.with_abs_depth(depth::CURSOR, |p| {
            p.apply_radial_dim(cx, cy, self.outer_dim_r, self.inner_dim_factor, 255);
            p.stroke_circle(cx, cy, self.ring_r, self.ring_stroke, ring_luma, 255);
            p.fill_circle(cx, cy, self.dot_r, luma::BRIGHT, 255);
        });
    }

    #[inline]
    fn clamp_to_viewport(&self, x: f32, y: f32) -> (f32, f32) {
        let cx = clamp(x, self.margin_x, VIEWPORT_W - self.margin_x);
        let cy = clamp(y, self.margin_y, VIEWPORT_H - self.margin_y);
        (cx, cy)
    }
}
