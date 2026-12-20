//! Power management drivers: dual `MAX17335` fuel gauges (`I2cBus::Bus0`, `0x36` & `0x76`),
//! `SC8315` battery charger (`0x6B` on `I2cBus::Bus2` / `I2cBus::Bus1`), and BEST1700 PMU
//! controls over Internal SPI (`0x4000_A000`, hardware lock `MEMSC2` `0x4000_00C8`):
//! - Hardware key-hold reset timer (`input_hold_reset`, PMU regs `0x10A` / `0x10C`).
//! - 3.3 V optical sensor supply rail (`vsensor`, module 13, PMU regs `0x08` / `0x85..0x87`
//!   with EFUSE word `0x19` trim calibration on PMU type 6).
//!
//! MAX17335 register scaling verified against Maxim MAX17335 datasheet & `emulator/platform/BoardI2cDevices.cs`:
//! - All registers are 16-bit little-endian words (`read_reg_u16_le`).
//! - `0x06` (`RepSOC`): 1/256 % per LSB -> `soc_pct = (val >> 8).min(100) as u8`.
//! - `0x1A` (`VCell`): `78.125 uV/LSB` (`5/64 mV/LSB`) -> `vcell_mv = ((val as u64) * 78_125 / 1_000_000) as u16`.
//! - `0x1B` (`Temp`): signed 1/256 °C per LSB -> `temp_c = ((val as i16) >> 8) as i8`
//!   (falls back to `0x08` if `0x1B == 0` for Renode `BoardI2cDevices.cs` compatibility).
//! - `0xDB` (`PCKP` PackV): `1.25 mV/LSB` -> `pack_mv = ((val as u32) * 5 / 4) as u16`.

use core::sync::atomic::{AtomicBool, AtomicU16, Ordering};

use orange_hal::i2c::{BesI2c, I2cBus, I2cError};
use orange_hal::time;
use orange_pac::{base, cmu, i2c_addr, modify32, read32, write32};

// MAX17335 volatile register addresses (word-indexed, 16-bit LE).
const MAX17335_REG_REP_SOC: u8 = 0x06;
const MAX17335_REG_TEMP_FALLBACK: u8 = 0x08;
const MAX17335_REG_VCELL: u8 = 0x1A;
const MAX17335_REG_TEMP: u8 = 0x1B;
const MAX17335_REG_PACK_V: u8 = 0xDB;

// SC8315 charger registers (7-bit address 0x6B).
const SC8315_REG_SYS_STATUS: u8 = 0x08;
const SC8315_REG_FAULT: u8 = 0x09;
const SC8315_REG_PART_INFO: u8 = 0x0B;

// BEST1700 PMU over ISPI (0x4000_A000) & multi-core hardware semaphore MEMSC2 (CMU + 0xC8).
const MEMSC2_ADDR: u32 = base::CMU + 0x0C8;
const LOCK_TIMEOUT_SLOW_TICKS: u32 = 82; // ~5 ms at 16384 Hz (matches docs/hw/input.md §1)

const ISPI_CR0: u32 = 0x00;
const ISPI_CR1: u32 = 0x04;
const ISPI_DR: u32 = 0x08;
const ISPI_SR: u32 = 0x0C;
const ISPI_CPSR: u32 = 0x10;
const ISPI_RX_TRIG: u32 = 0x20;
const ISPI_DMACR: u32 = 0x24;
const ISPI_EXT: u32 = 0x2C;
const ISPI_RX_CLR: u32 = 0x30;
const ISPI_AUX: u32 = 0x88;

const ISPI_PMU_CR1: u32 = 0x0802; // SSE enabled, chip select 0 (PMU)
const ISPI_SR_RX_NOT_EMPTY: u32 = 1 << 2;
const ISPI_SR_BUSY: u32 = 1 << 4;
const ISPI_POLL_LIMIT: u32 = 20_000;

// PMU registers (29-bit framing, types 6 & 7: reg 0 >> 4 == 0x18F).
const PMU_REG_ID0: u16 = 0x00;
const PMU_REG_ID1: u16 = 0x01;
const PMU_REG_VSENSOR_CTRL: u16 = 0x08;
const PMU_REG_VSENSOR_ACTIVE: u16 = 0x85;
const PMU_REG_VSENSOR_LP: u16 = 0x86;
const PMU_REG_VSENSOR_AUX: u16 = 0x87;
const PMU_REG_HOLD_RESET_KEY: u16 = 0x10A;
const PMU_REG_HOLD_RESET_CFG: u16 = 0x10C;

