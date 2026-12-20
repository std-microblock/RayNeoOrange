//! Power-saving frame dirty tracker and zero-allocation UI state hasher.
//!
//! Ensures the AR smart-glasses GPU and display clocks stay completely OFF whenever the
//! visible UI state hash has not changed, all spring/tween animations have settled, and
//! no app requests continuous rendering (such as active 3D navigation or scrolling lyrics).

use orange_anim::{FNV1A_OFFSET_BASIS, FNV1A_PRIME};

/// Zero-allocation incremental 64-bit FNV-1a hasher for computing deterministic UI state digests.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct StateHasher {
    hash: u64,
}

impl Default for StateHasher {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl StateHasher {
    /// Create a new [`StateHasher`] initialized with the standard 64-bit FNV-1a offset basis.
    #[inline]
    pub const fn new() -> Self {
        Self {
            hash: FNV1A_OFFSET_BASIS,
        }
    }

    /// Mix an arbitrary byte slice into the running digest.
    #[inline]
    pub fn write_bytes(&mut self, bytes: &[u8]) {
        for &b in bytes {
            self.hash ^= b as u64;
            self.hash = self.hash.wrapping_mul(FNV1A_PRIME);
        }
    }

    /// Mix a `u8` value.
    #[inline]
    pub fn write_u8(&mut self, v: u8) {
        self.write_bytes(&[v]);
    }

    /// Mix a `bool` value.
    #[inline]
    pub fn write_bool(&mut self, v: bool) {
        self.write_u8(u8::from(v));
    }

    /// Mix a `u16` value.
    #[inline]
    pub fn write_u16(&mut self, v: u16) {
        self.write_bytes(&v.to_le_bytes());
    }

    /// Mix a `u32` value.
    #[inline]
    pub fn write_u32(&mut self, v: u32) {
        self.write_bytes(&v.to_le_bytes());
    }

    /// Mix a `u64` value.
    #[inline]
    pub fn write_u64(&mut self, v: u64) {
        self.write_bytes(&v.to_le_bytes());
    }

    /// Mix an `i32` value.
    #[inline]
    pub fn write_i32(&mut self, v: i32) {
        self.write_bytes(&v.to_le_bytes());
    }

    /// Mix a UTF-8 string slice (with a `0xFF` terminator so adjacent strings cannot alias).
    #[inline]
    pub fn write_str(&mut self, s: &str) {
        self.write_bytes(s.as_bytes());
        self.write_u8(0xff);
    }

    /// Quantize a floating-point sensor value to multiples of `step` before hashing so
    /// sub-threshold noise does not trigger spurious GPU wakeups.
    #[inline]
    pub fn write_f32_quantized(&mut self, val: f32, step: f32) {
        if !val.is_finite() || !step.is_finite() || step <= 0.0 {
            self.write_i32(0);
            return;
        }
        let q = libm::roundf(val / step) as i32;
        self.write_i32(q);
    }

    /// Finalize and return the 64-bit state digest.
    #[inline]
    pub const fn finish(self) -> u64 {
        self.hash
    }
}

/// Power-saving frame scheduler deciding whether the GPU & waveguide display pipeline must
/// wake up and render, and how long the UI loop should sleep between ticks.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct DirtyTracker {
    /// Most recently rendered UI state hash.
    last_rendered_hash: u64,
    /// Latest observed UI state hash.
    pub state_hash: u64,
    /// `true` once at least one frame has been committed via [`Self::mark_rendered`].
    has_rendered_once: bool,
    /// `true` while any spring or tween in `AnimBank`, `ImuPointer`, or `SpatialCamera` is active.
    pub anim_active: bool,
    /// `true` while the foreground app explicitly requires continuous refresh
    /// (e.g., live 3D navigation turn-by-turn map or smoothly scrolling lyrics).
    pub continuous_render: bool,
    /// One-shot override forcing at least one render even when state hash and animations are idle.
    pub force_redraw: bool,
    /// Target frame interval (ms) while animations are actively moving (~60 Hz default).
    active_frame_ms: u32,
    /// Target frame interval (ms) during steady continuous rendering (~60 Hz default).
    continuous_frame_ms: u32,
    /// Sleep interval (ms) when completely idle with GPU & display clocks powered down.
    idle_sleep_ms: u32,
}

impl Default for DirtyTracker {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl DirtyTracker {
    /// Default frame interval while animations are active (`16 ms` ≈ 60 Hz).
    pub const DEFAULT_ACTIVE_FRAME_MS: u32 = 16;
    /// Default frame interval during steady continuous rendering (`16 ms` ≈ 60 Hz).
    pub const DEFAULT_CONTINUOUS_FRAME_MS: u32 = 16;
    /// Default deep-idle sleep interval when nothing requires redraw (`2000 ms`).
    pub const DEFAULT_IDLE_SLEEP_MS: u32 = 2_000;
    /// Upper bound for smart next-minute idle sleep when completely static (`5000 ms`).
    pub const MAX_IDLE_SLEEP_MS: u32 = 5_000;

