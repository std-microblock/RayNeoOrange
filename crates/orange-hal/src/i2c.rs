//! DesignWare APB I2C (`BesI2c`) controller driver for buses 0..4.
//!
//! Verified against `BoardI2cDevices.cs` (`BesI2c`) and RayNeo iO real-silicon docs
//! (24 MHz source -> 400 kHz Fast Mode, IOMUX/CMU bring-up via [`crate::silicon::enable_i2c_bus`],
//! TX abort bit-9 recovery, and split STOP-between-messages register reads for `MAX77713`).

use core::sync::atomic::{AtomicBool, Ordering};
use orange_pac::{base, cmu, modify32, read32, write32};

// DesignWare APB I2C register offsets
const IC_CON: u32 = 0x00;
const IC_TAR: u32 = 0x04;
const IC_DATA_CMD: u32 = 0x10;
const IC_SS_SCL_HCNT: u32 = 0x14;
const IC_SS_SCL_LCNT: u32 = 0x18;
const IC_FS_SCL_HCNT: u32 = 0x1C;
const IC_FS_SCL_LCNT: u32 = 0x20;
const IC_INTR_MASK: u32 = 0x30;
const IC_RAW_INTR_STAT: u32 = 0x34;
const IC_RX_TL: u32 = 0x38;
const IC_TX_TL: u32 = 0x3C;
const IC_CLR_INTR: u32 = 0x40;
const IC_CLR_TX_ABRT: u32 = 0x54;
const IC_ENABLE: u32 = 0x6C;
const IC_STATUS: u32 = 0x70;
const IC_SDA_HOLD: u32 = 0x7C;
const IC_TX_ABRT_SOURCE: u32 = 0x80;
const IC_FS_SPKLEN: u32 = 0xA0;
const IC_BES_CTRL_A8: u32 = 0xA8;

// IC_DATA_CMD bits
const CMD_READ: u32 = 1 << 8;
const CMD_STOP: u32 = 1 << 9;
const CMD_RESTART: u32 = 1 << 10;

// IC_STATUS bits
const STAT_ACTIVITY: u32 = 1 << 0;
const STAT_TFNF: u32 = 1 << 1;
const STAT_TFE: u32 = 1 << 2;
const STAT_RFNE: u32 = 1 << 3;

// IC_RAW_INTR_STAT error mask (RX_UNDER | RX_OVER | TX_OVER | TX_ABRT)
const RAW_ERR_MASK: u32 = 0x4B;
const ABRT_SBYTE_NORSTRT: u32 = 1 << 9;

// Hardware FIFO depth guard for pipelined multi-byte reads
const MAX_INFLIGHT_READS: usize = 7;

const NUM_I2C_BUSES: usize = 5;

/// Per-bus mutual exclusion locks replacing global `critical_section::with`, so
/// Cortex-M55 interrupts (`BT_RX_READY`, `DISPLAY`, `GPU`, `SysTick`, `WATCHDOG`)
/// stay 100% enabled across blocking transfers and 12–125 ms NACK/timeout waits.
static I2C_LOCKS: [AtomicBool; NUM_I2C_BUSES] = [const { AtomicBool::new(false) }; NUM_I2C_BUSES];

/// Tracks buses already configured for 400 kHz Fast Mode so subsequent `BesI2c::new(bus)`
/// calls (e.g. `sensors_task` sharing Bus 1 while `imu_task` is actively polling at 200 Hz)
/// skip destructive `IC_ENABLE = 0` resets.
static I2C_INIT_DONE: [AtomicBool; NUM_I2C_BUSES] =
    [const { AtomicBool::new(false) }; NUM_I2C_BUSES];

struct I2cBusGuard {
    bus_idx: usize,
}

impl I2cBusGuard {
    #[inline]
    fn acquire(bus: I2cBus) -> Result<Self, I2cError> {
        let bus_idx = bus as usize;
        if bus_idx >= NUM_I2C_BUSES {
            return Err(I2cError::InvalidBus);
        }
        let lock = &I2C_LOCKS[bus_idx];
        let timeout = bus.timeout_slow_ticks();
        let start = BesI2c::slow_ticks();
        while lock
            .compare_exchange_weak(false, true, Ordering::Acquire, Ordering::Relaxed)
            .is_err()
        {
            if BesI2c::slow_ticks().wrapping_sub(start) > timeout {
                return Err(I2cError::Timeout);
            }
            core::hint::spin_loop();
        }
        Ok(Self { bus_idx })
    }
}

