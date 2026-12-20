#![no_std]
//! Optical crown (MixoOts), buttons, temple fold hall sensor, dual MAX17335 fuel gauges,
//! AW21104 status LED, W1160 ambient light sensor, SC8315 charger, and PMU RTC.

pub mod ambient;
pub mod button;
pub mod crown;
pub mod led;
pub mod power;

pub use ambient::{AmbientLightSensor, DEFAULT_FALLBACK_LUX, recommended_panel_brightness};
pub use button::{
    ButtonConfig, ButtonInput, DOUBLE_CLICK_WINDOW_MS, HoldClickSuppressor, InputEvent,
    PinIrqFlags, is_button_pressed, is_temple_folded, is_temple_open, pin_irq_signal,
    take_pin_irq_flags, wait_pin_irq,
};
pub use crown::{
    CROWN_RESET_PIN, CrownDriver, CrownResetStatus, CrownStep, DEFAULT_DETENT_THRESHOLD,
    DEFAULT_X_RESOLUTION, KNOWN_SENSOR_IDS, decode_delta_12bit, is_known_sensor_id,
    read_factory_resolution,
};
pub use led::StatusLed;
pub use power::{
    BatteryReading, ChargeState, ChargerDriver, ChargerStatus, DEFAULT_HOLD_RESET_SECONDS,
    DualBatteryStatus, MAX_HOLD_RESET_SECONDS, PmuError, PmuType, detect_pmu_type,
    input_hold_reset, pmu_read_reg, pmu_write_reg, read_dual_batteries, read_fuel_gauge,
    read_pmu_ids, set_vsensor_power,
};

use embassy_futures::select::{Either, select};
use embassy_time::{Duration, Timer};
use heapless::Vec;
use orange_hal::i2c::{BesI2c, I2cBus, I2cError};
use orange_hal::ispi::{self, RtcDateTime};
use orange_hal::time;

/// Active-mode optical crown I2C poll floor (`25 ms` = `40 Hz`).
pub const ACTIVE_CROWN_POLL_MS: u64 = 25;
/// Low-power optical crown I2C poll floor when display is off or temples folded (`150 ms` ≈ `6.7 Hz`).
pub const LOW_POWER_CROWN_POLL_MS: u64 = 150;

/// Complete hardware telemetry snapshot gathered by [`SensorHub::read_telemetry`].
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct SensorTelemetry {
    pub batteries: DualBatteryStatus,
    pub charger: Option<ChargerStatus>,
    pub led_id: Option<u8>,
    pub crown_ids: Option<(u8, u8, u8)>,
    pub temple_folded: bool,
    pub ambient_lux: u16,
    pub ambient_present: bool,
    pub recommended_brightness: u8,
    pub rtc: RtcDateTime,
    pub uptime_ms: u64,
}

/// Unified sensor & input hub for `orange-firmware` Embassy tasks.
pub struct SensorHub {
    i2c0: BesI2c,
    i2c1: BesI2c,
    i2c2: BesI2c,
    crown: Option<CrownDriver>,
    button: ButtonInput,
    led: Option<StatusLed>,
    charger: Option<ChargerDriver>,
    ambient: AmbientLightSensor,
    low_power: bool,
    crown_poll_interval_ms: u64,
    last_crown_poll_ms: Option<u64>,
}

