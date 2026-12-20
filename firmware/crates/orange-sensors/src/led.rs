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
const GCR_CHIP_DISABLE: u8 = 0x00;
const ALL_CHANNELS_MASK: u8 = 0x0F;

trait LedBus {
    fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError>;
    fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError>;
    fn write(&self, addr: u8, bytes: &[u8]) -> Result<(), I2cError>;
}

impl LedBus for BesI2c {
    #[inline]
    fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
        BesI2c::read_reg(self, addr, reg)
    }

    #[inline]
    fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError> {
        BesI2c::write_reg(self, addr, reg, val)
    }

    #[inline]
    fn write(&self, addr: u8, bytes: &[u8]) -> Result<(), I2cError> {
        BesI2c::write(self, addr, bytes)
    }
}

/// Driver for the `AW21104` 4-channel (RGB / RGBW) status LED controller.
pub struct StatusLed {
    addr: u8,
    chip_id: u8,
    enabled: bool,
    channels: [u8; 4],
}

impl StatusLed {
    /// Probe the `AW21104` at `0x30`, verify ID register `0x00 == 0x40`, zero all channels,
    /// and power-gate the chip (`GCR.CHIPEN = 0`) into sub-uA standby until a non-zero color
    /// is requested.
    pub fn init(i2c: &BesI2c) -> Result<Self, I2cError> {
        Self::init_with(i2c)
    }

    fn init_with<B: LedBus>(i2c: &B) -> Result<Self, I2cError> {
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
        led.set_rgbw_with(i2c, 0, 0, 0, 0)?;
        Ok(led)
    }

    /// Return verified chip ID (`0x40`).
    #[inline]
    pub const fn chip_id(&self) -> u8 {
        self.chip_id
    }

    /// Returns whether the LED controller is currently enabled (`GCR.CHIPEN == 1`).
    #[inline]
    pub const fn is_enabled(&self) -> bool {
        self.enabled
    }

    /// Return last written `(r, g, b)` channel brightnesses.
    #[inline]
    pub const fn current_rgb(&self) -> (u8, u8, u8) {
        (self.channels[0], self.channels[1], self.channels[2])
    }

    /// Enable or disable the `AW21104` output stage and internal charge pump (`GCR.CHIPEN`).
    pub fn set_enabled(&mut self, i2c: &BesI2c, enabled: bool) -> Result<(), I2cError> {
        self.set_enabled_with(i2c, enabled)
    }

    fn set_enabled_with<B: LedBus>(&mut self, i2c: &B, enabled: bool) -> Result<(), I2cError> {
        if enabled {
            i2c.write_reg(self.addr, REG_GCR, GCR_CHIP_ENABLE)?;
            i2c.write_reg(self.addr, REG_LED_EN, ALL_CHANNELS_MASK)?;
        } else {
            i2c.write_reg(self.addr, REG_LED_EN, 0x00)?;
            i2c.write_reg(self.addr, REG_GCR, GCR_CHIP_DISABLE)?;
        }
        self.enabled = enabled;
        Ok(())
    }

    /// Set brightness (`0..=255`) for a single channel (`0..=3`) and latch the update.
    ///
    /// Automatically re-enables `GCR.CHIPEN = 1` before writing non-zero brightness, and clears
    /// `GCR.CHIPEN = 0` once all channels are zero to enter sub-uA quiescent standby.
    pub fn set_channel(
        &mut self,
        i2c: &BesI2c,
        channel: u8,
        brightness: u8,
    ) -> Result<(), I2cError> {
        self.set_channel_with(i2c, channel, brightness)
    }

    fn set_channel_with<B: LedBus>(
        &mut self,
        i2c: &B,
        channel: u8,
        brightness: u8,
    ) -> Result<(), I2cError> {
        if channel >= 4 {
            return Err(I2cError::InvalidBus);
        }
        if brightness != 0 && !self.enabled {
            self.set_enabled_with(i2c, true)?;
        }
        i2c.write_reg(self.addr, REG_PWM_BASE + channel, brightness)?;
        i2c.write_reg(self.addr, REG_UPDATE, 0x00)?;
        self.channels[channel as usize] = brightness;
        if self.channels == [0, 0, 0, 0] {
            self.set_enabled_with(i2c, false)?;
        }
        Ok(())
    }

    /// Set RGB status LED brightness (`0..=255` per channel).
    ///
    /// Re-enables `GCR.CHIPEN = 1` when any channel is non-zero, and shuts down
    /// `GCR.CHIPEN = 0` when all active channels are zero.
    pub fn set_rgb(&mut self, i2c: &BesI2c, r: u8, g: u8, b: u8) -> Result<(), I2cError> {
        self.set_rgb_with(i2c, r, g, b)
    }

