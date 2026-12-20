//! Trial boot guard, timed auto-rollback, and persistent RAM record/log readers.
//!
//! Hardware & recovery invariants (verified against BOOT2 1.0.7.22 / 1.0.8.13):
//! - Uncached NOR validation block (`ota_flag` at `0x3018_8000`):
//!   - `+0x20` (`0x3018_8020`): magic `0x4F54_4156` (`"OTAV"`)
//!   - `+0x24` (`0x3018_8024`): state `0x5045_4E44` (`"PEND"`), `0x5242_4B21` (`"RBK!"`),
//!     `0x4144_4F50` (`"ADOP"`), or `0xFFFF_FFFF` (idle/confirmed)
//!   - `+0x38` (`0x3018_8038`): boot attempts counter incremented by BOOT2 before AP jump
//! - On a real silicon trial (`OTAV` + `PEND`, `attempts >= 1`), a warm chip reset via
//!   `soc_reset(false)` without confirming causes BOOT2 to automatically enter recovery
//!   and restore the backup stock image (`1.0.8.13`) with zero NOR writes by this AP.
//! - Persistent DTCM records (`0x202E_0000`, `0x202E_0800`) and 16 KiB RAM ring log
//!   (`0x202E_2000`) survive warm chip reset and rollback so post-boot diagnostics can
//!   be streamed over BLE service `0xF3`.

use core::cell::Cell;
use core::ptr::{read_volatile, write_volatile};
use core::sync::atomic::{AtomicBool, AtomicU32, Ordering};
use cortex_m::interrupt::Mutex;
use orange_pac::{base, cmu, mem, read8, read32};

use crate::{BOOT_RECORD_MAGIC, BootRecord, display_emergency_off, soc_reset};

// ============================================================================
// OTAV Validation Block Constants (Uncached NOR @ 0x3018_8000)
// ============================================================================

/// Address of the `OTAV` magic word (`0x3018_8020`).
pub const OTAV_MAGIC_ADDR: u32 = mem::OTA_FLAG_UNCACHED + 0x20;
/// Address of the `OTAV` state word (`0x3018_8024`).
pub const OTAV_STATE_ADDR: u32 = mem::OTA_FLAG_UNCACHED + 0x24;
/// Address of the BOOT2 trial attempts counter (`0x3018_8038`).
pub const OTAV_ATTEMPTS_ADDR: u32 = mem::OTA_FLAG_UNCACHED + 0x38;

/// Expected magic word `"OTAV"` (`0x4F54_4156`).
pub const OTAV_MAGIC: u32 = 0x4F54_4156;
/// State word `"PEND"` (`0x5045_4E44`): trial boot in progress.
pub const OTAV_STATE_PEND: u32 = 0x5045_4E44;
/// State word `"RBK!"` (`0x5242_4B21`): rollback requested.
pub const OTAV_STATE_RBK: u32 = 0x5242_4B21;
/// State word `"ADOP"` (`0x4144_4F50`): adopted.
pub const OTAV_STATE_ADOP: u32 = 0x4144_4F50;
/// State word `0xFFFF_FFFF`: idle / confirmed.
pub const OTAV_STATE_IDLE: u32 = 0xFFFF_FFFF;

/// Uncached NOR address of the `RayNeoOrange` payload magic when packed behind `OrangeBootMux`
/// in a dual-payload `1.0.8.13` `nuttx_ap.bin` (`0x30A9_2000`, 8 KiB sector aligned).
pub const MUX_PAYLOAD_MAGIC_ADDR: u32 = 0x30A9_2000;
/// Payload magic `"ORNG"` (`0x4F52_4E47`) written at `0x30A9_2000` by `pack_dual_10813.py`.
pub const MUX_PAYLOAD_MAGIC: u32 = 0x4F52_4E47;
/// Uncached NOR address of the one-shot `OrangeBootMux` trial latch (`0x30BF_0000`).
/// Starts `0xFFFF_FFFF` (`ARMED`) and is burned `1->0` to `0x0000_0000` (`CONSUMED`) in ITCM
/// BEFORE `OrangeBootMux` jumps to `RayNeoOrange`, guaranteeing the next reset boots Stock 1.0.8.13.
pub const MUX_TRIAL_LATCH_ADDR: u32 = 0x30BF_0000;
/// Value of [`MUX_TRIAL_LATCH_ADDR`] once the one-shot trial has been consumed.
pub const MUX_TRIAL_LATCH_CONSUMED: u32 = 0x0000_0000;

/// Default trial duration: 3 minutes (`180_000` ms).
pub const DEFAULT_TRIAL_DURATION_MS: u64 = 180_000;

