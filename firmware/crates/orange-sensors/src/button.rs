//! Crown push button (`P0_1`), temple fold hall sensor (`P0_0`), debounce/gesture recognizer,
//! and NVIC 2 (`orange_irq_pin_router`) Embassy wakeup handler.
//!
//! Hardware polarity verified against `emulator/platform/BesDisplay.cs` & `best1700-ap.repl`:
//! - `gpio0` initial state: `0xFFFF_FFFE`
//! - `pins::TEMPLE_HALL` (`0x00`, `P0_0`): `0` = open (worn), `1` = folded (closed).
//! - `pins::CROWN_BUTTON` (`0x01`, `P0_1`): active-low (`1` = released, `0` = pressed).

use core::sync::atomic::{AtomicU32, Ordering};
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use heapless::Vec;
use orange_hal::gpio;
use orange_pac::pins;

/// Default mechanical debounce time for the crown push button (ms).
/// ~10 ms latency gives instant press-down/release responsiveness while rejecting switch bounce
/// and cleanly capturing rapid double-click pulses.
pub const BUTTON_DEBOUNCE_MS: u64 = 10;
/// Default debounce time for the temple fold hall sensor (ms).
pub const HALL_DEBOUNCE_MS: u64 = 30;
/// Maximum hold duration (ms) classified as a short click (`< 600 ms`).
pub const SHORT_PRESS_MAX_MS: u64 = 600;
/// Maximum inter-click gap (ms) for recognizing a double click (`<= 350 ms`).
pub const DOUBLE_CLICK_WINDOW_MS: u64 = 350;
/// Minimum continuous hold duration (ms) to trigger a long press (`>= 800 ms`).
pub const LONG_PRESS_MS: u64 = 800;

/// High-level input event stream consumed by `orange-firmware` / `orange-ui`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputEvent {
    /// Optical crown rotated by signed detents (`< 0` = up/prev, `> 0` = down/next).
    CrownRotate(i16),
    /// Debounced crown button transitioned from released to pressed (~10 ms latency).
    ButtonPressDown,
    /// Debounced crown button transitioned from pressed to released (~10 ms latency).
    ButtonRelease,
    /// Single short press (`< 600 ms`) with no follow-up click within `350 ms`.
    ButtonClick,
    /// Two short presses within `350 ms`.
    ButtonDoubleClick,
    /// Crown button held continuously for `>= 800 ms`.
    ButtonLongPress,
    /// Glasses temples unfolded (hall sensor transitioned to `0`).
    TempleOpened,
    /// Glasses temples folded shut (hall sensor transitioned to `1`).
    TempleClosed,
}

/// Bitmask of GPIO pins across banks 0..2 that triggered an NVIC 2 pin-router interrupt.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct PinIrqFlags {
    pub bank0: u32,
    pub bank1: u32,
    pub bank2: u32,
}

impl PinIrqFlags {
    #[inline]
    pub const fn any(self) -> bool {
        (self.bank0 | self.bank1 | self.bank2) != 0
    }

    #[inline]
    pub const fn contains_pin(self, pin: u8) -> bool {
        let mask = gpio::pin_mask(pin);
        match pin / 32 {
            0 => (self.bank0 & mask) != 0,
            1 => (self.bank1 & mask) != 0,
            _ => (self.bank2 & mask) != 0,
        }
    }
}

static PIN_IRQ_SIGNAL: Signal<CriticalSectionRawMutex, ()> = Signal::new();
static PENDING_BANK0: AtomicU32 = AtomicU32::new(0);
static PENDING_BANK1: AtomicU32 = AtomicU32::new(0);
static PENDING_BANK2: AtomicU32 = AtomicU32::new(0);
static EMPTY_PIN_IRQS: AtomicU32 = AtomicU32::new(0);

