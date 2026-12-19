//! MixoOts (Callisto 2X) optical rotary crown sensor driver on `I2cBus::Bus0` (`0x74`).
//!
//! Hardware protocol verified against `docs/hw/input.md`, stock `1.0.4.12`/`1.0.7.22`
//! (`mixo_ots_init`, `board_late_initialize`), and `emulator/platform/MixoOts.cs`:
//! - Supply & reset: PMU module 13 (`vsensor` 3.3 V on PMU type 6), GPIO reset pin `0x51`
//!   (`gpio2@17`, active-high running), and I2C0 pins `0x04`/`0x05` (IOMUX func 2, pull-up).
//! - Product / revision / sensor IDs: `0x00 = 0x58`, `0x01 = 0x5B`, `0x1B in {0xA1, 0xB1, 0xC1}`.
//! - Full register init (`mixo_ots_init`): unlock + soft-reset (`0x09=0xA5`, `0x06|=0x80`, 10 ms),
//!   unlock + ID re-check (`0x09=0x5A`, `0x3C=0xAC`, `0x09=0xA5`, `0x6D=0x39`), verify `0x06 & 0x88 == 0`,
//!   9 proven setup registers (`0x19..0x0D`), factory X resolution (`0x0E` from `0x30FF_2000` or `0x20`),
//!   readback verification (`0x0E`, `0x19`, `0x0D`), and double-read `0x02` clear.
//! - Motion status register `0x02`, bit 7 (`0x80`): `1` when motion sample or pending delta exists.
//! - 12-bit signed delta read sequence (MUST read in exact order for Renode & silicon):
//!   1. `0x12`: high nibble in bits `[7:4]` (snapshots pending delta clamped to `-2046..=2046`).
//!   2. `0x03`: low byte in bits `[7:0]`.
//!   3. `0x04`: releases snapshot and updates the `Motion` interrupt line (`gpio2@14`, active-low).

use orange_hal::gpio;
use orange_hal::i2c::{BesI2c, I2cBus, I2cError};
use orange_hal::time;
use orange_pac::{base, cmu, i2c_addr, mem, modify32, pins, read32, write32};

use crate::power;

/// Expected Callisto 2X register `0x00` value (product ID).
pub const EXPECTED_PRODUCT_ID: u8 = 0x58;
/// Expected Callisto 2X register `0x01` value (revision ID).
pub const EXPECTED_REVISION_ID: u8 = 0x5B;
/// Primary Callisto 2X register `0x1B` value (sensor ID in Renode & early hardware).
pub const EXPECTED_SENSOR_ID: u8 = 0xA1;
/// All proven MixoOts sensor IDs accepted by stock `rayneo_mixo_ots_init` (`0xA1`, `0xB1`, `0xC1`).
pub const KNOWN_SENSOR_IDS: [u8; 3] = [0xA1, 0xB1, 0xC1];
/// GPIO pin `0x51` (`gpio2@17`): active-high hardware reset / run line for the crown sensor.
pub const CROWN_RESET_PIN: u8 = 0x51;
/// Fallback X-axis resolution written to register `0x0E` when NOR factory data is absent.
pub const DEFAULT_X_RESOLUTION: u8 = 0x20;

/// Default raw optical counts per UI detent step (gives 1 step for Renode `Rotate ±400`
/// and responsive single-flick scrolling on real Callisto 2X silicon).
pub const DEFAULT_DETENT_THRESHOLD: i16 = 220;
/// Idle window (ms) after which residual sub-detent accumulator decays to zero.
/// Sits between `MixoOts::Turn`'s 25 ms intra-turn reports and 150 ms inter-turn gap.
pub const DETENT_IDLE_RESET_MS: u64 = 120;

// I2C0 pad & CMU constants (docs/hw/input.md §1 & firmware-rewrite/bsp/input.c).
const I2C0_SCL_PIN: u8 = 0x04;
const I2C0_SDA_PIN: u8 = 0x05;
const I2C0_IOMUX_FUNC: u32 = 2;
const I2C0_CLK10_BIT: u32 = 0x0200;
const I2C0_CLK08_BIT: u32 = 0x0040;
const PAD_LOCK_ADDR: u32 = base::AON_CMU + 0x100;
const PAD_LOCK_TIMEOUT_SLOW_TICKS: u32 = 82; // ~5 ms at 16384 Hz

