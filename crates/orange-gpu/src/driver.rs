//! Hardware driver for the BEST1700 Vivante `GC265` (`GCNanoUltraV`) GPU (`0x401F_0000`, NVIC 33).
//!
//! Manages static 64-byte-aligned DTCM buffers (`L8` render target, tessellation buffer,
//! 32 KiB command buffer, 8× 256 B linear gradient ramps, and optional 60 KiB legacy `A8`
//! ASCII glyph atlas when `feature = "legacy-bitmap-font"` is enabled),
//! interrupt-driven async command submission, and exact Stock `1.0.8.13` soft-reset & error recovery.

use core::cell::UnsafeCell;
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};

use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, with_timeout};
use orange_hal::{silicon, time};
use orange_pac::{base, irq, nvic_disable, nvic_enable, read32, write32};

use crate::cmdbuf::{ALL_TILES_MASK, CommandBuffer, StereoTrack, TessConfig};
#[cfg(feature = "legacy-bitmap-font")]
use crate::font::FontAtlas;
use crate::regs::{
    self, GpuError, SourceDesc, SourceFormat, SurfaceDesc, TargetFormat,
};
use crate::{
    GPU_CMD_WORDS, GPU_GRAD_SLOTS, GPU_L8_BYTES, GPU_L8_STRIDE, GPU_TESS_BYTES, GPU_VIEWPORT_H,
    GPU_VIEWPORT_W,
};

/// Default GC265 operating frequency in MHz.
pub const GPU_DEFAULT_FREQ_MHZ: u32 = 200;
/// NVIC interrupt priority for `irq::GPU` (`33`), matching Stock `1.0.8.13` (`0xA0`).
const GPU_IRQ_PRIORITY: u8 = 0xA0;
/// Async submission completion timeout in milliseconds.
const GPU_SUBMIT_TIMEOUT_MS: u64 = 500;
/// Synchronous init / recovery flush poll timeout in microseconds.
const GPU_SYNC_TIMEOUT_US: u64 = 50_000;

/// Signal raised by [`orange_irq_gpu`] when the GPU completes a command buffer or faults.
static GPU_DONE_SIGNAL: Signal<CriticalSectionRawMutex, u32> = Signal::new();
/// Most recent non-zero `INTR_ACK` flags observed in [`orange_irq_gpu`].
static LAST_IRQ_FLAGS: AtomicU32 = AtomicU32::new(0);
/// Cumulative count of non-zero GPU interrupts serviced.
static IRQ_COUNT: AtomicU32 = AtomicU32::new(0);

/// NVIC 33 (`irq::GPU`) interrupt handler bound in `orange-boot`'s vector table.
///
/// Reads `INTR_ACK` (`0x401F_0010`, read-to-clear), records diagnostics, and wakes
/// [`GpuDevice::submit_async`].
#[unsafe(no_mangle)]
pub extern "C" fn orange_irq_gpu() {
    let flags = unsafe { read32(base::GPU + regs::INTR_ACK) };
    if flags != 0 {
        LAST_IRQ_FLAGS.store(flags, Ordering::Release);
        IRQ_COUNT.fetch_add(1, Ordering::Relaxed);
        GPU_DONE_SIGNAL.signal(flags);
    }
}

/// Cumulative count of GPU completion/error interrupts observed since boot.
#[inline]
pub fn irq_count() -> u32 {
    IRQ_COUNT.load(Ordering::Relaxed)
}

/// Last non-zero `INTR_ACK` bitmask observed by [`orange_irq_gpu`].
#[inline]
pub fn last_irq_flags() -> u32 {
    LAST_IRQ_FLAGS.load(Ordering::Acquire)
}