/// NVIC 2 (`PIN_ROUTER`) interrupt handler registered in `orange-boot`'s vector table.
///
/// Clears latched GPIO bank interrupts, flips single-edge polarity on dual-edge inputs
/// (`CROWN_BUTTON` and `TEMPLE_HALL`) so both press/release and open/close wake immediately,
/// and wakes the Embassy `PIN_IRQ_SIGNAL`. Includes a storm-breaker if NVIC 2 fires
/// repeatedly with no active bank status bit.
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_pin_router() {
    let [s0, s1, s2] = gpio::clear_pending_irqs();
    if (s0 | s1 | s2) == 0 {
        if EMPTY_PIN_IRQS.fetch_add(1, Ordering::Relaxed) >= 8 {
            orange_pac::nvic_disable(orange_pac::irq::PIN_ROUTER);
        }
        return;
    }
    EMPTY_PIN_IRQS.store(0, Ordering::Relaxed);

    // Emulate dual-edge triggering on single-edge BesPanelPins for button & hall sensor.
    if (s0 & gpio::pin_mask(pins::CROWN_BUTTON)) != 0 {
        let high = gpio::read_pin(pins::CROWN_BUTTON);
        gpio::enable_pin_irq(pins::CROWN_BUTTON, true, !high);
    }
    if (s0 & gpio::pin_mask(pins::TEMPLE_HALL)) != 0 {
        let high = gpio::read_pin(pins::TEMPLE_HALL);
        gpio::enable_pin_irq(pins::TEMPLE_HALL, true, !high);
    }

    PENDING_BANK0.fetch_or(s0, Ordering::Release);
    PENDING_BANK1.fetch_or(s1, Ordering::Release);
    PENDING_BANK2.fetch_or(s2, Ordering::Release);
    PIN_IRQ_SIGNAL.signal(());
}

/// Asynchronously wait for any enabled GPIO interrupt (`CROWN_BUTTON`, `TEMPLE_HALL`, `CROWN_OTS_INT`).
pub async fn wait_pin_irq() -> PinIrqFlags {
    PIN_IRQ_SIGNAL.wait().await;
    take_pin_irq_flags()
}

/// Non-blockingly drain accumulated pin IRQ flags recorded by `orange_irq_pin_router`.
#[inline]
pub fn take_pin_irq_flags() -> PinIrqFlags {
    PinIrqFlags {
        bank0: PENDING_BANK0.swap(0, Ordering::AcqRel),
        bank1: PENDING_BANK1.swap(0, Ordering::AcqRel),
        bank2: PENDING_BANK2.swap(0, Ordering::AcqRel),
    }
}

/// Access the underlying Embassy wakeup signal for custom `select` combinators.
#[inline]
pub fn pin_irq_signal() -> &'static Signal<CriticalSectionRawMutex, ()> {
    &PIN_IRQ_SIGNAL
}

/// Read live hardware state of the crown push button (`true` = pressed, active-low on `P0_1`).
#[inline]
pub fn is_button_pressed() -> bool {
    !gpio::read_pin(pins::CROWN_BUTTON)
}

/// Read live hardware state of the temple fold hall sensor (`true` = folded, `P0_0 == 1`).
#[inline]
pub fn is_temple_folded() -> bool {
    gpio::read_pin(pins::TEMPLE_HALL)
}

/// Read live hardware state of the temple fold hall sensor (`true` = open, `P0_0 == 0`).
#[inline]
pub fn is_temple_open() -> bool {
    !is_temple_folded()
}

/// Configurable timing thresholds for [`ButtonInput`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ButtonConfig {
    pub button_debounce_ms: u64,
    pub hall_debounce_ms: u64,
    pub short_press_max_ms: u64,
    pub double_click_window_ms: u64,
    pub long_press_ms: u64,
}

