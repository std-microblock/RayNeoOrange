//! Hardware 6-axis IMU drivers (TDK ICM45608 & ST LSM6DSR/LSM6DSO) on BEST1700 I2C,
//! plus a physically consistent `SimulatedMotionSource` fallback / test injector.

use core::f32::consts::PI;
use libm::{cosf, sinf};
use orange_hal::i2c::{BesI2c, I2cBus, I2cError};
use orange_pac::i2c_addr::{IMU_ST_LSM6DSR, IMU_TDK_ICM45608};

// --- TDK ICM45608 registers (7-bit address 0x68) ---
// Bitfields verified against TDK ICM-45608 / ICM-45605 / ICM-456xx datasheet (DS-000595):
// - ACCEL_CONFIG0 (0x1B): [6:4] ACCEL_UI_FS_SEL (1=±16g, 2=±8g, 3=±4g, 4=±2g),
//                         [3:0] ACCEL_ODR       (7=400Hz, 8=200Hz, 9=100Hz, A=50Hz, B=25Hz)
// - GYRO_CONFIG0  (0x1C): [7:4] GYRO_UI_FS_SEL  (1=±2000dps, 2=±1000dps, 3=±500dps, 4=±250dps),
//                         [3:0] GYRO_ODR        (7=400Hz, 8=200Hz, 9=100Hz, A=50Hz, B=25Hz)
// - PWR_MGMT0     (0x10): [3:2] GYRO_MODE (10=LP, 11=LN), [1:0] ACCEL_MODE (10=LP, 11=LN)
// - IREG_ADDR     (0x7C..=0x7D) + IREG_DATA (0x7E): 16-bit indirect register window
// - REG_MISC2     (0x7F): [1] SOFT_RST (1=soft reset, self-clearing), [0] IREG_DONE (1=ready)
// - IPREG_TOP1::SREG_CTRL (indirect 0xA200 + 0x67 = 0xA267):
//                         [1] SREG_DATA_ENDIAN_SEL (0=little-endian POR default, 1=big-endian)
const ICM_REG_DATA_START: u8 = 0x00; // 0x00..=0x05 accel LE, 0x06..=0x0B gyro LE
const ICM_REG_PWR_MGMT0: u8 = 0x10;
const ICM_REG_ACCEL_CONFIG0: u8 = 0x1B;
const ICM_REG_GYRO_CONFIG0: u8 = 0x1C;
const ICM_REG_DMP_EXT_SEN_ODR_CFG: u8 = 0x27;
const ICM_REG_EDMP_APEX_EN0: u8 = 0x29;
const ICM_REG_EDMP_APEX_EN1: u8 = 0x2A;
const ICM_REG_INT_APEX_STATUS0: u8 = 0x3B;
const ICM_REG_WHO_AM_I: u8 = 0x72;
const ICM_REG_HOST_MSG: u8 = 0x73;
const ICM_REG_IREG_ADDR_15_8: u8 = 0x7C; // Followed by 0x7D (IREG_ADDR_7_0) in burst writes
const ICM_REG_IREG_DATA: u8 = 0x7E;
const ICM_REG_MISC2: u8 = 0x7F;

// Indirect registers (verified against tdk-invn-oss/motion.arduino.ICM45608 inv_imu_regmap_le.h)
const ICM_IREG_EDMP_PRGRM_IRQ0_0: u16 = 0xA24F;
const ICM_IREG_EDMP_SP_START_ADDR: u16 = 0xA255;
const ICM_IPREG_TOP1_BASE: u16 = 0xA200;
const ICM_IPREG_TOP1_SREG_CTRL_OFFSET: u16 = 0x0067;
const ICM_IREG_SREG_CTRL: u16 = ICM_IPREG_TOP1_BASE + ICM_IPREG_TOP1_SREG_CTRL_OFFSET; // 0xA267
const ICM_IREG_STATUS_MASK_PIN_0_7: u16 = 0xA271;
const ICM_IREG_STATUS_MASK_PIN_8_15: u16 = 0xA272;
const ICM_IREG_STATUS_MASK_PIN_16_23: u16 = 0xA273;
const ICM_IREG_IPREG_MISC: u16 = 0xA297;
const ICM_IREG_FIFO_SRAM_SLEEP: u16 = 0xA2A7;
const ICM_IREG_IPREG_SYS2_REG_131: u16 = 0xA583;
const ICM_SREG_DATA_ENDIAN_SEL: u8 = 1 << 1; // Bit 1: 0 = Little-Endian, 1 = Big-Endian

// ICM-45608 eDMP ROM/SRAM & APEX Tap constants (inv_imu_edmp_defs.h / inv_imu_edmp_memmap.h)
const ICM_EDMP_RAM_BASE: u16 = 0x0000;
const ICM_EDMP_ROM_BASE: u16 = 0x4000;
const ICM_EDMP_ROM_DATA_SIZE: u16 = 0x1800;
const ICM_EDMP_APEX_STACK_END: u16 = 0x0200;

const ICM_EDMP_APEX_ODR_400_HZ: u8 = 0x04;
const ICM_EDMP_APEX_EN0_TAP_EN: u8 = 1 << 0;
const ICM_EDMP_APEX_EN1_INIT_EN: u8 = 1 << 1;
const ICM_EDMP_APEX_EN1_EDMP_ENABLE: u8 = 1 << 6;
const ICM_INT_APEX_STATUS0_TAP_DET: u8 = 1 << 0;
const ICM_REG_HOST_MSG_ON_DEMAND_EN: u8 = 1 << 5;
const ICM_IPREG_MISC_EDMP_IDLE: u8 = 1 << 1;
const ICM_ACCEL_UI_LPFBW_DIV_4: u8 = 0x01;
const ICM_EDMP_INT_SRC_ACCEL_DRDY: u8 = 0x01;
const ICM_EDMP_INT_SRC_GYRO_DRDY: u8 = 0x02;
const ICM_EDMP_INT_SRC_ON_DEMAND: u8 = 0x20;

const ICM_EDMP_ONDEMAND_STATIC_SERVICE_REQ: u16 = 0x0118;
const ICM_EDMP_ONDEMAND_MEMSET_ADDR: u16 = 0x011C;
const ICM_EDMP_ONDEMAND_MEMSET_VALUE: u16 = 0x011E;
const ICM_EDMP_ONDEMAND_MEMSET_SIZE: u16 = 0x0120;
const ICM_EDMP_ONDEMAND_ENABLE_MEMSET: u32 = 0x01;

const ICM_EDMP_TAP_MIN_JERK: u16 = 0x0230;
const ICM_EDMP_TAP_TMAX: u16 = 0x0232;
const ICM_EDMP_TAP_TMIN: u16 = 0x0234;
const ICM_EDMP_TAP_SMUDGE_REJECT_THR: u16 = 0x0235;
const ICM_EDMP_TAP_MAX_PEAK_TOL: u16 = 0x0236;
const ICM_EDMP_TAP_TAVG: u16 = 0x0237;
const ICM_EDMP_TAP_ODR: u16 = 0x0238;
const ICM_EDMP_TAP_MAX: u16 = 0x0239;
const ICM_EDMP_TAP_MIN: u16 = 0x023A;
const ICM_EDMP_TAP_NUM: u16 = 0x0007;
const ICM_EDMP_TAP_AXIS: u16 = 0x0008;
const ICM_EDMP_TAP_DIR: u16 = 0x0009;

const ICM_TAP_TMAX_400HZ: u16 = 198;
const ICM_TAP_TMIN_400HZ: u8 = 66;
const ICM_TAP_SMUDGE_REJECT_THR_400HZ: u8 = 34;
const ICM_TAP_MAX_PEAK_TOL_25PCT: u8 = 2;
const ICM_TAP_TAVG_8: u8 = 8;
const ICM_TAP_ODR_400HZ: u8 = 1;

const ICM_WHO_AM_I_EXPECTED: u8 = 0x81;
const ICM_MISC2_IREG_DONE: u8 = 1 << 0; // Bit 0: 1 = indirect register access complete
const ICM_MISC2_SOFT_RST: u8 = 1 << 1; // Bit 1: 1 = soft reset (self-clearing)
const ICM_ACCEL_CFG_4G_200HZ: u8 = 0x38; // FS=3 (±4g) | ODR=8 (200 Hz)
const ICM_ACCEL_CFG_4G_400HZ: u8 = 0x37; // FS=3 (±4g) | ODR=7 (400 Hz) for APEX Tap
const ICM_GYRO_CFG_1000DPS_200HZ: u8 = 0x28; // FS=2 (±1000 dps) | ODR=8 (200 Hz)
const ICM_PWR_ACCEL_GYRO_LN: u8 = 0x0F; // GYRO=LN (11) | ACCEL=LN (11)

const ICM_SOFT_RESET_DELAY_MS: u32 = 2; // DS-000595: soft reset settles in <= 1 ms
const ICM_GYRO_STARTUP_SETTLE_MS: u32 = 35; // DS-000595: MEMS gyro PLL startup settle time
const ICM_IREG_GAP_US: u32 = 10; // DS-000595: >= 4 us minimum gap between IREG accesses

const ICM_ACCEL_LSB_PER_G: f32 = 8_192.0; // ±4g -> 32768 / 4 = 8192 LSB/g
const ICM_GYRO_LSB_PER_DPS: f32 = 32.8; // ±1000 dps -> 32.8 LSB/dps

/// Raw ICM-456xx invalid / data-not-ready sentinel (`-32768` / `0x8000`).
///
/// Per TDK DS-000595, ICM-45608 reports `i16::MIN` (`0x8000`) on sensor axes before valid
/// data is ready or during power-mode startup transitions.
pub const ICM_INVALID_SAMPLE_SENTINEL: i16 = i16::MIN;

