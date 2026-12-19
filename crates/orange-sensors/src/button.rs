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
/// Short enough to capture 65 ms rapid double-click pulses cleanly.
pub const BUTTON_DEBOUNCE_MS: u64 = 15;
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

        Self {
            cfg,
            button: Debouncer::new(!btn_level, cfg.button_debounce_ms),
            hall: Debouncer::new(hall_level, cfg.hall_debounce_ms),
            press_start_ms: 0,
            long_press_emitted: false,
            pending_click_release_ms: None,
            second_click_armed: false,
        }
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
            } else {
                // Button released
                let held_ms = edge_ms.saturating_sub(self.press_start_ms);
                let was_long = self.long_press_emitted;
                let was_second = self.second_click_armed;
                self.long_press_emitted = false;
                self.second_click_armed = false;

                if !was_long && held_ms < self.cfg.short_press_max_ms {
                    if was_second {
                        let _ = out.push(InputEvent::ButtonDoubleClick);
                    } else {
                        self.pending_click_release_ms = Some(edge_ms);
                    }
                }
            }
        }

        // 3. Long-press detection while continuously held
        if self.button.stable
            && !self.long_press_emitted
            && now_ms.saturating_sub(self.press_start_ms) >= self.cfg.long_press_ms
        {
            self.long_press_emitted = true;
            self.second_click_armed = false;
            self.pending_click_release_ms = None;
            let _ = out.push(InputEvent::ButtonLongPress);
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
        if self.button.stable && !self.long_press_emitted {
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