impl Default for ButtonConfig {
    fn default() -> Self {
        Self {
            button_debounce_ms: BUTTON_DEBOUNCE_MS,
            hall_debounce_ms: HALL_DEBOUNCE_MS,
            short_press_max_ms: SHORT_PRESS_MAX_MS,
            double_click_window_ms: DOUBLE_CLICK_WINDOW_MS,
            long_press_ms: LONG_PRESS_MS,
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct Debouncer {
    stable: bool,
    pending_since_ms: Option<u64>,
    debounce_ms: u64,
}

impl Debouncer {
    const fn new(initial: bool, debounce_ms: u64) -> Self {
        Self {
            stable: initial,
            pending_since_ms: None,
            debounce_ms,
        }
    }

    /// Update debouncer with current raw sample. Returns `Some((new_stable, edge_time_ms))`
    /// when a state change is confirmed.
    fn update(&mut self, raw: bool, now_ms: u64) -> Option<(bool, u64)> {
        if raw == self.stable {
            self.pending_since_ms = None;
            return None;
        }
        match self.pending_since_ms {
            None => {
                if self.debounce_ms == 0 {
                    self.stable = raw;
                    Some((raw, now_ms))
                } else {
                    self.pending_since_ms = Some(now_ms);
                    None
                }
            }
            Some(since) => {
                if now_ms.saturating_sub(since) >= self.debounce_ms {
                    self.stable = raw;
                    self.pending_since_ms = None;
                    Some((raw, since))
                } else {
                    None
                }
            }
        }
    }

    #[inline]
    fn deadline_ms(&self) -> Option<u64> {
        self.pending_since_ms
            .map(|since| since.saturating_add(self.debounce_ms))
    }

    #[inline]
    const fn is_pending(&self) -> bool {
        self.pending_since_ms.is_some()
    }
}

/// Debounced crown push-button gesture recognizer + temple fold hall monitor.
pub struct ButtonInput {
    cfg: ButtonConfig,
    button: Debouncer,
    hall: Debouncer,
    press_start_ms: u64,
    long_press_emitted: bool,
    pending_click_release_ms: Option<u64>,
    second_click_armed: bool,
}

impl ButtonInput {
    /// Initialize `CROWN_BUTTON` and `TEMPLE_HALL` edge interrupts with default timing thresholds.
    pub fn init() -> Self {
        Self::init_with_config(ButtonConfig::default())
    }

    /// Pure constructor initializing the state machine without touching GPIO MMIO registers.
    ///
    /// Useful for host unit tests and deterministic simulation.
    pub const fn new_for_state(
        cfg: ButtonConfig,
        initial_pressed: bool,
        initial_folded: bool,
    ) -> Self {
        Self {
            cfg,
            button: Debouncer::new(initial_pressed, cfg.button_debounce_ms),
            hall: Debouncer::new(initial_folded, cfg.hall_debounce_ms),
            press_start_ms: 0,
            long_press_emitted: false,
            pending_click_release_ms: None,
            second_click_armed: false,
        }
    }

    /// Initialize `CROWN_BUTTON` and `TEMPLE_HALL` edge interrupts with custom timing thresholds.
    pub fn init_with_config(cfg: ButtonConfig) -> Self {
        gpio::init_router();
        gpio::set_input(pins::CROWN_BUTTON);
        gpio::set_input(pins::TEMPLE_HALL);

        let btn_level = gpio::read_pin(pins::CROWN_BUTTON);
        let hall_level = gpio::read_pin(pins::TEMPLE_HALL);

        // Arm each pin for the opposite of its current logic level.
        gpio::enable_pin_irq(pins::CROWN_BUTTON, true, !btn_level);
        gpio::enable_pin_irq(pins::TEMPLE_HALL, true, !hall_level);

        Self::new_for_state(cfg, !btn_level, hall_level)
    }

    /// Current debounced crown button state (`true` = pressed).
    #[inline]
    pub const fn is_pressed(&self) -> bool {
        self.button.stable
    }

    /// Current debounced temple hall state (`true` = folded/closed, `false` = open/worn).
    #[inline]
    pub const fn is_temple_folded(&self) -> bool {
        self.hall.stable
    }

    /// Poll live GPIO hardware levels at `now_ms` and push any completed events into `out`.
    pub fn poll<const N: usize>(&mut self, now_ms: u64, out: &mut Vec<InputEvent, N>) {
        self.poll_levels(is_button_pressed(), is_temple_folded(), now_ms, out);
    }

    /// Pure state-machine update using explicit `(raw_button_pressed, raw_temple_folded)` levels.
    pub fn poll_levels<const N: usize>(
        &mut self,
        raw_pressed: bool,
        raw_folded: bool,
        now_ms: u64,
        out: &mut Vec<InputEvent, N>,
    ) {
        // 1. Temple fold hall sensor debounce
        if let Some((folded, _edge_ms)) = self.hall.update(raw_folded, now_ms) {
            let ev = if folded {
                InputEvent::TempleClosed
            } else {
                InputEvent::TempleOpened
            };
            let _ = out.push(ev);
        }

        // 2. Crown button debounce & press/release transitions
        if let Some((pressed, edge_ms)) = self.button.update(raw_pressed, now_ms) {
            if pressed {
                self.press_start_ms = edge_ms;
                self.long_press_emitted = false;
                if let Some(first_rel_ms) = self.pending_click_release_ms.take() {
                    if edge_ms.saturating_sub(first_rel_ms) <= self.cfg.double_click_window_ms {
                        self.second_click_armed = true;
                    } else {
                        let _ = out.push(InputEvent::ButtonClick);
                        self.second_click_armed = false;
                    }
                }
                let _ = out.push(InputEvent::ButtonPressDown);
            } else {
                // Button released
                let held_ms = edge_ms.saturating_sub(self.press_start_ms);
                let was_long = self.long_press_emitted;
                let was_second = self.second_click_armed;
                self.long_press_emitted = false;
                self.second_click_armed = false;

                let _ = out.push(InputEvent::ButtonRelease);

                // Never emit a single/double click after a hold that met or exceeded long_press_ms.
                let exceeded_long = was_long || held_ms >= self.cfg.long_press_ms;
                if !exceeded_long && held_ms < self.cfg.short_press_max_ms {
                    if was_second {
                        let _ = out.push(InputEvent::ButtonDoubleClick);
                    } else {
                        self.pending_click_release_ms = Some(edge_ms);
                    }
                }
            }
        }

        // 3. Long-press detection while continuously held (anchor to release-edge start if
        //    a release is currently debouncing so releasing just before long_press_ms never
        //    fires a spurious long press).
        if self.button.stable && !self.long_press_emitted {
            let hold_end_ms = self.button.pending_since_ms.unwrap_or(now_ms);
            if hold_end_ms.saturating_sub(self.press_start_ms) >= self.cfg.long_press_ms {
                self.long_press_emitted = true;
                self.second_click_armed = false;
                self.pending_click_release_ms = None;
                let _ = out.push(InputEvent::ButtonLongPress);
            }
        }

        // 4. Single-click timeout expiration (only when idle & not debouncing a new press)
        if !self.button.stable
            && !self.button.is_pending()
            && let Some(first_rel_ms) = self.pending_click_release_ms
            && now_ms.saturating_sub(first_rel_ms) >= self.cfg.double_click_window_ms
        {
            self.pending_click_release_ms = None;
            let _ = out.push(InputEvent::ButtonClick);
        }
    }

    /// Earliest future timestamp (ms) at which `poll()` needs to run to resolve an active
    /// debounce, long-press, or double-click timeout. Returns `None` when completely idle.
    pub fn next_deadline_ms(&self) -> Option<u64> {
        let mut earliest: Option<u64> = None;
        let mut consider = |t: u64| {
            earliest = Some(match earliest {
                Some(cur) => cur.min(t),
                None => t,
            });
        };

        if let Some(t) = self.button.deadline_ms() {
            consider(t);
        }
        if let Some(t) = self.hall.deadline_ms() {
            consider(t);
        }
        if self.button.stable && !self.long_press_emitted && !self.button.is_pending() {
            consider(self.press_start_ms.saturating_add(self.cfg.long_press_ms));
        }
        if !self.button.stable
            && !self.button.is_pending()
            && let Some(rel_ms) = self.pending_click_release_ms
        {
            consider(rel_ms.saturating_add(self.cfg.double_click_window_ms));
        }

        earliest
    }
}

/// Tracks click/double-click suppression after a crown hold engages (e.g., when the
/// shell charge ring starts at `220 ms`, earlier than [`SHORT_PRESS_MAX_MS`] = `600 ms`).
///
/// Unlike clearing a flag on `ButtonRelease` (which arrives `DOUBLE_CLICK_WINDOW_MS`
/// *before* `ButtonClick`), this keeps suppression armed across `ButtonRelease` until the
/// suppressed click/double-click is actually drained, or until a fresh press starts after
/// the double-click window has elapsed.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HoldClickSuppressor {
    suppress: bool,
    hold_release_ms: Option<u64>,
    double_click_window_ms: u64,
}

impl Default for HoldClickSuppressor {
    fn default() -> Self {
        Self::new(DOUBLE_CLICK_WINDOW_MS)
    }
}

impl HoldClickSuppressor {
    /// Construct a new idle [`HoldClickSuppressor`] using `double_click_window_ms`.
    pub const fn new(double_click_window_ms: u64) -> Self {
        Self {
            suppress: false,
            hold_release_ms: None,
            double_click_window_ms,
        }
    }

    /// Record that the current press has crossed into hold mode (or emitted `ButtonLongPress`).
    pub fn mark_hold_engaged(&mut self) {
        self.suppress = true;
        self.hold_release_ms = None;
    }

    /// Record that the button was released at `now_ms`.
    ///
    /// Does **not** clear suppression, because `ButtonClick` is emitted after
    /// `double_click_window_ms`.
    pub fn mark_release(&mut self, now_ms: u64) {
        if self.suppress && self.hold_release_ms.is_none() {
            self.hold_release_ms = Some(now_ms);
        }
    }

    /// Notify that a new press started at `now_ms`.
    ///
    /// Clears stale suppression only if the previous suppressed hold was released more than
    /// `double_click_window_ms` ago (so a subsequent normal click is never eaten).
    pub fn on_press_down(&mut self, now_ms: u64) {
        if self.suppress
            && let Some(rel_ms) = self.hold_release_ms
            && now_ms.saturating_sub(rel_ms) > self.double_click_window_ms
        {
            self.suppress = false;
            self.hold_release_ms = None;
        }
    }

    /// Consume a `ButtonClick` if it belongs to a suppressed hold. Returns `true` if swallowed.
    pub fn take_suppressed_click(&mut self) -> bool {
        if self.suppress {
            self.suppress = false;
            self.hold_release_ms = None;
            true
        } else {
            false
        }
    }

    /// Consume a `ButtonDoubleClick` if it involves a suppressed hold. Returns `true` if swallowed.
    pub fn take_suppressed_double_click(&mut self) -> bool {
        self.take_suppressed_click()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn poll_at(btn: &mut ButtonInput, pressed: bool, folded: bool, now_ms: u64) -> Vec<InputEvent, 8> {
        let mut out = Vec::new();
        btn.poll_levels(pressed, folded, now_ms, &mut out);
        out
    }

    #[test]
    fn instant_press_down_release_and_single_click() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);

        // Press edge detected at t = 100 ms -> debounce deadline at 110 ms.
        assert!(poll_at(&mut btn, true, false, 100).is_empty());
        assert_eq!(btn.next_deadline_ms(), Some(100 + BUTTON_DEBOUNCE_MS));

        // 10 ms later: ButtonPressDown fires immediately!
        assert_eq!(
            poll_at(&mut btn, true, false, 100 + BUTTON_DEBOUNCE_MS).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        assert!(btn.is_pressed());
        assert_eq!(btn.next_deadline_ms(), Some(100 + LONG_PRESS_MS));

        // Release edge at t = 200 ms -> debounced 10 ms later at t = 210 ms.
        assert!(poll_at(&mut btn, false, false, 200).is_empty());
        assert_eq!(btn.next_deadline_ms(), Some(200 + BUTTON_DEBOUNCE_MS));
        assert_eq!(
            poll_at(&mut btn, false, false, 200 + BUTTON_DEBOUNCE_MS).as_slice(),
            &[InputEvent::ButtonRelease]
        );
        assert!(!btn.is_pressed());

        // Single click resolves once double-click window elapses from release edge (200 + 350 = 550 ms).
        assert_eq!(btn.next_deadline_ms(), Some(200 + DOUBLE_CLICK_WINDOW_MS));
        assert!(poll_at(&mut btn, false, false, 549).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 550).as_slice(),
            &[InputEvent::ButtonClick]
        );
        assert_eq!(btn.next_deadline_ms(), None);
    }

    #[test]
    fn double_click_emits_press_release_and_double_click_without_single_click() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);