// --- ST LSM6DSR / LSM6DSO registers (7-bit address 0x6A) ---
// Bitfields verified against ST LSM6DSR / LSM6DSO datasheet (XL_FS_MODE = 0):
// - CTRL1_XL (0x10): [7:4] ODR_XL (0x50 = 208 Hz), [3:2] FS_XL (00=±2g, 01=±16g, 10=±4g, 11=±8g)
// - CTRL2_G  (0x11): [7:4] ODR_G  (0x50 = 208 Hz), [3:2] FS_G  (00=±250, 01=±500, 10=±1000, 11=±2000 dps)
const LSM_REG_WHO_AM_I: u8 = 0x0F;
const LSM_REG_CTRL1_XL: u8 = 0x10;
const LSM_REG_CTRL2_G: u8 = 0x11;
const LSM_REG_CTRL3_C: u8 = 0x12;
const LSM_REG_TAP_SRC: u8 = 0x1C;
const LSM_REG_DATA_START: u8 = 0x22; // 0x22..=0x27 gyro LE, 0x28..=0x2D accel LE
const LSM_REG_TAP_CFG0: u8 = 0x56;
const LSM_REG_TAP_CFG2: u8 = 0x58;
const LSM_REG_TAP_THS_6D: u8 = 0x59;
const LSM_REG_INT_DUR2: u8 = 0x5A;
const LSM_REG_WAKE_UP_THS: u8 = 0x5B;

const LSM_CTRL1_XL_208HZ_4G: u8 = 0x58; // 208 Hz (0x50) | ±4g (0x08)
const LSM_CTRL1_XL_416HZ_4G: u8 = 0x68; // 416 Hz (0x60) | ±4g (0x08) for hardware tap
const LSM_CTRL2_G_208HZ_1000DPS: u8 = 0x58; // 208 Hz (0x50) | ±1000 dps (0x08)
const LSM_CTRL3_C_BDU_IF_INC: u8 = 0x44; // BDU | IF_INC
const LSM_TAP_CFG0_ENABLE_XYZ: u8 = 0x0E; // TAP_X_EN | TAP_Y_EN | TAP_Z_EN
const LSM_TAP_CFG2_INTERRUPTS_EN: u8 = 0x80; // INTERRUPTS_ENABLE
const LSM_INT_DUR2_DEFAULT: u8 = 0x7F;
const LSM_TAP_SRC_SINGLE: u8 = 0x20;
const LSM_TAP_SRC_DOUBLE: u8 = 0x10;
const LSM_TAP_SRC_SIGN_NEG: u8 = 0x08;
const LSM_TAP_SRC_X: u8 = 0x04;
const LSM_TAP_SRC_Y: u8 = 0x02;
const LSM_TAP_SRC_Z: u8 = 0x01;

const LSM_GYRO_DPS_PER_LSB: f32 = 0.035; // 35 mdps/LSB at ±1000 dps
const LSM_ACCEL_G_PER_LSB: f32 = 0.000_122; // 0.122 mg/LSB at ±4g

const DEG_TO_RAD: f32 = PI / 180.0;

#[cfg(target_arch = "arm")]
#[inline]
fn driver_now_us() -> u64 {
    orange_hal::time::now_us()
}

#[cfg(not(target_arch = "arm"))]
#[inline]
fn driver_now_us() -> u64 {
    0
}

#[cfg(target_arch = "arm")]
#[inline]
fn driver_delay_ms(ms: u32) {
    orange_hal::time::delay_ms(ms);
}

#[cfg(not(target_arch = "arm"))]
#[inline]
fn driver_delay_ms(_ms: u32) {}

#[cfg(target_arch = "arm")]
#[inline]
fn driver_delay_us(us: u32) {
    orange_hal::time::delay_us(us);
}

#[cfg(not(target_arch = "arm"))]
#[inline]
fn driver_delay_us(_us: u32) {}

/// Error returned when sampling a hardware IMU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImuError {
    /// Underlying I2C bus transaction failed (NACK, timeout, or invalid bus).
    I2c(I2cError),
    /// Sensor returned an invalid / not-ready sample (e.g. ICM-456xx `i16::MIN` / `0x8000` sentinel).
    DataNotReady,
}

impl From<I2cError> for ImuError {
    #[inline]
    fn from(err: I2cError) -> Self {
        Self::I2c(err)
    }
}

/// Clear `SREG_DATA_ENDIAN_SEL` (bit 1) in ICM-45608 `IPREG_TOP1::SREG_CTRL` (`0xA267`)
/// to enforce little-endian sensor data registers while preserving all other bits.
#[inline]
pub const fn icm_sreg_ctrl_little_endian(current: u8) -> u8 {
    current & !ICM_SREG_DATA_ENDIAN_SEL
}

/// Decode a 12-byte little-endian ICM-45608 sensor burst (`0x00..=0x0B`: accel XYZ then gyro XYZ)
/// configured at `±4g` (`8192 LSB/g`) and `±1000 dps` (`32.8 LSB/dps`).
///
/// Rejects any frame where ANY accelerometer or gyroscope axis equals [`ICM_INVALID_SAMPLE_SENTINEL`]
/// (`i16::MIN` / `-32768` / `0x8000`), returning `Err(ImuError::DataNotReady)` instead of feeding
/// `-4.0 g` / `-999 dps` garbage into `SpatialStabilizer` or `GestureEngine`.
pub fn decode_icm45608_sample(buf: &[u8; 12], timestamp_us: u64) -> Result<RawImuSample, ImuError> {
    let raw_ax = i16::from_le_bytes([buf[0], buf[1]]);
    let raw_ay = i16::from_le_bytes([buf[2], buf[3]]);
    let raw_az = i16::from_le_bytes([buf[4], buf[5]]);
    let raw_gx = i16::from_le_bytes([buf[6], buf[7]]);
    let raw_gy = i16::from_le_bytes([buf[8], buf[9]]);
    let raw_gz = i16::from_le_bytes([buf[10], buf[11]]);

    if raw_ax == ICM_INVALID_SAMPLE_SENTINEL
        || raw_ay == ICM_INVALID_SAMPLE_SENTINEL
        || raw_az == ICM_INVALID_SAMPLE_SENTINEL
        || raw_gx == ICM_INVALID_SAMPLE_SENTINEL
        || raw_gy == ICM_INVALID_SAMPLE_SENTINEL
        || raw_gz == ICM_INVALID_SAMPLE_SENTINEL
    {
        return Err(ImuError::DataNotReady);
    }

    Ok(RawImuSample {
        ax_g: raw_ax as f32 / ICM_ACCEL_LSB_PER_G,
        ay_g: raw_ay as f32 / ICM_ACCEL_LSB_PER_G,
        az_g: raw_az as f32 / ICM_ACCEL_LSB_PER_G,
        gx_dps: raw_gx as f32 / ICM_GYRO_LSB_PER_DPS,
        gy_dps: raw_gy as f32 / ICM_GYRO_LSB_PER_DPS,
        gz_dps: raw_gz as f32 / ICM_GYRO_LSB_PER_DPS,
        timestamp_us,
    })
}

trait IcmBus {
    fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError>;
    fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError>;
    fn write(&self, addr: u8, bytes: &[u8]) -> Result<(), I2cError>;
}

impl IcmBus for BesI2c {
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

fn icm_wait_ireg_done<B: IcmBus>(i2c: &B) -> Result<(), I2cError> {
    for _ in 0..16 {
        let misc2 = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_MISC2)?;
        if (misc2 & ICM_MISC2_IREG_DONE) != 0 {
            return Ok(());
        }
        driver_delay_us(ICM_IREG_GAP_US);
    }
    Ok(())
}

fn icm_read_ireg<B: IcmBus>(i2c: &B, ireg_addr: u16) -> Result<u8, I2cError> {
    icm_wait_ireg_done(i2c)?;
    let [hi, lo] = ireg_addr.to_be_bytes();
    // DS-000595: burst-writing IREG_ADDR_15_8 + IREG_ADDR_7_0 triggers read pre-fetch.
    i2c.write(IMU_TDK_ICM45608, &[ICM_REG_IREG_ADDR_15_8, hi, lo])?;
    driver_delay_us(ICM_IREG_GAP_US);
    icm_wait_ireg_done(i2c)?;
    let val = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_IREG_DATA)?;
    driver_delay_us(ICM_IREG_GAP_US);
    Ok(val)
}

fn icm_write_ireg<B: IcmBus>(i2c: &B, ireg_addr: u16, val: u8) -> Result<(), I2cError> {
    icm_wait_ireg_done(i2c)?;
    let [hi, lo] = ireg_addr.to_be_bytes();
    // DS-000595: single burst write of IREG_ADDR_15_8, IREG_ADDR_7_0, and IREG_DATA
    // commits directly without triggering an intermediate read pre-fetch.
    i2c.write(IMU_TDK_ICM45608, &[ICM_REG_IREG_ADDR_15_8, hi, lo, val])?;
    driver_delay_us(ICM_IREG_GAP_US);
    icm_wait_ireg_done(i2c)?;
    Ok(())
}

fn icm_write_ireg_bytes<B: IcmBus>(i2c: &B, ireg_addr: u16, data: &[u8]) -> Result<(), I2cError> {
    if data.is_empty() {
        return Ok(());
    }
    icm_wait_ireg_done(i2c)?;
    let [hi, lo] = ireg_addr.to_be_bytes();
    i2c.write(IMU_TDK_ICM45608, &[ICM_REG_IREG_ADDR_15_8, hi, lo, data[0]])?;
    driver_delay_us(ICM_IREG_GAP_US);
    for &b in &data[1..] {
        i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_IREG_DATA, b)?;
        driver_delay_us(ICM_IREG_GAP_US);
    }
    icm_wait_ireg_done(i2c)?;
    Ok(())
}

fn icm_edmp_wait_idle<B: IcmBus>(i2c: &B) -> Result<(), I2cError> {
    for _ in 0..200 {
        let misc = icm_read_ireg(i2c, ICM_IREG_IPREG_MISC)?;
        if (misc & ICM_IPREG_MISC_EDMP_IDLE) != 0 {
            return Ok(());
        }
        driver_delay_us(100);
    }
    Err(I2cError::Timeout)
}