impl SensorHub {
    /// Initialize I2C buses 0..2 and probe all board sensors & GPIO input interrupts.
    ///
    /// Gracefully tolerates sensors unpopulated in Renode (`SC8315`, `W1160`), while
    /// enabling instant NVIC 2 edge wakeups for the crown OTS, crown button, and temple hall.
    pub fn init_all() -> Self {
        // Arm the 10-second PMU hardware key-hold reset safety net (PMU types 6/7).
        let _ = power::input_hold_reset(power::DEFAULT_HOLD_RESET_SECONDS);

        // Ensure I2C0 IOMUX pull-ups & CMU clocks are active before configuring BesI2c.
        crown::enable_i2c0_bus_hardware();

        let i2c0 = BesI2c::new(I2cBus::Bus0);
        let i2c1 = BesI2c::new(I2cBus::Bus1);
        let i2c2 = BesI2c::new(I2cBus::Bus2);

        let button = ButtonInput::init();
        let crown = CrownDriver::init_auto(&i2c0, &i2c1).ok();
        let led = StatusLed::init(&i2c0).ok();
        let charger = ChargerDriver::probe(&i2c2, Some(&i2c1));
        let ambient = AmbientLightSensor::probe(&i2c1, Some(&i2c2));

        Self {
            i2c0,
            i2c1,
            i2c2,
            crown,
            button,
            led,
            charger,
            ambient,
            low_power: false,
            crown_poll_interval_ms: ACTIVE_CROWN_POLL_MS,
            last_crown_poll_ms: None,
        }
    }

    /// Enable or disable low-power crown polling mode (e.g. when display is off or temples folded).
    ///
    /// Switches the optical crown I2C poll floor between [`LOW_POWER_CROWN_POLL_MS`] (`150 ms`)
    /// and [`ACTIVE_CROWN_POLL_MS`] (`25 ms`) while keeping NVIC 2 button/hall wakeups immediate.
    #[inline]
    pub fn set_low_power(&mut self, low_power: bool) {
        self.low_power = low_power;
        self.crown_poll_interval_ms = if low_power {
            LOW_POWER_CROWN_POLL_MS
        } else {
            ACTIVE_CROWN_POLL_MS
        };
    }

    /// Returns `true` when low-power crown polling mode is currently active.
    #[inline]
    pub const fn is_low_power(&self) -> bool {
        self.low_power
    }

    /// Set a custom optical crown I2C poll interval in milliseconds (clamped to `>= 5 ms`).
    ///
    /// Intervals above [`ACTIVE_CROWN_POLL_MS`] automatically enable low-power crown throttling.
    #[inline]
    pub fn set_poll_interval_ms(&mut self, interval_ms: u64) {
        self.crown_poll_interval_ms = interval_ms.max(5);
        self.low_power = self.crown_poll_interval_ms > ACTIVE_CROWN_POLL_MS;
    }

    /// Current optical crown I2C poll floor in milliseconds.
    #[inline]
    pub const fn poll_interval_ms(&self) -> u64 {
        self.crown_poll_interval_ms
    }

    /// Poll optical crown rotation, crown push button gestures, and temple hall transitions
    /// at timestamp `now_ms`.
    pub fn poll_input_events(&mut self, now_ms: u64) -> Vec<InputEvent, 8> {
        self.poll_input_events_inner(now_ms, true)
    }

    fn poll_input_events_inner(&mut self, now_ms: u64, poll_crown: bool) -> Vec<InputEvent, 8> {
        let mut events = Vec::new();
        if poll_crown && let Some(crown) = &mut self.crown {
            self.last_crown_poll_ms = Some(now_ms);
            let bus = match crown.bus() {
                I2cBus::Bus1 => &self.i2c1,
                _ => &self.i2c0,
            };
            if let Ok(Some(step)) = crown.poll_step(bus, now_ms) {
                let _ = events.push(InputEvent::CrownRotate(step.signed_steps()));
            }
        }
        self.button.poll(now_ms, &mut events);
        events
    }

    /// Earliest future timestamp (ms) when `poll_input_events` should run for pending
    /// button/hall debounce or click/long-press timers. `None` when completely idle.
    #[inline]
    pub fn next_input_deadline_ms(&self) -> Option<u64> {
        self.button.next_deadline_ms()
    }