// Factory crown X resolution in NOR uncached window (docs/hw/input.md §2).
const FACTORY_DATA_BASE: u32 = mem::FACTORY_MOUNT_ANGLES; // 0x30FF_2000
const FACTORY_DATA_MAGIC: u32 = 0x0135_011B;
const FACTORY_MAGIC_OFF: u32 = 0x1FFC;
const FACTORY_CROWN_RES_ALIGNED_OFF: u32 = 0x140; // LE u32 starts at +0x141

// MixoOts register addresses.
const REG_PRODUCT_ID: u8 = 0x00;
const REG_REVISION_ID: u8 = 0x01;
const REG_MOTION_STATUS: u8 = 0x02;
const REG_DELTA_LO: u8 = 0x03;
const REG_DELTA_CLEAR: u8 = 0x04;
const REG_CONTROL: u8 = 0x06;
const REG_UNLOCK: u8 = 0x09;
const REG_MODE: u8 = 0x0D;
const REG_X_RESOLUTION: u8 = 0x0E;
const REG_DELTA_HI: u8 = 0x12;
const REG_BANK: u8 = 0x19;
const REG_SENSOR_ID: u8 = 0x1B;
const REG_UNLOCK_3C: u8 = 0x3C;
const REG_UNLOCK_6D: u8 = 0x6D;

const MOTION_STATUS_BIT: u8 = 0x80;
const SOFT_RESET_BIT: u8 = 0x80;
const RESET_BUSY_MASK: u8 = 0x88;
const EXPECTED_BANK_VAL: u8 = 0x04;
const EXPECTED_MODE_VAL: u8 = 0x20;
const MAX_DRAIN_READS: usize = 16;
const RECOVERY_ERROR_THRESHOLD: u8 = 5;

/// Proven MixoOts configuration register sequence from `mixo_ots_init` (`0x1095c388` / `0x1828c4ff`).
const MIXO_INIT_TABLE: [(u8, u8); 9] = [
    (0x19, 0x04),
    (0x3E, 0x73),
    (0x48, 0x2F),
    (0x1F, 0xFE),
    (0x73, 0x08),
    (0x68, 0x67),
    (0x7D, 0x60),
    (0x60, 0x00),
    (0x0D, 0x20),
];

/// Returns `true` if `id` is one of the proven Callisto 2X / MixoOts sensor IDs (`0xA1`/`0xB1`/`0xC1`).
#[inline]
pub const fn is_known_sensor_id(id: u8) -> bool {
    matches!(id, 0xA1 | 0xB1 | 0xC1)
}