/// Translate a Cortex-M55 CPU address into the BEST1700 GPU AXI bus address.
///
/// - AP DTCM (`0x2000_0000..0x2040_0000`) -> SysBus alias (`+0x0100_0000`)
/// - Cached PSRAM (`0x1800_0000..0x1C00_0000`) -> Uncached alias (`+0x2000_0000`)
/// - All other addresses -> identity
#[inline]
pub const fn to_gpu_bus_addr(cpu_addr: u32) -> u32 {
    if cpu_addr >= 0x2000_0000 && cpu_addr < 0x2040_0000 {
        cpu_addr + 0x0100_0000
    } else if cpu_addr >= 0x1800_0000 && cpu_addr < 0x1C00_0000 {
        cpu_addr + 0x2000_0000
    } else {
        cpu_addr
    }
}

/// Probed hardware identification and active clock configuration of the GC265 GPU.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuInfo {
    pub chip_id: u32,
    pub chip_rev: u32,
    pub cid: u32,
    pub freq_mhz: u32,
}

/// 64-byte-aligned static DTCM buffers owned exclusively by [`GpuDevice`].
///
/// All arrays are sized as exact multiples of 64 bytes so every sub-buffer (including each
/// of the 4 gradient ramp slots) satisfies GC265's 64-byte AXI alignment requirement.
#[repr(C, align(64))]
pub struct GpuWorkspace {
    /// `540 × 220` `L8` render target (`576`-byte stride, `126,720` B).
    pub l8_fb: [u8; GPU_L8_BYTES],
    /// Hardware vector tessellation scratch buffer (`29,696` B for `540 × 220`).
    pub tess_buf: [u8; GPU_TESS_BYTES],
    /// Primary 48 KiB (`12288`-word) GPU command buffer.
    pub cmd_buf: CommandBuffer<GPU_CMD_WORDS>,
    /// Dedicated 32-word command buffer for recovery flush and tessellation re-init.
    pub recovery_buf: CommandBuffer<32>,
    /// 8× 256-byte `L8` linear gradient ramps (each 64-byte aligned).
    pub grad_ramps: [[u8; 256]; GPU_GRAD_SLOTS],
    /// Cached `(y0, y1)` key per gradient ramp slot (`0` = empty, `0x0001_0000 | (y0<<8) | y1`).
    pub grad_ramp_keys: [u32; GPU_GRAD_SLOTS],
    /// Optional legacy `512 × 120` `A8` ASCII glyph atlas (`61,440` B, gated by `legacy-bitmap-font`).
    #[cfg(feature = "legacy-bitmap-font")]
    pub font_atlas: FontAtlas,
    /// Per-frame Left->Right stereo word-patch log & 16-pixel dirty-tile mask.
    pub stereo: StereoTrack,
    /// Per-eye (`0 = Left`, `1 = Right`) previous-frame 16-pixel dirty-tile masks for zero-ghosting tiled packing.
    pub prev_eye_tiles: [[u64; GPU_VIEWPORT_H]; 2],
}

impl GpuWorkspace {
    const fn new() -> Self {
        // Keep EVERY field zero-initialized so the entire static resides in `.bss`
        // (zero flash footprint / Fast OTA payload bloat). Runtime non-zero defaults are
        // written in `GpuDevice::init()`.
        Self {
            l8_fb: [0u8; GPU_L8_BYTES],
            tess_buf: [0u8; GPU_TESS_BYTES],
            cmd_buf: CommandBuffer::new(),
            recovery_buf: CommandBuffer::new(),
            grad_ramps: [[0u8; 256]; GPU_GRAD_SLOTS],
            grad_ramp_keys: [0u32; GPU_GRAD_SLOTS],
            #[cfg(feature = "legacy-bitmap-font")]
            font_atlas: FontAtlas::new(),
            stereo: StereoTrack::new(),
            prev_eye_tiles: [[0u64; GPU_VIEWPORT_H]; 2],
        }
    }

    /// GPU bus descriptor for the `540 × 220` `L8` render target.
    #[inline]
    pub fn target_surface(&self) -> SurfaceDesc {
        SurfaceDesc {
            bus_addr: to_gpu_bus_addr(self.l8_fb.as_ptr() as u32),
            width: GPU_VIEWPORT_W as u16,
            height: GPU_VIEWPORT_H as u16,
            stride: GPU_L8_STRIDE as u32,
            format: TargetFormat::L8,
        }
    }