/// Map UI tap sensitivity level (`0 = Low`, `1 = Medium`, `2 = High`) to ICM-45608
/// `EDMP_TAP_MIN_JERK` (1 LSB = `1g / 4096`).
#[inline]
pub const fn icm_tap_min_jerk_for_sensitivity(level: u8) -> u16 {
    match level {
        0 => 3_277, // ~0.80 g (anti-false-trigger)
        2 => 1_229, // ~0.30 g (sensitive)
        _ => 1_843, // ~0.45 g (default)
    }
}

/// Map UI tap sensitivity level (`0 = Low`, `1 = Medium`, `2 = High`) to ST LSM6DSR/O
/// `TAP_THS_6D` threshold field (`±4g` full scale).
#[inline]
pub const fn lsm_tap_threshold_for_sensitivity(level: u8) -> u8 {
    match level {
        0 => 0x07, // ~0.875 g
        2 => 0x03, // ~0.375 g
        _ => 0x04, // ~0.500 g
    }
}

/// Enable TDK ICM-45608 on-chip APEX/eDMP single-tap detection at 400 Hz accel ODR.
///
/// Follows the official `inv_imu_edmp_init` + `inv_imu_edmp_set_tap_parameters` +
/// `inv_imu_edmp_enable_tap` + `inv_imu_edmp_enable` sequence from `tdk-invn-oss/motion.arduino.ICM45608`.
fn init_icm45608_apex_tap_bus<B: IcmBus>(i2c: &B, sensitivity: u8) -> Result<(), I2cError> {
    // Ensure eDMP is off before reconfiguring.
    let en1 = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN1)?;
    if (en1 & ICM_EDMP_APEX_EN1_EDMP_ENABLE) != 0 {
        i2c.write_reg(
            IMU_TDK_ICM45608,
            ICM_REG_EDMP_APEX_EN1,
            en1 & !ICM_EDMP_APEX_EN1_EDMP_ENABLE,
        )?;
        icm_edmp_wait_idle(i2c)?;
    }

    // Configure accel ODR = 400 Hz (±4g), LPF BW = ODR/4, APEX ODR = 400 Hz.
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_ACCEL_CONFIG0,
        ICM_ACCEL_CFG_4G_400HZ,
    )?;
    let sys2 = icm_read_ireg(i2c, ICM_IREG_IPREG_SYS2_REG_131)?;
    icm_write_ireg(
        i2c,
        ICM_IREG_IPREG_SYS2_REG_131,
        (sys2 & !0x07) | ICM_ACCEL_UI_LPFBW_DIV_4,
    )?;
    let odr_cfg = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_DMP_EXT_SEN_ODR_CFG)?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_DMP_EXT_SEN_ODR_CFG,
        (odr_cfg & !0x07) | ICM_EDMP_APEX_ODR_400_HZ,
    )?;

    // 1. Configure eDMP IRQ handler ROM entry points (IRQ0..IRQ2) and stack pointer.
    let irq0 = ICM_EDMP_ROM_BASE.to_le_bytes();
    let irq1 = (ICM_EDMP_ROM_BASE + 0x04).to_le_bytes();
    let irq2 = (ICM_EDMP_ROM_BASE + 0x08).to_le_bytes();
    icm_write_ireg_bytes(
        i2c,
        ICM_IREG_EDMP_PRGRM_IRQ0_0,
        &[irq0[0], irq0[1], irq1[0], irq1[1], irq2[0], irq2[1]],
    )?;
    icm_write_ireg(
        i2c,
        ICM_IREG_EDMP_SP_START_ADDR,
        (ICM_EDMP_APEX_STACK_END >> 8) as u8,
    )?;

    // 2. Power up shared SRAM (`fifo_gsleep_shared_sram = 0x03`).
    let sram_sleep = icm_read_ireg(i2c, ICM_IREG_FIFO_SRAM_SLEEP)?;
    icm_write_ireg(i2c, ICM_IREG_FIFO_SRAM_SLEEP, (sram_sleep & !0x03) | 0x03)?;

    // 3. Clear eDMP SRAM (`0x0000..0x1800`) using the built-in ROM memset service.
    let req = ICM_EDMP_ONDEMAND_ENABLE_MEMSET.to_le_bytes();
    let addr = ICM_EDMP_RAM_BASE.to_le_bytes();
    let size = ICM_EDMP_ROM_DATA_SIZE.to_le_bytes();
    icm_write_ireg_bytes(i2c, ICM_EDMP_ONDEMAND_STATIC_SERVICE_REQ, &req)?;
    icm_write_ireg_bytes(i2c, ICM_EDMP_ONDEMAND_MEMSET_ADDR, &addr)?;
    icm_write_ireg(i2c, ICM_EDMP_ONDEMAND_MEMSET_VALUE, 0)?;
    icm_write_ireg_bytes(i2c, ICM_EDMP_ONDEMAND_MEMSET_SIZE, &size)?;

    let m2 = icm_read_ireg(i2c, ICM_IREG_STATUS_MASK_PIN_16_23)?;
    icm_write_ireg(
        i2c,
        ICM_IREG_STATUS_MASK_PIN_16_23,
        m2 & !ICM_EDMP_INT_SRC_ON_DEMAND,
    )?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_EDMP_APEX_EN1,
        ICM_EDMP_APEX_EN1_EDMP_ENABLE,
    )?;
    let hm = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_HOST_MSG)?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_HOST_MSG,
        hm | ICM_REG_HOST_MSG_ON_DEMAND_EN,
    )?;
    driver_delay_us(200);
    icm_edmp_wait_idle(i2c)?;
    let m2 = icm_read_ireg(i2c, ICM_IREG_STATUS_MASK_PIN_16_23)?;
    icm_write_ireg(
        i2c,
        ICM_IREG_STATUS_MASK_PIN_16_23,
        m2 | ICM_EDMP_INT_SRC_ON_DEMAND,
    )?;
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN0, 0)?;
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN1, 0)?;

    // 4. Recompute eDMP decimation for 400 Hz APEX ODR.
    icm_write_ireg(i2c, ICM_IREG_STATUS_MASK_PIN_0_7, 0x3F)?;
    icm_write_ireg(i2c, ICM_IREG_STATUS_MASK_PIN_8_15, 0x3F)?;
    icm_write_ireg(i2c, ICM_IREG_STATUS_MASK_PIN_16_23, 0x3F)?;
    icm_write_ireg(
        i2c,
        ICM_IREG_STATUS_MASK_PIN_8_15,
        0x3F & !ICM_EDMP_INT_SRC_ON_DEMAND,
    )?;
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN0, 0)?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_EDMP_APEX_EN1,
        ICM_EDMP_APEX_EN1_INIT_EN | ICM_EDMP_APEX_EN1_EDMP_ENABLE,
    )?;
    let hm = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_HOST_MSG)?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_HOST_MSG,
        hm | ICM_REG_HOST_MSG_ON_DEMAND_EN,
    )?;
    driver_delay_us(200);
    icm_edmp_wait_idle(i2c)?;
    icm_write_ireg(i2c, ICM_IREG_STATUS_MASK_PIN_8_15, 0x3F)?;
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN0, 0)?;
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN1, 0)?;
    icm_write_ireg(
        i2c,
        ICM_IREG_STATUS_MASK_PIN_0_7,
        0x3F & !(ICM_EDMP_INT_SRC_ACCEL_DRDY | ICM_EDMP_INT_SRC_GYRO_DRDY),
    )?;

    // 5. Write tuned single-tap parameters into eDMP SRAM.
    let min_jerk = icm_tap_min_jerk_for_sensitivity(sensitivity).to_le_bytes();
    let tmax = ICM_TAP_TMAX_400HZ.to_le_bytes();
    icm_write_ireg_bytes(i2c, ICM_EDMP_TAP_MIN_JERK, &min_jerk)?;
    icm_write_ireg_bytes(i2c, ICM_EDMP_TAP_TMAX, &tmax)?;
    icm_write_ireg(i2c, ICM_EDMP_TAP_TMIN, ICM_TAP_TMIN_400HZ)?;
    icm_write_ireg(
        i2c,
        ICM_EDMP_TAP_SMUDGE_REJECT_THR,
        ICM_TAP_SMUDGE_REJECT_THR_400HZ,
    )?;
    icm_write_ireg(i2c, ICM_EDMP_TAP_MAX_PEAK_TOL, ICM_TAP_MAX_PEAK_TOL_25PCT)?;
    icm_write_ireg(i2c, ICM_EDMP_TAP_TAVG, ICM_TAP_TAVG_8)?;
    icm_write_ireg(i2c, ICM_EDMP_TAP_ODR, ICM_TAP_ODR_400HZ)?;
    icm_write_ireg(i2c, ICM_EDMP_TAP_MAX, 1)?;
    icm_write_ireg(i2c, ICM_EDMP_TAP_MIN, 1)?;

    // 6. Enable APEX TAP engine and start eDMP.
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_EDMP_APEX_EN0,
        ICM_EDMP_APEX_EN0_TAP_EN,
    )?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_EDMP_APEX_EN1,
        ICM_EDMP_APEX_EN1_EDMP_ENABLE,
    )?;
    Ok(())
}

/// Default debounce cooldown (us) for hardware IMU tap events (`320 ms`), matching
/// `GestureConfig::default().tap_cooldown_us` so a single temple flick and its mechanical
/// rebound never emit duplicate `TempleTap` actions.
pub const HW_TAP_COOLDOWN_US: u64 = 320_000;

/// Event emitted by the IMU's on-chip hardware tap detector (ICM-45608 APEX / LSM6DSR/O Tap).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareTapEvent {
    /// Number of taps detected (`1` = single, `2` = double, `3` = triple).
    pub count: u8,
    /// Primary impact axis in the raw **sensor** frame (`0` = X, `1` = Y, `2` = Z).
    pub axis: u8,
    /// `true` for positive direction along `axis`, `false` for negative direction.
    pub positive: bool,
}