/// Diagnostic result returned by [`CrownDriver::hardware_reset`].
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CrownResetStatus {
    /// `true` if PMU type 6 `vsensor` 3.3 V supply rail ramped and enabled cleanly.
    pub vsensor_enabled: bool,
    /// `true` if GPIO pin `0x51` (`CROWN_RESET_PIN`) read back high after releasing reset.
    pub reset_pin_high: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum PadPull {
    None,
    Up,
}

#[inline]
fn slow_ticks() -> u32 {
    unsafe { read32(base::AON_CMU + cmu::AON_SLOW_TICKS) }
}

/// Configure a BEST1700 IOMUX pad function and pull state under the `AON + 0x100` hardware lock.
///
/// Matches `io_pad()` in `firmware-rewrite/bsp/input.c`: if the pad lock does not come free
/// within 5 ms, the pad is still updated inside a critical section without releasing a lock we
/// do not own.
fn configure_pad(pin: u8, function: u32, pull: PadPull) {
    const PULL_UP_OFFS: [u32; 3] = [0x64, 0x68, 0x80];
    const PULL_DOWN_OFFS: [u32; 3] = [0x6C, 0x70, 0x84];

    let mux_off: u32 = if pin < 0x48 {
        0x04 + ((pin as u32) >> 3) * 4
    } else if pin < 0x50 {
        0x4C
    } else if pin < 0x58 {
        0x74
    } else {
        0x7C
    };
    let shift = ((pin & 7) as u32) * 4;
    let bank = (pin >> 5) as usize;
    let bit = gpio::pin_mask(pin);

    let start = slow_ticks();
    let mut late = false;
    loop {
        let done = critical_section::with(|_| {
            let held = unsafe { (read32(PAD_LOCK_ADDR) & 1) != 0 };
            if !held && !late {
                return false;
            }
            unsafe {
                modify32(base::IOMUX + mux_off, |v| {
                    (v & !(0xFu32 << shift)) | ((function & 0xF) << shift)
                });
                if pull != PadPull::Up {
                    modify32(base::IOMUX + PULL_UP_OFFS[bank], |v| v & !bit);
                }
                modify32(base::IOMUX + PULL_DOWN_OFFS[bank], |v| v & !bit);
                if pull == PadPull::Up {
                    modify32(base::IOMUX + PULL_UP_OFFS[bank], |v| v | bit);
                }
                if held {
                    write32(PAD_LOCK_ADDR, 1);
                }
            }
            true
        });
        if done {
            return;
        }
        if slow_ticks().wrapping_sub(start) > PAD_LOCK_TIMEOUT_SLOW_TICKS {
            late = true;
        }
    }
}

/// Enable I2C0 IOMUX pull-ups (`pins 0x04, 0x05`, function 2) and CMU peripheral clocks/resets.
///
/// Safe on both real BEST1700 silicon and Renode (`iomux` ArrayMemory + `BesClockUnit`).
pub(crate) fn enable_i2c0_bus_hardware() {
    gpio::set_input(I2C0_SCL_PIN);
    gpio::set_input(I2C0_SDA_PIN);
    configure_pad(I2C0_SCL_PIN, I2C0_IOMUX_FUNC, PadPull::Up);
    configure_pad(I2C0_SDA_PIN, I2C0_IOMUX_FUNC, PadPull::Up);
    unsafe {
        write32(base::CMU + cmu::CLK_ENABLE_2, I2C0_CLK10_BIT);
        write32(base::CMU + cmu::CLK_ENABLE_1, I2C0_CLK08_BIT);
        write32(base::CMU + cmu::RST_CLEAR_2, I2C0_CLK10_BIT);
        write32(base::CMU + cmu::RST_CLEAR_1, I2C0_CLK08_BIT);
    }
    critical_section::with(|_| unsafe {
        modify32(base::CMU + 0x74, |v| v & !0x0200_0038);
    });
    // Re-initialize the DesignWare I2C0 controller after pad muxing / clock release (input.md §2).
    let _ = BesI2c::new(I2cBus::Bus0);
}

/// Read the factory-calibrated crown X resolution from NOR `0x30FF_2000` (`+0x141`, magic `+0x1FFC`).
///
/// Falls back cleanly to [`DEFAULT_X_RESOLUTION`] (`0x20`) when the factory sector is blank (Renode)
/// or out of range (`1..=254`).
pub fn read_factory_resolution() -> u8 {
    let magic = unsafe { read32(FACTORY_DATA_BASE + FACTORY_MAGIC_OFF) };
    if magic != FACTORY_DATA_MAGIC {
        return DEFAULT_X_RESOLUTION;
    }
    let lo = unsafe { read32(FACTORY_DATA_BASE + FACTORY_CROWN_RES_ALIGNED_OFF) };
    let hi = unsafe { read32(FACTORY_DATA_BASE + FACTORY_CROWN_RES_ALIGNED_OFF + 4) };
    let val = (lo >> 8) | (hi << 24);
    if (1..=254).contains(&val) {
        val as u8
    } else {
        DEFAULT_X_RESOLUTION
    }
}

/// Detent-quantized crown rotation event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum CrownStep {
    /// Upward scroll (negative raw delta, matching Renode `i2c0.ots Rotate -400`).
    Up(u16),
    /// Downward scroll (positive raw delta, matching Renode `i2c0.ots Rotate 400`).
    Down(u16),
}

