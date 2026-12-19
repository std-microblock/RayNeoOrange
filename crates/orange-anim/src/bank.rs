//! Zero-allocation fixed-capacity retained animation bank ([`AnimBank`]).
//!
//! Designed for immediate-mode / retained-hybrid AR HUD rendering loops where widgets
//! query smooth values by [`AnimId`] every frame, unused settled slots are automatically
//! reclaimed at [`AnimBank::end_frame`], and [`AnimBank::has_active`] tells the display
//! scheduler exactly when the GPU/display pipeline can sleep with zero redraws.

use crate::{AnimId, EaseKind, Spring1D, SpringPreset, Tween};

/// Default animation bank capacity (`128` simultaneous slots, ~5 KiB static footprint).
pub type DefaultAnimBank = AnimBank<128>;

#[derive(Debug, Clone, Copy, PartialEq)]
enum SlotKind {
    Empty,
    Spring(Spring1D),
    Tween(Tween),
}

#[derive(Debug, Clone, Copy, PartialEq)]
struct Slot {
    id: AnimId,
    kind: SlotKind,
    touched: bool,
}

impl Slot {
    const EMPTY: Self = Self {
        id: AnimId(0),
        kind: SlotKind::Empty,
        touched: false,
    };

    #[inline]
    const fn is_occupied(&self) -> bool {
        !matches!(self.kind, SlotKind::Empty)
    }

    #[inline]
    fn is_settled(&self, eps: f32) -> bool {
        match self.kind {
            SlotKind::Empty => true,
            SlotKind::Spring(ref s) => s.is_settled(eps),
            SlotKind::Tween(ref t) => t.is_done(),
        }
    }

    #[inline]
    fn value(&self) -> f32 {
        match self.kind {
            SlotKind::Empty => 0.0,
            SlotKind::Spring(ref s) => s.value(),
            SlotKind::Tween(ref t) => t.value(),
        }
    }
}

/// Fixed-capacity, zero-allocation retained animation bank for implicit UI animations.
///
/// # Typical Frame Lifecycle
/// ```rust
/// use orange_anim::{DefaultAnimBank, SpringPreset, anim_id};
///
/// let mut bank = DefaultAnimBank::new();
/// bank.begin_frame(1.0 / 60.0);
/// let pill_x = bank.spring(anim_id!("nav_pill_x"), 120.0, SpringPreset::Snappy);
/// bank.end_frame();
///
/// // Sleep display loop whenever `bank.has_active()` is false!
/// assert!(!bank.has_active());
/// assert_eq!(pill_x, 120.0);
/// ```
#[derive(Debug, Clone)]
pub struct AnimBank<const N: usize> {
    slots: [Slot; N],
    settle_eps: f32,
}

impl<const N: usize> Default for AnimBank<N> {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> AnimBank<N> {
    /// Default settling epsilon for spring slots (`0.001`).
    pub const DEFAULT_SETTLE_EPS: f32 = Spring1D::DEFAULT_EPS;

    /// Construct an empty animation bank in `const` context.
    #[inline]
    pub const fn new() -> Self {
        Self {
            slots: [Slot::EMPTY; N],
            settle_eps: Self::DEFAULT_SETTLE_EPS,
        }
    }

    /// Construct an empty animation bank with a custom settling epsilon.
    #[inline]
    pub const fn with_settle_eps(eps: f32) -> Self {
        Self {
            slots: [Slot::EMPTY; N],
            settle_eps: eps,
        }
    }

    /// Update the settling epsilon used for snapping springs and [`Self::has_active`].
    #[inline]
    pub fn set_settle_eps(&mut self, eps: f32) {
        if eps.is_finite() && eps >= 0.0 {
            self.settle_eps = eps;
        }
    }

    /// Return the configured settling epsilon.
    #[inline]
    pub const fn settle_eps(&self) -> f32 {
        self.settle_eps
    }

    /// Advance all active slots by `dt_s` seconds and reset every slot's `touched` flag.
    ///
    /// Springs that cross within `settle_eps` of their target (both displacement and
    /// velocity) are cleanly snapped to their exact target with zero velocity so the
    /// final frame renders crisp geometry and [`Self::has_active`] flips to `false`.
    pub fn begin_frame(&mut self, dt_s: f32) {
        let eps = self.settle_eps;
        for slot in self.slots.iter_mut() {
            match slot.kind {
                SlotKind::Empty => continue,
                SlotKind::Spring(ref mut s) => {
                    s.step(dt_s);
                    if s.is_settled(eps) {
                        s.snap(s.target());
                    }
                    slot.touched = false;
                }
                SlotKind::Tween(ref mut t) => {
                    t.step(dt_s);
                    slot.touched = false;
                }
            }
        }
    }