    /// Asynchronously wait until one or more [`InputEvent`]s are ready.
    ///
    /// Uses instant NVIC 2 (`wait_pin_irq`) edge wakeups so [`InputEvent::ButtonPressDown`],
    /// [`InputEvent::ButtonRelease`], and temple hall transitions wake immediately (~10 ms
    /// debounce), while respecting the configured crown poll interval ([`Self::set_low_power`] /
    /// [`Self::set_poll_interval_ms`], defaulting to `25 ms` = `40 Hz`).
    pub async fn wait_input_events(&mut self) -> Vec<InputEvent, 8> {
        self.wait_input_events_with_interval(self.crown_poll_interval_ms, self.low_power)
            .await
    }

    /// Asynchronously wait until one or more [`InputEvent`]s are ready using an explicit
    /// `low_power` mode for this wait (`150 ms` crown I2C poll floor when `low_power == true`,
    /// `25 ms` when `false`, while button press/release IRQs still wake immediately).
    pub async fn wait_input_events_with_mode(&mut self, low_power: bool) -> Vec<InputEvent, 8> {
        let interval = if low_power {
            LOW_POWER_CROWN_POLL_MS
        } else {
            ACTIVE_CROWN_POLL_MS
        };
        self.wait_input_events_with_interval(interval, low_power)
            .await
    }

    /// Asynchronously wait up to `timeout_ms` for one or more [`InputEvent`]s using an explicit
    /// `low_power` mode. Returns an empty `Vec` if `timeout_ms` elapses with no input events.
    pub async fn wait_input_events_timeout(
        &mut self,
        timeout_ms: u64,
        low_power: bool,
    ) -> Vec<InputEvent, 8> {
        match select(
            self.wait_input_events_with_mode(low_power),
            Timer::after(Duration::from_millis(timeout_ms)),
        )
        .await
        {
            Either::First(events) => events,
            Either::Second(()) => Vec::new(),
        }
    }

    async fn wait_input_events_with_interval(
        &mut self,
        crown_poll_ms: u64,
        low_power: bool,
    ) -> Vec<InputEvent, 8> {
        let crown_interval = crown_poll_ms.max(5);
        loop {
            let now = time::now_ms();
            let has_motion_irq = self.crown.as_ref().is_some_and(|c| c.has_motion_irq());
            let poll_crown = should_poll_crown(
                self.last_crown_poll_ms,
                now,
                crown_interval,
                low_power,
                has_motion_irq,
            );
            let events = self.poll_input_events_inner(now, poll_crown);
            if !events.is_empty() {
                return events;
            }
            if !low_power && self.crown.as_ref().is_some_and(|c| c.has_motion_irq()) {
                let _ = select(wait_pin_irq(), Timer::after(Duration::from_millis(5))).await;
                continue;
            }
            let now_after = time::now_ms();
            match compute_input_wait_ms(
                self.next_input_deadline_ms(),
                self.last_crown_poll_ms,
                now_after,
                self.crown.is_some(),
                crown_interval,
                low_power,
            ) {
                Some(wait_ms) => {
                    let _ = select(wait_pin_irq(), Timer::after(Duration::from_millis(wait_ms)))
                        .await;
                }
                None => {
                    let _ = wait_pin_irq().await;
                }
            }
        }
    }

    /// Collect a complete [`SensorTelemetry`] snapshot (dual batteries, optional charger,
    /// status LED ID, crown ID, temple fold state, ambient lux, auto-brightness, and PMU RTC).
    pub fn read_telemetry(&mut self) -> SensorTelemetry {
        let batteries = read_dual_batteries(&self.i2c0);
        let charger = self.charger.and_then(|drv| {
            let bus = match drv.bus() {
                I2cBus::Bus1 => &self.i2c1,
                _ => &self.i2c2,
            };
            drv.read_status(bus).ok()
        });
        let ambient_lux = self.ambient.read_lux(&self.i2c1, Some(&self.i2c2));
        let recommended_brightness = recommended_panel_brightness(ambient_lux);
        let rtc = ispi::read_rtc();
        let uptime_ms = time::now_ms();

        SensorTelemetry {
            batteries,
            charger,
            led_id: self.led.as_ref().map(|l| l.chip_id()),
            crown_ids: self.crown.as_ref().map(|c| c.ids()),
            temple_folded: self.button.is_temple_folded(),
            ambient_lux,
            ambient_present: self.ambient.is_present(),
            recommended_brightness,
            rtc,
            uptime_ms,
        }
    }