    /// GPU bus address of the tessellation buffer.
    #[inline]
    pub fn tess_bus_addr(&self) -> u32 {
        to_gpu_bus_addr(self.tess_buf.as_ptr() as u32)
    }

    /// GPU bus descriptor for the packed legacy `A8` ASCII font atlas.
    #[cfg(feature = "legacy-bitmap-font")]
    #[inline]
    pub fn font_source(&self) -> SourceDesc {
        self.font_atlas
            .source_desc(to_gpu_bus_addr(self.font_atlas.as_ptr() as u32))
    }

    /// GPU bus addresses of all `256 × 1` `L8` gradient ramp slots.
    #[inline]
    pub fn grad_bus_addrs(&self) -> [u32; GPU_GRAD_SLOTS] {
        core::array::from_fn(|i| to_gpu_bus_addr(self.grad_ramps[i].as_ptr() as u32))
    }

    /// GPU bus descriptor for gradient ramp slot `slot` (`0..GPU_GRAD_SLOTS`).
    #[inline]
    pub fn grad_source(&self, slot: usize) -> SourceDesc {
        SourceDesc {
            bus_addr: to_gpu_bus_addr(self.grad_ramps[slot].as_ptr() as u32),
            width: 256,
            height: 1,
            stride: 256,
            format: SourceFormat::L8,
            premultiplied: true,
        }
    }
}

struct StaticGpuWorkspace(UnsafeCell<GpuWorkspace>);

// SAFETY: Exclusive mutable access is enforced via atomic compare-exchange in `take_gpu_workspace`.
unsafe impl Sync for StaticGpuWorkspace {}

static GPU_WORKSPACE: StaticGpuWorkspace = StaticGpuWorkspace(UnsafeCell::new(GpuWorkspace::new()));
static GPU_WORKSPACE_TAKEN: AtomicBool = AtomicBool::new(false);

/// Acquire exclusive ownership of the static DTCM [`GpuWorkspace`] (succeeds once per boot).
pub fn take_gpu_workspace() -> Result<&'static mut GpuWorkspace, GpuError> {
    if GPU_WORKSPACE_TAKEN
        .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
        .is_ok()
    {
        // SAFETY: Atomic CAS guarantees unique &'static mut access.
        Ok(unsafe { &mut *GPU_WORKSPACE.0.get() })
    } else {
        Err(GpuError::AlreadyTaken)
    }
}

/// Execute the exact Stock `1.0.8.13` `AQHiClockControl` (`0x00`) soft-reset sequence
/// and poll `IDLE (0x04) & 0x0B05 == 0x0B05` with bounded exponential backoff.
fn soft_reset_hw() -> Result<(), GpuError> {
    unsafe {
        // 1. Clear bit 1
        let mut clk = read32(base::GPU + regs::CLOCK_CTRL) & !0x2;
        write32(base::GPU + regs::CLOCK_CTRL, clk);
        cortex_m::asm::dsb();
        time::delay_ms(1);

        // 2. Load full-scale clock divisor (FSCALE=64 + FSCALE_CMD_LOAD)
        clk = (clk & !0x3FC) | 0x300;
        write32(base::GPU + regs::CLOCK_CTRL, clk);
        cortex_m::asm::dsb();
        time::delay_ms(1);

        // 3. Clear FSCALE_CMD_LOAD
        clk &= !0x200;
        write32(base::GPU + regs::CLOCK_CTRL, clk);
        cortex_m::asm::dsb();
        time::delay_ms(5);

        // 4. Assert ISOLATE_GPU (bit 19) then SOFT_RESET (bit 12)
        let base_clk = read32(base::GPU + regs::CLOCK_CTRL);
        write32(base::GPU + regs::CLOCK_CTRL, base_clk | 0x0008_0000);
        write32(base::GPU + regs::CLOCK_CTRL, base_clk | 0x0008_1000);
        cortex_m::asm::dsb();
        time::delay_ms(5);

        // 5. Release SOFT_RESET then ISOLATE_GPU
        write32(base::GPU + regs::CLOCK_CTRL, base_clk | 0x0008_0000);
        write32(base::GPU + regs::CLOCK_CTRL, base_clk & !0x0008_1000);
        cortex_m::asm::dsb();
    }

    // 6. Bounded poll for idle (2, 4, 8, 16, 32, 64, 128 ms max = ~254 ms).
    // Check immediately first so Renode (where IDLE reads 0x7FFF_FFFF) exits without extra delay.
    let mut wait_ms = 2u32;
    for _ in 0..8 {
        let idle = unsafe { read32(base::GPU + regs::IDLE) };
        if (idle & regs::IDLE_MASK) == regs::IDLE_MASK {
            return Ok(());
        }
        time::delay_ms(wait_ms);
        wait_ms = wait_ms.saturating_mul(2).min(128);
    }

    let idle = unsafe { read32(base::GPU + regs::IDLE) };
    if (idle & regs::IDLE_MASK) == regs::IDLE_MASK {
        Ok(())
    } else {
        Err(GpuError::ResetTimeout)
    }
}