/// Leading-edge cooldown debouncer for hardware IMU tap interrupts (`ICM-45608` APEX /
/// `LSM6DSR/O` Tap).
///
/// Always poll and clear the hardware tap status register first, then pass the timestamp to
/// [`accept`](Self::accept): the first tap fires immediately (zero latency), while any
/// mechanical rebound / secondary impulse within `cooldown_us` (default `320 ms`) is
/// suppressed without leaving stale latched flags in the sensor.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct HardwareTapDebouncer {
    cooldown_us: u64,
    last_accepted_us: Option<u64>,
}

impl Default for HardwareTapDebouncer {
    fn default() -> Self {
        Self::new(HW_TAP_COOLDOWN_US)
    }
}

impl HardwareTapDebouncer {
    /// Construct a new debouncer with the specified cooldown window in microseconds.
    #[inline]
    pub const fn new(cooldown_us: u64) -> Self {
        Self {
            cooldown_us,
            last_accepted_us: None,
        }
    }

    /// Configured cooldown window in microseconds.
    #[inline]
    pub const fn cooldown_us(&self) -> u64 {
        self.cooldown_us
    }

    /// Update the cooldown window in microseconds live.
    #[inline]
    pub fn set_cooldown_us(&mut self, cooldown_us: u64) {
        self.cooldown_us = cooldown_us;
    }

    /// Clear any active cooldown latch.
    #[inline]
    pub fn reset(&mut self) {
        self.last_accepted_us = None;
    }

    /// Evaluate a hardware tap detected at `now_us`.
    ///
    /// Returns `true` if the tap is accepted (outside the cooldown window) and arms the
    /// cooldown timer; returns `false` if it should be suppressed as a bounce.
    #[inline]
    pub fn accept(&mut self, now_us: u64) -> bool {
        match self.last_accepted_us {
            Some(prev) if now_us.saturating_sub(prev) < self.cooldown_us => false,
            _ => {
                self.last_accepted_us = Some(now_us);
                true
            }
        }
    }
}

impl HardwareTapEvent {
    /// Short ASCII axis label (`"X"`, `"Y"`, `"Z"`, or `"?"`).
    #[inline]
    pub const fn axis_str(self) -> &'static str {
        match self.axis {
            0 => "X",
            1 => "Y",
            2 => "Z",
            _ => "?",
        }
    }

    /// Sign character (`'+'` for positive, `'-'` for negative).
    #[inline]
    pub const fn sign_char(self) -> char {
        if self.positive { '+' } else { '-' }
    }
}

fn init_icm45608_bus<B: IcmBus>(i2c: &B) -> Result<(), I2cError> {
    // 1. Warm-reboot clean init: soft reset (REG_MISC2 0x7F = 0x02) and wait 2 ms so any
    //    leftover Stock 1.0.8.13 state (FIFO, endianness, ODR/FSR, power mode) is cleared.
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_MISC2, ICM_MISC2_SOFT_RST)?;
    driver_delay_ms(ICM_SOFT_RESET_DELAY_MS);

    // 2. Configure accel (±4g, 200 Hz) and gyro (±1000 dps, 200 Hz) while sensors are off.
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_ACCEL_CONFIG0,
        ICM_ACCEL_CFG_4G_200HZ,
    )?;
    i2c.write_reg(
        IMU_TDK_ICM45608,
        ICM_REG_GYRO_CONFIG0,
        ICM_GYRO_CFG_1000DPS_200HZ,
    )?;

    // 3. Power on Accel + Gyro Low-Noise mode and wait 35 ms for the MEMS gyro PLL to settle
    //    (also ensures internal MCLK/RCOSC is active before indirect IPREG_TOP1 access).
    i2c.write_reg(IMU_TDK_ICM45608, ICM_REG_PWR_MGMT0, ICM_PWR_ACCEL_GYRO_LN)?;
    driver_delay_ms(ICM_GYRO_STARTUP_SETTLE_MS);

    // 4. Explicitly ensure little-endian sensor registers in IPREG_TOP1::SREG_CTRL (0xA267 =
    //    0xA200 + 0x67): clear bit 1 (SREG_DATA_ENDIAN_SEL = 0) while preserving other bits.
    let sreg_ctrl = icm_read_ireg(i2c, ICM_IREG_SREG_CTRL)?;
    icm_write_ireg(
        i2c,
        ICM_IREG_SREG_CTRL,
        icm_sreg_ctrl_little_endian(sreg_ctrl),
    )?;

    Ok(())
}

/// Detected or configured IMU backend.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ImuKind {
    /// TDK ICM45608 at I2C 0x68 (`WHO_AM_I == 0x81`).
    Icm45608,
    /// ST LSM6DSR (`0x6B`) / LSM6DSO (`0x6C`) at I2C 0x6A.
    Lsm6dsr,
    /// Software motion generator / test injector (no hardware IMU required).
    Simulated,
    /// No IMU detected on the probed I2C bus.
    None,
}

impl ImuKind {
    /// Short human-readable label for UART logs and diagnostics.
    #[inline]
    pub const fn as_str(self) -> &'static str {
        match self {
            ImuKind::Icm45608 => "ICM45608",
            ImuKind::Lsm6dsr => "LSM6DSR/O",
            ImuKind::Simulated => "SIMULATED",
            ImuKind::None => "NONE",
        }
    }
}

/// A single 6-axis IMU measurement in physical units.
///
/// Body coordinate frame (right-handed, glasses worn normally):
/// - `+X`: right (out the right temple); `+gx` = pitch UP (nodding chin up)
/// - `+Y`: forward (along optical axis); `+gy` = roll right-ear-down (CW)
/// - `+Z`: up (out the top of the head); `+gz` = yaw LEFT (CCW from above)
///
/// At rest level: `accel ≈ (0, 0, +1.0 g)`, `gyro ≈ (0, 0, 0 dps)`.
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct RawImuSample {
    pub ax_g: f32,
    pub ay_g: f32,
    pub az_g: f32,
    pub gx_dps: f32,
    pub gy_dps: f32,
    pub gz_dps: f32,
    pub timestamp_us: u64,
}

impl RawImuSample {
    /// Construct a sample from 3-element acceleration (g) and angular-rate (dps) arrays.
    #[inline]
    pub const fn from_vectors(accel_g: [f32; 3], gyro_dps: [f32; 3], timestamp_us: u64) -> Self {
        Self {
            ax_g: accel_g[0],
            ay_g: accel_g[1],
            az_g: accel_g[2],
            gx_dps: gyro_dps[0],
            gy_dps: gyro_dps[1],
            gz_dps: gyro_dps[2],
            timestamp_us,
        }
    }

    /// Accelerometer vector `[ax_g, ay_g, az_g]` in g.
    #[inline]
    pub const fn accel_vec(&self) -> [f32; 3] {
        [self.ax_g, self.ay_g, self.az_g]
    }

    /// Gyroscope vector `[gx_dps, gy_dps, gz_dps]` in degrees/sec.
    #[inline]
    pub const fn gyro_vec(&self) -> [f32; 3] {
        [self.gx_dps, self.gy_dps, self.gz_dps]
    }
}

/// Built-in synthetic motion scenarios for `SimulatedMotionSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimMotionProfile {
    /// Level and completely still (`a = [0, 0, 1g]`, `g = [0, 0, 0]`).
    Stationary,
    /// Realistic ~2 Hz walking pitch bob + ~1 Hz subtle yaw sway + slight roll cadence.
    WalkingJitter,
    /// Periodic 8 s demo: walking jitter, then a crisp rising Head-Up nod (>20 deg),
    /// hold, and smooth Head-Down return (exercises both stabilization and HeadUpDetector).
    HeadNodDemo,
    /// Deliberate slow ±25 deg left/right head turns plus light walking tremor
    /// (exercises spring-damped lazy-follow recentering).
    HeadTurnSweep,
    /// Returns the manually injected sample configured via `set_manual_*`.
    Manual,
}

/// Deterministic synthetic gesture motion bursts injectable into `SimulatedMotionSource`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SimGestureBurst {
    /// Crisp right-temple fingertip tap (~20 ms lateral `+X` impulse peaking ~1.65 g,
    /// minimal angular velocity `< 10 dps`).
    TempleTap,
    /// Fast alternating horizontal yaw shake (`+180 / -190 / +165 dps` over 500 ms).
    HeadShake,
    /// Deliberate quick downward-then-upward pitch nod (`0 -> -11.5° -> 0°`,
    /// `-90 dps` down then `+90 dps` up over 400 ms).
    HeadNod,
    /// Crisp rising head-up motion (`0 -> +25°`, hold, smooth return over 1.4 s).
    HeadUp,
    /// Crisp falling head-down motion (`0 -> -25°`, hold, smooth return over 1.4 s).
    HeadDown,
}

impl SimGestureBurst {
    /// Total duration of this synthetic motion burst in microseconds.
    #[inline]
    pub const fn duration_us(self) -> u64 {
        match self {
            SimGestureBurst::TempleTap => 25_000,
            SimGestureBurst::HeadShake => 500_000,
            SimGestureBurst::HeadNod => 400_000,
            SimGestureBurst::HeadUp => 1_400_000,
            SimGestureBurst::HeadDown => 1_400_000,
        }
    }
}

/// Deterministic, physically self-consistent 6-axis IMU simulator and test injector.
///
/// Used as a fallback when no AP-side hardware IMU responds on `I2cBus::Bus1`
/// (e.g. in stock Renode `best1700-ap.repl`) or for deterministic unit/bench tests.
#[derive(Debug, Clone, Copy)]
pub struct SimulatedMotionSource {
    profile: SimMotionProfile,
    origin_us: u64,
    gyro_bias_dps: [f32; 3],
    manual_sample: RawImuSample,
    burst: Option<(SimGestureBurst, u64)>,
}

impl SimulatedMotionSource {
    /// Create a new motion generator anchored at `origin_us`.
    pub const fn new(profile: SimMotionProfile, origin_us: u64) -> Self {
        Self {
            profile,
            origin_us,
            gyro_bias_dps: [0.0, 0.0, 0.0],
            manual_sample: RawImuSample {
                ax_g: 0.0,
                ay_g: 0.0,
                az_g: 1.0,
                gx_dps: 0.0,
                gy_dps: 0.0,
                gz_dps: 0.0,
                timestamp_us: origin_us,
            },
            burst: None,
        }
    }