    fn set_rgb_with<B: LedBus>(&mut self, i2c: &B, r: u8, g: u8, b: u8) -> Result<(), I2cError> {
        self.set_rgbw_with(i2c, r, g, b, self.channels[3])
    }

    /// Set all four channels (R, G, B, W/Aux) and latch atomically.
    ///
    /// Re-enables `GCR.CHIPEN = 1` before writing PWM levels when any channel is non-zero,
    /// and clears `GCR.CHIPEN = 0` after latching zero when all channels are `0` so the
    /// AW21104 charge pump shuts down to sub-uA quiescent current.
    pub fn set_rgbw(&mut self, i2c: &BesI2c, r: u8, g: u8, b: u8, w: u8) -> Result<(), I2cError> {
        self.set_rgbw_with(i2c, r, g, b, w)
    }

    fn set_rgbw_with<B: LedBus>(
        &mut self,
        i2c: &B,
        r: u8,
        g: u8,
        b: u8,
        w: u8,
    ) -> Result<(), I2cError> {
        let any_on = (r | g | b | w) != 0;
        if any_on && !self.enabled {
            self.set_enabled_with(i2c, true)?;
        }
        i2c.write(self.addr, &[REG_PWM_BASE, r, g, b, w])?;
        i2c.write_reg(self.addr, REG_UPDATE, 0x00)?;
        self.channels = [r, g, b, w];
        if !any_on {
            self.set_enabled_with(i2c, false)?;
        }
        Ok(())
    }

    /// Turn all LED channels off (`0, 0, 0, 0`) and clear `GCR.CHIPEN = 0` for sub-uA standby.
    pub fn off(&mut self, i2c: &BesI2c) -> Result<(), I2cError> {
        self.off_with(i2c)
    }

    fn off_with<B: LedBus>(&mut self, i2c: &B) -> Result<(), I2cError> {
        self.set_rgbw_with(i2c, 0, 0, 0, 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use heapless::Vec;

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum LedWrite {
        Reg(u8, u8),
        Pwm([u8; 4]),
    }

    struct MockLedBus {
        chip_id: u8,
        gcr: RefCell<u8>,
        led_en: RefCell<u8>,
        writes: RefCell<Vec<LedWrite, 32>>,
    }

    impl MockLedBus {
        fn new(chip_id: u8) -> Self {
            Self {
                chip_id,
                gcr: RefCell::new(0x01), // Simulate warm-reboot where stock left CHIPEN = 1
                led_en: RefCell::new(0x0F),
                writes: RefCell::new(Vec::new()),
            }
        }

        fn clear_log(&self) {
            self.writes.borrow_mut().clear();
        }
    }

    impl LedBus for MockLedBus {
        fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
            assert_eq!(addr, i2c_addr::STATUS_LED_AW21104);
            match reg {
                REG_CHIP_ID => Ok(self.chip_id),
                REG_GCR => Ok(*self.gcr.borrow()),
                REG_LED_EN => Ok(*self.led_en.borrow()),
                _ => Err(I2cError::Nack),
            }
        }

        fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError> {
            assert_eq!(addr, i2c_addr::STATUS_LED_AW21104);
            if reg == REG_GCR {
                *self.gcr.borrow_mut() = val;
            } else if reg == REG_LED_EN {
                *self.led_en.borrow_mut() = val;
            }
            self.writes
                .borrow_mut()
                .push(LedWrite::Reg(reg, val))
                .expect("write log capacity");
            Ok(())
        }

        fn write(&self, addr: u8, bytes: &[u8]) -> Result<(), I2cError> {
            assert_eq!(addr, i2c_addr::STATUS_LED_AW21104);
            assert_eq!(bytes.len(), 5);
            assert_eq!(bytes[0], REG_PWM_BASE);
            self.writes
                .borrow_mut()
                .push(LedWrite::Pwm([bytes[1], bytes[2], bytes[3], bytes[4]]))
                .expect("write log capacity");
            Ok(())
        }
    }

    #[test]
    fn aw21104_power_gates_gcr_chipen_across_init_rgb_and_off() {
        let bus = MockLedBus::new(EXPECTED_CHIP_ID);
        let mut led = StatusLed::init_with(&bus).expect("AW21104 init should succeed");

        // Init zeroes PWM and explicitly clears GCR.CHIPEN = 0 even if stock left it on.
        assert_eq!(led.chip_id(), EXPECTED_CHIP_ID);
        assert!(!led.is_enabled());
        assert_eq!(led.current_rgb(), (0, 0, 0));
        assert_eq!(*bus.gcr.borrow(), GCR_CHIP_DISABLE);
        assert_eq!(*bus.led_en.borrow(), 0x00);
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Pwm([0, 0, 0, 0]),
                LedWrite::Reg(REG_UPDATE, 0x00),
                LedWrite::Reg(REG_LED_EN, 0x00),
                LedWrite::Reg(REG_GCR, GCR_CHIP_DISABLE),
            ]
        );