/// Submit a small command buffer synchronously while NVIC `irq::GPU` is masked,
/// polling `INTR_ACK (0x10)` directly with a bounded timeout.
fn submit_sync_masked<const N: usize>(cmd_buf: &CommandBuffer<N>) -> Result<u32, GpuError> {
    if cmd_buf.len_words() == 0 {
        return Ok(0);
    }
    unsafe {
        // Clear any pending flags and ensure hardware latches events into INTR_ACK.
        let _ = read32(base::GPU + regs::INTR_ACK);
        write32(base::GPU + regs::INTR_ENBL, 0x7FFF_FFFF);
        cortex_m::asm::dsb();

        write32(
            base::GPU + regs::CMD_ADDR,
            to_gpu_bus_addr(cmd_buf.as_ptr() as u32),
        );
        write32(base::GPU + regs::CMD_CTRL, cmd_buf.units());
        cortex_m::asm::dsb();
    }

    let start_us = time::now_us();
    loop {
        let flags = unsafe { read32(base::GPU + regs::INTR_ACK) };
        if flags != 0 {
            let axi = unsafe { read32(base::GPU + regs::AXI_STATUS) };
            if (flags & regs::IRQ_BUS_ERR) != 0 || (axi & regs::AXI_ERROR_MASK) != 0 {
                return Err(GpuError::BusError { irq: flags, axi });
            }
            if (flags & regs::IRQ_CMD_ERR) != 0 {
                return Err(GpuError::CmdError(flags));
            }
            return Ok(flags);
        }
        if time::now_us().wrapping_sub(start_us) >= GPU_SYNC_TIMEOUT_US {
            return Err(GpuError::SubmitTimeout);
        }
        core::hint::spin_loop();
    }
}

/// Active BEST1700 `GC265` (`GCNanoUltraV`) hardware GPU device handle.
pub struct GpuDevice {
    ws: &'static mut GpuWorkspace,
    info: GpuInfo,
    tess_cfg: TessConfig,
    needs_tess_reinit: bool,
    awake: bool,
}