impl CrownStep {
    /// Convert to signed detent count (`Up(n) => -n`, `Down(n) => +n`).
    #[inline]
    pub fn signed_steps(self) -> i16 {
        match self {
            CrownStep::Up(n) => -(n.min(i16::MAX as u16) as i16),
            CrownStep::Down(n) => n.min(i16::MAX as u16) as i16,
        }
    }
}

/// Sign-extend the 12-bit Callisto 2X delta packed into `reg 0x12` (bits 7:4) and `reg 0x03` (bits 7:0).
#[inline]
pub const fn decode_delta_12bit(hi_reg: u8, lo_reg: u8) -> i16 {
    let raw12: u16 = (((hi_reg & 0xF0) as u16) << 4) | (lo_reg as u16);
    ((raw12 << 4) as i16) >> 4
}

/// Driver for the MixoOts (Callisto 2X) optical crown sensor.
pub struct CrownDriver {
    bus: I2cBus,
    addr: u8,
    product_id: u8,
    revision_id: u8,
    sensor_id: u8,
    x_resolution: u8,
    reset_status: CrownResetStatus,
    consecutive_errors: u8,
    detent_threshold: i16,
    accum: i32,
    last_motion_ms: u64,
    has_last_motion: bool,
}

impl CrownDriver {
    /// Execute the real-silicon MixoOts hardware power & reset sequence (`docs/hw/input.md` §2).
    ///
    /// Sequence (combining `board_late_initialize` `0x109257f2` and `crown_hard_reset` `0x108dc660`):
    /// 1. Power off PMU `vsensor` 3.3 V rail (type 6 only; safely skipped if unsupported/busy), wait 2 ms.
    /// 2. Latch I2C0 lines (`0x04`, `0x05`) and crown reset pin `0x51` LOW as no-pull GPIO outputs so
    ///    nothing back-powers the sensor through pull-ups while resetting; hold low for 150 ms.
    /// 3. Release pin `0x51` HIGH, wait 3 ms, ramp & enable PMU `vsensor` 3.3 V rail (2 ms settle),
    ///    then wait 150 ms for oscillator startup.
    /// 4. Restore I2C0 pins (`0x04`, `0x05`) to IOMUX function 2 with pull-up and ensure CMU clocks
    ///    are active.
    ///
    /// Safe in Renode: all PMU, IOMUX, CMU, and GPIO2 accesses map to modeled registers and leave
    /// `MixoOts` + bus 0 (`AW21104`, `MAX17335`) ready for immediate communication.
    pub fn hardware_reset() -> CrownResetStatus {
        let _ = power::set_vsensor_power(false);
        time::delay_ms(2);

        // Pre-latch LOW before switching direction/mux so no glitch drives the sensor during reset.
        gpio::write_pin(I2C0_SCL_PIN, false);
        gpio::write_pin(I2C0_SDA_PIN, false);
        gpio::write_pin(CROWN_RESET_PIN, false);
        configure_pad(I2C0_SCL_PIN, 0, PadPull::None);
        gpio::set_output(I2C0_SCL_PIN, false);
        configure_pad(I2C0_SDA_PIN, 0, PadPull::None);
        gpio::set_output(I2C0_SDA_PIN, false);
        configure_pad(CROWN_RESET_PIN, 0, PadPull::None);
        gpio::set_output(CROWN_RESET_PIN, false);

        time::delay_ms(150);

        gpio::write_pin(CROWN_RESET_PIN, true);
        time::delay_ms(3);

        let vsensor_enabled = power::set_vsensor_power(true).is_ok();
        time::delay_ms(150);

        enable_i2c0_bus_hardware();
        let reset_pin_high = gpio::read_pin(CROWN_RESET_PIN);

        CrownResetStatus {
            vsensor_enabled,
            reset_pin_high,
        }
    }