impl Drop for I2cBusGuard {
    #[inline]
    fn drop(&mut self) {
        I2C_LOCKS[self.bus_idx].store(false, Ordering::Release);
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I2cError {
    Nack,
    Timeout,
    InvalidBus,
    Empty,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum I2cBus {
    Bus0 = 0, // Crown (MixoOts 0x74), Fuel Gauges (0x36/0x76), Status LED (0x30)
    Bus1 = 1, // AP IMU (0x68/0x6A), Light sensor, MAX77713 (board v-1)
    Bus2 = 2, // MAX77713 panel supply (0x70), Charger SC8315 (0x75/0x6B)
    Bus3 = 3,
    Bus4 = 4,
}

impl I2cBus {
    #[inline]
    pub const fn base_addr(self) -> u32 {
        match self {
            I2cBus::Bus0 => base::I2C0,
            I2cBus::Bus1 => base::I2C1,
            I2cBus::Bus2 => base::I2C2,
            I2cBus::Bus3 => base::I2C3,
            I2cBus::Bus4 => base::I2C4,
        }
    }

    #[inline]
    const fn timeout_slow_ticks(self) -> u32 {
        match self {
            I2cBus::Bus2 => 2_000, // ~125 ms generous real-silicon bound for MAX77713/SC8315
            _ => 200,              // ~12 ms bound on Bus 0/1
        }
    }
}

pub struct BesI2c {
    bus: I2cBus,
}

impl BesI2c {
    /// Enable silicon IOMUX/CMU clocks for `bus` and configure the DesignWare I2C controller
    /// in 7-bit Fast Mode (400 kHz @ 24 MHz source) master mode.
    ///
    /// Idempotent per bus: if `bus` has already been initialized at 400 kHz Fast Mode,
    /// returns a handle immediately without disrupting an active bus with `IC_ENABLE = 0`.
    pub fn new(bus: I2cBus) -> Self {
        let idx = bus as usize;
        if idx < NUM_I2C_BUSES && I2C_INIT_DONE[idx].load(Ordering::Acquire) {
            return Self { bus };
        }
        let Ok(_guard) = I2cBusGuard::acquire(bus) else {
            return Self { bus };
        };
        if idx < NUM_I2C_BUSES && I2C_INIT_DONE[idx].load(Ordering::Acquire) {
            return Self { bus };
        }
        crate::silicon::enable_i2c_bus(bus);
        let base = bus.base_addr();
        unsafe {
            write32(base + IC_INTR_MASK, 0);
            let _ = read32(base + IC_CLR_INTR);
            write32(base + IC_ENABLE, 0);
            write32(base + IC_CON, 0);
            modify32(base + IC_BES_CTRL_A8, |v| v & !0xC0);
            write32(base + IC_FS_SPKLEN, 1);
            write32(base + IC_SS_SCL_HCNT, 120);
            write32(base + IC_SS_SCL_LCNT, 120);
            // Proven BEST1700 24 MHz -> 400 kHz Fast Mode timing (display.md §4)
            write32(base + IC_FS_SCL_HCNT, 0x14);
            write32(base + IC_FS_SCL_LCNT, 0x1F);
            write32(base + IC_SDA_HOLD, 0x0F);
            write32(base + IC_RX_TL, 0);
            write32(base + IC_TX_TL, 1);
            // Master (0x01) | Fast speed 2<<1 (0x04) | Restart enable (0x20) | Slave disable (0x40) = 0x65
            write32(base + IC_CON, 0x65);
            let _ = read32(base + IC_CLR_TX_ABRT);
            let _ = read32(base + IC_CLR_INTR);
        }
        if idx < NUM_I2C_BUSES {
            I2C_INIT_DONE[idx].store(true, Ordering::Release);
        }
        Self { bus }
    }

    #[inline]
    fn slow_ticks() -> u32 {
        unsafe { read32(base::AON_CMU + cmu::AON_SLOW_TICKS) }
    }

    #[inline]
    fn wait_idle_if_enabled(&self) {
        let base = self.bus.base_addr();
        unsafe {
            if (read32(base + IC_ENABLE) & 1) == 0 {
                return;
            }
            let start = Self::slow_ticks();
            while (read32(base + IC_STATUS) & (STAT_TFE | STAT_ACTIVITY)) != STAT_TFE {
                if (read32(base + IC_RAW_INTR_STAT) & RAW_ERR_MASK) != 0
                    || Self::slow_ticks().wrapping_sub(start) > 82
                {
                    break;
                }
                core::hint::spin_loop();
            }
        }
    }

    #[inline]
    fn drain_rx_fifo(&self) {
        let base = self.bus.base_addr();
        unsafe {
            for _ in 0..16 {
                if (read32(base + IC_STATUS) & STAT_RFNE) == 0 {
                    break;
                }
                let _ = read32(base + IC_DATA_CMD);
            }
        }
    }

    #[inline]
    fn begin(&self, addr: u8) {
        let base = self.bus.base_addr();
        self.wait_idle_if_enabled();
        unsafe {
            write32(base + IC_ENABLE, 0);
            let _ = read32(base + IC_CLR_TX_ABRT);
            let _ = read32(base + IC_CLR_INTR);
            // 7-bit address with 10-bit mode and SPECIAL/GC_OR_START bits cleared.
            write32(base + IC_TAR, (addr & 0x7F) as u32);
            write32(base + IC_ENABLE, 1);
        }
        self.drain_rx_fifo();
    }

    #[inline]
    fn end(&self) {
        let base = self.bus.base_addr();
        unsafe {
            let _ = read32(base + IC_CLR_TX_ABRT);
            let _ = read32(base + IC_CLR_INTR);
            write32(base + IC_ENABLE, 0);
        }
    }

    #[inline]
    fn check_abort(&self) -> Result<(), I2cError> {
        let base = self.bus.base_addr();
        unsafe {
            let raw = read32(base + IC_RAW_INTR_STAT);
            let abrt = read32(base + IC_TX_ABRT_SOURCE);
            if (raw & RAW_ERR_MASK) != 0 || abrt != 0 {
                let _ = read32(base + IC_CLR_TX_ABRT);
                // Proven BEST1700 recovery for ABRT_SBYTE_NORSTRT (abort bit 9):
                // re-enable RESTART in CON, clear TAR[11:10], and re-clear TX_ABRT.
                if (abrt & ABRT_SBYTE_NORSTRT) != 0 {
                    modify32(base + IC_CON, |v| v | 0x20);
                    modify32(base + IC_TAR, |v| v & !0x0C00);
                    let _ = read32(base + IC_CLR_TX_ABRT);
                }
                let _ = read32(base + IC_CLR_INTR);
                return Err(I2cError::Nack);
            }
        }
        Ok(())
    }

    /// Write raw bytes to a 7-bit I2C device.
    pub fn write(&self, addr: u8, bytes: &[u8]) -> Result<(), I2cError> {
        if bytes.is_empty() {
            return Err(I2cError::Empty);
        }
        let _guard = I2cBusGuard::acquire(self.bus)?;
        let timeout = self.bus.timeout_slow_ticks();
        self.begin(addr);
        let base = self.bus.base_addr();
        let start = Self::slow_ticks();
        let mut idx = 0usize;
        let res = loop {
            if let Err(e) = self.check_abort() {
                break Err(e);
            }
            let st = unsafe { read32(base + IC_STATUS) };
            if idx < bytes.len() {
                if (st & STAT_TFNF) != 0 {
                    let mut cmd = bytes[idx] as u32;
                    if idx + 1 == bytes.len() {
                        cmd |= CMD_STOP;
                    }
                    unsafe { write32(base + IC_DATA_CMD, cmd) };
                    idx += 1;
                }
            } else if (st & (STAT_TFE | STAT_ACTIVITY)) == STAT_TFE {
                if let Err(e) = self.check_abort() {
                    break Err(e);
                }
                break Ok(());
            }
            if Self::slow_ticks().wrapping_sub(start) > timeout {
                break Err(I2cError::Timeout);
            }
        };
        self.end();
        res
    }

    /// Read raw bytes from a 7-bit I2C device.
    pub fn read(&self, addr: u8, out: &mut [u8]) -> Result<(), I2cError> {
        if out.is_empty() {
            return Err(I2cError::Empty);
        }
        let _guard = I2cBusGuard::acquire(self.bus)?;
        let timeout = self.bus.timeout_slow_ticks();
        self.begin(addr);
        let base = self.bus.base_addr();
        let start = Self::slow_ticks();
        let mut tx = 0usize;
        let mut rx = 0usize;
        let res = loop {
            if let Err(e) = self.check_abort() {
                break Err(e);
            }
            let st = unsafe { read32(base + IC_STATUS) };
            if tx < out.len() && (tx - rx) < MAX_INFLIGHT_READS && (st & STAT_TFNF) != 0 {
                let mut cmd = CMD_READ;
                if tx + 1 == out.len() {
                    cmd |= CMD_STOP;
                }
                unsafe { write32(base + IC_DATA_CMD, cmd) };
                tx += 1;
            }
            if rx < out.len() && (unsafe { read32(base + IC_STATUS) } & STAT_RFNE) != 0 {
                out[rx] = unsafe { (read32(base + IC_DATA_CMD) & 0xFF) as u8 };
                rx += 1;
                if rx == out.len() {
                    break Ok(());
                }
            }
            if Self::slow_ticks().wrapping_sub(start) > timeout {
                break Err(I2cError::Timeout);
            }
        };
        self.end();
        res
    }

    /// Combined write-then-read transaction (repeated start).
    pub fn write_read(
        &self,
        addr: u8,
        write_buf: &[u8],
        read_buf: &mut [u8],
    ) -> Result<(), I2cError> {
        if write_buf.is_empty() {
            return self.read(addr, read_buf);
        }
        if read_buf.is_empty() {
            return self.write(addr, write_buf);
        }
        let _guard = I2cBusGuard::acquire(self.bus)?;
        let timeout = self.bus.timeout_slow_ticks();
        self.begin(addr);
        let base = self.bus.base_addr();
        let start = Self::slow_ticks();
        let mut w_idx = 0usize;
        let mut r_tx = 0usize;
        let mut r_rx = 0usize;
        let res = loop {
            if let Err(e) = self.check_abort() {
                break Err(e);
            }
            let st = unsafe { read32(base + IC_STATUS) };
            if w_idx < write_buf.len() {
                if (st & STAT_TFNF) != 0 {
                    unsafe { write32(base + IC_DATA_CMD, write_buf[w_idx] as u32) };
                    w_idx += 1;
                }
            } else if r_tx < read_buf.len()
                && (r_tx - r_rx) < MAX_INFLIGHT_READS
                && (st & STAT_TFNF) != 0
            {
                let mut cmd = CMD_READ;
                if r_tx == 0 {
                    cmd |= CMD_RESTART;
                }
                if r_tx + 1 == read_buf.len() {
                    cmd |= CMD_STOP;
                }
                unsafe { write32(base + IC_DATA_CMD, cmd) };
                r_tx += 1;
            }

            if r_rx < read_buf.len() && (unsafe { read32(base + IC_STATUS) } & STAT_RFNE) != 0 {
                read_buf[r_rx] = unsafe { (read32(base + IC_DATA_CMD) & 0xFF) as u8 };
                r_rx += 1;
                if r_rx == read_buf.len() {
                    break Ok(());
                }
            }
            if Self::slow_ticks().wrapping_sub(start) > timeout {
                break Err(I2cError::Timeout);
            }
        };
        self.end();
        res
    }

    /// Convenience helper: read a single 8-bit register using repeated START.
    pub fn read_reg(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
        let mut out = [0u8; 1];
        self.write_read(addr, &[reg], &mut out)?;
        Ok(out[0])
    }

    /// Read a single 8-bit register using a split transaction (STOP between register byte and read).
    ///
    /// Proven silicon requirement for `MAX77713` (`0x70`) on RayNeo iO.
    pub fn read_reg_split(&self, addr: u8, reg: u8) -> Result<u8, I2cError> {
        self.write(addr, &[reg])?;
        let mut out = [0u8; 1];
        self.read(addr, &mut out)?;
        Ok(out[0])
    }

    /// Convenience helper: write a single 8-bit register.
    pub fn write_reg(&self, addr: u8, reg: u8, val: u8) -> Result<(), I2cError> {
        self.write(addr, &[reg, val])
    }

    /// Convenience helper: read a 16-bit little-endian register (used by MAX17335 fuel gauge).
    pub fn read_reg_u16_le(&self, addr: u8, reg: u8) -> Result<u16, I2cError> {
        let mut out = [0u8; 2];
        self.write_read(addr, &[reg], &mut out)?;
        Ok(u16::from_le_bytes(out))
    }

    /// Probe whether a 7-bit address ACKs on this bus.
    pub fn probe(&self, addr: u8) -> bool {
        let mut buf = [0u8; 1];
        self.read(addr, &mut buf).is_ok()
    }
}