    /// Query or implicitly create a spring slot for `id`.
    ///
    /// - **First sight**: creates the slot initialized *directly* to `target` with zero
    ///   velocity (no unwanted jump from `0.0`), marks `touched = true`, and returns `target`.
    /// - **Existing slot**: updates `target` and `preset`, marks `touched = true`, and
    ///   returns the current smooth value.
    /// - **Capacity full**: attempts to reclaim an untouched settled slot; if all `N` slots
    ///   are busy, gracefully falls back to returning `target` without panicking.
    pub fn spring(&mut self, id: AnimId, target: f32, preset: SpringPreset) -> f32 {
        let safe_target = if target.is_finite() { target } else { 0.0 };

        if let Some(idx) = self.find_slot(id) {
            let slot = &mut self.slots[idx];
            slot.touched = true;
            match slot.kind {
                SlotKind::Spring(ref mut s) => {
                    s.set_preset(preset);
                    s.set_target(safe_target);
                    return s.value();
                }
                SlotKind::Tween(_) | SlotKind::Empty => {
                    let s = Spring1D::new(safe_target, preset);
                    slot.kind = SlotKind::Spring(s);
                    return safe_target;
                }
            }
        }

        if let Some(idx) = self.alloc_slot() {
            self.slots[idx] = Slot {
                id,
                kind: SlotKind::Spring(Spring1D::new(safe_target, preset)),
                touched: true,
            };
        }
        safe_target
    }

    /// Query or create an entrance spring slot initialized at `initial` heading toward `target`.
    ///
    /// Ideal for slide-in, fade-in, or scale-in entrances: on first sight the slot begins
    /// at `initial` and animates smoothly to `target`; on subsequent frames `initial` is
    /// ignored while `target` and `preset` remain reactive.
    pub fn spring_from(
        &mut self,
        id: AnimId,
        initial: f32,
        target: f32,
        preset: SpringPreset,
    ) -> f32 {
        let safe_target = if target.is_finite() { target } else { 0.0 };
        let safe_initial = if initial.is_finite() {
            initial
        } else {
            safe_target
        };

        if let Some(idx) = self.find_slot(id) {
            let slot = &mut self.slots[idx];
            slot.touched = true;
            match slot.kind {
                SlotKind::Spring(ref mut s) => {
                    s.set_preset(preset);
                    s.set_target(safe_target);
                    return s.value();
                }
                SlotKind::Tween(_) | SlotKind::Empty => {
                    let mut s = Spring1D::with_target(safe_initial, safe_target, preset);
                    if s.is_settled(self.settle_eps) {
                        s.snap(safe_target);
                    }
                    let v = s.value();
                    slot.kind = SlotKind::Spring(s);
                    return v;
                }
            }
        }

        let mut s = Spring1D::with_target(safe_initial, safe_target, preset);
        if s.is_settled(self.settle_eps) {
            s.snap(safe_target);
        }
        let v = s.value();

        if let Some(idx) = self.alloc_slot() {
            self.slots[idx] = Slot {
                id,
                kind: SlotKind::Spring(s),
                touched: true,
            };
            v
        } else {
            safe_target
        }
    }

    /// Convenience helper for implicit 2D springs using derived sub-IDs (`id.with_index(0/1)`).
    #[inline]
    pub fn spring_2d(
        &mut self,
        id: AnimId,
        target: (f32, f32),
        preset: SpringPreset,
    ) -> (f32, f32) {
        let x = self.spring(id.with_index(0), target.0, preset);
        let y = self.spring(id.with_index(1), target.1, preset);
        (x, y)
    }

    /// Convenience helper for 2D entrance springs starting at `initial` heading toward `target`.
    #[inline]
    pub fn spring_2d_from(
        &mut self,
        id: AnimId,
        initial: (f32, f32),
        target: (f32, f32),
        preset: SpringPreset,
    ) -> (f32, f32) {
        let x = self.spring_from(id.with_index(0), initial.0, target.0, preset);
        let y = self.spring_from(id.with_index(1), initial.1, target.1, preset);
        (x, y)
    }

    /// Query or create a timed [`Tween`] slot for `id`.
    ///
    /// - **First sight**: creates a tween running from `from` to `to` over `duration_s` seconds.
    /// - **Existing tween**: if `to` changes, retargets smoothly from the current value to the
    ///   new `to` over `duration_s` seconds; otherwise returns the current tween value.
    pub fn tween(
        &mut self,
        id: AnimId,
        from: f32,
        to: f32,
        duration_s: f32,
        ease: EaseKind,
    ) -> f32 {
        let safe_to = if to.is_finite() { to } else { 0.0 };
        let safe_from = if from.is_finite() { from } else { safe_to };

        if let Some(idx) = self.find_slot(id) {
            let slot = &mut self.slots[idx];
            slot.touched = true;
            match slot.kind {
                SlotKind::Tween(ref mut t) => {
                    if libm::fabsf(t.to() - safe_to) > 1e-6 {
                        let cur = t.value();
                        t.start(cur, safe_to, duration_s, ease);
                    }
                    return t.value();
                }
                SlotKind::Spring(_) | SlotKind::Empty => {
                    let tw = Tween::new(safe_from, safe_to, duration_s, ease);
                    let v = tw.value();
                    slot.kind = SlotKind::Tween(tw);
                    return v;
                }
            }
        }

        let tw = Tween::new(safe_from, safe_to, duration_s, ease);
        let v = tw.value();
        if let Some(idx) = self.alloc_slot() {
            self.slots[idx] = Slot {
                id,
                kind: SlotKind::Tween(tw),
                touched: true,
            };
            v
        } else {
            safe_to
        }
    }