impl GpuDevice {
    /// Bring up the GC265 GPU at 200 MHz, verify `CHIP_ID == 0x0265`, populate the
    /// `A8` glyph atlas, initialize hardware tessellation registers, and enable NVIC 33.
    pub fn init() -> Result<Self, GpuError> {
        let ws = take_gpu_workspace()?;
        ws.prev_eye_tiles = [[ALL_TILES_MASK; GPU_VIEWPORT_H]; 2];
        ws.grad_ramp_keys = [0u32; GPU_GRAD_SLOTS];
        #[cfg(feature = "legacy-bitmap-font")]
        ws.font_atlas.populate();

        let freq_mhz = GPU_DEFAULT_FREQ_MHZ;
        silicon::enable_gpu_clocks(freq_mhz);
        if !silicon::gpu_clocks_ready() {
            return Err(GpuError::ClockNotReady);
        }

        // Mask NVIC during bring-up soft-reset and one-time tessellation init submit.
        nvic_disable(irq::GPU);
        soft_reset_hw()?;

        let chip_id = unsafe { read32(base::GPU + regs::CHIP_ID) };
        let chip_rev = unsafe { read32(base::GPU + regs::CHIP_REV) };
        let cid = unsafe { read32(base::GPU + regs::CHIP_CID) };
        if chip_id != regs::CHIP_ID_GC265 {
            return Err(GpuError::UnexpectedChipId(chip_id));
        }

        let tess_cfg = TessConfig::for_dimensions(GPU_VIEWPORT_W as u16, GPU_VIEWPORT_H as u16);
        let tess_bus = ws.tess_bus_addr();
        ws.recovery_buf.reset();
        ws.recovery_buf.encode_init_tessellation(tess_bus, &tess_cfg)?;
        ws.recovery_buf.encode_finish()?;
        submit_sync_masked(&ws.recovery_buf)?;

        // Enable interrupts cleanly for normal async operation.
        GPU_DONE_SIGNAL.reset();
        LAST_IRQ_FLAGS.store(0, Ordering::Release);
        unsafe {
            let _ = read32(base::GPU + regs::INTR_ACK);
            write32(base::GPU + regs::INTR_ENBL, 0x7FFF_FFFF);
        }
        nvic_enable(irq::GPU, GPU_IRQ_PRIORITY);

        let info = GpuInfo {
            chip_id,
            chip_rev,
            cid,
            freq_mhz,
        };

        orange_hal::log_println!(
            "[GPU] GC265 ready | id=0x{:04X} rev=0x{:04X} cid=0x{:04X} | {}MHz | L8 {}x{} + {}KiB tess | mve={} (mvfr1=0x{:08X})",
            info.chip_id,
            info.chip_rev,
            info.cid,
            info.freq_mhz,
            GPU_VIEWPORT_W,
            GPU_VIEWPORT_H,
            GPU_TESS_BYTES / 1024,
            crate::pack::has_helium_mve(),
            crate::pack::mvfr1_raw(),
        );

        Ok(Self {
            ws,
            info,
            tess_cfg,
            needs_tess_reinit: false,
            awake: true,
        })
    }

    /// Return probed chip ID, revision, customer ID, and frequency.
    #[inline]
    pub const fn info(&self) -> GpuInfo {
        self.info
    }

    /// Return the active tessellation configuration (`540 × 220`).
    #[inline]
    pub const fn tess_config(&self) -> TessConfig {
        self.tess_cfg
    }

    /// Shared access to the owned static [`GpuWorkspace`].
    #[inline]
    pub fn workspace(&self) -> &GpuWorkspace {
        self.ws
    }

    /// Mutable access to the owned static [`GpuWorkspace`].
    #[inline]
    pub fn workspace_mut(&mut self) -> &mut GpuWorkspace {
        self.ws
    }

    /// Wake the GPU from light clock-gated sleep (`silicon::gpu_wakeup`).
    #[inline]
    pub fn wakeup(&mut self) {
        if !self.awake {
            silicon::gpu_wakeup();
            self.awake = true;
        }
    }

    /// Place the GPU into light clock-gated sleep without losing register state.
    #[inline]
    pub fn sleep(&mut self) {
        if self.awake {
            silicon::gpu_sleep();
            self.awake = false;
        }
    }