    /// Convenience helper to set the `AW21104` status LED RGB brightness (`0..=255`).
    pub fn set_status_led_rgb(&mut self, r: u8, g: u8, b: u8) -> Result<(), I2cError> {
        match &mut self.led {
            Some(led) => led.set_rgb(&self.i2c0, r, g, b),
            None => Err(I2cError::Nack),
        }
    }

    /// Convenience helper to turn the `AW21104` status LED off.
    pub fn status_led_off(&mut self) -> Result<(), I2cError> {
        match &mut self.led {
            Some(led) => led.off(&self.i2c0),
            None => Err(I2cError::Nack),
        }
    }

    /// Borrow I2C Bus 0 controller.
    #[inline]
    pub fn i2c0(&self) -> &BesI2c {
        &self.i2c0
    }

    /// Borrow the optical crown driver if initialized.
    #[inline]
    pub fn crown(&self) -> Option<&CrownDriver> {
        self.crown.as_ref()
    }

    /// Mutably borrow the optical crown driver (e.g., to adjust detent threshold).
    #[inline]
    pub fn crown_mut(&mut self) -> Option<&mut CrownDriver> {
        self.crown.as_mut()
    }

    /// Borrow the debounced button & temple hall controller.
    #[inline]
    pub fn button(&self) -> &ButtonInput {
        &self.button
    }

    /// Mutably borrow the debounced button & temple hall controller.
    #[inline]
    pub fn button_mut(&mut self) -> &mut ButtonInput {
        &mut self.button
    }

    /// Borrow the `AW21104` status LED driver if present.
    #[inline]
    pub fn led(&self) -> Option<&StatusLed> {
        self.led.as_ref()
    }

    /// Mutably borrow the `AW21104` status LED driver if present.
    #[inline]
    pub fn led_mut(&mut self) -> Option<&mut StatusLed> {
        self.led.as_mut()
    }

    /// Borrow the `SC8315` charger driver if detected.
    #[inline]
    pub fn charger(&self) -> Option<&ChargerDriver> {
        self.charger.as_ref()
    }

    /// Borrow the `W1160` ambient light sensor driver.
    #[inline]
    pub fn ambient(&self) -> &AmbientLightSensor {
        &self.ambient
    }

    /// Mutably borrow the `W1160` ambient light sensor driver.
    #[inline]
    pub fn ambient_mut(&mut self) -> &mut AmbientLightSensor {
        &mut self.ambient
    }
}

/// Decide whether to perform an I2C optical crown poll at `now_ms`.
///
/// - Active mode (`!low_power`): always polls immediately for lowest scroll latency.
/// - Low-power mode (`low_power`): polls on the first pass, on active crown motion IRQ,
///   or once `crown_interval_ms` (e.g. `150 ms`) has elapsed since the previous crown poll.
#[inline]
fn should_poll_crown(
    last_crown_poll_ms: Option<u64>,
    now_ms: u64,
    crown_interval_ms: u64,
    low_power: bool,
    has_motion_irq: bool,
) -> bool {
    if !low_power || has_motion_irq {
        return true;
    }
    match last_crown_poll_ms {
        None => true,
        Some(last) => now_ms.saturating_sub(last) >= crown_interval_ms,
    }
}