    /// Active synthetic motion profile.
    #[inline]
    pub const fn profile(&self) -> SimMotionProfile {
        self.profile
    }

    /// Switch motion profile and reset its phase origin to `origin_us`.
    #[inline]
    pub fn set_profile(&mut self, profile: SimMotionProfile, origin_us: u64) {
        self.profile = profile;
        self.origin_us = origin_us;
    }

    /// Inject a synthetic constant gyroscope bias (dps) to test runtime bias cancellation.
    #[inline]
    pub fn set_injected_gyro_bias(&mut self, bias_dps: [f32; 3]) {
        self.gyro_bias_dps = bias_dps;
    }

    /// Inject a one-shot synthetic gesture burst starting at `start_us`.
    ///
    /// While `timestamp_us` falls inside `[start_us, start_us + burst.duration_us())`,
    /// `sample_at(timestamp_us)` synthesizes the burst motion; outside that window it
    /// returns the normal configured `SimMotionProfile`.
    #[inline]
    pub fn inject_burst(&mut self, burst: SimGestureBurst, start_us: u64) {
        self.burst = Some((burst, start_us));
    }

    /// Inject a synthetic crisp temple tap impulse starting at `start_us`.
    #[inline]
    pub fn inject_temple_tap(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::TempleTap, start_us);
    }

    /// Inject a synthetic fast alternating yaw head shake starting at `start_us`.
    #[inline]
    pub fn inject_head_shake(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadShake, start_us);
    }

    /// Inject a synthetic deliberate down-then-up confirmation nod starting at `start_us`.
    #[inline]
    pub fn inject_head_nod(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadNod, start_us);
    }

    /// Inject a synthetic head-up wake motion (`0 -> +25° -> 0°`) starting at `start_us`.
    #[inline]
    pub fn inject_head_up(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadUp, start_us);
    }

    /// Inject a synthetic head-down wake motion (`0 -> -25° -> 0°`) starting at `start_us`.
    #[inline]
    pub fn inject_head_down(&mut self, start_us: u64) {
        self.inject_burst(SimGestureBurst::HeadDown, start_us);
    }

    /// Clear any pending or active injected gesture burst.
    #[inline]
    pub fn clear_burst(&mut self) {
        self.burst = None;
    }

    /// Currently configured gesture burst, if any.
    #[inline]
    pub const fn active_burst(&self) -> Option<SimGestureBurst> {
        match self.burst {
            Some((b, _)) => Some(b),
            None => None,
        }
    }

    /// Switch to `SimMotionProfile::Manual` and set an exact raw sample.
    #[inline]
    pub fn set_manual_sample(&mut self, sample: RawImuSample) {
        self.profile = SimMotionProfile::Manual;
        self.manual_sample = sample;
    }

    /// Switch to `SimMotionProfile::Manual` and synthesize a gravity-consistent sample
    /// for the specified head orientation and angular rates.
    pub fn set_manual_pose(
        &mut self,
        pitch_deg: f32,
        roll_deg: f32,
        gyro_dps: [f32; 3],
        timestamp_us: u64,
    ) {
        let accel = gravity_body_from_pitch_roll(pitch_deg, roll_deg);
        self.profile = SimMotionProfile::Manual;
        self.manual_sample = RawImuSample::from_vectors(accel, gyro_dps, timestamp_us);
    }

    /// Sample the motion source at the current hardware timestamp (`orange_hal::time::now_us()`).
    #[inline]
    pub fn read_now(&self) -> RawImuSample {
        self.sample_at(driver_now_us())
    }

    /// Evaluate the motion source deterministically at an arbitrary timestamp in microseconds.
    pub fn sample_at(&self, timestamp_us: u64) -> RawImuSample {
        if let Some((burst, start_us)) = self.burst
            && timestamp_us >= start_us
        {
            let rel_us = timestamp_us - start_us;
            if rel_us < burst.duration_us() {
                return self.sample_burst(burst, rel_us, timestamp_us);
            }
        }

        self.sample_profile_at(timestamp_us)
    }

    fn sample_burst(&self, burst: SimGestureBurst, rel_us: u64, timestamp_us: u64) -> RawImuSample {
        let t = rel_us as f32 * 1e-6;
        match burst {
            SimGestureBurst::TempleTap => {
                // Crisp ~20 ms fingertip impulse on right temple (+X) superimposed on current pose.
                let mut base = self.sample_profile_at(timestamp_us);
                if t <= 0.020 {
                    let env = sinf(PI * (t / 0.020));
                    base.ax_g += 1.65 * env;
                    base.ay_g += 0.25 * env;
                    base.az_g += 0.15 * env;
                    // Tiny mechanical ring (< 6 dps) far below the 40 dps stillness gate.
                    base.gz_dps += 4.5 * env;
                }
                base
            }

            SimGestureBurst::HeadShake => {
                // 3-lobe alternating yaw shake: +180 dps (0..160ms), -190 dps (160..340ms),
                // +165 dps (340..500ms). Pure yaw around vertical Z keeps gravity at [0, 0, 1g].
                let wz = if t < 0.16 {
                    180.0 * sinf(PI * (t / 0.16))
                } else if t < 0.34 {
                    -190.0 * sinf(PI * ((t - 0.16) / 0.18))
                } else {
                    165.0 * sinf(PI * ((t - 0.34) / 0.16))
                };
                let accel = gravity_body_from_pitch_roll(0.0, 0.0);
                RawImuSample {
                    ax_g: accel[0],
                    ay_g: accel[1],
                    az_g: accel[2],
                    gx_dps: self.gyro_bias_dps[0],
                    gy_dps: self.gyro_bias_dps[1],
                    gz_dps: wz + self.gyro_bias_dps[2],
                    timestamp_us,
                }
            }

            SimGestureBurst::HeadNod => {
                // Quick deliberate pitch down-then-up nod: 0 -> -11.5° (0..200ms) -> 0° (200..400ms).
                // Peak rates: -90.3 dps down at t=100ms, +90.3 dps up at t=300ms.
                let amp = -11.5_f32;
                let (pitch, wx) = if t < 0.20 {
                    let u = t / 0.20;
                    let p = amp * 0.5 * (1.0 - cosf(PI * u));
                    let w = amp * 0.5 * (PI / 0.20) * sinf(PI * u);
                    (p, w)
                } else {
                    let u = (t - 0.20) / 0.20;
                    let p = amp * 0.5 * (1.0 + cosf(PI * u));
                    let w = -amp * 0.5 * (PI / 0.20) * sinf(PI * u);
                    (p, w)
                };
                let accel = gravity_body_from_pitch_roll(pitch, 0.0);
                RawImuSample {
                    ax_g: accel[0],
                    ay_g: accel[1],
                    az_g: accel[2],
                    gx_dps: wx + self.gyro_bias_dps[0],
                    gy_dps: self.gyro_bias_dps[1],
                    gz_dps: self.gyro_bias_dps[2],
                    timestamp_us,
                }
            }

            SimGestureBurst::HeadUp | SimGestureBurst::HeadDown => {
                // Crisp 0 -> ±25° wake gesture (0..450ms), hold (450..900ms), return (900..1400ms).
                let amp = if burst == SimGestureBurst::HeadUp {
                    25.0_f32
                } else {
                    -25.0_f32
                };
                let (pitch, wx) = if t < 0.45 {
                    let u = t / 0.45;
                    let p = amp * 0.5 * (1.0 - cosf(PI * u));
                    let w = amp * 0.5 * (PI / 0.45) * sinf(PI * u);
                    (p, w)
                } else if t < 0.90 {
                    (amp, 0.0)
                } else {
                    let u = (t - 0.90) / 0.50;
                    let p = amp * 0.5 * (1.0 + cosf(PI * u));
                    let w = -amp * 0.5 * (PI / 0.50) * sinf(PI * u);
                    (p, w)
                };
                let accel = gravity_body_from_pitch_roll(pitch, 0.0);
                RawImuSample {
                    ax_g: accel[0],
                    ay_g: accel[1],
                    az_g: accel[2],
                    gx_dps: wx + self.gyro_bias_dps[0],
                    gy_dps: self.gyro_bias_dps[1],
                    gz_dps: self.gyro_bias_dps[2],
                    timestamp_us,
                }
            }
        }
    }

    fn sample_profile_at(&self, timestamp_us: u64) -> RawImuSample {
        if self.profile == SimMotionProfile::Manual {
            let mut s = self.manual_sample;
            s.timestamp_us = timestamp_us;
            s.gx_dps += self.gyro_bias_dps[0];
            s.gy_dps += self.gyro_bias_dps[1];
            s.gz_dps += self.gyro_bias_dps[2];
            return s;
        }

        let (pitch_deg, roll_deg, wx_dps, wy_dps, wz_dps) = match self.profile {
            SimMotionProfile::Stationary => (0.0, 0.0, 0.0, 0.0, 0.0),

            SimMotionProfile::WalkingJitter => {
                // Exact 2.0 s periodic loop (4×2.0 Hz, 2×1.0 Hz, 9×4.5 Hz) to prevent f32 phase drift.
                let t_loop = (timestamp_us.saturating_sub(self.origin_us) % 2_000_000) as f32 * 1e-6;
                let w_step = 2.0 * PI * 2.0;
                let w_sway = 2.0 * PI * 1.0;
                let w_tremor = 2.0 * PI * 4.5;

                let pitch = 0.9 * sinf(w_step * t_loop) + 0.18 * sinf(w_tremor * t_loop);
                let wx = 0.9 * w_step * cosf(w_step * t_loop)
                    + 0.18 * w_tremor * cosf(w_tremor * t_loop);

                let roll = 0.4 * sinf(w_step * t_loop + 0.6);
                let wy = 0.4 * w_step * cosf(w_step * t_loop + 0.6);

                let wz = 0.8 * w_sway * cosf(w_sway * t_loop)
                    + 0.15 * w_tremor * cosf(w_tremor * t_loop + 1.1);
                (pitch, roll, wx, wy, wz)
            }

            SimMotionProfile::HeadNodDemo => {
                // 8-second repeating choreography (exact u64 modulo avoids f32 drift):
                //   0.0..3.0 s: walking jitter
                //   3.0..3.6 s: crisp raised-cosine head-up nod (0 -> +26 deg)
                //   3.6..5.0 s: hold at +26 deg with subtle micro-sway
                //   5.0..5.6 s: crisp raised-cosine head-down return (+26 -> 0 deg)
                //   5.6..8.0 s: walking jitter
                let cycle = (timestamp_us.saturating_sub(self.origin_us) % 8_000_000) as f32 * 1e-6;
                let w_step = 2.0 * PI * 2.0;
                let w_sway = 2.0 * PI * 1.0;

                if !(3.0..5.6).contains(&cycle) {
                    let pitch = 0.85 * sinf(w_step * cycle);
                    let wx = 0.85 * w_step * cosf(w_step * cycle);
                    let roll = 0.35 * sinf(w_step * cycle + 0.5);
                    let wy = 0.35 * w_step * cosf(w_step * cycle + 0.5);
                    let wz = 0.75 * w_sway * cosf(w_sway * cycle);
                    (pitch, roll, wx, wy, wz)
                } else if cycle < 3.6 {
                    let u = (cycle - 3.0) / 0.6;
                    let amp = 26.0;
                    let pitch = amp * 0.5 * (1.0 - cosf(PI * u));
                    let wx = amp * 0.5 * (PI / 0.6) * sinf(PI * u);
                    (pitch, 0.5 * sinf(PI * u), wx, 0.5 * (PI / 0.6) * cosf(PI * u), 0.5)
                } else if cycle < 5.0 {
                    let hold_t = cycle - 3.6;
                    let w_hold = 2.0 * PI * 0.8;
                    let pitch = 26.0 + 0.3 * sinf(w_hold * hold_t);
                    let wx = 0.3 * w_hold * cosf(w_hold * hold_t);
                    (pitch, 0.0, wx, 0.0, 0.4 * cosf(w_hold * hold_t))
                } else {
                    let u = (cycle - 5.0) / 0.6;
                    let amp = 26.0;
                    let pitch = amp * 0.5 * (1.0 + cosf(PI * u));
                    let wx = -amp * 0.5 * (PI / 0.6) * sinf(PI * u);
                    (pitch, 0.0, wx, 0.0, -0.4)
                }
            }

            SimMotionProfile::HeadTurnSweep => {
                // Exact 20.0 s periodic loop: 0.15 Hz (3 cycles) ±25 deg intentional yaw sweep
                // + 2.1 Hz (42 cycles) micro-jitter.
                let t_loop =
                    (timestamp_us.saturating_sub(self.origin_us) % 20_000_000) as f32 * 1e-6;
                let w_turn = 2.0 * PI * 0.15;
                let w_jit = 2.0 * PI * 2.1;
                let pitch = 0.6 * sinf(w_jit * t_loop);
                let wx = 0.6 * w_jit * cosf(w_jit * t_loop);
                let roll = 0.3 * sinf(w_jit * t_loop + 0.4);
                let wy = 0.3 * w_jit * cosf(w_jit * t_loop + 0.4);
                let wz = 25.0 * w_turn * cosf(w_turn * t_loop) + 0.5 * w_jit * cosf(w_jit * t_loop);
                (pitch, roll, wx, wy, wz)
            }

            SimMotionProfile::Manual => unreachable!(),
        };

        let accel = gravity_body_from_pitch_roll(pitch_deg, roll_deg);
        RawImuSample {
            ax_g: accel[0],
            ay_g: accel[1],
            az_g: accel[2],
            gx_dps: wx_dps + self.gyro_bias_dps[0],
            gy_dps: wy_dps + self.gyro_bias_dps[1],
            gz_dps: wz_dps + self.gyro_bias_dps[2],
            timestamp_us,
        }
    }
}