/// `BootRecord.reason` code for clean timed or manual trial rollback.
pub const BOOT_REASON_TRIAL_END: u32 = 7;

// Conservative slow-clock nominal rate (16384 Hz on BEST1700 silicon, 16000 Hz in Renode).
const SLOW_CLOCK_HZ: u64 = 16_384;

// Persistent RAM ring log layout (must match `orange_hal::uart` at `0x202E_2000`).
const RAM_LOG_MAGIC: u32 = 0x4F52_474C; // "ORGL"

#[repr(C)]
struct RamLogHeader {
    magic: u32,
    write_pos: u32,
    total_written: u32,
    reserved: u32,
}

const RAM_LOG_HEADER_SIZE: usize = core::mem::size_of::<RamLogHeader>();
const RAM_LOG_BODY_SIZE: usize = mem::RAM_LOG_SIZE - RAM_LOG_HEADER_SIZE;

// ============================================================================
// Trial Configuration & State
// ============================================================================

/// Configuration for the timed trial auto-rollback guard.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct TrialConfig {
    /// Maximum runtime in milliseconds before triggering automatic rollback to stock firmware.
    pub duration_ms: u64,
}

impl Default for TrialConfig {
    #[inline]
    fn default() -> Self {
        Self {
            duration_ms: DEFAULT_TRIAL_DURATION_MS,
        }
    }
}

/// Decoded trial boot status inspected from the uncached `OTAV` block (`0x3018_8020`).
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TrialState {
    /// BOOT2 launched this image on an active `OTAV/PEND` trial.
    TrialActive { attempts: u32 },
    /// No active `OTAV/PEND` trial (e.g. standalone Renode simulation or non-trial boot).
    NotOnTrial { raw_state: u32 },
}

impl TrialState {
    /// Returns `true` if BOOT2 actually launched this image as an active `OTAV/PEND` trial.
    #[inline]
    pub const fn is_real_trial(self) -> bool {
        matches!(self, Self::TrialActive { .. })
    }
}

// Cached state initialized once by `boot_guard()`.
static GUARD_INITIALIZED: AtomicBool = AtomicBool::new(false);
static IS_REAL_TRIAL: AtomicBool = AtomicBool::new(false);
static CACHED_STATE_OR_ATTEMPTS: AtomicU32 = AtomicU32::new(OTAV_STATE_IDLE);
static START_SLOW_TICKS: AtomicU32 = AtomicU32::new(0);
static START_FAST_MS: Mutex<Cell<u64>> = Mutex::new(Cell::new(0));

/// Read `(magic, state, attempts)` from uncached `OTAV` until two consecutive reads agree.
fn read_otav_stable() -> (u32, u32, u32) {
    let mut prev = unsafe {
        (
            read32(OTAV_MAGIC_ADDR),
            read32(OTAV_STATE_ADDR),
            read32(OTAV_ATTEMPTS_ADDR),
        )
    };
    for _ in 0..4 {
        let cur = unsafe {
            (
                read32(OTAV_MAGIC_ADDR),
                read32(OTAV_STATE_ADDR),
                read32(OTAV_ATTEMPTS_ADDR),
            )
        };
        if cur == prev {
            return cur;
        }
        prev = cur;
    }
    prev
}

/// Returns `true` when running inside a dual-payload `1.0.8.13` `OrangeBootMux` image whose
/// one-shot NOR trial latch (`0x30B5_E000`) has already been burned to `0x0000_0000`.
#[inline]
pub fn is_mux_10813_trial() -> bool {
    let payload_magic = unsafe { read32(MUX_PAYLOAD_MAGIC_ADDR) };
    let latch = unsafe { read32(MUX_TRIAL_LATCH_ADDR) };
    payload_magic == MUX_PAYLOAD_MAGIC && latch == MUX_TRIAL_LATCH_CONSUMED
}

/// Inspect the live `OTAV` block at `0x3018_8020` (and `OrangeBootMux` one-shot latch at
/// `0x30B5_E000`) without modifying flash or state.
pub fn inspect_trial_state() -> TrialState {
    let (magic, state, attempts) = read_otav_stable();
    if magic == OTAV_MAGIC && state == OTAV_STATE_PEND {
        TrialState::TrialActive { attempts }
    } else if is_mux_10813_trial() {
        TrialState::TrialActive { attempts: 1 }
    } else {
        TrialState::NotOnTrial { raw_state: state }
    }
}