    /// Immediately snap the slot identified by `id` to `value` with zero velocity.
    ///
    /// If `id` does not yet exist, creates a settled spring slot at `value` so a subsequent
    /// [`Self::spring`] call can smoothly animate away from `value`.
    pub fn snap(&mut self, id: AnimId, value: f32) {
        if !value.is_finite() {
            return;
        }
        if let Some(idx) = self.find_slot(id) {
            let slot = &mut self.slots[idx];
            slot.touched = true;
            match slot.kind {
                SlotKind::Spring(ref mut s) => s.snap(value),
                SlotKind::Tween(ref mut t) => t.snap(value),
                SlotKind::Empty => {
                    slot.kind = SlotKind::Spring(Spring1D::new(value, SpringPreset::Snappy));
                }
            }
        } else if let Some(idx) = self.alloc_slot() {
            self.slots[idx] = Slot {
                id,
                kind: SlotKind::Spring(Spring1D::new(value, SpringPreset::Snappy)),
                touched: true,
            };
        }
    }

    /// Inject a velocity impulse `dv` into an existing spring slot identified by `id`.
    ///
    /// No-op if `id` is not present, is a tween slot, or `dv` is non-finite.
    pub fn impulse(&mut self, id: AnimId, dv: f32) {
        if !dv.is_finite() {
            return;
        }
        if let Some(idx) = self.find_slot(id) {
            let slot = &mut self.slots[idx];
            if let SlotKind::Spring(ref mut s) = slot.kind {
                s.impulse(dv);
                slot.touched = true;
            }
        }
    }

    /// Garbage-collect all untouched, settled slots so the fixed capacity never leaks.
    pub fn end_frame(&mut self) {
        let eps = self.settle_eps;
        for slot in self.slots.iter_mut() {
            if slot.is_occupied() && !slot.touched && slot.is_settled(eps) {
                *slot = Slot::EMPTY;
            }
        }
    }

    /// Critical power-saving query: returns `true` **only** if at least one occupied
    /// spring or tween slot is still moving (`!is_settled()`).
    ///
    /// When this returns `false`, the RayNeoOrange display/GPU loop can sleep with zero redraws.
    #[inline]
    pub fn has_active(&self) -> bool {
        let eps = self.settle_eps;
        for slot in self.slots.iter() {
            if slot.is_occupied() && !slot.is_settled(eps) {
                return true;
            }
        }
        false
    }

    /// Count of currently moving (unsettled) animation slots.
    pub fn active_count(&self) -> usize {
        let eps = self.settle_eps;
        let mut count = 0;
        for slot in self.slots.iter() {
            if slot.is_occupied() && !slot.is_settled(eps) {
                count += 1;
            }
        }
        count
    }

    /// Total count of currently occupied slots (both moving and settled).
    pub fn occupied_count(&self) -> usize {
        let mut count = 0;
        for slot in self.slots.iter() {
            if slot.is_occupied() {
                count += 1;
            }
        }
        count
    }

    /// Maximum number of retained slots `N`.
    #[inline]
    pub const fn capacity(&self) -> usize {
        N
    }

    /// Peek at the current value of `id` without touching or creating a slot.
    pub fn get(&self, id: AnimId) -> Option<f32> {
        self.find_slot(id).map(|idx| self.slots[idx].value())
    }

    /// Explicitly remove a slot by `id`. Returns `true` if a slot was removed.
    pub fn remove(&mut self, id: AnimId) -> bool {
        if let Some(idx) = self.find_slot(id) {
            self.slots[idx] = Slot::EMPTY;
            true
        } else {
            false
        }
    }

    /// Clear all slots immediately.
    pub fn clear(&mut self) {
        for slot in self.slots.iter_mut() {
            *slot = Slot::EMPTY;
        }
    }

    #[inline]
    fn find_slot(&self, id: AnimId) -> Option<usize> {
        for (i, slot) in self.slots.iter().enumerate() {
            if slot.is_occupied() && slot.id == id {
                return Some(i);
            }
        }
        None
    }

    /// Find an empty slot, or opportunistically reclaim an untouched settled slot if full.
    fn alloc_slot(&self) -> Option<usize> {
        let mut reclaimable = None;
        let eps = self.settle_eps;
        for (i, slot) in self.slots.iter().enumerate() {
            if !slot.is_occupied() {
                return Some(i);
            }
            if reclaimable.is_none() && !slot.touched && slot.is_settled(eps) {
                reclaimable = Some(i);
            }
        }
        reclaimable
    }
}