        // First press (0..80 ms)
        assert!(poll_at(&mut btn, true, false, 0).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 10).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        assert!(poll_at(&mut btn, false, false, 80).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 90).as_slice(),
            &[InputEvent::ButtonRelease]
        );

        // Second press (180..250 ms, within 350 ms window)
        assert!(poll_at(&mut btn, true, false, 180).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 190).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        assert!(poll_at(&mut btn, false, false, 250).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 260).as_slice(),
            &[InputEvent::ButtonRelease, InputEvent::ButtonDoubleClick]
        );

        // No stray single click afterward
        assert!(poll_at(&mut btn, false, false, 1_000).is_empty());
        assert_eq!(btn.next_deadline_ms(), None);
    }

    #[test]
    fn long_press_never_emits_click_after_release() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);

        assert!(poll_at(&mut btn, true, false, 0).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 10).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        assert!(poll_at(&mut btn, true, false, 799).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 800).as_slice(),
            &[InputEvent::ButtonLongPress]
        );

        // Release at 1000 ms -> ButtonRelease only, no ButtonClick ever.
        assert!(poll_at(&mut btn, false, false, 1_000).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 1_010).as_slice(),
            &[InputEvent::ButtonRelease]
        );
        assert!(poll_at(&mut btn, false, false, 2_000).is_empty());
        assert_eq!(btn.next_deadline_ms(), None);
    }

    #[test]
    fn long_hold_without_intermediate_poll_and_custom_short_max_never_emits_click() {
        let cfg = ButtonConfig {
            button_debounce_ms: 0,
            short_press_max_ms: 1_000,
            long_press_ms: 500,
            ..ButtonConfig::default()
        };
        let mut btn = ButtonInput::new_for_state(cfg, false, false);

        assert_eq!(
            poll_at(&mut btn, true, false, 0).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        // Jump straight to release at 600 ms (>= long_press_ms=500, < short_press_max_ms=1000).
        assert_eq!(
            poll_at(&mut btn, false, false, 600).as_slice(),
            &[InputEvent::ButtonRelease]
        );
        assert!(poll_at(&mut btn, false, false, 1_500).is_empty());
    }

    #[test]
    fn second_click_held_into_long_press_suppresses_double_and_single_click() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);

        // First short click (0..80 ms)
        assert!(poll_at(&mut btn, true, false, 0).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 10).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        assert!(poll_at(&mut btn, false, false, 80).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 90).as_slice(),
            &[InputEvent::ButtonRelease]
        );

        // Second press within double-click window held >= 800 ms
        assert!(poll_at(&mut btn, true, false, 200).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 210).as_slice(),
            &[InputEvent::ButtonPressDown]
        );
        assert_eq!(
            poll_at(&mut btn, true, false, 1_000).as_slice(),
            &[InputEvent::ButtonLongPress]
        );
        assert!(poll_at(&mut btn, false, false, 1_100).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 1_110).as_slice(),
            &[InputEvent::ButtonRelease]
        );
        assert!(poll_at(&mut btn, false, false, 2_000).is_empty());
    }

    #[test]
    fn release_just_before_long_press_threshold_does_not_fire_spurious_long_press() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);

        assert!(poll_at(&mut btn, true, false, 0).is_empty());
        assert_eq!(
            poll_at(&mut btn, true, false, 10).as_slice(),
            &[InputEvent::ButtonPressDown]
        );

        // Release begins at 795 ms (< 800 ms)
        assert!(poll_at(&mut btn, false, false, 795).is_empty());
        // Poll at 800 ms while release is still debouncing -> must NOT emit ButtonLongPress!
        assert!(poll_at(&mut btn, false, false, 800).is_empty());
        // Release debounces at 805 ms -> ButtonRelease only (795 >= short_press_max_ms=600)
        assert_eq!(
            poll_at(&mut btn, false, false, 805).as_slice(),
            &[InputEvent::ButtonRelease]
        );
        assert!(poll_at(&mut btn, false, false, 1_500).is_empty());
    }

    #[test]
    fn bounce_glitch_under_debounce_emits_no_events() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);
        assert!(poll_at(&mut btn, true, false, 10).is_empty());
        assert!(poll_at(&mut btn, false, false, 15).is_empty());
        assert!(!btn.is_pressed());
        assert_eq!(btn.next_deadline_ms(), None);
    }

    #[test]
    fn temple_hall_open_close_debounces_cleanly() {
        let mut btn = ButtonInput::new_for_state(ButtonConfig::default(), false, false);
        assert!(poll_at(&mut btn, false, true, 0).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, true, HALL_DEBOUNCE_MS).as_slice(),
            &[InputEvent::TempleClosed]
        );
        assert!(btn.is_temple_folded());

        assert!(poll_at(&mut btn, false, false, 100).is_empty());
        assert_eq!(
            poll_at(&mut btn, false, false, 100 + HALL_DEBOUNCE_MS).as_slice(),
            &[InputEvent::TempleOpened]
        );
        assert!(!btn.is_temple_folded());
    }

    #[test]
    fn hold_suppressor_swallows_click_emitted_after_release() {
        let mut sup = HoldClickSuppressor::default();
        sup.on_press_down(0);
        // Charge ring engages at 220 ms.
        sup.mark_hold_engaged();
        // Released early at 450 ms (< SHORT_PRESS_MAX_MS=600 ms).
        sup.mark_release(450);
        // ButtonClick arrives 350 ms later at 800 ms -> MUST be swallowed!
        assert!(sup.take_suppressed_click());

        // Subsequent normal click must NOT be swallowed.
        sup.on_press_down(1_200);
        sup.mark_release(1_300);
        assert!(!sup.take_suppressed_click());
    }

    #[test]
    fn hold_suppressor_does_not_eat_next_click_after_completed_long_press() {
        let mut sup = HoldClickSuppressor::default();
        sup.on_press_down(0);
        sup.mark_hold_engaged();
        // Long press finished & released at 1050 ms; ButtonInput emitted no click.
        sup.mark_release(1_050);

        // User starts a fresh normal click at 1600 ms (> 350 ms window).
        sup.on_press_down(1_600);
        sup.mark_release(1_700);
        assert!(!sup.take_suppressed_click());
    }

    #[test]
    fn hold_suppressor_swallows_double_click_within_window_after_hold() {
        let mut sup = HoldClickSuppressor::default();
        sup.on_press_down(0);
        sup.mark_hold_engaged();
        sup.mark_release(400);

        // Second press within 350 ms double-click window.
        sup.on_press_down(550);
        sup.mark_release(650);
        assert!(sup.take_suppressed_double_click());
    }

    #[test]
    fn hold_suppressor_swallows_tap_then_hold_double_click() {
        let mut sup = HoldClickSuppressor::default();
        sup.on_press_down(0);
        sup.mark_release(100);
        // Second press inside window, then held past charge ring delay.
        sup.on_press_down(250);
        sup.mark_hold_engaged();
        sup.mark_release(500);
        assert!(sup.take_suppressed_double_click());
    }
}