/// Return the [`TrialState`] captured at early boot by [`boot_guard`] (or inspect live if called earlier).
pub fn trial_state() -> TrialState {
    if !GUARD_INITIALIZED.load(Ordering::Acquire) {
        return inspect_trial_state();
    }
    let val = CACHED_STATE_OR_ATTEMPTS.load(Ordering::Acquire);
    if IS_REAL_TRIAL.load(Ordering::Acquire) {
        TrialState::TrialActive { attempts: val }
    } else {
        TrialState::NotOnTrial { raw_state: val }
    }
}

/// Returns `true` if this boot is an active BOOT2 `OTAV/PEND` trial.
#[inline]
pub fn is_real_trial() -> bool {
    trial_state().is_real_trial()
}

/// Early-boot trial guard called in `_orange_rust_entry()` before `analog_boot()` and `orange_main()`.
///
/// Captures the `OTAV` state and both hardware clock origins (6 MHz fast counter and ~16 kHz AON
/// slow counter), updates `BootRecord`, and logs whether this run is a live trial or `SIM_NO_OTAV`.
pub fn boot_guard() -> TrialState {
    let (magic, raw_state, attempts) = read_otav_stable();
    let fast_ms = orange_hal::time::now_ms();
    let slow_ticks = unsafe { read32(base::AON_CMU + cmu::AON_SLOW_TICKS) };

    cortex_m::interrupt::free(|cs| {
        START_FAST_MS.borrow(cs).set(fast_ms);
    });
    START_SLOW_TICKS.store(slow_ticks, Ordering::Release);

    unsafe {
        let cur = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        write_volatile(&mut (*cur).otav_state, raw_state);
        write_volatile(&mut (*cur).otav_attempts, attempts);
    }

    if magic == OTAV_MAGIC && raw_state == OTAV_STATE_PEND {
        IS_REAL_TRIAL.store(true, Ordering::Release);
        CACHED_STATE_OR_ATTEMPTS.store(attempts, Ordering::Release);
        GUARD_INITIALIZED.store(true, Ordering::Release);

        orange_hal::log_println!(
            "[BOOT] guard: OTAV/PEND trial active (attempts={}, default_limit={}s)",
            attempts,
            DEFAULT_TRIAL_DURATION_MS / 1_000
        );
        TrialState::TrialActive { attempts }
    } else if is_mux_10813_trial() {
        IS_REAL_TRIAL.store(true, Ordering::Release);
        CACHED_STATE_OR_ATTEMPTS.store(1, Ordering::Release);
        GUARD_INITIALIZED.store(true, Ordering::Release);

        orange_hal::log_println!(
            "[BOOT] guard: MUX-1.0.8.13 one-shot trial active (latch=CONSUMED, default_limit={}s)",
            DEFAULT_TRIAL_DURATION_MS / 1_000
        );
        TrialState::TrialActive { attempts: 1 }
    } else {
        IS_REAL_TRIAL.store(false, Ordering::Release);
        CACHED_STATE_OR_ATTEMPTS.store(raw_state, Ordering::Release);
        GUARD_INITIALIZED.store(true, Ordering::Release);

        orange_hal::log_println!(
            "[BOOT] guard: SIM_NO_OTAV (magic=0x{:08X} state=0x{:08X} attempts=0x{:08X})",
            magic,
            raw_state,
            attempts
        );
        TrialState::NotOnTrial { raw_state }
    }
}

/// Elapsed milliseconds since [`boot_guard`] ran, taking the maximum of the 6 MHz fast counter
/// and the ~16 kHz AON slow counter so neither stalled clock can prevent trial expiration.
pub fn trial_elapsed_ms() -> u64 {
    let now_fast = orange_hal::time::now_ms();
    if !GUARD_INITIALIZED.load(Ordering::Acquire) {
        return now_fast;
    }

    let start_fast = cortex_m::interrupt::free(|cs| START_FAST_MS.borrow(cs).get());
    let fast_elapsed = now_fast.saturating_sub(start_fast);

    let now_slow = unsafe { read32(base::AON_CMU + cmu::AON_SLOW_TICKS) };
    let start_slow = START_SLOW_TICKS.load(Ordering::Acquire);
    let slow_delta = now_slow.wrapping_sub(start_slow) as u64;
    let slow_elapsed = slow_delta.saturating_mul(1_000) / SLOW_CLOCK_HZ;

    fast_elapsed.max(slow_elapsed)
}

/// Remaining milliseconds before a trial with budget `duration_ms` expires (`0` once expired).
#[inline]
pub fn trial_remaining_ms(duration_ms: u64) -> u64 {
    duration_ms.saturating_sub(trial_elapsed_ms())
}

