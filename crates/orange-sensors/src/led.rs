//! `AW21104` status LED driver on `I2cBus::Bus0` (`0x30`).
//!
//! Verified against `emulator/platform/BoardI2cDevices.cs` and `best1700-ap.repl`:
//! - 7-bit address `0x30` (`orange_pac::i2c_addr::STATUS_LED_AW21104`).
//! - Byte-addressed register file with chip ID register `0x00 = 0x40`.
//! - Register `0x00` is read-only during normal operation so `0x40` stays intact in Renode.

use orange_hal::i2c::{BesI2c, I2cError};
use orange_pac::i2c_addr;

/// Expected `AW21104` chip identifier at register `0x00`.
pub const EXPECTED_CHIP_ID: u8 = 0x40;

const REG_CHIP_ID: u8 = 0x00;
const REG_GCR: u8 = 0x01; // Global Control Register: bit 0 = CHIPEN
const REG_LED_EN: u8 = 0x30; // Channel enable bitmask [3:0]
const REG_PWM_BASE: u8 = 0x34; // Channels 0..=3 PWM brightness (0..=255)
const REG_UPDATE: u8 = 0x49; // Write 0x00 to latch PWM updates

const GCR_CHIP_ENABLE: u8 = 0x01;
const ALL_CHANNELS_MASK: u8 = 0x0F;

/// Driver for the `AW21104` 4-channel (RGB / RGBW) status LED controller.
pub struct StatusLed {
    addr: u8,
    chip_id: u8,
    enabled: bool,
    channels: [u8; 4],
}

impl StatusLed {
    /// Probe the `AW21104` at `0x30`, verify ID register `0x00 == 0x40`, enable the chip,
    /// and initialize all channels to off (`0`).
    pub fn init(i2c: &BesI2c) -> Result<Self, I2cError> {
        let addr = i2c_addr::STATUS_LED_AW21104;
        let chip_id = i2c.read_reg(addr, REG_CHIP_ID)?;
        if chip_id != EXPECTED_CHIP_ID {
            return Err(I2cError::Nack);
        }

        let mut led = Self {
            addr,
            chip_id,
            enabled: false,
            channels: [0; 4],
        };
        led.set_enabled(i2c, true)?;
        led.set_rgbw(i2c, 0, 0, 0, 0)?;
        Ok(led)
    }

    /// Return verified chip ID (`0x40`).
    #[inline]
    pub const fn chip_id(&self) -> u8 {
        self.chip_id
    }

    /// Returns whether the LED controller is currently enabled.
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Return last written `(r, g, b)` channel brightnesses.
    #[inline]
    pub const fn current_rgb(&self) -> (u8, u8, u8) {
        (self.channels[0], self.channels[1], self.channels[2])
    }

    /// Enable or disable the `AW21104` output stage.
    pub fn set_enabled(&mut self, i2c: &BesI2c, enabled: bool) -> Result<(), I2cError> {
        let gcr = if enabled { GCR_CHIP_ENABLE } else { 0x00 };
        let mask = if enabled { ALL_CHANNELS_MASK } else { 0x00 };
        i2c.write_reg(self.addr, REG_GCR, gcr)?;
        i2c.write_reg(self.addr, REG_LED_EN, mask)?;
        self.enabled = enabled;
        Ok(())
    }

    /// Set brightness (`0..=255`) for a single channel (`0..=3`) and latch the update.
    pub fn set_channel(
        &mut self,
        i2c: &BesI2c,
        channel: u8,
        brightness: u8,
    ) -> Result<(), I2cError> {
        if channel >= 4 {
            return Err(I2cError::InvalidBus);
        }
        i2c.write_reg(self.addr, REG_PWM_BASE + channel, brightness)?;
        i2c.write_reg(self.addr, REG_UPDATE, 0x00)?;
        self.channels[channel as usize] = brightness;
        Ok(())
    }

    /// Set RGB status LED brightness (`0..=255` per channel).
    pub fn set_rgb(&mut self, i2c: &BesI2c, r: u8, g: u8, b: u8) -> Result<(), I2cError> {
        self.set_rgbw(i2c, r, g, b, self.channels[3])
    }

    /// Set all four channels (R, G, B, W/Aux) and latch atomically.
    pub fn set_rgbw(&mut self, i2c: &BesI2c, r: u8, g: u8, b: u8, w: u8) -> Result<(), I2cError> {
        i2c.write(self.addr, &[REG_PWM_BASE, r, g, b, w])?;
        i2c.write_reg(self.addr, REG_UPDATE, 0x00)?;
        self.channels = [r, g, b, w];
        Ok(())
    }

    /// Turn all LED channels off (`0, 0, 0, 0`).
    pub fn off(&mut self, i2c: &BesI2c) -> Result<(), I2cError> {
        self.set_rgbw(i2c, 0, 0, 0, 0)
    }
}