        // Non-zero RGB must re-enable GCR.CHIPEN = 1 BEFORE writing PWM levels.
        bus.clear_log();
        led.set_rgb_with(&bus, 48, 16, 0).unwrap();
        assert!(led.is_enabled());
        assert_eq!(led.current_rgb(), (48, 16, 0));
        assert_eq!(*bus.gcr.borrow(), GCR_CHIP_ENABLE);
        assert_eq!(*bus.led_en.borrow(), ALL_CHANNELS_MASK);
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Reg(REG_GCR, GCR_CHIP_ENABLE),
                LedWrite::Reg(REG_LED_EN, ALL_CHANNELS_MASK),
                LedWrite::Pwm([48, 16, 0, 0]),
                LedWrite::Reg(REG_UPDATE, 0x00),
            ]
        );

        // Updating to another non-zero color skips redundant GCR writes.
        bus.clear_log();
        led.set_rgb_with(&bus, 0, 64, 32).unwrap();
        assert!(led.is_enabled());
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Pwm([0, 64, 32, 0]),
                LedWrite::Reg(REG_UPDATE, 0x00)
            ]
        );

        // set_rgb(0, 0, 0) latches zero PWM and shuts down GCR.CHIPEN = 0.
        bus.clear_log();
        led.set_rgb_with(&bus, 0, 0, 0).unwrap();
        assert!(!led.is_enabled());
        assert_eq!(*bus.gcr.borrow(), GCR_CHIP_DISABLE);
        assert_eq!(*bus.led_en.borrow(), 0x00);
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Pwm([0, 0, 0, 0]),
                LedWrite::Reg(REG_UPDATE, 0x00),
                LedWrite::Reg(REG_LED_EN, 0x00),
                LedWrite::Reg(REG_GCR, GCR_CHIP_DISABLE),
            ]
        );

        // Single-channel enable/disable and off() follow the same quiescent power gating.
        bus.clear_log();
        led.set_channel_with(&bus, 3, 200).unwrap();
        assert!(led.is_enabled());
        assert_eq!(*bus.gcr.borrow(), GCR_CHIP_ENABLE);
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Reg(REG_GCR, GCR_CHIP_ENABLE),
                LedWrite::Reg(REG_LED_EN, ALL_CHANNELS_MASK),
                LedWrite::Reg(REG_PWM_BASE + 3, 200),
                LedWrite::Reg(REG_UPDATE, 0x00),
            ]
        );

        // off() clears all 4 channels (including W/Aux) and gates GCR.CHIPEN = 0.
        bus.clear_log();
        led.off_with(&bus).unwrap();
        assert!(!led.is_enabled());
        assert_eq!(*bus.gcr.borrow(), GCR_CHIP_DISABLE);
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Pwm([0, 0, 0, 0]),
                LedWrite::Reg(REG_UPDATE, 0x00),
                LedWrite::Reg(REG_LED_EN, 0x00),
                LedWrite::Reg(REG_GCR, GCR_CHIP_DISABLE),
            ]
        );

        // set_channel(0, 128) -> set_channel(0, 0) also re-enables then shuts down cleanly.
        bus.clear_log();
        led.set_channel_with(&bus, 0, 128).unwrap();
        assert!(led.is_enabled());
        bus.clear_log();
        led.set_channel_with(&bus, 0, 0).unwrap();
        assert!(!led.is_enabled());
        assert_eq!(*bus.gcr.borrow(), GCR_CHIP_DISABLE);
        assert_eq!(
            bus.writes.borrow().as_slice(),
            &[
                LedWrite::Reg(REG_PWM_BASE, 0),
                LedWrite::Reg(REG_UPDATE, 0x00),
                LedWrite::Reg(REG_LED_EN, 0x00),
                LedWrite::Reg(REG_GCR, GCR_CHIP_DISABLE),
            ]
        );
    }
}