    /// Shorter power/pin hard-reset cycle (`0x108dc660`) used when retrying an unresponsive sensor.
    fn hard_reset_pulse() -> CrownResetStatus {
        let _ = power::set_vsensor_power(false);
        time::delay_ms(2);

        configure_pad(CROWN_RESET_PIN, 0, PadPull::None);
        gpio::set_output(CROWN_RESET_PIN, false);
        time::delay_ms(150);

        gpio::write_pin(CROWN_RESET_PIN, true);
        time::delay_ms(3);

        let vsensor_enabled = power::set_vsensor_power(true).is_ok();
        time::delay_ms(3);

        enable_i2c0_bus_hardware();
        let reset_pin_high = gpio::read_pin(CROWN_RESET_PIN);

        CrownResetStatus {
            vsensor_enabled,
            reset_pin_high,
        }
    }

    fn probe_sensor_id(i2c: &BesI2c, addr: u8) -> Result<u8, I2cError> {
        let mut last_err = I2cError::Nack;
        for _ in 0..3 {
            match i2c.read_reg(addr, REG_SENSOR_ID) {
                Ok(id) if is_known_sensor_id(id) => return Ok(id),
                Ok(_) => last_err = I2cError::Nack,
                Err(e) => last_err = e,
            }
        }
        Err(last_err)
    }

    /// Run the full proven `mixo_ots_init` register sequence (software reset, unlock, ID verification,
    /// setup table, factory X resolution, readback checks, and stale motion clear).
    fn configure_registers(
        i2c: &BesI2c,
        addr: u8,
        x_resolution: u8,
    ) -> Result<(u8, u8, u8), I2cError> {
        // 1. Unlock and issue software reset, then wait 10 ms.
        // CRITICAL (verified from Stock `1.0.8.13` `0x109c22a8`): writing bit 7 of reg 0x06
        // resets the Callisto 2X immediately and may NACK the data byte on real silicon!
        // Stock intentionally ignores any NACK on this write, waits 10 ms, and proceeds.
        i2c.write_reg(addr, REG_UNLOCK, 0xA5)?;
        let ctrl = i2c.read_reg(addr, REG_CONTROL)?;
        let _ = i2c.write_reg(addr, REG_CONTROL, ctrl | SOFT_RESET_BIT);
        time::delay_ms(10);

        // 2. Unlock register bank and verify product/revision/sensor identity.
        i2c.write_reg(addr, REG_UNLOCK, 0x5A)?;
        i2c.write_reg(addr, REG_UNLOCK_3C, 0xAC)?;
        i2c.write_reg(addr, REG_UNLOCK, 0xA5)?;
        i2c.write_reg(addr, REG_UNLOCK_6D, 0x39)?;

        let product_id = i2c.read_reg(addr, REG_PRODUCT_ID)?;
        let revision_id = i2c.read_reg(addr, REG_REVISION_ID)?;
        let sensor_id = i2c.read_reg(addr, REG_SENSOR_ID)?;
        if product_id != EXPECTED_PRODUCT_ID
            || revision_id != EXPECTED_REVISION_ID
            || !is_known_sensor_id(sensor_id)
        {
            return Err(I2cError::Nack);
        }

        // 3. Require reset status bits 7 and 3 clear (stock 1.0.7.22 check).
        let post_ctrl = i2c.read_reg(addr, REG_CONTROL)?;
        if (post_ctrl & RESET_BUSY_MASK) != 0 {
            return Err(I2cError::Nack);
        }

        // 4. Program proven 9-entry MixoOts setup table.
        for &(reg, val) in &MIXO_INIT_TABLE {
            i2c.write_reg(addr, reg, val)?;
        }

        // 5. Set X resolution from NOR factory data (or 0x20 default) and verify readbacks.
        i2c.write_reg(addr, REG_X_RESOLUTION, x_resolution)?;
        if i2c.read_reg(addr, REG_X_RESOLUTION)? != x_resolution
            || i2c.read_reg(addr, REG_BANK)? != EXPECTED_BANK_VAL
            || i2c.read_reg(addr, REG_MODE)? != EXPECTED_MODE_VAL
        {
            return Err(I2cError::Nack);
        }

        // 6. Double-read motion status register 0x02 to clear stale startup motion flags.
        let _ = i2c.read_reg(addr, REG_MOTION_STATUS)?;
        let _ = i2c.read_reg(addr, REG_MOTION_STATUS)?;

        Ok((product_id, revision_id, sensor_id))
    }