/// Compute the next async sleep duration (ms) for [`SensorHub::wait_input_events`],
/// or `None` to sleep indefinitely until the next GPIO pin IRQ.
#[inline]
fn compute_input_wait_ms(
    button_deadline_ms: Option<u64>,
    last_crown_poll_ms: Option<u64>,
    now_ms: u64,
    has_crown: bool,
    crown_interval_ms: u64,
    low_power: bool,
) -> Option<u64> {
    let crown_interval = crown_interval_ms.max(5);
    let crown_wait = if has_crown {
        if low_power {
            match last_crown_poll_ms {
                Some(last) => last
                    .saturating_add(crown_interval)
                    .saturating_sub(now_ms)
                    .max(1),
                None => 1,
            }
        } else {
            crown_interval
        }
    } else {
        u64::MAX
    };

    match button_deadline_ms {
        Some(deadline) => {
            let btn_wait = deadline.saturating_sub(now_ms).max(1);
            Some(if has_crown {
                btn_wait.min(crown_wait)
            } else {
                btn_wait
            })
        }
        None if has_crown => Some(crown_wait),
        None => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn active_mode_polls_crown_at_40hz_and_respects_button_debounce() {
        assert!(should_poll_crown(
            Some(100),
            105,
            ACTIVE_CROWN_POLL_MS,
            false,
            false
        ));
        assert_eq!(
            compute_input_wait_ms(None, Some(100), 100, true, ACTIVE_CROWN_POLL_MS, false),
            Some(ACTIVE_CROWN_POLL_MS)
        );
        // Button debounce deadline 10 ms away must pre-empt the 25 ms crown floor
        assert_eq!(
            compute_input_wait_ms(
                Some(110),
                Some(100),
                100,
                true,
                ACTIVE_CROWN_POLL_MS,
                false
            ),
            Some(10)
        );
    }

    #[test]
    fn low_power_mode_throttles_crown_to_150ms_while_keeping_button_wake_instant() {
        // First poll always runs
        assert!(should_poll_crown(
            None,
            0,
            LOW_POWER_CROWN_POLL_MS,
            true,
            false
        ));
        // Before 150 ms elapses, skip redundant I2C crown polls (unless motion IRQ is asserted)
        assert!(!should_poll_crown(
            Some(100),
            140,
            LOW_POWER_CROWN_POLL_MS,
            true,
            false
        ));
        assert!(should_poll_crown(
            Some(100),
            140,
            LOW_POWER_CROWN_POLL_MS,
            true,
            true
        ));
        // At 150 ms elapsed, resume crown I2C poll
        assert!(should_poll_crown(
            Some(100),
            250,
            LOW_POWER_CROWN_POLL_MS,
            true,
            false
        ));

        // Idle low-power wait is 150 ms (6.7 Hz instead of 40 Hz)
        assert_eq!(
            compute_input_wait_ms(None, Some(100), 100, true, LOW_POWER_CROWN_POLL_MS, true),
            Some(LOW_POWER_CROWN_POLL_MS)
        );
        // When button IRQ fires at t=140 ms (debounce deadline 150 ms), wait drops to 10 ms!
        assert_eq!(
            compute_input_wait_ms(
                Some(150),
                Some(100),
                140,
                true,
                LOW_POWER_CROWN_POLL_MS,
                true
            ),
            Some(10)
        );
        // Without crown present and no button timers, sleep indefinitely on pin IRQ
        assert_eq!(
            compute_input_wait_ms(None, None, 100, false, LOW_POWER_CROWN_POLL_MS, true),
            None
        );
    }
}

#[cfg(all(test, not(target_arch = "arm")))]
mod host_test_shims {
    use core::task::Waker;

    // `orange-hal` exports Cortex-M SysTick IRQ handlers that reference `critical-section`
    // and `embassy-executor-timer-queue`. Provide no-op host test shims so
    // `cargo test -p orange-sensors --target x86_64-pc-windows-msvc` links without a Cortex-M runtime.
    #[unsafe(no_mangle)]
    pub extern "C" fn _critical_section_1_0_acquire() {}

    #[unsafe(no_mangle)]
    pub extern "C" fn _critical_section_1_0_release() {}

    #[unsafe(no_mangle)]
    pub fn __embassy_time_queue_item_from_waker(_waker: &Waker) -> *mut () {
        core::ptr::null_mut()
    }
}