const PMU_FAMILY_PREFIX: u16 = 0x18F;
const PMU_ID1_TYPE6: u16 = 0x0650;
const PMU_ID1_TYPE7: u16 = 0x1050;

// Module 13 ("vsensor") 3.3 V supply constants & EFUSE calibration word (docs/hw/input.md §5).
const VSENSOR_3V3_CODE: u16 = 0x1BC; // 3300 mV nominal (~4.7 mV/step)
const VSENSOR_RAMP_STEP: u16 = 10;
const VSENSOR_LEVEL_MASK: u16 = 0x01FF;
const EFUSE_DATA_ADDR: u32 = 0x4008_E000;
const EFUSE_CTRL_ADDR: u32 = 0x4008_E004;
const EFUSE_WORD_VSENSOR: u8 = 0x19;

/// Default hardware power-key long-press reset duration (10 seconds, per `boot.md` §5 & `input.md` §3).
pub const DEFAULT_HOLD_RESET_SECONDS: u8 = 10;
/// Maximum permitted hardware key-hold reset duration in seconds (6-bit field, capped at 60 s).
pub const MAX_HOLD_RESET_SECONDS: u8 = 60;

static PMU_BUS_READY: AtomicBool = AtomicBool::new(false);
static VSENSOR_TARGET_CACHE: AtomicU16 = AtomicU16::new(0);

/// Errors returned by PMU register and power-rail operations over Internal SPI.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmuError {
    /// Hardware semaphore `MEMSC2` (`0x4000_00C8`) stayed busy for > 5 ms; bus untouched.
    LockBusy,
    /// Internal SPI transfer did not complete within the polling bound.
    Timeout,
    /// Detected PMU silicon family does not support this 29-bit operation.
    UnsupportedPmu,
    /// Caller passed an out-of-range parameter (e.g. `seconds > 60`).
    InvalidArgument,
}

/// Identified BEST1700 PMU silicon variant from registers `0x00` and `0x01`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PmuType {
    /// 29-bit PMU type 6 (`0x18F0 / 0x0650`): supports `vsensor` 3.3 V and hardware hold-reset.
    Type6,
    /// 29-bit PMU type 7 (`0x18F0 / 0x1050`): supports hardware hold-reset; `vsensor` not driven.
    Type7,
    /// Unrecognized or legacy 25-bit PMU; writes are refused to prevent register corruption.
    Unsupported { id0: u16, id1: u16 },
}

#[inline]
fn slow_ticks() -> u32 {
    unsafe { read32(base::AON_CMU + cmu::AON_SLOW_TICKS) }
}

/// Execute `f` while holding hardware semaphore `MEMSC2` (`0x4000_00C8`) with interrupts masked.
///
/// Waits up to ~5 ms (`82` slow ticks at 16384 Hz) and NEVER releases the lock if it was not
/// acquired (preserving any concurrent transfer on another core, per `docs/hw/input.md` §1).
fn with_pmu_lock<R>(f: impl FnOnce() -> R) -> Result<R, PmuError> {
    let mut op = Some(f);
    let start = slow_ticks();
    let mut late = false;
    loop {
        let attempt = critical_section::with(|_| {
            let acquired = unsafe { (read32(MEMSC2_ADDR) & 1) != 0 };
            if acquired {
                let res = op.take().map(|func| func());
                unsafe { write32(MEMSC2_ADDR, 1) };
                res
            } else {
                None
            }
        });
        if let Some(res) = attempt {
            return Ok(res);
        }
        if late {
            return Err(PmuError::LockBusy);
        }
        if slow_ticks().wrapping_sub(start) > LOCK_TIMEOUT_SLOW_TICKS {
            late = true;
        }
    }
}