/// Compute body-frame specific force (gravity vector in g) for a given pitch & roll (deg).
#[inline]
pub(crate) fn gravity_body_from_pitch_roll(pitch_deg: f32, roll_deg: f32) -> [f32; 3] {
    let p = pitch_deg * DEG_TO_RAD;
    let r = roll_deg * DEG_TO_RAD;
    let sp = sinf(p);
    let cp = cosf(p);
    let sr = sinf(r);
    let cr = cosf(r);
    [-sr * cp, sp, cr * cp]
}

/// Unified 6-axis IMU driver supporting TDK ICM45608 (`0x68`), ST LSM6DSR/LSM6DSO (`0x6A`),
/// and an optional `SimulatedMotionSource` fallback / injector.
pub struct ImuDriver {
    i2c: Option<BesI2c>,
    kind: ImuKind,
    who_am_i: u8,
    hw_tap_enabled: bool,
    sim: SimulatedMotionSource,
}

impl ImuDriver {
    /// Probe `bus` (typically `I2cBus::Bus1`) for ICM45608 (`0x68`) and LSM6DSR/O (`0x6A`),
    /// initializing the first matching hardware sensor.
    ///
    /// If neither chip ACKs with a valid `WHO_AM_I`, returns a driver with `ImuKind::None`.
    /// Call `enable_simulated(...)` or use `probe_or_simulated(...)` to engage the fallback.
    pub fn probe_and_init(bus: I2cBus) -> Self {
        let i2c = BesI2c::new(bus);
        let sim = SimulatedMotionSource::new(SimMotionProfile::Stationary, driver_now_us());

        // 1. Probe TDK ICM45608 at 0x68 (WHO_AM_I reg 0x72 == 0x81)
        if let Ok(id) = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_WHO_AM_I)
            && id == ICM_WHO_AM_I_EXPECTED
            && init_icm45608_bus(&i2c).is_ok()
        {
            let hw_tap_enabled = init_icm45608_apex_tap_bus(&i2c, 1).is_ok();
            return Self {
                i2c: Some(i2c),
                kind: ImuKind::Icm45608,
                who_am_i: id,
                hw_tap_enabled,
                sim,
            };
        }

        // 2. Probe ST LSM6DSR (0x6B) / LSM6DSO (0x6C) at 0x6A (WHO_AM_I reg 0x0F)
        if let Ok(id) = i2c.read_reg(IMU_ST_LSM6DSR, LSM_REG_WHO_AM_I)
            && id != 0x00
            && id != 0xFF
        {
            let ok = i2c
                .write_reg(IMU_ST_LSM6DSR, LSM_REG_CTRL3_C, LSM_CTRL3_C_BDU_IF_INC)
                .and_then(|()| {
                    i2c.write_reg(IMU_ST_LSM6DSR, LSM_REG_CTRL1_XL, LSM_CTRL1_XL_208HZ_4G)
                })
                .and_then(|()| {
                    i2c.write_reg(
                        IMU_ST_LSM6DSR,
                        LSM_REG_CTRL2_G,
                        LSM_CTRL2_G_208HZ_1000DPS,
                    )
                })
                .is_ok();

            if ok {
                let hw_tap_enabled = i2c
                    .write_reg(IMU_ST_LSM6DSR, LSM_REG_CTRL1_XL, LSM_CTRL1_XL_416HZ_4G)
                    .and_then(|()| {
                        i2c.write_reg(IMU_ST_LSM6DSR, LSM_REG_TAP_CFG0, LSM_TAP_CFG0_ENABLE_XYZ)
                    })
                    .and_then(|()| {
                        i2c.write_reg(
                            IMU_ST_LSM6DSR,
                            LSM_REG_TAP_THS_6D,
                            lsm_tap_threshold_for_sensitivity(1),
                        )
                    })
                    .and_then(|()| {
                        i2c.write_reg(IMU_ST_LSM6DSR, LSM_REG_INT_DUR2, LSM_INT_DUR2_DEFAULT)
                    })
                    .and_then(|()| i2c.write_reg(IMU_ST_LSM6DSR, LSM_REG_WAKE_UP_THS, 0x00))
                    .and_then(|()| {
                        i2c.write_reg(
                            IMU_ST_LSM6DSR,
                            LSM_REG_TAP_CFG2,
                            LSM_TAP_CFG2_INTERRUPTS_EN,
                        )
                    })
                    .is_ok();
                return Self {
                    i2c: Some(i2c),
                    kind: ImuKind::Lsm6dsr,
                    who_am_i: id,
                    hw_tap_enabled,
                    sim,
                };
            }
        }