    fn configure_with_retries(
        i2c: &BesI2c,
        addr: u8,
        x_resolution: u8,
    ) -> Result<(u8, u8, u8), I2cError> {
        let mut last_err = I2cError::Nack;
        for attempt in 0..3 {
            match Self::configure_registers(i2c, addr, x_resolution) {
                Ok(ids) => return Ok(ids),
                Err(e) => {
                    last_err = e;
                    if attempt < 2 {
                        time::delay_ms(10);
                    }
                }
            }
        }
        Err(last_err)
    }

    /// Power & hardware-reset the MixoOts sensor at `0x74` on a single I2C bus (`I2cBus::Bus0`),
    /// verify IDs (`0x58`, `0x5B`, `0xA1`/`0xB1`/`0xC1`), apply `mixo_ots_init`, and arm `0x4E` IRQ.
    pub fn init(i2c: &BesI2c) -> Result<Self, I2cError> {
        Self::init_on_bus(i2c, I2cBus::Bus0, true)
    }

    /// Stock `1.0.8.13` `rayneo_mixo_ots_init` (`0x109a42a0`) multi-bus probe:
    /// powers `vsensor` 3.3 V + pin `0x51` and probes BOTH `I2cBus::Bus0` and `I2cBus::Bus1`
    /// so all RayNeo iO board revisions (including Board Rev 3) are detected cleanly.
    pub fn init_auto(i2c0: &BesI2c, i2c1: &BesI2c) -> Result<Self, I2cError> {
        let addr = i2c_addr::CROWN_MIXO_OTS;
        let x_resolution = read_factory_resolution();

        // First: Stock `1.0.8.13` `0x109a42a0` gentle power-up (`vsensor` on + pin `0x51` high)
        // without grounding I2C0 pins, probing Bus 0 then Bus 1.
        let vsensor_ok = power::set_vsensor_power(true).is_ok();
        configure_pad(CROWN_RESET_PIN, 0, PadPull::None);
        gpio::set_output(CROWN_RESET_PIN, true);
        time::delay_ms(10);
        let mut reset_status = CrownResetStatus {
            vsensor_enabled: vsensor_ok,
            reset_pin_high: gpio::read_pin(CROWN_RESET_PIN),
        };

        let mut detected = Self::probe_both(i2c0, i2c1, addr);
        if detected.is_none() {
            // Second: Stock `0x109a4200` hard reset pulse (`vsensor` off -> pin `0x51` low 150ms -> high -> `vsensor` on)
            reset_status = Self::hard_reset_pulse();
            detected = Self::probe_both(i2c0, i2c1, addr);
        }
        if detected.is_none() {
            // Third: Full I2C0-grounded back-power discharge reset (`board_late_initialize`)
            reset_status = Self::hardware_reset();
            detected = Self::probe_both(i2c0, i2c1, addr);
        }

        let (bus, i2c) = match detected {
            Some((I2cBus::Bus0, _)) => (I2cBus::Bus0, i2c0),
            Some((I2cBus::Bus1, _)) => (I2cBus::Bus1, i2c1),
            _ => return Err(I2cError::Nack),
        };

        let (product_id, revision_id, sensor_id) =
            match Self::configure_with_retries(i2c, addr, x_resolution) {
                Ok(ids) => ids,
                Err(_) => {
                    reset_status = Self::hard_reset_pulse();
                    Self::configure_with_retries(i2c, addr, x_resolution)?
                }
            };

        gpio::enable_pin_irq(pins::CROWN_OTS_INT, true, false);

        Ok(Self {
            bus,
            addr,
            product_id,
            revision_id,
            sensor_id,
            x_resolution,
            reset_status,
            consecutive_errors: 0,
            detent_threshold: DEFAULT_DETENT_THRESHOLD,
            accum: 0,
            last_motion_ms: 0,
            has_last_motion: false,
        })
    }

    fn probe_both(i2c0: &BesI2c, i2c1: &BesI2c, addr: u8) -> Option<(I2cBus, u8)> {
        if let Ok(id) = Self::probe_sensor_id(i2c0, addr) {
            return Some((I2cBus::Bus0, id));
        }
        if let Ok(id) = Self::probe_sensor_id(i2c1, addr) {
            return Some((I2cBus::Bus1, id));
        }
        None
    }