/// Perform a single 29-bit PMU register transaction (chip select 0) under `MEMSC2`.
fn pmu_transfer(word: u32, is_read: bool) -> Result<u32, PmuError> {
    with_pmu_lock(|| unsafe {
        if !PMU_BUS_READY.load(Ordering::Relaxed) {
            write32(base::CMU + cmu::CLK_ENABLE_2, 0x2000);
            write32(base::CMU + cmu::CLK_ENABLE_1, 0x0400);
            write32(base::CMU + cmu::RST_CLEAR_2, 0x2000);
            write32(base::CMU + cmu::RST_CLEAR_1, 0x0400);
            write32(base::ISPI + ISPI_CR0, 0x001C_0100);
            write32(base::ISPI + ISPI_AUX, 0);
            write32(base::ISPI + ISPI_CR1, ISPI_PMU_CR1);
            write32(base::ISPI + ISPI_CPSR, 2);
            write32(base::ISPI + ISPI_DMACR, 0);
            write32(base::ISPI + ISPI_EXT, 0);
            modify32(base::CMU + 0xA8, |v| v & !0x4400_0000);
            PMU_BUS_READY.store(true, Ordering::Relaxed);
        }
        write32(base::ISPI + ISPI_CR1, ISPI_PMU_CR1);
        for _ in 0..16 {
            if (read32(base::ISPI + ISPI_SR) & ISPI_SR_RX_NOT_EMPTY) == 0 {
                break;
            }
            let _ = read32(base::ISPI + ISPI_DR);
        }
        if is_read {
            write32(base::ISPI + ISPI_RX_TRIG, 0xFFFF_FFFF);
        }
        write32(base::ISPI + ISPI_RX_CLR, 0);
        write32(base::ISPI + ISPI_DR, word);

        for _ in 0..ISPI_POLL_LIMIT {
            let st = read32(base::ISPI + ISPI_SR);
            if (st & ISPI_SR_RX_NOT_EMPTY) != 0 && (st & ISPI_SR_BUSY) == 0 {
                return Ok(read32(base::ISPI + ISPI_DR));
            }
        }
        Err(PmuError::Timeout)
    })?
}

/// Read a 16-bit PMU register (29-bit framing, slave 0) safely under `MEMSC2`.
pub fn pmu_read_reg(reg: u16) -> Result<u16, PmuError> {
    let word = (1u32 << 28) | (((reg & 0x3FF) as u32) << 18);
    let reply = pmu_transfer(word, true)?;
    Ok(((reply >> 2) & 0xFFFF) as u16)
}

/// Write a 16-bit PMU register (29-bit framing, slave 0) safely under `MEMSC2`.
pub fn pmu_write_reg(reg: u16, val: u16) -> Result<(), PmuError> {
    let word = (((reg & 0x3FF) as u32) << 18) | ((val as u32) << 2);
    let _ = pmu_transfer(word, false)?;
    Ok(())
}

/// Read-modify-write a 16-bit PMU register (`(old & !clear) | set`).
fn pmu_modify_reg(reg: u16, clear: u16, set: u16) -> Result<(), PmuError> {
    let cur = pmu_read_reg(reg)?;
    pmu_write_reg(reg, (cur & !clear) | set)
}

/// Read raw PMU identification registers `(PMU[0x00], PMU[0x01])` over ISPI.
pub fn read_pmu_ids() -> Result<(u16, u16), PmuError> {
    let id0 = pmu_read_reg(PMU_REG_ID0)?;
    let id1 = pmu_read_reg(PMU_REG_ID1)?;
    Ok((id0, id1))
}

/// Probe PMU registers `0x00` and `0x01` to identify whether this unit has PMU type 6 or 7.
pub fn detect_pmu_type() -> Result<PmuType, PmuError> {
    let (id0, id1) = read_pmu_ids()?;
    if (id0 >> 4) != PMU_FAMILY_PREFIX {
        return Ok(PmuType::Unsupported { id0, id1 });
    }
    match id1 & 0xFFF0 {
        PMU_ID1_TYPE6 => Ok(PmuType::Type6),
        PMU_ID1_TYPE7 => Ok(PmuType::Type7),
        _ => Ok(PmuType::Unsupported { id0, id1 }),
    }
}

/// Configure the PMU hardware key-hold reset timer (`pmu_power_key_hw_reset_enable`).
///
/// Sets a processor-independent long-press hardware reboot safety net on real PMU types 6 & 7
/// (typically `seconds = 10` at startup, or `40` during an update; `0` disables the timer).
///
/// Register sequence verified against `docs/hw/input.md` §3 and `boot.md` §5:
/// - `PMU[0x10A] = 0x7FFE`
/// - `PMU[0x10C] = (old & 0x01FF) | ((seconds << 10) | 0x0200)` (or `old & 0x01FF` when `seconds == 0`)
///
/// Refuses unsupported PMU families without writing any register so 25-bit PMUs are never corrupted.
pub fn input_hold_reset(seconds: u8) -> Result<(), PmuError> {
    if seconds > MAX_HOLD_RESET_SECONDS {
        return Err(PmuError::InvalidArgument);
    }
    match detect_pmu_type()? {
        PmuType::Type6 | PmuType::Type7 => {}
        PmuType::Unsupported { .. } => return Err(PmuError::UnsupportedPmu),
    }
    pmu_write_reg(PMU_REG_HOLD_RESET_KEY, 0x7FFE)?;
    let cfg_bits = if seconds > 0 {
        ((seconds as u16) << 10) | 0x0200
    } else {
        0
    };
    pmu_modify_reg(PMU_REG_HOLD_RESET_CFG, 0xFE00, cfg_bits)
}