    /// Submit the primary `ws.cmd_buf` asynchronously and await NVIC 33 completion.
    ///
    /// Returns the elapsed hardware execution time in microseconds. Automatically runs
    /// [`Self::recover_sync`] on timeout, command error, or AXI bus error.
    pub async fn submit_async(&mut self) -> Result<u32, GpuError> {
        self.wakeup();
        if self.ws.cmd_buf.len_words() == 0 {
            return Ok(0);
        }

        // If a previous fault triggered `recover_sync()`, transparently restore tessellation state
        // using `recovery_buf` without disturbing the caller's queued `cmd_buf`.
        if self.needs_tess_reinit {
            nvic_disable(irq::GPU);
            let tess_bus = self.ws.tess_bus_addr();
            self.ws.recovery_buf.reset();
            self.ws
                .recovery_buf
                .encode_init_tessellation(tess_bus, &self.tess_cfg)?;
            self.ws.recovery_buf.encode_finish()?;
            let init_res = submit_sync_masked(&self.ws.recovery_buf);
            GPU_DONE_SIGNAL.reset();
            nvic_enable(irq::GPU, GPU_IRQ_PRIORITY);
            if let Err(err) = init_res {
                self.recover_sync();
                return Err(err);
            }
            self.needs_tess_reinit = false;
        }

        let start_us = time::now_us();
        GPU_DONE_SIGNAL.reset();
        LAST_IRQ_FLAGS.store(0, Ordering::Release);

        let cmd_bus = to_gpu_bus_addr(self.ws.cmd_buf.as_ptr() as u32);
        let units = self.ws.cmd_buf.units();

        // DTCM is Normal Non-Cacheable (MPU region 5); DSB ensures all command & ramp writes
        // are globally visible on the SysBus before ringing `CMD_CTRL`.
        cortex_m::asm::dsb();
        unsafe {
            write32(base::GPU + regs::CMD_ADDR, cmd_bus);
            write32(base::GPU + regs::CMD_CTRL, units);
        }

        match with_timeout(
            Duration::from_millis(GPU_SUBMIT_TIMEOUT_MS),
            GPU_DONE_SIGNAL.wait(),
        )
        .await
        {
            Ok(flags) => {
                let axi = unsafe { read32(base::GPU + regs::AXI_STATUS) };
                if (flags & regs::IRQ_BUS_ERR) != 0 || (axi & regs::AXI_ERROR_MASK) != 0 {
                    orange_hal::log_println!(
                        "[GPU] BUS ERROR irq=0x{:08X} axi=0x{:08X} -> recovering",
                        flags,
                        axi
                    );
                    self.recover_sync();
                    return Err(GpuError::BusError { irq: flags, axi });
                }
                if (flags & regs::IRQ_CMD_ERR) != 0 {
                    orange_hal::log_println!(
                        "[GPU] CMD ERROR irq=0x{:08X} -> recovering",
                        flags
                    );
                    self.recover_sync();
                    return Err(GpuError::CmdError(flags));
                }
                let elapsed_us = time::now_us().wrapping_sub(start_us) as u32;
                Ok(elapsed_us)
            }
            Err(_) => {
                orange_hal::log_println!("[GPU] SUBMIT TIMEOUT (>500ms) -> recovering");
                self.recover_sync();
                Err(GpuError::SubmitTimeout)
            }
        }
    }

    /// Exact Stock `1.0.8.13` synchronous GPU error/hang recovery sequence.
    ///
    /// Disables NVIC 33, cycles GPU clocks with AXI LP handshake, waits 610 us, re-enables
    /// clocks, runs `AQHiClockControl` soft-reset, submits the 4-QWORD recovery flush,
    /// re-enables interrupts, and schedules tessellation re-initialization.
    pub fn recover_sync(&mut self) {
        nvic_disable(irq::GPU);
        silicon::disable_gpu_clocks();
        time::delay_us(610);
        silicon::enable_gpu_clocks(self.info.freq_mhz);
        let _ = soft_reset_hw();

        let _ = self.ws.recovery_buf.encode_recovery_flush();
        let _ = submit_sync_masked(&self.ws.recovery_buf);

        GPU_DONE_SIGNAL.reset();
        LAST_IRQ_FLAGS.store(0, Ordering::Release);
        unsafe {
            let _ = read32(base::GPU + regs::INTR_ACK);
            write32(base::GPU + regs::INTR_ENBL, 0x7FFF_FFFF);
        }
        nvic_enable(irq::GPU, GPU_IRQ_PRIORITY);
        self.needs_tess_reinit = true;
        self.awake = true;
    }
}