    fn init_on_bus(i2c: &BesI2c, bus: I2cBus, do_hw_reset: bool) -> Result<Self, I2cError> {
        let addr = i2c_addr::CROWN_MIXO_OTS;
        let x_resolution = read_factory_resolution();

        let mut reset_status = if do_hw_reset {
            Self::hardware_reset()
        } else {
            Self::hard_reset_pulse()
        };
        if Self::probe_sensor_id(i2c, addr).is_err() {
            reset_status = Self::hard_reset_pulse();
            Self::probe_sensor_id(i2c, addr)?;
        }

        let (product_id, revision_id, sensor_id) =
            match Self::configure_with_retries(i2c, addr, x_resolution) {
                Ok(ids) => ids,
                Err(_) => {
                    reset_status = Self::hard_reset_pulse();
                    Self::configure_with_retries(i2c, addr, x_resolution)?
                }
            };

        // Configure gpio2@14 (0x4E) for falling-edge (active-low motion assert) interrupts.
        // Per docs/hw/input.md §1, pad mux/pull on 0x4E is intentionally left untouched.
        gpio::enable_pin_irq(pins::CROWN_OTS_INT, true, false);

        Ok(Self {
            bus,
            addr,
            product_id,
            revision_id,
            sensor_id,
            x_resolution,
            reset_status,
            consecutive_errors: 0,
            detent_threshold: DEFAULT_DETENT_THRESHOLD,
            accum: 0,
            last_motion_ms: 0,
            has_last_motion: false,
        })
    }

    /// Which I2C bus (`I2cBus::Bus0` or `I2cBus::Bus1`) the MixoOts sensor was detected on.
    #[inline]
    pub const fn bus(&self) -> I2cBus {
        self.bus
    }

    /// Return verified `(product_id, revision_id, sensor_id)` tuple (e.g. `(0x58, 0x5B, 0xA1)`).
    #[inline]
    pub const fn ids(&self) -> (u8, u8, u8) {
        (self.product_id, self.revision_id, self.sensor_id)
    }

    /// Return the configured X-axis resolution written to register `0x0E`.
    #[inline]
    pub const fn resolution(&self) -> u8 {
        self.x_resolution
    }

    /// Return the PMU/GPIO status captured during the most recent hardware reset.
    #[inline]
    pub const fn reset_status(&self) -> CrownResetStatus {
        self.reset_status
    }

    /// Issue a soft reset (`0x09=0xA5`, `0x06 |= 0x80`), re-apply the MixoOts register table,
    /// and clear local accumulator state.
    pub fn soft_reset(&mut self, i2c: &BesI2c) -> Result<(), I2cError> {
        let (product_id, revision_id, sensor_id) =
            Self::configure_with_retries(i2c, self.addr, self.x_resolution)?;
        self.product_id = product_id;
        self.revision_id = revision_id;
        self.sensor_id = sensor_id;
        self.consecutive_errors = 0;
        self.accum = 0;
        self.has_last_motion = false;
        Ok(())
    }

    /// Run a full hardware reset (`vsensor` + pin `0x51`) and re-initialize all MixoOts registers.
    pub fn reinit(&mut self, i2c: &BesI2c) -> Result<(), I2cError> {
        self.reset_status = Self::hard_reset_pulse();
        let (product_id, revision_id, sensor_id) =
            Self::configure_with_retries(i2c, self.addr, self.x_resolution)?;
        self.product_id = product_id;
        self.revision_id = revision_id;
        self.sensor_id = sensor_id;
        self.consecutive_errors = 0;
        self.accum = 0;
        self.has_last_motion = false;
        Ok(())
    }

    /// Configure raw optical counts per detent step (clamped to >= 1).
    #[inline]
    pub fn set_detent_threshold(&mut self, counts: i16) {
        self.detent_threshold = counts.max(1);
    }

    /// Current raw counts required per detent step.
    #[inline]
    pub const fn detent_threshold(&self) -> i16 {
        self.detent_threshold
    }