/// Read one 16-bit EFUSE word twice using the proven `hal_pmu_get_efuse` (`0x114174`) sequence.
///
/// Returns `None` if the two reads disagree; in Renode (`0x4008_E000` unmodeled) both reads
/// return `0`, yielding `Some(0)` (zero trim offset) safely without faulting.
fn read_efuse_word_twice(word: u8) -> Option<u16> {
    let w = word as u32;
    let mut seen = [0u16; 2];
    for slot in &mut seen {
        unsafe {
            write32(EFUSE_CTRL_ADDR, 0x0004_0000);
            write32(EFUSE_CTRL_ADDR, 0x0006_0000);
            write32(EFUSE_CTRL_ADDR, 0x0006_0000 | w);
            time::delay_us(30);
            write32(EFUSE_CTRL_ADDR, 0x0007_0000 | w);
            time::delay_us(5);
            write32(EFUSE_CTRL_ADDR, 0x0006_0000 | w);
            time::delay_us(2);
            let both = read32(EFUSE_DATA_ADDR);
            *slot = (both | (both >> 16)) as u16;
            write32(EFUSE_CTRL_ADDR, 0x0004_0000);
            time::delay_us(30);
            write32(EFUSE_CTRL_ADDR, 0);
        }
    }
    if seen[0] == seen[1] {
        Some(seen[0])
    } else {
        None
    }
}

/// Decode per-chip `vsensor` trim offset from EFUSE word `0x19` (`bits 0..4` magnitude, `bit 5` sign).
fn vsensor_target_code() -> u16 {
    let cached = VSENSOR_TARGET_CACHE.load(Ordering::Relaxed);
    if cached != 0 {
        return cached;
    }
    let trim_steps: i32 = match read_efuse_word_twice(EFUSE_WORD_VSENSOR) {
        Some(word) => {
            let mag = (word & 0x1F) as i32;
            if (word & 0x20) != 0 { -mag } else { mag }
        }
        None => 0,
    };
    let target = (VSENSOR_3V3_CODE as i32 + trim_steps).clamp(1, VSENSOR_LEVEL_MASK as i32) as u16;
    VSENSOR_TARGET_CACHE.store(target, Ordering::Relaxed);
    target
}

/// Enable or disable the PMU 3.3 V optical sensor supply (`vsensor`, module 13).
///
/// Verified against Stock `1.0.8.13` `0x001129ac` / `0x00112a00` and `docs/hw/input.md` §5:
/// - Driven on 29-bit PMU types 6 & 7 (`id0 >> 4 == 0x18F`).
/// - Power-on ramps active/LP registers `0x85`/`0x86`/`0x87` up in steps of 10 to `0x1BC + trim`,
///   clears `0x0100` and sets `0x3E00` in PMU `0x08`, then waits 2 ms.
/// - Power-off clears `0x1200` in PMU `0x08`, waits 1000 us, and sets `0x0100`.
pub fn set_vsensor_power(on: bool) -> Result<(), PmuError> {
    match detect_pmu_type()? {
        PmuType::Type6 | PmuType::Type7 => {}
        PmuType::Unsupported { .. } => return Err(PmuError::UnsupportedPmu),
    }
    if !on {
        pmu_modify_reg(PMU_REG_VSENSOR_CTRL, 0x1200, 0)?;
        time::delay_us(1_000);
        return pmu_modify_reg(PMU_REG_VSENSOR_CTRL, 0, 0x0100);
    }

    let target = vsensor_target_code();
    let active = pmu_read_reg(PMU_REG_VSENSOR_ACTIVE)?;
    let mut low = pmu_read_reg(PMU_REG_VSENSOR_LP)?;
    let mut level = active & VSENSOR_LEVEL_MASK;

    while level != target || (low & VSENSOR_LEVEL_MASK) != target {
        level = if level.saturating_add(VSENSOR_RAMP_STEP) < target {
            level + VSENSOR_RAMP_STEP
        } else {
            target
        };
        low = target;
        pmu_modify_reg(PMU_REG_VSENSOR_ACTIVE, VSENSOR_LEVEL_MASK, level)?;
        pmu_modify_reg(PMU_REG_VSENSOR_LP, VSENSOR_LEVEL_MASK, target)?;
        pmu_modify_reg(PMU_REG_VSENSOR_AUX, VSENSOR_LEVEL_MASK, level)?;
    }

    pmu_modify_reg(PMU_REG_VSENSOR_CTRL, 0x0100, 0)?;
    pmu_modify_reg(PMU_REG_VSENSOR_CTRL, 0, 0x3E00)?;
    time::delay_ms(2);
    Ok(())
}