/// Returns `true` once elapsed runtime has reached or exceeded `duration_ms`.
#[inline]
pub fn trial_expired(duration_ms: u64) -> bool {
    trial_elapsed_ms() >= duration_ms
}

/// Cleanly terminate the trial and trigger warm chip reset back to BOOT2 auto-rollback.
///
/// Records `BootRecord.reason = 7` and writes a non-volatile flight-recorder slot (`0x100`)
/// with diagnostic `(tag, detail)` so Stock `OrangeDiag` always reports why a rollback occurred.
pub fn end_trial_and_rollback_with(tag: u32, detail: u32) -> ! {
    unsafe {
        let rec = mem::BOOT_RECORD_ADDR as *mut BootRecord;
        let stage = read_volatile(&(*rec).stage);
        write_volatile(&mut (*rec).reason, BOOT_REASON_TRIAL_END);
        crate::record_flight_slot(0x100, BOOT_REASON_TRIAL_END, stage, tag, detail);
    }
    orange_hal::log_println!("[BOOT] trial ended -> rolling back");
    display_emergency_off();
    soc_reset(false)
}

/// Cleanly terminate the trial and trigger warm chip reset back to BOOT2 auto-rollback.
///
/// Records `BootRecord.reason = 7`, emits `[BOOT] trial ended -> rolling back`, cuts panel
/// supplies via [`display_emergency_off`], and calls [`soc_reset`]`(false)` so BOOT2 sees
/// `OTAV/PEND` with `attempts >= 1` and automatically restores stock firmware (`1.0.8.13`).
pub fn end_trial_and_rollback() -> ! {
    end_trial_and_rollback_with(0x5452_4941, 0) // "TRIA"
}

// ============================================================================
// Persistent Boot Record & RAM Ring Log Readers (for BLE 0xF3 Diagnostics)
// ============================================================================

/// Read the current persistent [`BootRecord`] (`0x202E_0000`) and, if valid, the archived
/// previous run's [`BootRecord`] (`0x202E_0800`).
pub fn read_boot_records() -> (BootRecord, Option<BootRecord>) {
    cortex_m::interrupt::free(|_| unsafe {
        let cur = read_volatile(mem::BOOT_RECORD_ADDR as *const BootRecord);
        let prev = read_volatile(mem::BOOT_RECORD_PREV_ADDR as *const BootRecord);
        let prev_opt = if prev.magic == BOOT_RECORD_MAGIC {
            Some(prev)
        } else {
            None
        };
        (cur, prev_opt)
    })
}

/// Read a chunk of the persistent RAM ring log (`0x202E_2000`) starting at logical byte `offset`.
///
/// Returns `(actual_from, bytes_read, has_more)`:
/// - `actual_from`: starting logical byte offset of the returned slice (clamped up to the
///   oldest surviving byte if the 16 KiB ring has wrapped past `offset`).
/// - `bytes_read`: number of bytes copied into `out[..bytes_read]`.
/// - `has_more`: `true` if unread bytes remain after `actual_from + bytes_read`.
///
/// Callers streaming over BLE (`0xF3` kind 4) should advance their cursor to
/// `actual_from + bytes_read` on each subsequent request.
pub fn read_ram_log_chunk(offset: usize, out: &mut [u8]) -> (usize, usize, bool) {
    cortex_m::interrupt::free(|_| unsafe {
        let hdr = mem::RAM_LOG_ADDR as *const RamLogHeader;
        if read_volatile(&(*hdr).magic) != RAM_LOG_MAGIC {
            return (0, 0, false);
        }

        let write_pos = (read_volatile(&(*hdr).write_pos) as usize) % RAM_LOG_BODY_SIZE;
        let total = read_volatile(&(*hdr).total_written) as usize;
        let retained = total.min(RAM_LOG_BODY_SIZE);
        let oldest = total.saturating_sub(retained);

        let start = offset.clamp(oldest, total);
        let available = total - start;
        let to_read = available.min(out.len());

        let ring_base = (write_pos + RAM_LOG_BODY_SIZE - retained + (start - oldest))
            % RAM_LOG_BODY_SIZE;
        let body_addr = mem::RAM_LOG_ADDR + RAM_LOG_HEADER_SIZE as u32;

        for (i, dst) in out.iter_mut().take(to_read).enumerate() {
            let ring_idx = (ring_base + i) % RAM_LOG_BODY_SIZE;
            *dst = read8(body_addr + ring_idx as u32);
        }

        let has_more = (start + to_read) < total;
        (start, to_read, has_more)
    })
}