    /// Construct a new [`DirtyTracker`] scheduled to render the initial boot frame immediately.
    #[inline]
    pub const fn new() -> Self {
        Self::with_intervals(
            Self::DEFAULT_ACTIVE_FRAME_MS,
            Self::DEFAULT_CONTINUOUS_FRAME_MS,
            Self::DEFAULT_IDLE_SLEEP_MS,
        )
    }

    /// Construct a [`DirtyTracker`] with custom active, continuous, and idle sleep intervals.
    #[inline]
    pub const fn with_intervals(
        active_frame_ms: u32,
        continuous_frame_ms: u32,
        idle_sleep_ms: u32,
    ) -> Self {
        Self {
            last_rendered_hash: 0,
            state_hash: 0,
            has_rendered_once: false,
            anim_active: false,
            continuous_render: false,
            force_redraw: true,
            active_frame_ms,
            continuous_frame_ms,
            idle_sleep_ms,
        }
    }

    /// Update the tracker with the current tick's state digest, animation activity flag,
    /// and continuous-render demand.
    #[inline]
    pub fn update(&mut self, state_hash: u64, anim_active: bool, continuous_render: bool) {
        self.state_hash = state_hash;
        self.anim_active = anim_active;
        self.continuous_render = continuous_render;
    }

    /// Request an explicit redraw on the next frame regardless of state hash equality.
    #[inline]
    pub fn mark_dirty(&mut self) {
        self.force_redraw = true;
    }

    /// Returns `true` if no frame has been rendered yet or `state_hash` differs from the
    /// last committed frame.
    #[inline]
    pub const fn state_changed(&self) -> bool {
        !self.has_rendered_once || self.state_hash != self.last_rendered_hash
    }

    /// Returns `true` if a new frame must be rasterized and presented to the waveguides.
    ///
    /// Returns `false` when the UI state hash is unchanged, all springs/tweens have settled,
    /// continuous rendering is disabled, and no forced redraw is pending — allowing the GPU
    /// and display clocks to stay powered off.
    #[inline]
    pub const fn needs_render(&self) -> bool {
        self.force_redraw || self.state_changed() || self.anim_active || self.continuous_render
    }

    /// Commit that the current `state_hash` has been rendered, clearing `force_redraw`.
    #[inline]
    pub fn mark_rendered(&mut self) {
        self.last_rendered_hash = self.state_hash;
        self.has_rendered_once = true;
        self.force_redraw = false;
    }

    /// Reset rendered history so the next tick is guaranteed to render (e.g., after display wake).
    #[inline]
    pub fn reset(&mut self) {
        self.has_rendered_once = false;
        self.force_redraw = true;
    }

    /// Recommended scheduler sleep duration in milliseconds before polling the next frame.
    ///
    /// - `0 ms`: immediate wakeup when state changed or `force_redraw` is set.
    /// - `active_frame_ms` (`16 ms`): high-smoothness 60 Hz cadence while springs/tweens move.
    /// - `continuous_frame_ms` (`16 ms`): steady 60 Hz cadence for live nav/lyrics/reader streams.
    /// - `idle_sleep_ms` (`2000 ms` default): low-power idle sleep when nothing needs redraw.
    #[inline]
    pub const fn recommended_sleep_ms(&self) -> u32 {
        if self.force_redraw || self.state_changed() {
            0
        } else if self.anim_active {
            self.active_frame_ms
        } else if self.continuous_render {
            self.continuous_frame_ms
        } else {
            self.idle_sleep_ms
        }
    }

    /// Smart power-saving sleep recommendation aware of the next wall-clock minute boundary.
    ///
    /// When completely static (no state change, no animations, no continuous rendering), sleeps
    /// up to [`Self::MAX_IDLE_SLEEP_MS`] (`5000 ms`, or `idle_sleep_ms` if configured higher),
    /// clamping automatically to `(60 - second) * 1000 ms` as the minute boundary approaches so
    /// the displayed `HH:MM` clock rolls over promptly without waking the CPU 4×/sec all minute.
    #[inline]
    pub const fn recommended_sleep_ms_with_next_minute(&self, second: u8) -> u32 {
        if self.force_redraw || self.state_changed() {
            0
        } else if self.anim_active {
            self.active_frame_ms
        } else if self.continuous_render {
            self.continuous_frame_ms
        } else {
            let secs_left = if second < 60 { (60 - second) as u32 } else { 1 };
            let next_min_ms = secs_left * 1_000;
            let max_sleep = if self.idle_sleep_ms > Self::MAX_IDLE_SLEEP_MS {
                self.idle_sleep_ms
            } else {
                Self::MAX_IDLE_SLEEP_MS
            };
            if next_min_ms < max_sleep {
                next_min_ms
            } else {
                max_sleep
            }
        }
    }
}