    /// Returns `true` when the active-low `CROWN_OTS_INT` (`gpio2@14`) line is asserted.
    #[inline]
    pub fn has_motion_irq(&self) -> bool {
        !gpio::read_pin(pins::CROWN_OTS_INT)
    }

    /// Clear any accumulated sub-detent counts.
    #[inline]
    pub fn reset_accumulator(&mut self) {
        self.accum = 0;
        self.has_last_motion = false;
    }

    /// Poll a single raw 12-bit signed delta sample (`-2048..=2047`) if motion bit (`0x02 & 0x80`) is set.
    ///
    /// Reads registers `0x12`, `0x03`, `0x04` in exact hardware order so the sample snapshot is
    /// atomically latched and cleared (compatible with both Renode `MixoOts.cs` and real silicon).
    pub fn poll_delta(&self, i2c: &BesI2c) -> Result<Option<i16>, I2cError> {
        let status = i2c.read_reg(self.addr, REG_MOTION_STATUS)?;
        if (status & MOTION_STATUS_BIT) == 0 {
            return Ok(None);
        }
        let hi = i2c.read_reg(self.addr, REG_DELTA_HI)?;
        let lo = i2c.read_reg(self.addr, REG_DELTA_LO)?;
        let _clear = i2c.read_reg(self.addr, REG_DELTA_CLEAR)?;
        let delta = decode_delta_12bit(hi, lo);
        // Stock saturation clear on real silicon (±2047); Renode clamps to ±2046 so never fires there.
        if delta == 2047 || delta == -2047 {
            let _ = i2c.read_reg(self.addr, REG_MOTION_STATUS);
            let _ = i2c.read_reg(self.addr, REG_MOTION_STATUS);
        }
        Ok(Some(delta))
    }

    /// Feed a raw optical delta count into the detent accumulator and return any emitted `CrownStep`.
    pub fn feed_delta(&mut self, delta: i32, now_ms: u64) -> Option<CrownStep> {
        if delta == 0 {
            return None;
        }
        if self.has_last_motion && now_ms.saturating_sub(self.last_motion_ms) >= DETENT_IDLE_RESET_MS
        {
            self.accum = 0;
        }
        // Crisp direction reversal: discard leftover fractional counts from the opposite direction.
        if (self.accum > 0 && delta < 0) || (self.accum < 0 && delta > 0) {
            self.accum = 0;
        }
        self.last_motion_ms = now_ms;
        self.has_last_motion = true;
        self.accum = self.accum.saturating_add(delta);

        let thresh = self.detent_threshold as i32;
        let detents = self.accum / thresh;
        if detents == 0 {
            return None;
        }
        self.accum -= detents * thresh;
        if detents > 0 {
            Some(CrownStep::Down(detents.min(u16::MAX as i32) as u16))
        } else {
            Some(CrownStep::Up((-detents).min(u16::MAX as i32) as u16))
        }
    }

    /// Drain all currently queued sensor samples (up to 16 reads) and convert into detent steps.
    ///
    /// On real silicon, automatically triggers a hard reset and register re-initialization after
    /// 5 consecutive I2C errors (`docs/hw/input.md` §2).
    pub fn poll_step(&mut self, i2c: &BesI2c, now_ms: u64) -> Result<Option<CrownStep>, I2cError> {
        let mut total_delta: i32 = 0;
        let mut any = false;
        for _ in 0..MAX_DRAIN_READS {
            match self.poll_delta(i2c) {
                Ok(Some(d)) => {
                    self.consecutive_errors = 0;
                    total_delta = total_delta.saturating_add(d as i32);
                    any = true;
                }
                Ok(None) => {
                    self.consecutive_errors = 0;
                    break;
                }
                Err(e) => {
                    self.consecutive_errors = self.consecutive_errors.saturating_add(1);
                    if self.consecutive_errors >= RECOVERY_ERROR_THRESHOLD {
                        self.consecutive_errors = 0;
                        let _ = self.reinit(i2c);
                    }
                    return Err(e);
                }
            }
        }
        if !any {
            return Ok(None);
        }
        Ok(self.feed_delta(total_delta, now_ms))
    }
}