/// Telemetry snapshot from a single MAX17335 battery fuel gauge.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct BatteryReading {
    /// State of charge percentage (`0..=100`).
    pub soc_pct: u8,
    /// Cell voltage in millivolts (from `VCell` `0x1A`, falling back to `PackV` `0xDB`).
    pub voltage_mv: u16,
    /// Pack voltage in millivolts (from `PCKP` `0xDB`, `1.25 mV/LSB`).
    pub pack_voltage_mv: u16,
    /// Die / thermistor temperature in degrees Celsius (`-128..=127`).
    pub temp_c: i8,
    /// `true` if the fuel gauge responded to I2C reads.
    pub present: bool,
}

/// Combined status of the left (`0x36`) and right (`0x76`) temple batteries.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DualBatteryStatus {
    pub left: BatteryReading,
    pub right: BatteryReading,
}

impl DualBatteryStatus {
    /// Average state of charge across all present batteries (`0` if neither responds).
    #[inline]
    pub const fn average_soc(&self) -> u8 {
        match (self.left.present, self.right.present) {
            (true, true) => ((self.left.soc_pct as u16 + self.right.soc_pct as u16) / 2) as u8,
            (true, false) => self.left.soc_pct,
            (false, true) => self.right.soc_pct,
            (false, false) => 0,
        }
    }

    /// Lowest cell voltage (mV) across all present batteries (`0` if neither responds).
    #[inline]
    pub const fn min_voltage_mv(&self) -> u16 {
        match (self.left.present, self.right.present) {
            (true, true) => {
                if self.left.voltage_mv <= self.right.voltage_mv {
                    self.left.voltage_mv
                } else {
                    self.right.voltage_mv
                }
            }
            (true, false) => self.left.voltage_mv,
            (false, true) => self.right.voltage_mv,
            (false, false) => 0,
        }
    }

    /// Highest temperature (°C) across all present batteries (`0` if neither responds).
    #[inline]
    pub const fn max_temp_c(&self) -> i8 {
        match (self.left.present, self.right.present) {
            (true, true) => {
                if self.left.temp_c >= self.right.temp_c {
                    self.left.temp_c
                } else {
                    self.right.temp_c
                }
            }
            (true, false) => self.left.temp_c,
            (false, true) => self.right.temp_c,
            (false, false) => 0,
        }
    }

    /// Returns `true` if at least one fuel gauge responded.
    #[inline]
    pub const fn any_present(&self) -> bool {
        self.left.present || self.right.present
    }

    /// Returns `true` if both left and right fuel gauges responded.
    #[inline]
    pub const fn both_present(&self) -> bool {
        self.left.present && self.right.present
    }
}

/// Convert raw MAX17335 `VCell` (`0x1A`, 78.125 uV/LSB) to millivolts without 32-bit overflow.
#[inline]
pub const fn vcell_raw_to_mv(raw: u16) -> u16 {
    (((raw as u64) * 78_125) / 1_000_000) as u16
}

/// Convert raw MAX17335 `PCKP` (`0xDB`, 1.25 mV/LSB) to millivolts.
#[inline]
pub const fn pack_raw_to_mv(raw: u16) -> u16 {
    (((raw as u32) * 5) / 4) as u16
}

