//! `W1160` ambient light sensor driver (`0x38` on `I2cBus::Bus1` / `I2cBus::Bus2`)
//! and perceptual auto-brightness curve for the waveguide MicroLED panels.

use orange_hal::i2c::{BesI2c, I2cBus};
use orange_pac::i2c_addr;

/// Fallback ambient illuminance (lux) used when the W1160 is unpopulated (e.g., in Renode).
/// Represents typical indoor room lighting (~250 lux).
pub const DEFAULT_FALLBACK_LUX: u16 = 250;

const REG_STATE: u8 = 0x00;
const REG_GAIN_IT: u8 = 0x01;
const REG_DATA_LO: u8 = 0x04;

const STATE_ALS_ENABLE: u8 = 0x01;
const DEFAULT_GAIN_IT: u8 = 0x22;

/// Driver for the `W1160` ambient light sensor with graceful fallback when absent.
#[derive(Debug, Clone, Copy)]
pub struct AmbientLightSensor {
    bus: Option<I2cBus>,
    addr: u8,
    fallback_lux: u16,
    last_lux: u16,
}

impl AmbientLightSensor {
    /// Probe `W1160` (`0x38`) on `I2cBus::Bus1` first, then optionally `I2cBus::Bus2`.
    /// Always succeeds, falling back to `DEFAULT_FALLBACK_LUX` if absent in Renode.
    pub fn probe(i2c1: &BesI2c, i2c2: Option<&BesI2c>) -> Self {
        let addr = i2c_addr::LIGHT_SENSOR_W1160;
        let detected_bus = if Self::try_init_on(i2c1, addr) {
            Some(I2cBus::Bus1)
        } else if let Some(bus2) = i2c2 {
            if Self::try_init_on(bus2, addr) {
                Some(I2cBus::Bus2)
            } else {
                None
            }
        } else {
            None
        };

        Self {
            bus: detected_bus,
            addr,
            fallback_lux: DEFAULT_FALLBACK_LUX,
            last_lux: DEFAULT_FALLBACK_LUX,
        }
    }

    fn try_init_on(i2c: &BesI2c, addr: u8) -> bool {
        if !i2c.probe(addr) {
            return false;
        }
        let _ = i2c.write_reg(addr, REG_GAIN_IT, DEFAULT_GAIN_IT);
        i2c.write_reg(addr, REG_STATE, STATE_ALS_ENABLE).is_ok()
    }

    /// Returns `true` if a physical `W1160` sensor ACKed on `Bus1` or `Bus2`.
    #[inline]
    pub const fn is_present(&self) -> bool {
        self.bus.is_some()
    }

    /// Return the I2C bus where the sensor was detected, if present.
    #[inline]
    pub const fn bus(&self) -> Option<I2cBus> {
        self.bus
    }

    /// Override the fallback lux reported when no hardware sensor is populated.
    #[inline]
    pub fn set_fallback_lux(&mut self, lux: u16) {
        self.fallback_lux = lux;
        if self.bus.is_none() {
            self.last_lux = lux;
        }
    }

    /// Last measured (or fallback) illuminance in lux.
    #[inline]
    pub const fn last_lux(&self) -> u16 {
        self.last_lux
    }

    /// Read estimated illuminance in lux, gracefully returning `fallback_lux` if unpopulated.
    pub fn read_lux(&mut self, i2c1: &BesI2c, i2c2: Option<&BesI2c>) -> u16 {
        let i2c = match self.bus {
            Some(I2cBus::Bus1) => i2c1,
            Some(I2cBus::Bus2) => match i2c2 {
                Some(b) => b,
                None => return self.fallback_lux,
            },
            _ => {
                self.last_lux = self.fallback_lux;
                return self.fallback_lux;
            }
        };

        match i2c.read_reg_u16_le(self.addr, REG_DATA_LO) {
            Ok(raw) => {
                // Nominal W1160 conversion (~0.5 lux/count at default gain/integration).
                let lux = (raw / 2).max(if raw > 0 { 1 } else { 0 });
                self.last_lux = lux;
                lux
            }
            Err(_) => {
                self.last_lux = self.fallback_lux;
                self.fallback_lux
            }
        }
    }
}

/// Piecewise-linear perceptual auto-brightness curve mapping ambient `lux` to panel PWM (`24..=255`).
///
/// - `0..=10 lux` (dark / night): `24..=40`
/// - `11..=100 lux` (dim room): `40..=90`
/// - `101..=500 lux` (indoor office, 250 lux ≈ 112): `90..=150`
/// - `501..=2000 lux` (bright indoor / overcast): `150..=195`
/// - `2001..=10000 lux` (outdoor shade): `195..=235`
/// - `10001..=30000 lux` (direct sun): `235..=255`
pub const fn recommended_panel_brightness(lux: u16) -> u8 {
    let x = lux as u32;
    let y = if x <= 10 {
        24 + (x * 16) / 10
    } else if x <= 100 {
        40 + ((x - 10) * 50) / 90
    } else if x <= 500 {
        90 + ((x - 100) * 60) / 400
    } else if x <= 2_000 {
        150 + ((x - 500) * 45) / 1_500
    } else if x <= 10_000 {
        195 + ((x - 2_000) * 40) / 8_000
    } else if x <= 30_000 {
        235 + ((x - 10_000) * 20) / 20_000
    } else {
        255
    };
    y as u8
}