        Self {
            i2c: Some(i2c),
            kind: ImuKind::None,
            who_am_i: 0,
            hw_tap_enabled: false,
            sim,
        }
    }

    /// Probe hardware on `bus`, falling back automatically to `ImuKind::Simulated`
    /// with `fallback_profile` when no hardware IMU is attached (such as in stock Renode).
    pub fn probe_or_simulated(bus: I2cBus, fallback_profile: SimMotionProfile) -> Self {
        let mut drv = Self::probe_and_init(bus);
        if drv.kind == ImuKind::None {
            drv.enable_simulated(fallback_profile);
        }
        drv
    }

    /// Create a purely simulated `ImuDriver` without touching I2C hardware.
    pub fn new_simulated(profile: SimMotionProfile) -> Self {
        Self {
            i2c: None,
            kind: ImuKind::Simulated,
            who_am_i: 0,
            hw_tap_enabled: false,
            sim: SimulatedMotionSource::new(profile, driver_now_us()),
        }
    }

    /// Switch this driver into `ImuKind::Simulated` mode with the requested motion profile.
    pub fn enable_simulated(&mut self, profile: SimMotionProfile) {
        self.kind = ImuKind::Simulated;
        self.hw_tap_enabled = false;
        self.sim.set_profile(profile, driver_now_us());
    }

    /// Active IMU backend type.
    #[inline]
    pub const fn kind(&self) -> ImuKind {
        self.kind
    }

    /// Raw `WHO_AM_I` register value read during probe (`0` if simulated or absent).
    #[inline]
    pub const fn who_am_i(&self) -> u8 {
        self.who_am_i
    }

    /// Returns `true` if on-chip hardware tap detection (ICM-45608 APEX / LSM6DSR/O Tap)
    /// initialized cleanly and is active.
    #[inline]
    pub const fn hw_tap_enabled(&self) -> bool {
        self.hw_tap_enabled
    }

    /// Update the hardware tap detector sensitivity live (`0 = Low`, `1 = Medium`, `2 = High`).
    pub fn set_tap_sensitivity(&self, level: u8) -> Result<(), ImuError> {
        if !self.hw_tap_enabled {
            return Ok(());
        }
        let i2c = self
            .i2c
            .as_ref()
            .ok_or(ImuError::I2c(I2cError::InvalidBus))?;
        match self.kind {
            ImuKind::Icm45608 => {
                // Stop eDMP, update EDMP_TAP_MIN_JERK in SRAM, then re-enable eDMP.
                let en1 = i2c.read_reg(IMU_TDK_ICM45608, ICM_REG_EDMP_APEX_EN1)?;
                i2c.write_reg(
                    IMU_TDK_ICM45608,
                    ICM_REG_EDMP_APEX_EN1,
                    en1 & !ICM_EDMP_APEX_EN1_EDMP_ENABLE,
                )?;
                icm_edmp_wait_idle(i2c)?;
                let min_jerk = icm_tap_min_jerk_for_sensitivity(level).to_le_bytes();
                icm_write_ireg_bytes(i2c, ICM_EDMP_TAP_MIN_JERK, &min_jerk)?;
                i2c.write_reg(
                    IMU_TDK_ICM45608,
                    ICM_REG_EDMP_APEX_EN1,
                    ICM_EDMP_APEX_EN1_EDMP_ENABLE,
                )?;
                Ok(())
            }
            ImuKind::Lsm6dsr => {
                i2c.write_reg(
                    IMU_ST_LSM6DSR,
                    LSM_REG_TAP_THS_6D,
                    lsm_tap_threshold_for_sensitivity(level),
                )?;
                Ok(())
            }
            ImuKind::Simulated | ImuKind::None => Ok(()),
        }
    }

    /// Poll the IMU's on-chip hardware tap status register over I2C (no INT pin required).
    ///
    /// Returns `Some(HardwareTapEvent)` when the hardware engine latched a new tap event.
    pub fn poll_hardware_tap(&self) -> Option<HardwareTapEvent> {
        if !self.hw_tap_enabled {
            return None;
        }
        let i2c = self.i2c.as_ref()?;
        match self.kind {
            ImuKind::Icm45608 => {
                let st0 = i2c
                    .read_reg(IMU_TDK_ICM45608, ICM_REG_INT_APEX_STATUS0)
                    .ok()?;
                if (st0 & ICM_INT_APEX_STATUS0_TAP_DET) == 0 {
                    return None;
                }
                let num = icm_read_ireg(i2c, ICM_EDMP_TAP_NUM).ok()?;
                let axis = icm_read_ireg(i2c, ICM_EDMP_TAP_AXIS).ok()?;
                let dir = icm_read_ireg(i2c, ICM_EDMP_TAP_DIR).ok()?;
                if num == 0 {
                    return None;
                }
                Some(HardwareTapEvent {
                    count: num,
                    axis: axis & 0x03,
                    positive: dir == 0,
                })
            }
            ImuKind::Lsm6dsr => {
                let src = i2c.read_reg(IMU_ST_LSM6DSR, LSM_REG_TAP_SRC).ok()?;
                let count = if (src & LSM_TAP_SRC_DOUBLE) != 0 {
                    2
                } else if (src & LSM_TAP_SRC_SINGLE) != 0 {
                    1
                } else {
                    return None;
                };
                let axis = if (src & LSM_TAP_SRC_X) != 0 {
                    0
                } else if (src & LSM_TAP_SRC_Y) != 0 {
                    1
                } else if (src & LSM_TAP_SRC_Z) != 0 {
                    2
                } else {
                    0
                };
                Some(HardwareTapEvent {
                    count,
                    axis,
                    positive: (src & LSM_TAP_SRC_SIGN_NEG) == 0,
                })
            }
            ImuKind::Simulated | ImuKind::None => None,
        }
    }

    /// Shared reference to the built-in `SimulatedMotionSource`.
    #[inline]
    pub const fn simulated(&self) -> &SimulatedMotionSource {
        &self.sim
    }

    /// Mutable reference to the built-in `SimulatedMotionSource` (for runtime profile changes
    /// or manual sample injection).
    #[inline]
    pub fn simulated_mut(&mut self) -> &mut SimulatedMotionSource {
        &mut self.sim
    }

    /// Read a 6-axis sample from the active IMU (or `SimulatedMotionSource`).
    ///
    /// Returns `Err(ImuError::I2c(I2cError::Nack))` if `kind() == ImuKind::None`, or
    /// `Err(ImuError::DataNotReady)` if ICM-45608 reports its invalid-data sentinel (`i16::MIN`).
    pub fn read_sample(&self) -> Result<RawImuSample, ImuError> {
        match self.kind {
            ImuKind::Icm45608 => self.read_icm45608(),
            ImuKind::Lsm6dsr => self.read_lsm6dsr(),
            ImuKind::Simulated => Ok(self.sim.read_now()),
            ImuKind::None => Err(ImuError::I2c(I2cError::Nack)),
        }
    }

    fn read_icm45608(&self) -> Result<RawImuSample, ImuError> {
        let i2c = self
            .i2c
            .as_ref()
            .ok_or(ImuError::I2c(I2cError::InvalidBus))?;
        let mut buf = [0u8; 12];
        i2c.write_read(IMU_TDK_ICM45608, &[ICM_REG_DATA_START], &mut buf)?;
        let ts = driver_now_us();
        decode_icm45608_sample(&buf, ts)
    }

    fn read_lsm6dsr(&self) -> Result<RawImuSample, ImuError> {
        let i2c = self
            .i2c
            .as_ref()
            .ok_or(ImuError::I2c(I2cError::InvalidBus))?;
        let mut buf = [0u8; 12];
        i2c.write_read(IMU_ST_LSM6DSR, &[LSM_REG_DATA_START], &mut buf)?;
        let ts = driver_now_us();

        let gx = i16::from_le_bytes([buf[0], buf[1]]) as f32 * LSM_GYRO_DPS_PER_LSB;
        let gy = i16::from_le_bytes([buf[2], buf[3]]) as f32 * LSM_GYRO_DPS_PER_LSB;
        let gz = i16::from_le_bytes([buf[4], buf[5]]) as f32 * LSM_GYRO_DPS_PER_LSB;
        let ax = i16::from_le_bytes([buf[6], buf[7]]) as f32 * LSM_ACCEL_G_PER_LSB;
        let ay = i16::from_le_bytes([buf[8], buf[9]]) as f32 * LSM_ACCEL_G_PER_LSB;
        let az = i16::from_le_bytes([buf[10], buf[11]]) as f32 * LSM_ACCEL_G_PER_LSB;

        Ok(RawImuSample {
            ax_g: ax,
            ay_g: ay,
            az_g: az,
            gx_dps: gx,
            gy_dps: gy,
            gz_dps: gz,
            timestamp_us: ts,
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use core::cell::RefCell;
    use heapless::Vec;

    fn pack_icm_sample(axes: [i16; 6]) -> [u8; 12] {
        let mut buf = [0u8; 12];
        for (i, v) in axes.into_iter().enumerate() {
            let le = v.to_le_bytes();
            buf[i * 2] = le[0];
            buf[i * 2 + 1] = le[1];
        }
        buf
    }

    #[derive(Debug, Clone, Copy, PartialEq, Eq)]
    enum MockOp {
        WriteReg(u8, u8),
        WriteBurst([u8; 4], usize),
    }

    struct MockIcmBus {
        sreg_ctrl: RefCell<u8>,
        ireg_addr: RefCell<u16>,
        ops: RefCell<Vec<MockOp, 16>>,
    }

    impl MockIcmBus {
        fn new(initial_sreg_ctrl: u8) -> Self {
            Self {
                sreg_ctrl: RefCell::new(initial_sreg_ctrl),
                ireg_addr: RefCell::new(0),
                ops: RefCell::new(Vec::new()),
            }
        }
    }

    impl IcmBus for MockIcmBus {
        fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
            assert_eq!(addr, IMU_TDK_ICM45608);
            match reg {
                ICM_REG_MISC2 => Ok(ICM_MISC2_IREG_DONE),
                ICM_REG_IREG_DATA => {
                    assert_eq!(*self.ireg_addr.borrow(), ICM_IREG_SREG_CTRL);
                    Ok(*self.sreg_ctrl.borrow())
                }
                _ => Err(I2cError::Nack),
            }
        }

        fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError> {
            assert_eq!(addr, IMU_TDK_ICM45608);
            self.ops
                .borrow_mut()
                .push(MockOp::WriteReg(reg, val))
                .expect("op log capacity");
            Ok(())
        }

        fn write(&self, addr: u8, bytes: &[u8]) -> Result<(), I2cError> {
            assert_eq!(addr, IMU_TDK_ICM45608);
            let mut fixed = [0u8; 4];
            fixed[..bytes.len()].copy_from_slice(bytes);
            self.ops
                .borrow_mut()
                .push(MockOp::WriteBurst(fixed, bytes.len()))
                .expect("op log capacity");
            if bytes.len() >= 3 && bytes[0] == ICM_REG_IREG_ADDR_15_8 {
                let ireg_addr = u16::from_be_bytes([bytes[1], bytes[2]]);
                *self.ireg_addr.borrow_mut() = ireg_addr;
                if bytes.len() == 4 && ireg_addr == ICM_IREG_SREG_CTRL {
                    *self.sreg_ctrl.borrow_mut() = bytes[3];
                }
            }
            Ok(())
        }
    }

    #[test]
    fn imu_register_encodings_match_4g_200hz_datasheets() {
        // ICM45608: ACCEL_CONFIG0 [6:4]=3 (±4g), [3:0]=8 (200 Hz) => 0x38, 8192 LSB/g
        assert_eq!(ICM_ACCEL_CFG_4G_200HZ, 0x38);
        assert_eq!(ICM_ACCEL_CFG_4G_200HZ >> 4, 0x03);
        assert_eq!(ICM_ACCEL_CFG_4G_200HZ & 0x0F, 0x08);
        assert!((ICM_ACCEL_LSB_PER_G - 8192.0).abs() < 1e-3);

        // ICM45608: GYRO_CONFIG0 [7:4]=2 (±1000 dps), [3:0]=8 (200 Hz) => 0x28
        assert_eq!(ICM_GYRO_CFG_1000DPS_200HZ, 0x28);
        assert_eq!(ICM_GYRO_CFG_1000DPS_200HZ >> 4, 0x02);
        assert_eq!(ICM_GYRO_CFG_1000DPS_200HZ & 0x0F, 0x08);
        assert_eq!(ICM_PWR_ACCEL_GYRO_LN, 0x0F);

        // ICM45608: soft reset (REG_MISC2 0x7F = 0x02), IPREG_TOP1::SREG_CTRL (0xA267),
        //           and DS-000595 reset / gyro PLL settle delays.
        assert_eq!(ICM_REG_MISC2, 0x7F);
        assert_eq!(ICM_MISC2_SOFT_RST, 0x02);
        assert_eq!(ICM_IREG_SREG_CTRL, 0xA267);
        assert_eq!(ICM_SREG_DATA_ENDIAN_SEL, 0x02);
        assert_eq!(ICM_SOFT_RESET_DELAY_MS, 2);
        assert_eq!(ICM_GYRO_STARTUP_SETTLE_MS, 35);
        assert_eq!(icm_sreg_ctrl_little_endian(0x00), 0x00);
        assert_eq!(icm_sreg_ctrl_little_endian(0x02), 0x00);
        assert_eq!(icm_sreg_ctrl_little_endian(0x0A), 0x08);

        // ST LSM6DSR/O: CTRL1_XL = 208 Hz (0x50) | ±4g (0x08) => 0x58, 0.122 mg/LSB
        assert_eq!(LSM_CTRL1_XL_208HZ_4G, 0x58);
        assert!((LSM_ACCEL_G_PER_LSB - 0.000_122).abs() < 1e-7);

        // ST LSM6DSR/O: CTRL2_G = 208 Hz (0x50) | ±1000 dps (0x08) => 0x58, 35 mdps/LSB
        assert_eq!(LSM_CTRL2_G_208HZ_1000DPS, 0x58);
        assert!((LSM_GYRO_DPS_PER_LSB - 0.035).abs() < 1e-6);
    }

    #[test]
    fn icm45608_decode_rejects_i16_min_sentinel_and_decodes_valid_samples() {
        // Stationary +1.0 g on Z, ±100 dps on X/Y, -50 dps on Z (exact ±4g / ±1000 dps scaling).
        let valid_buf = pack_icm_sample([0, -4096, 8192, 3280, -3280, -1640]);
        let s = decode_icm45608_sample(&valid_buf, 123_456).expect("valid sample should decode");
        assert_eq!(s.timestamp_us, 123_456);
        assert!((s.ax_g - 0.0).abs() < 1e-6);
        assert!((s.ay_g - (-0.5)).abs() < 1e-6);
        assert!((s.az_g - 1.0).abs() < 1e-6);
        assert!((s.gx_dps - 100.0).abs() < 1e-4);
        assert!((s.gy_dps - (-100.0)).abs() < 1e-4);
        assert!((s.gz_dps - (-50.0)).abs() < 1e-4);

        // Extreme valid signed values (i16::MIN + 1 = -32767 and i16::MAX = +32767) must pass.
        let extreme_buf = pack_icm_sample([i16::MIN + 1, i16::MAX, 0, i16::MAX, i16::MIN + 1, 0]);
        let ext = decode_icm45608_sample(&extreme_buf, 999).expect("±32767 must be accepted");
        assert!((ext.ax_g - (-32767.0 / 8192.0)).abs() < 1e-5);
        assert!((ext.ay_g - (32767.0 / 8192.0)).abs() < 1e-5);
        assert!((ext.gx_dps - (32767.0 / 32.8)).abs() < 1e-3);
        assert!((ext.gy_dps - (-32767.0 / 32.8)).abs() < 1e-3);

        // ICM-456xx invalid-data sentinel i16::MIN (-32768 / 0x8000) on ANY axis must be rejected.
        for bad_axis in 0..6 {
            let mut axes = [0i16, 0, 8192, 0, 0, 0];
            axes[bad_axis] = i16::MIN;
            let buf = pack_icm_sample(axes);
            assert_eq!(
                decode_icm45608_sample(&buf, 42),
                Err(ImuError::DataNotReady),
                "axis {bad_axis} sentinel i16::MIN must be rejected"
            );
        }

        // All-sentinel startup burst (all 6 axes = 0x8000 LE) must also be rejected.
        let all_bad = pack_icm_sample([i16::MIN; 6]);
        assert_eq!(
            decode_icm45608_sample(&all_bad, 0),
            Err(ImuError::DataNotReady)
        );
    }

    #[test]
    fn icm45608_warm_reboot_init_soft_resets_and_clears_big_endian_flag() {
        // Simulate a warm reboot where SREG_CTRL had SREG_DATA_ENDIAN_SEL (bit 1) set plus bit 3.
        let bus = MockIcmBus::new(0x0A);
        init_icm45608_bus(&bus).expect("ICM45608 init should succeed");

        assert_eq!(*bus.sreg_ctrl.borrow(), 0x08);
        let ops = bus.ops.borrow();
        assert_eq!(
            ops.as_slice(),
            &[
                MockOp::WriteReg(ICM_REG_MISC2, ICM_MISC2_SOFT_RST),
                MockOp::WriteReg(ICM_REG_ACCEL_CONFIG0, ICM_ACCEL_CFG_4G_200HZ),
                MockOp::WriteReg(ICM_REG_GYRO_CONFIG0, ICM_GYRO_CFG_1000DPS_200HZ),
                MockOp::WriteReg(ICM_REG_PWR_MGMT0, ICM_PWR_ACCEL_GYRO_LN),
                MockOp::WriteBurst([ICM_REG_IREG_ADDR_15_8, 0xA2, 0x67, 0x00], 3),
                MockOp::WriteBurst([ICM_REG_IREG_ADDR_15_8, 0xA2, 0x67, 0x08], 4),
            ]
        );
    }

    #[test]
    fn hardware_tap_constants_and_sensitivity_mapping_match_datasheets() {
        // Official ICM-45608 eDMP register/SRAM constants (tdk-invn-oss/motion.arduino.ICM45608)
        assert_eq!(ICM_REG_DMP_EXT_SEN_ODR_CFG, 0x27);
        assert_eq!(ICM_REG_EDMP_APEX_EN0, 0x29);
        assert_eq!(ICM_REG_EDMP_APEX_EN1, 0x2A);
        assert_eq!(ICM_REG_INT_APEX_STATUS0, 0x3B);
        assert_eq!(ICM_REG_HOST_MSG, 0x73);
        assert_eq!(ICM_IREG_EDMP_PRGRM_IRQ0_0, 0xA24F);
        assert_eq!(ICM_IREG_EDMP_SP_START_ADDR, 0xA255);
        assert_eq!(ICM_IREG_IPREG_MISC, 0xA297);
        assert_eq!(ICM_IREG_FIFO_SRAM_SLEEP, 0xA2A7);
        assert_eq!(ICM_IREG_IPREG_SYS2_REG_131, 0xA583);
        assert_eq!(ICM_EDMP_TAP_MIN_JERK, 0x0230);
        assert_eq!(ICM_EDMP_TAP_NUM, 0x0007);
        assert_eq!(ICM_EDMP_TAP_AXIS, 0x0008);
        assert_eq!(ICM_EDMP_TAP_DIR, 0x0009);
        assert_eq!(ICM_ACCEL_CFG_4G_400HZ, 0x37);

        // Monotonic sensitivity mapping: Low > Medium > High jerk threshold
        assert!(icm_tap_min_jerk_for_sensitivity(0) > icm_tap_min_jerk_for_sensitivity(1));
        assert!(icm_tap_min_jerk_for_sensitivity(1) > icm_tap_min_jerk_for_sensitivity(2));
        assert!(lsm_tap_threshold_for_sensitivity(0) > lsm_tap_threshold_for_sensitivity(1));
        assert!(lsm_tap_threshold_for_sensitivity(1) > lsm_tap_threshold_for_sensitivity(2));

        let ev = HardwareTapEvent {
            count: 1,
            axis: 0,
            positive: false,
        };
        assert_eq!(ev.axis_str(), "X");
        assert_eq!(ev.sign_char(), '-');
    }

    #[test]
    fn hardware_tap_debouncer_suppresses_rebound_within_cooldown() {
        let mut deb = HardwareTapDebouncer::default();
        assert_eq!(deb.cooldown_us(), HW_TAP_COOLDOWN_US);
        assert_eq!(HW_TAP_COOLDOWN_US, 320_000);

        // First tap fires immediately at t = 100 ms.
        assert!(deb.accept(100_000));

        // Mechanical rebounds at +10 ms, +120 ms, and +319.999 ms must be suppressed.
        assert!(!deb.accept(110_000));
        assert!(!deb.accept(220_000));
        assert!(!deb.accept(419_999));

        // Intentional next tap once 320 ms cooldown has elapsed fires cleanly.
        assert!(deb.accept(420_000));
        // Subsequent bounce inside the new cooldown window is suppressed again.
        assert!(!deb.accept(500_000));

        // Explicit reset re-arms immediately.
        deb.reset();
        assert!(deb.accept(510_000));
    }
}