/// Read a single `MAX17335` fuel gauge via an abstract 16-bit LE register reader.
///
/// Reads `RepSOC` (`0x06`), `Temp` (`0x1B`, falling back to `0x08` when `0x1B == 0` for
/// Renode `BoardI2cDevices.cs` compatibility), `VCell` (`0x1A`), and `PCKP` (`0xDB`).
fn read_fuel_gauge_with<E>(
    mut read_word: impl FnMut(u8) -> Result<u16, E>,
) -> Result<BatteryReading, E> {
    let raw_soc = read_word(MAX17335_REG_REP_SOC)?;
    let raw_temp_1b = read_word(MAX17335_REG_TEMP)?;
    let raw_temp = if raw_temp_1b != 0 {
        raw_temp_1b
    } else {
        read_word(MAX17335_REG_TEMP_FALLBACK)?
    };
    let raw_vcell = read_word(MAX17335_REG_VCELL)?;
    let raw_pack = read_word(MAX17335_REG_PACK_V)?;

    let soc_pct = (raw_soc >> 8).min(100) as u8;
    let temp_c = ((raw_temp as i16) >> 8) as i8;
    let vcell_mv = vcell_raw_to_mv(raw_vcell);
    let pack_mv = pack_raw_to_mv(raw_pack);
    let voltage_mv = if vcell_mv != 0 { vcell_mv } else { pack_mv };

    Ok(BatteryReading {
        soc_pct,
        voltage_mv,
        pack_voltage_mv: pack_mv,
        temp_c,
        present: true,
    })
}

/// Read a single `MAX17335` fuel gauge at `addr` (`0x36` left or `0x76` right) on `I2cBus::Bus0`.
pub fn read_fuel_gauge(i2c: &BesI2c, addr: u8) -> Result<BatteryReading, I2cError> {
    read_fuel_gauge_with(|reg| i2c.read_reg_u16_le(addr, reg))
}

/// Read both left (`0x36`) and right (`0x76`) MAX17335 fuel gauges on `i2c0`,
/// marking any non-responding gauge as `present: false`.
pub fn read_dual_batteries(i2c0: &BesI2c) -> DualBatteryStatus {
    let left = read_fuel_gauge(i2c0, i2c_addr::GAUGE_LEFT_MAX17335).unwrap_or_default();
    let right = read_fuel_gauge(i2c0, i2c_addr::GAUGE_RIGHT_MAX17335).unwrap_or_default();
    DualBatteryStatus { left, right }
}

/// Decoded charging phase from the `SC8315` charger status register.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub enum ChargeState {
    #[default]
    NotCharging,
    PreCharge,
    FastCharge,
    ChargeDone,
}

/// Snapshot of `SC8315` charger status.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ChargerStatus {
    pub present: bool,
    pub vbus_attached: bool,
    pub state: ChargeState,
    pub part_id: u8,
    pub raw_status: u8,
    pub raw_fault: u8,
}

/// Driver for the `SC8315` switching battery charger (`0x6B` on `I2cBus::Bus2` or `I2cBus::Bus1`).
#[derive(Debug, Clone, Copy)]
pub struct ChargerDriver {
    bus: I2cBus,
    addr: u8,
    part_id: u8,
}

impl ChargerDriver {
    /// Probe the `SC8315` charger at `0x6B` on a specific I2C bus.
    /// Returns `None` cleanly if unpopulated (e.g., in Renode).
    pub fn probe_on(i2c: &BesI2c, bus: I2cBus) -> Option<Self> {
        let addr = i2c_addr::CHARGER_SC8315;
        let part_id = i2c.read_reg(addr, SC8315_REG_PART_INFO).ok()?;
        Some(Self { bus, addr, part_id })
    }

    /// Probe `SC8315` (`0x6B`) on `I2cBus::Bus2` first, then optionally fallback to `I2cBus::Bus1`.
    /// Returns `None` gracefully if absent on both buses.
    pub fn probe(i2c2: &BesI2c, i2c1: Option<&BesI2c>) -> Option<Self> {
        if let Some(drv) = Self::probe_on(i2c2, I2cBus::Bus2) {
            return Some(drv);
        }
        if let Some(bus1) = i2c1 {
            return Self::probe_on(bus1, I2cBus::Bus1);
        }
        None
    }

    /// Which I2C bus the charger was detected on (`Bus2` or `Bus1`).
    #[inline]
    pub const fn bus(&self) -> I2cBus {
        self.bus
    }

    /// Cached part-info register (`0x0B`) read at probe time.
    #[inline]
    pub const fn part_id(&self) -> u8 {
        self.part_id
    }

