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
    ButtonConfig, ButtonInput, InputEvent, PinIrqFlags, is_button_pressed, is_temple_folded,
    is_temple_open, pin_irq_signal, take_pin_irq_flags, wait_pin_irq,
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

use embassy_futures::select::select;
use embassy_time::{Duration, Timer};
use heapless::Vec;
use orange_hal::i2c::{BesI2c, I2cBus, I2cError};
use orange_hal::ispi::{self, RtcDateTime};
use orange_hal::time;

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
        }
    }

    /// Poll optical crown rotation, crown push button gestures, and temple hall transitions
    /// at timestamp `now_ms`.
    pub fn poll_input_events(&mut self, now_ms: u64) -> Vec<InputEvent, 8> {
        let mut events = Vec::new();
        if let Some(crown) = &mut self.crown {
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
    /// Uses instant NVIC 2 (`wait_pin_irq`) edge wakeups plus a 25 ms (40 Hz) floor when
    /// the optical crown is present so scrolling stays responsive even if motion IRQ gating
    /// differs across board revisions.
    pub async fn wait_input_events(&mut self) -> Vec<InputEvent, 8> {
        loop {
            let now = time::now_ms();
            let events = self.poll_input_events(now);
            if !events.is_empty() {
                return events;
            }
            if self.crown.as_ref().is_some_and(|c| c.has_motion_irq()) {
                Timer::after(Duration::from_millis(5)).await;
                continue;
            }
            match self.next_input_deadline_ms() {
                Some(deadline_ms) => {
                    let wait_ms = deadline_ms.saturating_sub(time::now_ms()).max(1);
                    let wait_ms = if self.crown.is_some() {
                        wait_ms.min(25)
                    } else {
                        wait_ms
                    };
                    let _ = select(wait_pin_irq(), Timer::after(Duration::from_millis(wait_ms)))
                        .await;
                }
                None if self.crown.is_some() => {
                    let _ = select(wait_pin_irq(), Timer::after(Duration::from_millis(25))).await;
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