    /// Read live charging status and fault flags using the `BesI2c` matching `self.bus()`.
    pub fn read_status(&self, i2c: &BesI2c) -> Result<ChargerStatus, I2cError> {
        let raw_status = i2c.read_reg(self.addr, SC8315_REG_SYS_STATUS)?;
        let raw_fault = i2c.read_reg(self.addr, SC8315_REG_FAULT)?;
        let vbus_attached = (raw_status & 0x04) != 0 || ((raw_status >> 5) & 0x07) != 0;
        let state = match (raw_status >> 3) & 0x03 {
            0 => ChargeState::NotCharging,
            1 => ChargeState::PreCharge,
            2 => ChargeState::FastCharge,
            _ => ChargeState::ChargeDone,
        };
        Ok(ChargerStatus {
            present: true,
            vbus_attached,
            state,
            part_id: self.part_id,
            raw_status,
            raw_fault,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn max17335_reads_0x1a_vcell_and_0x1b_temp_on_real_silicon() {
        // Real MAX17335 register map:
        // - 0x06 RepSOC = 87%
        // - 0x08 MaxMinVolt (garbage if read as Temp, e.g. -30C = 0xE200)
        // - 0x09 MaxMinCurr (garbage if read as VCell, e.g. 9228 -> 721 mV)
        // - 0x1A VCell = 52480 -> 4100 mV
        // - 0x1B Temp = 29°C
        // - 0xDB PCKP = 3280 -> 4100 mV
        let mut fallback_read = false;
        let reading = read_fuel_gauge_with(|reg| -> Result<u16, ()> {
            Ok(match reg {
                0x06 => 87u16 << 8,
                0x08 => {
                    fallback_read = true;
                    (-30i16 as u16) << 8
                }
                0x09 => 9228,
                0x1A => 52_480,
                0x1B => 29u16 << 8,
                0xDB => 3_280,
                _ => 0,
            })
        })
        .expect("real silicon read succeeds");

        assert!(!fallback_read, "0x08 fallback must not be read when 0x1B is non-zero");
        assert!(reading.present);
        assert_eq!(reading.soc_pct, 87);
        assert_eq!(reading.voltage_mv, 4100);
        assert_eq!(reading.pack_voltage_mv, 4100);
        assert_eq!(reading.temp_c, 29);

        // Verify signed negative temperatures in 0x1B decode cleanly (-5°C = 0xFB00).
        let cold = read_fuel_gauge_with(|reg| -> Result<u16, ()> {
            Ok(match reg {
                0x06 => 50u16 << 8,
                0x1A => 49_920, // 3900 mV
                0x1B => ((-5i8) as u8 as u16) << 8,
                0xDB => 3_120,
                _ => 0,
            })
        })
        .expect("cold temp read succeeds");
        assert_eq!(cold.temp_c, -5);
        assert_eq!(cold.voltage_mv, 3900);
    }

    #[test]
    fn max17335_falls_back_to_0x08_temp_when_0x1b_is_zero_for_renode() {
        // Matches `emulator/platform/BoardI2cDevices.cs`:
        // 0x06 = 82<<8, 0x08 = 25<<8, 0x1A = 51200 (4000 mV), 0x1B = 0, 0xDB = 3200 (4000 mV).
        let reading = read_fuel_gauge_with(|reg| -> Result<u16, ()> {
            Ok(match reg {
                0x06 => 82u16 << 8,
                0x08 => 25u16 << 8,
                0x1A => 51_200,
                0x1B => 0,
                0xDB => 3_200,
                _ => 0,
            })
        })
        .expect("renode fallback read succeeds");

        assert_eq!(reading.soc_pct, 82);
        assert_eq!(reading.voltage_mv, 4000);
        assert_eq!(reading.pack_voltage_mv, 4000);
        assert_eq!(reading.temp_c, 25);

        // If 0x1A VCell is 0, fall back to 0xDB PackV.
        let pack_fallback = read_fuel_gauge_with(|reg| -> Result<u16, ()> {
            Ok(match reg {
                0x06 => 75u16 << 8,
                0x1A => 0,
                0x1B => 26u16 << 8,
                0xDB => 3_100, // 3875 mV
                _ => 0,
            })
        })
        .expect("pack fallback read succeeds");
        assert_eq!(pack_fallback.voltage_mv, 3875);
        assert_eq!(pack_fallback.pack_voltage_mv, 3875);
    }
}
