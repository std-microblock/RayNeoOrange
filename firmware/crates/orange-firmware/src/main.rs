#![no_std]
#![no_main]

mod app_set;
mod events;
mod font_loader;

use core::cell::UnsafeCell;
use core::fmt::Write as _;
use core::mem::MaybeUninit;
use core::sync::atomic::{AtomicBool, Ordering};

use embassy_executor::{Executor, Spawner};
use embassy_futures::join::join;
use embassy_futures::select::{Either, select};
use embassy_futures::yield_now;
use embassy_time::{Duration, Timer};
use libm::fabsf;
use orange_app_sdk::{AppId, AppRegistry};
use orange_boot as _; // Links BES v5 header, vector table, SP805 watchdog, MPU, ITCM analog_boot, panic handler
use orange_bt::{BleAppEvent, BtController, BtState, DiagProvider, rnlink};
use orange_display::{
    DisplayController, Eye, MARGIN_LEFT_BYTES, STRIDE, VIEWPORT_HEIGHT, take_stereo_buffers,
};
use orange_font::TtfFont;
use orange_gpu::{DitherMode, Gpu25DCanvas, GpuError, GpuFrameStats};
use orange_gpu_backend::Gc265Backend;
use orange_hal::i2c::I2cBus;
use orange_hal::log_println;
use orange_imu::{
    GestureConfig, GestureEngine, GestureEvent, HardwareTapDebouncer, ImuDriver, ImuKind,
    MountMatrix, SimMotionProfile, SpatialStabilizer, StabilizerConfig, WakeMode as ImuWakeMode,
};
use orange_protocol::music::MusicMessage;
use orange_protocol::notify::NotifyMessage;
use orange_protocol::reader::ReaderMessage;
use orange_protocol::system::SystemMessage;
use orange_protocol::AppPayload;
use orange_sensors::{HoldClickSuppressor, InputEvent, SensorHub, is_button_pressed};
use orange_shell::{HardwareSetting, OrangeShell, PowerState, ShellInput, ShellOutbound};
use orange_ui::StereoPainter;

use crate::app_set::OrangeAppSet;
use crate::events::{
    BLE_OUTBOUND_CH, BleOutbound, FAST_OTA_ACTIVE, IMU_NEED_MOTION_ATOMIC, IMU_WHO_AM_I,
    OS_EVENT_CH, OsEvent, SCREEN_ACTIVE_ATOMIC, TAP_SENS_ATOMIC, TEMPLE_OPEN_ATOMIC,
    WAKE_ANGLE_ATOMIC, WAKE_MODE_ATOMIC, distance_preset_from_u8, post_ble_outbound,
    post_os_event, snapshot_diag, update_diag,
};
use crate::font_loader::{
    FirmwareFontData, GraphicsBuffers, init_graphics_buffers, mount_offline_font,
};

/// Automatic trial rollback timeout (`None` = disabled / unlimited runtime).
/// Feature `test-short-trial` enables a 2.5 s timeout ONLY for automated Renode rollback tests.
#[cfg(not(feature = "test-short-trial"))]
const TRIAL_DURATION_MS: Option<u64> = None;
#[cfg(feature = "test-short-trial")]
const TRIAL_DURATION_MS: Option<u64> = Some(2_500);

/// Critical low-battery threshold (%) at which RayNeoOrange cleanly rolls back to Stock.
const CRITICAL_LOW_BATTERY_PCT: u8 = 10;
/// Critical minimum cell voltage (mV) backup threshold alongside percentage check.
const CRITICAL_LOW_BATTERY_MV: u16 = 3_350;
/// Consecutive 500 ms watchdog beats (1.5 s) required to debounce critical low-battery rollback.
const LOW_BATTERY_DEBOUNCE_BEATS: u8 = 3;

/// Maximum Rust payload staged in DTCM RAM for 5-second BLE Fast Rust OTA (`512 KiB`,
/// fits well inside the 760 KiB `0x30A9_2000..0x30B5_0000` NOR slot).
const FAST_OTA_MAX_RAM_BYTES: usize = 512 * 1024;
const FAST_OTA_CHUNK_HINT: usize = 200;
const FAST_OTA_WIN_HINT: usize = 8;

/// Build identifier surfaced in `0x09 kind=1 OsVersion` and `0xF3 kind=3 BootStatus`.
const ORANGE_OS_VERSION: &str = match option_env!("ORANGE_OS_VERSION") {
    Some(v) => v,
    None => "RayNeoOrange 0.2.0",
};

/// Hold duration (ms) before the smooth 0.85s Long-Press Exit Charge Ring engages.
const HOLD_CHARGE_DELAY_MS: u64 = 220;

static mut EXECUTOR: MaybeUninit<Executor> = MaybeUninit::uninit();
static mut FAST_OTA_BUF: [u8; FAST_OTA_MAX_RAM_BYTES] = [0u8; FAST_OTA_MAX_RAM_BYTES];

struct StaticApps(UnsafeCell<MaybeUninit<OrangeAppSet>>);
unsafe impl Sync for StaticApps {}

struct StaticShell(UnsafeCell<MaybeUninit<OrangeShell>>);
unsafe impl Sync for StaticShell {}

static OS_APPS_SLOT: StaticApps = StaticApps(UnsafeCell::new(MaybeUninit::uninit()));
static OS_SHELL_SLOT: StaticShell = StaticShell(UnsafeCell::new(MaybeUninit::uninit()));
static OS_RUNTIME_TAKEN: AtomicBool = AtomicBool::new(false);

/// Construct [`OrangeAppSet`] and [`OrangeShell`] in static `.bss` storage inside a `#[inline(never)]`
/// helper so LLVM never hoists one-time initialization temporaries into `display_ui_task`'s
/// persistent async state-machine frame on every poll.
#[inline(never)]
fn init_os_runtime() -> (&'static mut OrangeAppSet, &'static mut OrangeShell) {
    assert!(
        OS_RUNTIME_TAKEN
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .is_ok(),
        "OS runtime already initialized"
    );
    unsafe {
        let apps = OrangeAppSet::init_in_place(&mut *OS_APPS_SLOT.0.get());
        let shell_slot = &mut *OS_SHELL_SLOT.0.get();
        let shell = shell_slot.write(OrangeShell::new_active(apps));
        (apps, shell)
    }
}

// ============================================================================
// BLE 0xF3 Remote Diagnostics & Fast Rust OTA Provider (100% Preserved)
// ============================================================================
#[derive(Default)]
struct FastOtaState {
    active: bool,
    expected_size: u32,
    expected_crc32: u32,
    expected_sha256: [u8; 32],
    received: u32,
}

#[derive(Default)]
struct OrangeDiagProvider {
    ota: FastOtaState,
}

impl OrangeDiagProvider {
    fn abort_ota(&mut self) {
        self.ota.active = false;
        self.ota.received = 0;
        FAST_OTA_ACTIVE.store(false, Ordering::Relaxed);
    }
}

impl DiagProvider for OrangeDiagProvider {
    fn os_version(&self) -> &str {
        ORANGE_OS_VERSION
    }

    fn battery_level_pct(&self) -> u8 {
        snapshot_diag().min_battery_pct().unwrap_or(82)
    }

    fn can_end_trial(&self) -> bool {
        true
    }

    fn write_boot_status_json(&mut self, out: &mut heapless::String<384>) {
        let (now_rec, prev_rec) = orange_boot::read_boot_records();
        let analog = orange_boot::last_analog_report();
        let (profile, rem_s) = match TRIAL_DURATION_MS {
            Some(dur) => ("TRIAL TIMED", orange_boot::trial_remaining_ms(dur) / 1000),
            None => ("UNLIMITED", 0),
        };
        let prev_reason = prev_rec.map(|r| r.reason).unwrap_or(0);
        let _ = write!(
            out,
            "{{\"os\":\"{}\",\"profile\":\"{}\",\"left\":{},\"mpu\":{},\"radio_blob\":{},\"fast_ota\":{},\"analog\":\"{}\",\"now\":{{\"boot\":{},\"stage\":{},\"chip\":{},\"pmu\":{},\"otav\":{},\"att\":{}}},\"last\":{{\"reason\":{}}}}}",
            ORANGE_OS_VERSION,
            profile,
            rem_s,
            orange_boot::mpu::is_enabled(),
            orange_bt::has_embedded_radio_blob(),
            orange_boot::guard::is_mux_10813_trial(),
            analog.state.as_str(),
            now_rec.boot_count,
            now_rec.stage,
            now_rec.chip_id,
            now_rec.pmu_id,
            now_rec.otav_state,
            now_rec.otav_attempts,
            prev_reason
        );
    }

    fn read_ram_log_chunk(&mut self, from: u32, buf: &mut [u8]) -> (usize, bool) {
        let (_actual_from, read_len, has_more) = orange_boot::read_ram_log_chunk(from as usize, buf);
        (read_len, has_more)
    }

    fn write_telemetry_json(&mut self, out: &mut heapless::String<384>) {
        let st = snapshot_diag();
        let _ = write!(
            out,
            "{{\"up_ms\":{},\"app\":{},\"page\":{},\"pwr\":{},\"crown\":{},\"bat_l\":{},\"bat_r\":{},\"mv\":{},\"dist\":\"{}\",\"disp_px\":{},\"temple_open\":{},\"lux\":{},\"imu_p\":{:.1},\"imu_r\":{:.1},\"fps\":{}.{},\"frame_us\":{},\"gpu_hw\":{},\"gpu_id\":{},\"build_us\":{},\"gpu_us\":{},\"pack_us\":{},\"scan_us\":{},\"gpu_draws\":{},\"font\":{}}}",
            orange_hal::time::now_ms(),
            st.active_app,
            st.active_app,
            st.power_state,
            st.crown_pos,
            st.battery_left_pct,
            st.battery_right_pct,
            st.battery_mv,
            st.distance_mode.short_label(),
            st.distance_mode.disparity_px(),
            st.temple_open,
            st.light_lux,
            st.imu_pitch_deg,
            st.imu_roll_deg,
            st.fps_x10 / 10,
            st.fps_x10 % 10,
            st.frame_total_us,
            st.gpu_hw,
            st.gpu_chip_id,
            st.gpu_last_build_us,
            st.gpu_last_us,
            st.gpu_last_pack_us,
            st.disp_last_scan_us,
            st.gpu_last_draws,
            st.font_ready
        );
    }

    fn fast_ota_begin(
        &mut self,
        size: u32,
        crc32: u32,
        sha256: &[u8; 32],
        out: &mut heapless::String<160>,
    ) {
        self.abort_ota();
        if !orange_boot::guard::is_mux_10813_trial() {
            let _ = out.push_str("{\"ok\":0,\"err\":\"not_mux_10813\"}");
            return;
        }
        let min_sz = orange_boot::fast_ota::FAST_OTA_MIN_SIZE;
        let max_sz = (FAST_OTA_MAX_RAM_BYTES as u32).min(orange_boot::fast_ota::FAST_OTA_SLOT_MAX);
        if !(min_sz..=max_sz).contains(&size) || (size & 3) != 0 {
            let _ = write!(out, "{{\"ok\":0,\"err\":\"bad_size\",\"max\":{}}}", max_sz);
            return;
        }
        if let Some(bat) = snapshot_diag().min_battery_pct()
            && bat < 20
        {
            let _ = write!(out, "{{\"ok\":0,\"err\":\"low_battery\",\"bat\":{}}}", bat);
            return;
        }

        self.ota = FastOtaState {
            active: true,
            expected_size: size,
            expected_crc32: crc32,
            expected_sha256: *sha256,
            received: 0,
        };
        FAST_OTA_ACTIVE.store(true, Ordering::Relaxed);
        orange_boot::watchdog_feed();
        log_println!(
            "[OTA] Fast Rust OTA begin: size={} B crc32=0x{:08X}",
            size,
            crc32
        );
        let _ = write!(
            out,
            "{{\"ok\":1,\"max\":{},\"chunk\":{},\"win\":{}}}",
            max_sz, FAST_OTA_CHUNK_HINT, FAST_OTA_WIN_HINT
        );
    }

    fn fast_ota_data(
        &mut self,
        offset: u32,
        data: &[u8],
        want_ack: bool,
        out: &mut heapless::String<128>,
    ) -> bool {
        if !self.ota.active {
            let _ = out.push_str("{\"ok\":0,\"err\":\"not_active\"}");
            return true;
        }
        orange_boot::watchdog_feed();
        if offset == self.ota.received {
            let Some(end) = offset.checked_add(data.len() as u32) else {
                let _ = write!(out, "{{\"ok\":0,\"next\":{}}}", self.ota.received);
                return true;
            };
            if end > self.ota.expected_size || (end as usize) > FAST_OTA_MAX_RAM_BYTES {
                let _ = write!(
                    out,
                    "{{\"ok\":0,\"err\":\"overflow\",\"next\":{}}}",
                    self.ota.received
                );
                return true;
            }
            unsafe {
                let dst = core::ptr::addr_of_mut!(FAST_OTA_BUF) as *mut u8;
                core::ptr::copy_nonoverlapping(data.as_ptr(), dst.add(offset as usize), data.len());
            }
            self.ota.received = end;
            if want_ack || self.ota.received == self.ota.expected_size {
                let _ = write!(out, "{{\"ok\":1,\"next\":{}}}", self.ota.received);
                return true;
            }
            false
        } else if offset < self.ota.received {
            if want_ack {
                let _ = write!(out, "{{\"ok\":1,\"next\":{}}}", self.ota.received);
                return true;
            }
            false
        } else {
            let _ = write!(out, "{{\"ok\":0,\"next\":{}}}", self.ota.received);
            true
        }
    }

    fn fast_ota_commit(&mut self, out: &mut heapless::String<160>) -> Option<(u32, u32)> {
        if !self.ota.active {
            let _ = out.push_str("{\"ok\":0,\"err\":\"not_active\"}");
            return None;
        }
        if self.ota.received != self.ota.expected_size {
            let _ = write!(
                out,
                "{{\"ok\":0,\"err\":\"incomplete\",\"got\":{},\"want\":{}}}",
                self.ota.received, self.ota.expected_size
            );
            return None;
        }
        let len = self.ota.expected_size as usize;
        let staged: &[u8] = unsafe {
            core::slice::from_raw_parts(core::ptr::addr_of!(FAST_OTA_BUF) as *const u8, len)
        };
        let hdr_crc = match orange_boot::fast_ota::validate_staged_payload(staged) {
            Ok(c) => c,
            Err(reason) => {
                self.abort_ota();
                let _ = write!(out, "{{\"ok\":0,\"err\":\"{}\"}}", reason);
                return None;
            }
        };
        if hdr_crc != self.ota.expected_crc32 {
            self.abort_ota();
            let _ = out.push_str("{\"ok\":0,\"err\":\"begin_crc32_mismatch\"}");
            return None;
        }
        let mut hasher = orange_bt::link_service::Sha256::new();
        hasher.update(staged);
        let actual_sha = hasher.finalize();
        if actual_sha != self.ota.expected_sha256 {
            self.abort_ota();
            let _ = out.push_str("{\"ok\":0,\"err\":\"sha256_mismatch\"}");
            return None;
        }

        let _ = write!(
            out,
            "{{\"ok\":1,\"flashing\":1,\"size\":{},\"crc32\":{}}}",
            self.ota.expected_size, hdr_crc
        );
        Some((self.ota.expected_size, hdr_crc))
    }
}

// ============================================================================
// Task 1: Watchdog, Trial / Low-Battery Safety Guard & 1 Hz [SYS] Telemetry
// ============================================================================
#[embassy_executor::task]
async fn watchdog_task() {
    let mut beat: u32 = 0;
    let mut low_bat_streak: u8 = 0;
    loop {
        orange_boot::watchdog_feed();

        if let Some(dur) = TRIAL_DURATION_MS
            && orange_boot::is_real_trial()
            && orange_boot::trial_expired(dur)
        {
            log_println!("[TRIAL] trial window reached -> clean reset to stock fallback");
            orange_boot::end_trial_and_rollback();
        }

        #[cfg(feature = "test-fault")]
        if beat >= 2 {
            log_println!("[TEST] injecting deliberate panic/fault to verify automatic stock recovery");
            panic!("deliberate test-fault rollback verification");
        }

        #[cfg(feature = "test-hang")]
        if beat >= 2 {
            log_println!("[TEST] injecting deliberate masked hang to verify SP805 watchdog reset");
            cortex_m::interrupt::disable();
            loop {
                core::hint::spin_loop();
            }
        }

        let st = snapshot_diag();
        let low_soc = st
            .min_battery_pct()
            .is_some_and(|pct| pct <= CRITICAL_LOW_BATTERY_PCT);
        // Only engage voltage backup rollback if SOC is unavailable or already <= 20%,
        // and reject implausible < 2500 mV register glitches so a healthy battery pack never
        // false-triggers rollback on real silicon.
        let low_mv = st.battery_valid
            && st.battery_mv >= 2_500
            && st.battery_mv < CRITICAL_LOW_BATTERY_MV
            && st.min_battery_pct().is_none_or(|pct| pct <= 20);
        if low_soc || low_mv {
            low_bat_streak = low_bat_streak.saturating_add(1);
            if low_bat_streak >= LOW_BATTERY_DEBOUNCE_BEATS {
                log_println!(
                    "[TRIAL] critical low battery (L={}% R={}% {}mV) -> clean reset to stock fallback",
                    st.battery_left_pct,
                    st.battery_right_pct,
                    st.battery_mv
                );
                let detail = ((st.battery_left_pct as u32) << 24)
                    | ((st.battery_right_pct as u32) << 16)
                    | (st.battery_mv as u32);
                orange_boot::guard::end_trial_and_rollback_with(0x4241_544C, detail); // "BATL"
            }
        } else {
            low_bat_streak = 0;
        }

        // Compact 1 Hz [SYS] log (watchdog fed at 2 Hz).
        if (beat & 1) == 0 {
            let pwr_str = match st.power_state {
                0 => "OFF",
                1 => "GLANCE",
                _ => "ACT",
            };
            let app_str = match AppId::from_u8(st.active_app) {
                Some(AppId::Hub) => "Hub",
                Some(AppId::Nav) => "Nav",
                Some(AppId::Reader) => "Rdr",
                Some(AppId::Music) => "Mus",
                Some(AppId::Settings) => "Set",
                None => "?",
            };
            let mut gpu_tag: heapless::String<44> = heapless::String::new();
            if st.gpu_hw {
                let _ = write!(
                    gpu_tag,
                    "HW(b={} g={} p={} s={})",
                    st.gpu_last_build_us, st.gpu_last_us, st.gpu_last_pack_us, st.disp_last_scan_us
                );
            } else {
                let _ = gpu_tag.push_str("OFF");
            }
            log_println!(
                "[SYS] up={}ms app={} pwr={} dist={} bat={}%/{}% ble={} imu=({:.1},{:.1}) fps={}.{} font={} gpu={}",
                orange_hal::time::now_ms(),
                app_str,
                pwr_str,
                st.distance_mode.short_label(),
                st.battery_left_pct,
                st.battery_right_pct,
                st.ble_status,
                st.imu_pitch_deg,
                st.imu_roll_deg,
                st.fps_x10 / 10,
                st.fps_x10 % 10,
                if st.font_ready { "TTF" } else { "ASC" },
                gpu_tag.as_str(),
            );
        }

        beat = beat.wrapping_add(1);
        Timer::after(Duration::from_millis(500)).await;
    }
}

// ============================================================================
// Task 2: Cancel-Safe Bidirectional BLE 0xB81D, orange-protocol & 0xF3 Diag
// ============================================================================
fn sync_bt_diag_state(bt: &BtController) {
    let st = bt.state();
    update_diag(|s| {
        s.ble_connected = st == BtState::Connected;
        s.ble_status = match st {
            BtState::Connected => "CONN",
            BtState::Advertising => "ADV",
            BtState::ControllerReady => "HCI",
            BtState::Uninitialized => "OFF",
        };
    });
}

async fn handle_ble_app_event(ev: BleAppEvent, diag: &mut OrangeDiagProvider) {
    match ev {
        BleAppEvent::Connected { handle } => {
            diag.abort_ota();
            log_println!("[BT] BLE connected handle=0x{:04X}", handle);
            post_os_event(OsEvent::BleConnected(true));
        }
        BleAppEvent::Disconnected { handle, reason } => {
            diag.abort_ota();
            log_println!(
                "[BT] BLE disconnected handle=0x{:04X} reason=0x{:02X}",
                handle,
                reason
            );
            post_os_event(OsEvent::BleConnected(false));
        }
        BleAppEvent::Registered { phone_id } => {
            log_println!(
                "[BT] RNLink guest registered phone={:02X}:{:02X}:{:02X}:{:02X}:{:02X}:{:02X}",
                phone_id[0],
                phone_id[1],
                phone_id[2],
                phone_id[3],
                phone_id[4],
                phone_id[5]
            );
            post_os_event(OsEvent::BleConnected(true));
        }
        BleAppEvent::DiagRequest(kind) => {
            log_println!("[BT] 0xF3 diag served: {:?}", kind);
        }
        BleAppEvent::EndTrialRequested => {
            log_println!("[BT] 0xF3 EndTrial requested by companion -> rolling back in 250ms");
            Timer::after(Duration::from_millis(250)).await;
            orange_boot::end_trial_and_rollback();
        }
        BleAppEvent::FastOtaCommitReady { size, crc32 } => {
            log_println!(
                "[OTA] Fast Rust OTA verified ({} B, CRC=0x{:08X}) -> flashing NOR in 200ms",
                size,
                crc32
            );
            Timer::after(Duration::from_millis(200)).await;
            let src_ptr = core::ptr::addr_of!(FAST_OTA_BUF) as *const u8;
            unsafe {
                orange_boot::fast_ota::commit_and_reboot(src_ptr, size, crc32);
            }
        }
        BleAppEvent::AppMessage { business, payload } => match business {
            rnlink::Business::System => match SystemMessage::decode(payload.as_slice()) {
                Ok(msg) => post_os_event(OsEvent::SystemMsg(msg)),
                Err(e) => log_println!("[BT] 0x0F decode err {:?} ({}B)", e, payload.len()),
            },
            rnlink::Business::Notification => match NotifyMessage::decode(payload.as_slice()) {
                Ok(msg) => post_os_event(OsEvent::NotifyMsg(msg)),
                Err(e) => log_println!("[BT] 0x15 decode err {:?} ({}B)", e, payload.len()),
            },
            rnlink::Business::NativeAppData => match AppPayload::decode(payload.as_slice()) {
                Ok(msg) => post_os_event(OsEvent::AppMsg(msg)),
                Err(e) => log_println!("[BT] 0xF1 decode err {:?} ({}B)", e, payload.len()),
            },
            other => {
                log_println!("[BT] RNLink msg biz={:?} len={}B", other, payload.len());
            }
        },
    }
}

async fn send_ble_outbound(bt: &mut BtController, msg: BleOutbound) {
    if FAST_OTA_ACTIVE.load(Ordering::Relaxed) || !bt.is_notifications_enabled() {
        return;
    }
    let mut buf = [0u8; 64];
    let (biz, encoded) = match msg {
        BleOutbound::GlassesStatus(st) => (
            rnlink::Business::System,
            SystemMessage::GlassesStatus(st).encode(&mut buf),
        ),
        BleOutbound::SettingsSync(sync) => (
            rnlink::Business::System,
            SystemMessage::SettingsSync(sync).encode(&mut buf),
        ),
        BleOutbound::MusicControl(ctrl) => (
            rnlink::Business::NativeAppData,
            MusicMessage::Control(ctrl).encode(&mut buf),
        ),
        BleOutbound::ReaderProgress(prog) => (
            rnlink::Business::NativeAppData,
            ReaderMessage::Progress(prog).encode(&mut buf),
        ),
        BleOutbound::RequestReaderChunk { book_id, offset } => (
            rnlink::Business::NativeAppData,
            ReaderMessage::RequestChunk { book_id, offset }.encode(&mut buf),
        ),
    };
    if let Ok(len) = encoded
        && let Err(e) = bt.send_rnlink_frame(biz, false, &buf[..len]).await
    {
        log_println!("[BT] outbound send err {:?} (biz={:?})", e, biz);
    }
}

#[embassy_executor::task]
async fn bluetooth_task() {
    log_println!(
        "[BT] starting controller | embedded_radio_blob={}",
        orange_bt::has_embedded_radio_blob()
    );
    let mut bt = BtController::from_hardware();
    match bt.init().await {
        Ok(info) => {
            orange_boot::record_flight_slot(
                0xC0,
                0x5333_304F, // "S30O"
                (info.hci_version as u32)
                    | (if info.ble_advertising { 0x100 } else { 0 })
                    | ((info.vendor_hci_ok as u32) << 16)
                    | ((info.vendor_hci_total as u32) << 24),
                info.manufacturer as u32,
                info.hci_revision as u32,
            );
            log_println!(
                "[BT] online | hci_ver={} mfg=0x{:04X} adv={} state={:?}",
                info.hci_version,
                info.manufacturer,
                info.ble_advertising,
                bt.state()
            );
            update_diag(|s| s.ble_ready = true);
            sync_bt_diag_state(&bt);
        }
        Err(e) => {
            let (ecode, detail) = match e {
                orange_bt::BtError::InvalidPacket => (0xEEEE_0001u32, 0u32),
                orange_bt::BtError::TxTimeout => (0xEEEE_0002, 0),
                orange_bt::BtError::Timeout => (0xEEEE_0003, 0),
                orange_bt::BtError::HciStatus { opcode, status } => {
                    (0xEEEE_0004, ((opcode as u32) << 8) | (status as u32))
                }
                orange_bt::BtError::MalformedEvent => (0xEEEE_0005, 0),
                orange_bt::BtError::RadioLoad(_) => (0xEEEE_0006, 0),
            };
            orange_boot::record_flight_slot(0xC0, 0x5333_3045, ecode, detail, 0);
            log_println!("[BT] init error: {:?}", e);
            update_diag(|s| {
                s.ble_ready = false;
                s.ble_status = "ERR";
            });
        }
    }

    let mut diag = OrangeDiagProvider::default();
    let mut prev_notify_enabled = bt.is_notifications_enabled();
    loop {
        // Cancel-safe split: neither `wait_rx_packet()` nor `BLE_OUTBOUND_CH.receive()` performs TX
        // or mutates controller state; both branches finish completely outside `select`.
        match select(bt.wait_rx_packet(), BLE_OUTBOUND_CH.receive()).await {
            Either::First(pkt) => {
                if let Some(ev) = bt.handle_rx_packet(pkt, &mut diag).await {
                    handle_ble_app_event(ev, &mut diag).await;
                }
                while let Some(ev) = bt.pop_pending_event() {
                    handle_ble_app_event(ev, &mut diag).await;
                }
                let notify_now = bt.is_notifications_enabled();
                if notify_now && !prev_notify_enabled {
                    // Push fresh GlassesStatus once CCCD notifications are actually subscribed.
                    post_os_event(OsEvent::BleConnected(true));
                }
                prev_notify_enabled = notify_now;
                sync_bt_diag_state(&bt);
            }
            Either::Second(out_msg) => {
                send_ble_outbound(&mut bt, out_msg).await;
            }
        }
    }
}

// ============================================================================
// Task 3: 200 Hz 6-Axis IMU, SpatialStabilizer & Unified GestureEngine
// ============================================================================
#[inline]
fn imu_wake_mode_from_u8(v: u8) -> ImuWakeMode {
    match v {
        0 => ImuWakeMode::Off,
        2 => ImuWakeMode::HeadDown,
        _ => ImuWakeMode::HeadUp,
    }
}

#[inline]
fn wrap_delta_deg(a: f32, b: f32) -> f32 {
    let mut d = a - b;
    while d >= 180.0 {
        d -= 360.0;
    }
    while d < -180.0 {
        d += 360.0;
    }
    d
}

fn build_gesture_config(wake_mode_u8: u8, wake_angle_u8: u8, tap_sens_u8: u8) -> GestureConfig {
    let (tap_g, tap_jerk) = match tap_sens_u8 {
        0 => (1.05, 125.0), // Low (anti-false-trigger)
        2 => (0.52, 65.0),  // High (sensitive)
        _ => (0.75, 90.0),  // Medium (default)
    };
    GestureConfig {
        wake_mode: imu_wake_mode_from_u8(wake_mode_u8),
        wake_angle_deg: (wake_angle_u8.clamp(12, 32)) as f32,
        tap_threshold_g: tap_g,
        tap_jerk_threshold_g_per_s: tap_jerk,
        ..GestureConfig::default()
    }
}

#[embassy_executor::task]
async fn imu_task() {
    Timer::after(Duration::from_millis(1_000)).await;
    orange_boot::watchdog_feed();

    let imu = ImuDriver::probe_or_simulated(I2cBus::Bus1, SimMotionProfile::Stationary);
    IMU_WHO_AM_I.store(imu.who_am_i(), Ordering::Relaxed);
    orange_boot::set_boot_stage(40);
    log_println!(
        "[IMU] active kind={} who_am_i=0x{:02X} hw_tap={}",
        imu.kind().as_str(),
        imu.who_am_i(),
        imu.hw_tap_enabled()
    );

    let mut stabilizer = if imu.kind() == ImuKind::Simulated {
        log_println!("[IMU] mount=identity (simulated)");
        SpatialStabilizer::default()
    } else {
        let (euler, from_factory) = MountMatrix::read_factory_euler_deg();
        log_println!(
            "[IMU] mount=({:.2},{:.2},{:.2}) factory={}",
            euler[0],
            euler[1],
            euler[2],
            from_factory
        );
        SpatialStabilizer::new(StabilizerConfig::default().with_mount_matrix(
            MountMatrix::from_euler_deg(euler[0], euler[1], euler[2]),
        ))
    };

    let mut synced_wake = WAKE_MODE_ATOMIC.load(Ordering::Relaxed);
    let mut synced_angle = WAKE_ANGLE_ATOMIC.load(Ordering::Relaxed);
    let mut synced_tap = TAP_SENS_ATOMIC.load(Ordering::Relaxed);
    let mut gestures = GestureEngine::new(build_gesture_config(
        synced_wake,
        synced_angle,
        synced_tap,
    ));
    if imu.hw_tap_enabled() {
        gestures.set_tap_enabled(false);
        let _ = imu.set_tap_sensitivity(synced_tap);
    }

    let mut hw_tap_debouncer = HardwareTapDebouncer::new(gestures.config().tap_cooldown_us);
    let mut last_sample_us = orange_hal::time::now_us();
    let mut last_motion_post_us = last_sample_us;
    let mut motion_active_until_us = last_sample_us;
    let mut last_diag_us = last_sample_us;
    let mut prev_yaw: f32 = 0.0;
    let mut prev_pitch: f32 = 0.0;
    let mut prev_roll: f32 = 0.0;

    loop {
        // Dynamically synchronize GestureEngine thresholds from live OS setting atomics.
        let wm = WAKE_MODE_ATOMIC.load(Ordering::Relaxed);
        let wa = WAKE_ANGLE_ATOMIC.load(Ordering::Relaxed);
        let ts = TAP_SENS_ATOMIC.load(Ordering::Relaxed);
        if wm != synced_wake || wa != synced_angle || ts != synced_tap {
            let tap_changed = ts != synced_tap;
            synced_wake = wm;
            synced_angle = wa;
            synced_tap = ts;
            gestures.set_config(build_gesture_config(wm, wa, ts));
            if tap_changed && imu.hw_tap_enabled() {
                let _ = imu.set_tap_sensitivity(ts);
            }
        }

        let now_us = orange_hal::time::now_us();
        if let Some(tap) = imu.poll_hardware_tap() {
            if hw_tap_debouncer.accept(now_us) {
                log_println!(
                    "[IMU] hw_tap: count={} axis={} dir={}",
                    tap.count,
                    tap.axis_str(),
                    tap.sign_char()
                );
                post_os_event(OsEvent::TempleTap);
            } else {
                log_println!(
                    "[IMU] hw_tap suppressed (debounce): count={} axis={} dir={}",
                    tap.count,
                    tap.axis_str(),
                    tap.sign_char()
                );
            }
        }

        let dt_s = ((now_us.wrapping_sub(last_sample_us) as f32) * 1e-6).clamp(0.001, 0.05);
        last_sample_us = now_us;

        if let Ok(raw) = imu.read_sample() {
            let (att, _hud_off) = stabilizer.update(raw, dt_s);
            let body = stabilizer.last_body_sample();

            if let Some(gev) = gestures.update_with_dt(att, &body, dt_s) {
                match gev {
                    GestureEvent::Wake => {
                        log_println!("[IMU] gesture: Wake");
                        post_os_event(OsEvent::WakeGesture);
                    }
                    GestureEvent::ShakeSleep => {
                        log_println!("[IMU] gesture: ShakeSleep");
                        post_os_event(OsEvent::ShakeSleep);
                    }
                    GestureEvent::NodConfirm => {
                        log_println!("[IMU] gesture: NodConfirm");
                        post_os_event(OsEvent::NodConfirm);
                    }
                    GestureEvent::TempleTap => {
                        log_println!("[IMU] gesture: TempleTap");
                        post_os_event(OsEvent::TempleTap);
                    }
                }
            }

            // Emit ImuMotion ONLY when active app / Quick Panel needs it, using a hysteretic
            // angular threshold (0.25 deg to wake from idle stillness, 0.08 deg while moving) so
            // stationary MEMS micro-noise never defeats zero-redraw power saving.
            if IMU_NEED_MOTION_ATOMIC.load(Ordering::Relaxed)
                && now_us.wrapping_sub(last_motion_post_us) >= 15_000
            {
                let dyaw = fabsf(wrap_delta_deg(att.yaw_deg, prev_yaw));
                let dpitch = fabsf(att.pitch_deg - prev_pitch);
                let droll = fabsf(wrap_delta_deg(att.roll_deg, prev_roll));
                let is_tracking = now_us.wrapping_sub(motion_active_until_us) > (u64::MAX / 2)
                    || now_us <= motion_active_until_us;
                let thresh_deg = if is_tracking { 0.08 } else { 0.25 };
                if dyaw >= thresh_deg || dpitch >= thresh_deg || droll >= thresh_deg {
                    let motion_dt_s =
                        ((now_us.wrapping_sub(last_motion_post_us) as f32) * 1e-6).clamp(0.005, 0.1);
                    prev_yaw = att.yaw_deg;
                    prev_pitch = att.pitch_deg;
                    prev_roll = att.roll_deg;
                    last_motion_post_us = now_us;
                    motion_active_until_us = now_us.wrapping_add(350_000);
                    post_os_event(OsEvent::ImuMotion {
                        yaw_deg: att.yaw_deg,
                        pitch_deg: att.pitch_deg,
                        roll_deg: att.roll_deg,
                        yaw_rate_dps: body.gz_dps,
                        pitch_rate_dps: body.gx_dps,
                        dt_s: motion_dt_s,
                    });
                }
            }

            // Keep diagnostics snapshot fresh at ~10 Hz without lock churn.
            if now_us.wrapping_sub(last_diag_us) >= 100_000 {
                last_diag_us = now_us;
                update_diag(|s| {
                    s.imu_pitch_deg = att.pitch_deg;
                    s.imu_roll_deg = att.roll_deg;
                    s.imu_yaw_deg = att.yaw_deg;
                });
            }
        }

        // 200 Hz (5 ms) when active (tap + spatial tracking); 40 Hz (25 ms) while asleep with
        // pitch-wake enabled (saves 80% I2C1/CPU wakeups); 20 Hz (50 ms) when temples folded or
        // asleep with pitch-wake disabled.
        let temple_open = TEMPLE_OPEN_ATOMIC.load(Ordering::Relaxed);
        let screen_active = SCREEN_ACTIVE_ATOMIC.load(Ordering::Relaxed);
        let wake_enabled = synced_wake != 0;
        let poll_ms = if temple_open && screen_active {
            5
        } else if temple_open && wake_enabled {
            25
        } else {
            50
        };
        Timer::after(Duration::from_millis(poll_ms)).await;
    }
}

// ============================================================================
// Task 4: Optical Crown, Button/Long-Press Hold, Hall, Dual Batteries & RTC
// ============================================================================
#[embassy_executor::task]
async fn sensors_task() {
    Timer::after(Duration::from_millis(1_600)).await;
    orange_boot::watchdog_feed();

    let mut hub = SensorHub::init_all();
    orange_boot::watchdog_feed();
    let _ = hub.set_status_led_rgb(48, 16, 0);

    let telem = hub.read_telemetry();
    // Shut down AW21104 charge pump (`GCR.CHIPEN = 0`) right after the brief boot glow to save mW.
    let _ = hub.set_status_led_rgb(0, 0, 0);
    orange_boot::set_boot_stage(50);

    let crown_id = telem.crown_ids.map(|c| c.2 as u32).unwrap_or(0);
    let crown_bus_tag: u32 = match hub.crown().map(|c| c.bus()) {
        Some(I2cBus::Bus0) => 0x10,
        Some(I2cBus::Bus1) => 0x20,
        Some(_) => 0x30,
        None => 0x00,
    };
    let pmu_id1 = orange_sensors::read_pmu_ids()
        .map(|(_, id1)| id1 as u32)
        .unwrap_or(0);
    let imu_id = IMU_WHO_AM_I.load(Ordering::Relaxed) as u32;
    orange_boot::record_flight_slot(
        0xE0,
        0x5334_304F, // "S40O"
        (crown_bus_tag << 24)
            | (crown_id << 16)
            | ((telem.batteries.left.soc_pct as u32) << 8)
            | (telem.batteries.right.soc_pct as u32),
        (pmu_id1 << 16) | (imu_id << 8) | (if telem.temple_folded { 1 } else { 0 }),
        telem.batteries.min_voltage_mv() as u32,
    );
    log_println!(
        "[SENSORS] crown={:?} bus={:?} pmu_id1=0x{:04X} led={:?} batL={}%({}mV,{}C) batR={}%({}mV) temple_folded={} lux={}",
        telem.crown_ids,
        hub.crown().map(|c| c.bus()),
        pmu_id1,
        telem.led_id,
        telem.batteries.left.soc_pct,
        telem.batteries.left.voltage_mv,
        telem.batteries.left.temp_c,
        telem.batteries.right.soc_pct,
        telem.batteries.right.voltage_mv,
        telem.temple_folded,
        telem.ambient_lux
    );

    let mut last_bat_l = telem.batteries.left.soc_pct;
    let mut last_bat_r = telem.batteries.right.soc_pct;
    let mut last_temple_open = !telem.temple_folded;
    let mut last_minute = telem.rtc.minute;
    let mut ambient_ema: f32 = telem.recommended_brightness as f32;
    let mut last_ambient_pwm: u8 = telem.recommended_brightness;
    let init_bat_valid = last_bat_l > 0 || last_bat_r > 0 || telem.batteries.min_voltage_mv() > 0;
    TEMPLE_OPEN_ATOMIC.store(last_temple_open, Ordering::Relaxed);
    update_diag(|s| {
        s.battery_left_pct = last_bat_l;
        s.battery_right_pct = last_bat_r;
        s.battery_mv = telem.batteries.min_voltage_mv();
        s.battery_valid = init_bat_valid;
        s.temple_open = last_temple_open;
        s.light_lux = telem.ambient_lux;
    });
    post_os_event(OsEvent::TelemetryUpdate {
        rtc: telem.rtc,
        bat_l: last_bat_l,
        bat_r: last_bat_r,
        bat_mv: telem.batteries.min_voltage_mv(),
        lux: telem.ambient_lux,
        temple_open: last_temple_open,
    });

    // Live button hold state driving the smooth 0.85s Long-Press Exit Charge Ring.
    let mut press_start_ms: Option<u64> = None;
    let mut hold_active = false;
    let mut last_hold_tick_ms: u64 = 0;
    let mut hold_suppressor = HoldClickSuppressor::default();
    let mut last_telem_ms = orange_hal::time::now_ms();

    loop {
        let now_ms = orange_hal::time::now_ms();
        let pressed_now = is_button_pressed();

        if pressed_now {
            match press_start_ms {
                None => {
                    press_start_ms = Some(now_ms);
                    last_hold_tick_ms = now_ms;
                    hold_suppressor.on_press_down(now_ms);
                }
                Some(start_ms) => {
                    if now_ms.saturating_sub(start_ms) >= HOLD_CHARGE_DELAY_MS {
                        if !hold_active {
                            hold_active = true;
                            hold_suppressor.mark_hold_engaged();
                            last_hold_tick_ms = now_ms;
                            post_os_event(OsEvent::CrownHoldUpdate {
                                holding: true,
                                dt_s: 0.025,
                            });
                        } else if now_ms.saturating_sub(last_hold_tick_ms) >= 20 {
                            let dt_s = ((now_ms - last_hold_tick_ms) as f32 * 1e-3).clamp(0.01, 0.1);
                            last_hold_tick_ms = now_ms;
                            post_os_event(OsEvent::CrownHoldUpdate {
                                holding: true,
                                dt_s,
                            });
                        }
                    }
                }
            }
        } else {
            if hold_active {
                hold_active = false;
                post_os_event(OsEvent::CrownHoldUpdate {
                    holding: false,
                    dt_s: 0.0,
                });
            }
            if press_start_ms.take().is_some() {
                hold_suppressor.mark_release(now_ms);
            }
        }

        let screen_on = SCREEN_ACTIVE_ATOMIC.load(Ordering::Relaxed);
        let low_power = !screen_on || !last_temple_open;
        hub.set_low_power(low_power);
        let wait_ms = if pressed_now || hold_active {
            20
        } else if !low_power {
            500
        } else {
            1_500
        };

        match select(
            hub.wait_input_events(),
            Timer::after(Duration::from_millis(wait_ms)),
        )
        .await
        {
            Either::First(events) => {
                let ev_now_ms = orange_hal::time::now_ms();
                for ev in events {
                    match ev {
                        InputEvent::CrownRotate(steps) => {
                            update_diag(|s| s.crown_pos = s.crown_pos.saturating_add(steps as i32));
                            post_os_event(OsEvent::CrownRotate(steps));
                        }
                        InputEvent::ButtonPressDown => {
                            if press_start_ms.is_none() {
                                press_start_ms = Some(ev_now_ms);
                                last_hold_tick_ms = ev_now_ms;
                                hold_suppressor.on_press_down(ev_now_ms);
                            }
                        }
                        InputEvent::ButtonRelease => {
                            if hold_active {
                                hold_active = false;
                                post_os_event(OsEvent::CrownHoldUpdate {
                                    holding: false,
                                    dt_s: 0.0,
                                });
                            }
                            press_start_ms = None;
                            // Keep hold suppression armed across ButtonRelease until the
                            // deferred ButtonClick/ButtonDoubleClick window drains.
                            hold_suppressor.mark_release(ev_now_ms);
                        }
                        InputEvent::ButtonClick => {
                            if !hold_suppressor.take_suppressed_click() {
                                post_os_event(OsEvent::CrownShortPress);
                            }
                        }
                        InputEvent::ButtonDoubleClick => {
                            if !hold_suppressor.take_suppressed_double_click() {
                                post_os_event(OsEvent::CrownDoubleClick);
                            }
                        }
                        InputEvent::ButtonLongPress => {
                            // Handled smoothly by live `CrownHoldUpdate` 0.85s Charge Ring;
                            // keep click suppression armed until release + double-click window.
                            hold_suppressor.mark_hold_engaged();
                        }
                        InputEvent::TempleOpened => {
                            log_println!("[INPUT] TempleOpened");
                            last_temple_open = true;
                            TEMPLE_OPEN_ATOMIC.store(true, Ordering::Relaxed);
                            update_diag(|s| s.temple_open = true);
                            post_os_event(OsEvent::TempleFolded(false));
                        }
                        InputEvent::TempleClosed => {
                            log_println!("[INPUT] TempleClosed");
                            last_temple_open = false;
                            TEMPLE_OPEN_ATOMIC.store(false, Ordering::Relaxed);
                            update_diag(|s| s.temple_open = false);
                            post_os_event(OsEvent::TempleFolded(true));
                        }
                    }
                }
            }
            Either::Second(()) => {}
        }

        let cur_ms = orange_hal::time::now_ms();
        let telem_period_ms = if !last_temple_open {
            30_000
        } else if !screen_on {
            15_000
        } else {
            1_000
        };
        if !pressed_now && !hold_active && cur_ms.saturating_sub(last_telem_ms) >= telem_period_ms {
            last_telem_ms = cur_ms;
            let t = hub.read_telemetry();
            let bat_l = t.batteries.left.soc_pct;
            let bat_r = t.batteries.right.soc_pct;
            let bat_mv = t.batteries.min_voltage_mv();
            let temple_open = !t.temple_folded;

            let bat_valid = bat_l > 0 || bat_r > 0 || bat_mv > 0;
            TEMPLE_OPEN_ATOMIC.store(temple_open, Ordering::Relaxed);
            update_diag(|s| {
                s.battery_left_pct = bat_l;
                s.battery_right_pct = bat_r;
                s.battery_mv = bat_mv;
                if bat_valid {
                    s.battery_valid = true;
                }
                s.temple_open = temple_open;
                s.light_lux = t.ambient_lux;
            });

            // Smooth zero-redraw ambient auto-brightness when a real W1160 lux sensor is online
            // and the waveguide display is active (never fires in Renode where ambient_present=false).
            let screen_on = SCREEN_ACTIVE_ATOMIC.load(Ordering::Relaxed);
            if t.ambient_present && screen_on {
                ambient_ema += 0.25 * (t.recommended_brightness as f32 - ambient_ema);
                let target_pwm = (ambient_ema + 0.5).clamp(24.0, 255.0) as u8;
                if target_pwm.abs_diff(last_ambient_pwm) >= 5 {
                    last_ambient_pwm = target_pwm;
                    post_os_event(OsEvent::AmbientBrightness(target_pwm));
                }
            }

            // Avoid waking display_ui_task while asleep unless temple state changed.
            let changed = bat_l != last_bat_l
                || bat_r != last_bat_r
                || temple_open != last_temple_open
                || t.rtc.minute != last_minute;
            if temple_open != last_temple_open || (screen_on && changed) {
                last_bat_l = bat_l;
                last_bat_r = bat_r;
                last_temple_open = temple_open;
                last_minute = t.rtc.minute;
                post_os_event(OsEvent::TelemetryUpdate {
                    rtc: t.rtc,
                    bat_l,
                    bat_r,
                    bat_mv,
                    lux: t.ambient_lux,
                    temple_open,
                });
            }
        }
    }
}

// ============================================================================
// Task 5: OrangeShell, 5 OS Apps, GC265 Backend & Dirty-Driven Power-Saving Loop
// ============================================================================
/// Apply an OS event to `OrangeShell` and apps without touching `DisplayController`.
///
/// Returns `Some(hw_pwm)` when [`OsEvent::AmbientBrightness`] requests a panel brightness
/// register update so callers overlapping `scan_R` with next-frame preparation can apply it
/// safely after LCDC scanout completes.
fn apply_os_event_shell(
    ev: OsEvent,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    phone_clock_synced: &mut bool,
) -> Option<u8> {
    match ev {
        OsEvent::CrownRotate(steps) => shell.handle_input(ShellInput::CrownRotate(steps), apps),
        OsEvent::CrownShortPress => shell.handle_input(ShellInput::CrownShortPress, apps),
        OsEvent::CrownDoubleClick => shell.handle_input(ShellInput::CrownDoubleClick, apps),
        OsEvent::CrownHoldUpdate { holding, dt_s } => {
            shell.handle_input(ShellInput::CrownHoldProgress { holding, dt_s }, apps);
        }
        OsEvent::TempleFolded(folded) => {
            shell.handle_input(ShellInput::TempleFolded(folded), apps);
        }
        OsEvent::WakeGesture => shell.handle_input(ShellInput::WakeGesture, apps),
        OsEvent::ShakeSleep => shell.handle_input(ShellInput::ShakeSleep, apps),
        OsEvent::NodConfirm => shell.handle_input(ShellInput::NodConfirm, apps),
        OsEvent::TempleTap => shell.handle_input(ShellInput::TempleTap, apps),
        OsEvent::ImuMotion {
            yaw_deg,
            pitch_deg,
            roll_deg,
            yaw_rate_dps,
            pitch_rate_dps,
            dt_s,
        } => {
            if yaw_deg.is_finite() {
                shell.system_mut().imu_yaw_x10 = (yaw_deg * 10.0).clamp(-3600.0, 3600.0) as i16;
            }
            if pitch_deg.is_finite() {
                shell.system_mut().imu_pitch_x10 =
                    (pitch_deg * 10.0).clamp(-1800.0, 1800.0) as i16;
            }
            // In Reader (when Quick Panel is closed), `display_ui_task` immediately calls
            // `shell.tick(frame_dt_s)` on the same loop iteration; passing `dt_s = 0.0` updates
            // pitch/roll attitude cleanly without letting bursty inter-event `motion_dt_s` (up to
            // 100 ms after brief stillness) jump `scroll_y` and freeze subsequent frames via
            // `imu_credit_s`.
            let eff_dt_s = if shell.active_app() == AppId::Reader && !shell.quick_panel().is_open()
            {
                0.0
            } else {
                dt_s
            };
            shell.handle_input(
                ShellInput::ImuMotion {
                    yaw_deg,
                    pitch_deg,
                    roll_deg,
                    yaw_rate_dps,
                    pitch_rate_dps,
                    dt_s: eff_dt_s,
                },
                apps,
            );
        }
        OsEvent::BleConnected(connected) => {
            shell.system_mut().ble_connected = connected;
            if connected {
                post_ble_outbound(BleOutbound::GlassesStatus(shell.glasses_status()));
            }
        }
        OsEvent::SystemMsg(msg) => {
            if matches!(msg, SystemMessage::ClockSync(_)) {
                *phone_clock_synced = true;
            }
            shell.on_system_message(msg, apps);
        }
        OsEvent::NotifyMsg(msg) => shell.on_notify_message(msg),
        OsEvent::AppMsg(payload) => shell.on_app_payload(&payload, apps),
        OsEvent::TelemetryUpdate {
            rtc,
            bat_l,
            bat_r,
            bat_mv,
            lux,
            temple_open,
        } => {
            if bat_mv > 0 {
                update_diag(|s| s.battery_mv = bat_mv);
            }
            let prev_open = shell.system().temple_open;
            if temple_open != prev_open {
                shell.handle_input(ShellInput::TempleFolded(!temple_open), apps);
            }
            let sys = shell.system_mut();
            if bat_l > 0 {
                sys.battery_left_pct = bat_l;
            }
            if bat_r > 0 {
                sys.battery_right_pct = bat_r;
            }
            sys.ambient_lux = lux;
            if !*phone_clock_synced
                && rtc.year >= 2020
                && (1..=12).contains(&rtc.month)
                && (1..=31).contains(&rtc.day)
                && rtc.hour < 24
                && rtc.minute < 60
                && rtc.second < 60
            {
                sys.year = rtc.year;
                sys.month = rtc.month;
                sys.day = rtc.day;
                sys.weekday = rtc.weekday;
                sys.hour = rtc.hour;
                sys.minute = rtc.minute;
                sys.second = rtc.second;
            }
        }
        OsEvent::AmbientBrightness(hw_pwm) => {
            return Some(hw_pwm);
        }
    }
    None
}

fn apply_os_event(
    ev: OsEvent,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    display: &mut DisplayController,
    phone_clock_synced: &mut bool,
    manual_brightness_override: &mut bool,
) {
    if let Some(hw_pwm) = apply_os_event_shell(ev, shell, apps, phone_clock_synced) {
        // Apply directly to IV654DSF reg 0x3E without mutating `shell.system().brightness`
        // so `DirtyTracker` never triggers GPU/framebuffer redraws on static scenes!
        if !*manual_brightness_override && display.is_powered() {
            display.set_brightness(hw_pwm);
        }
    }
}

fn apply_hardware_setting(
    setting: HardwareSetting,
    display: &mut DisplayController,
    manual_brightness_override: &mut bool,
) {
    match setting {
        HardwareSetting::Brightness(b) => {
            *manual_brightness_override = true;
            display.set_brightness(b);
        }
        HardwareSetting::DistancePreset(p) => {
            let preset = distance_preset_from_u8(p);
            display.set_distance(preset);
            update_diag(|s| s.distance_mode = preset);
        }
        HardwareSetting::WakeMode(mode) => {
            WAKE_MODE_ATOMIC.store(mode.to_u8(), Ordering::Relaxed);
        }
        HardwareSetting::WakeAngleDeg(angle) => {
            WAKE_ANGLE_ATOMIC.store(angle.clamp(12, 32), Ordering::Relaxed);
        }
        HardwareSetting::TapSensitivity(sens) => {
            TAP_SENS_ATOMIC.store(sens.min(2), Ordering::Relaxed);
        }
        HardwareSetting::ParallaxPct(_) | HardwareSetting::LightHome(_) => {}
        HardwareSetting::All(all) => {
            *manual_brightness_override = true;
            display.set_brightness(all.brightness);
            let preset = distance_preset_from_u8(all.distance_preset);
            display.set_distance(preset);
            update_diag(|s| s.distance_mode = preset);
            WAKE_MODE_ATOMIC.store(all.wake_mode.to_u8(), Ordering::Relaxed);
            WAKE_ANGLE_ATOMIC.store(all.wake_angle_deg.clamp(12, 32), Ordering::Relaxed);
            TAP_SENS_ATOMIC.store(all.tap_sensitivity.min(2), Ordering::Relaxed);
        }
    }
}

async fn dispatch_shell_outbound(
    shell: &mut OrangeShell,
    display: &mut DisplayController,
    manual_brightness_override: &mut bool,
) {
    for ev in shell.drain_outbound() {
        match ev {
            ShellOutbound::HandoffEndedByGlasses => {
                log_println!("[SHELL] handoff ended by glasses");
            }
            ShellOutbound::SendMusicControl(ctrl) => {
                post_ble_outbound(BleOutbound::MusicControl(ctrl));
            }
            ShellOutbound::SendReaderProgress(prog) => {
                post_ble_outbound(BleOutbound::ReaderProgress(prog));
            }
            ShellOutbound::RequestReaderChunk { book_id, offset } => {
                post_ble_outbound(BleOutbound::RequestReaderChunk { book_id, offset });
            }
            ShellOutbound::PushGlassesStatus(st) => {
                post_ble_outbound(BleOutbound::GlassesStatus(st));
            }
            ShellOutbound::SyncSettings(sync) => {
                post_ble_outbound(BleOutbound::SettingsSync(sync));
            }
            ShellOutbound::ApplyHardwareSetting(setting) => {
                apply_hardware_setting(setting, display, manual_brightness_override);
            }
            ShellOutbound::RequestStockRollback => {
                log_println!("[SHELL] Stock OS rollback confirmed -> resetting in 150ms");
                Timer::after(Duration::from_millis(150)).await;
                orange_boot::end_trial_and_rollback();
            }
        }
    }
}

/// Render a single stereoscopic eye into `gpu`'s command buffer using [`Gc265Backend`].
fn record_eye_commands(
    gpu: &mut Gpu25DCanvas,
    gfx: &mut GraphicsBuffers,
    font_ref: Option<&TtfFont>,
    font_data: Option<&FirmwareFontData>,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    eye_sign: f32,
) -> bool {
    gpu.begin_frame(0.0, 0.0);
    let gen_before = gfx.atlas.dirty_generation();
    let had_overflow = gpu.record(|rec| {
        let mut backend = Gc265Backend::new(
            rec,
            gfx.atlas,
            gfx.atlas_bus_addr,
            gfx.radial_mask_src,
            gfx.edge_fade_src,
        )
        .with_icon_scratch(gfx.icon_scratch)
        .with_optional_font(font_ref, font_data);
        let mut painter = StereoPainter::new(&mut backend);
        shell.render_eye(&mut painter, eye_sign, apps);
        backend.had_overflow()
    });
    if gfx.atlas.dirty_generation() != gen_before {
        // Ensure freshly rasterized DTCM A8 glyphs are globally visible on SysBus before GPU submit.
        cortex_m::asm::dsb();
    }
    had_overflow
}

/// Completed Left-eye GPU + Gray4 pack state ready to enter Phase A (`scan_L || render_R`).
struct PrebuiltLeftEye {
    stats: GpuFrameStats,
    overflow_l: bool,
}

/// Result of Phase A (`scan_L || render_R`), carrying the dirty row span for Phase B (`scan_R`).
struct LeftPresentRightRender {
    combined: GpuFrameStats,
    scan_l_us: u32,
    scan_y0: u16,
    scan_rows: u16,
    replayed: bool,
}

/// Pin the glyph atlas frame generation once for BOTH stereoscopic eyes, record the Left eye
/// (`+1.0`), submit to GC265 (yielding immediately to Embassy while GPU hardware runs), and pack
/// `L8 -> Gray4` into `fb_left`.
#[allow(clippy::too_many_arguments)]
async fn render_left_eye_into_gray4(
    gpu: &mut Gpu25DCanvas,
    fb_left: &mut orange_display::Gray4Canvas,
    gfx: &mut GraphicsBuffers,
    font_ref: Option<&TtfFont>,
    font_data: Option<&FirmwareFontData>,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
) -> Result<PrebuiltLeftEye, GpuError> {
    // Advance atlas frame generation ONCE before Left eye so both eyes share frame-pinned cells.
    gfx.atlas.begin_frame();
    let overflow_l = record_eye_commands(gpu, gfx, font_ref, font_data, shell, apps, 1.0);
    // Do NOT yield before ringing GC265 CMD_CTRL: `finish_eye_into_gray4_async` immediately
    // yields to Embassy while GC265 hardware renders, overlapping 200 Hz IMU & sensor tasks
    // with GPU execution instead of serializing them ahead of it.
    let stats = gpu
        .finish_eye_into_gray4_async(
            0,
            fb_left.as_bytes_mut(),
            STRIDE,
            MARGIN_LEFT_BYTES,
            DitherMode::Round,
        )
        .await?;
    Ok(PrebuiltLeftEye { stats, overflow_l })
}

/// Phase A: Overlap Left-eye LCDC QSPI scanout with Right-eye (`-1.0`) GC265 render + Gray4 pack.
///
/// Uses zero-rebuild `StereoTrack` replay (`R1`) whenever valid; on `R0` fallback, Right-eye
/// command recording runs INSIDE the `join` branch so Left-eye QSPI DMA starts immediately and
/// overlaps Right-eye CPU recording + GPU + pack.
#[allow(clippy::too_many_arguments)]
async fn present_left_and_render_right(
    gpu: &mut Gpu25DCanvas,
    display: &mut DisplayController,
    fb_left: &orange_display::Gray4Canvas,
    fb_right: &mut orange_display::Gray4Canvas,
    gfx: &mut GraphicsBuffers,
    font_ref: Option<&TtfFont>,
    font_data: Option<&FirmwareFontData>,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    left: PrebuiltLeftEye,
) -> Result<LeftPresentRightRender, GpuError> {
    let replayed = gpu.can_replay_right_eye() && !left.overflow_l;
    let (scan_y0, scan_rows) = if replayed {
        gpu.last_dirty_row_span()
    } else {
        (0, VIEWPORT_HEIGHT as u16)
    };
    let mut overflow_r = false;
    let (scan_l_res, right_res) = if replayed {
        join(
            display.present_eye_rows_async(Eye::Left, fb_left, scan_y0, scan_rows),
            gpu.replay_right_eye_into_gray4_async(
                fb_right.as_bytes_mut(),
                STRIDE,
                MARGIN_LEFT_BYTES,
                DitherMode::Round,
            ),
        )
        .await
    } else {
        join(
            display.present_eye_rows_async(Eye::Left, fb_left, scan_y0, scan_rows),
            async {
                overflow_r = record_eye_commands(gpu, gfx, font_ref, font_data, shell, apps, -1.0);
                gpu.finish_eye_into_gray4_async(
                    1,
                    fb_right.as_bytes_mut(),
                    STRIDE,
                    MARGIN_LEFT_BYTES,
                    DitherMode::Round,
                )
                .await
            },
        )
        .await
    };

    if left.overflow_l || overflow_r {
        log_println!(
            "[GPU][WARN] command buffer overflow (L={} R={} cmd={}B)",
            left.overflow_l,
            overflow_r,
            left.stats.cmd_bytes
        );
    }
    if let Err(e) = scan_l_res {
        log_println!("[DISP] left present error: {:?}", e);
    }
    let scan_l_us = display.last_scan_us();
    let right_stats = right_res?;

    let combined = GpuFrameStats {
        draw_calls: left.stats.draw_calls.saturating_add(right_stats.draw_calls),
        cmd_bytes: left.stats.cmd_bytes.saturating_add(right_stats.cmd_bytes),
        build_us: left.stats.build_us.saturating_add(right_stats.build_us),
        gpu_us: left.stats.gpu_us.saturating_add(right_stats.gpu_us),
        pack_us: left.stats.pack_us.saturating_add(right_stats.pack_us),
    };

    Ok(LeftPresentRightRender {
        combined,
        scan_l_us,
        scan_y0,
        scan_rows,
        replayed,
    })
}

/// Phase B partner: run next frame's event drain, `shell.tick`, and Left-eye GPU render + pack
/// into `fb_left` (free as soon as `scan_L` finishes) CONCURRENTLY with `scan_R` over QSPI.
#[allow(clippy::too_many_arguments)]
async fn prepare_next_left_eye(
    gpu: &mut Gpu25DCanvas,
    fb_left: &mut orange_display::Gray4Canvas,
    gfx: &mut GraphicsBuffers,
    font_ref: Option<&TtfFont>,
    font_data: Option<&FirmwareFontData>,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    pending_event: &mut Option<OsEvent>,
    last_tick_us: &mut u64,
    phone_clock_synced: &mut bool,
    force_render: bool,
) -> Result<(Option<PrebuiltLeftEye>, Option<u8>), GpuError> {
    let mut got_imu_motion = false;
    let mut deferred_ambient: Option<u8> = None;

    if let Some(ev) = pending_event.take() {
        if matches!(ev, OsEvent::ImuMotion { .. }) {
            got_imu_motion = true;
        }
        if let Some(pwm) = apply_os_event_shell(ev, shell, apps, phone_clock_synced) {
            deferred_ambient = Some(pwm);
        }
    }
    while let Ok(ev) = OS_EVENT_CH.try_receive() {
        if matches!(ev, OsEvent::ImuMotion { .. }) {
            got_imu_motion = true;
        }
        if let Some(pwm) = apply_os_event_shell(ev, shell, apps, phone_clock_synced) {
            deferred_ambient = Some(pwm);
        }
    }

    let now_us = orange_hal::time::now_us();
    let raw_dt_s = (now_us.wrapping_sub(*last_tick_us) as f32) * 1e-6;
    let dt_s = raw_dt_s.clamp(0.0, 0.30);
    *last_tick_us = now_us;
    if raw_dt_s > dt_s {
        shell.advance_clock(raw_dt_s - dt_s);
    }
    shell.tick(dt_s, apps);

    if !shell.should_power_display() {
        return Ok((None, deferred_ambient));
    }

    if shell.system().debug_hud && !got_imu_motion {
        let d = snapshot_diag();
        let sys = shell.system_mut();
        if d.imu_yaw_deg.is_finite() {
            sys.imu_yaw_x10 = (d.imu_yaw_deg * 10.0).clamp(-3600.0, 3600.0) as i16;
        }
        if d.imu_pitch_deg.is_finite() {
            sys.imu_pitch_x10 = (d.imu_pitch_deg * 10.0).clamp(-1800.0, 1800.0) as i16;
        }
    }

    let need_render = shell.needs_render(apps) || force_render;
    if !need_render {
        return Ok((None, deferred_ambient));
    }

    let prebuilt = render_left_eye_into_gray4(
        gpu, fb_left, gfx, font_ref, font_data, shell, apps,
    )
    .await?;
    Ok((Some(prebuilt), deferred_ambient))
}

#[embassy_executor::task]
async fn display_ui_task(nor_jedec_id: [u8; 3], nand_ok: bool) {
    // Let watchdog_task and bluetooth_task bring up live BLE 0xB81D + 0xF3 first.
    Timer::after(Duration::from_millis(500)).await;
    orange_boot::watchdog_feed();

    let display_opt = match DisplayController::init() {
        Ok(d) => {
            let info = d.info();
            orange_boot::record_flight_slot(
                0xA0,
                0x5332_304F, // "S20O"
                ((info.board_version as u8 as u32) << 16)
                    | ((info.left_panel_id as u32) << 8)
                    | (info.right_panel_id as u32),
                ((nor_jedec_id[0] as u32) << 16)
                    | ((nor_jedec_id[1] as u32) << 8)
                    | (nor_jedec_id[2] as u32),
                0,
            );
            log_println!(
                "[DISP] IV654DSF ready | rev={} left_id=0x{:02X} right_id=0x{:02X} supply_bus={:?}",
                info.board_version,
                info.left_panel_id,
                info.right_panel_id,
                info.supply_bus
            );
            Some(d)
        }
        Err(e) => {
            let ecode = match e {
                orange_display::DisplayError::PoweredOff => 1,
                orange_display::DisplayError::UnexpectedPanelId { left, right } => {
                    0x1000_0000 | ((left as u32) << 8) | (right as u32)
                }
                orange_display::DisplayError::InvalidRowWindow => 3,
                orange_display::DisplayError::ScanoutTimeout => 4,
                orange_display::DisplayError::PanelSetupFailed => 5,
                orange_display::DisplayError::CommandTimeout => 6,
            };
            orange_boot::record_flight_slot(
                0xA0,
                0x5332_3045, // "S20E"
                ecode,
                ((nor_jedec_id[0] as u32) << 16)
                    | ((nor_jedec_id[1] as u32) << 8)
                    | (nor_jedec_id[2] as u32),
                0,
            );
            log_println!(
                "[DISP] WARNING: DisplayController::init failed: {:?} (continuing headless)",
                e
            );
            None
        }
    };
    orange_boot::set_boot_stage(30);

    let Some(mut display) = display_opt else {
        log_println!("[DISP] running headless (display unavailable; BLE 0xF3 diagnostics remain active)");
        loop {
            Timer::after(Duration::from_secs(10)).await;
        }
    };

    let fb = take_stereo_buffers().expect("stereo buffers already taken");
    let mut gfx = init_graphics_buffers().expect("graphics buffers already taken");
    // Cap per-frame cold glyph rasterizations to 16 so cold-opening a dense CJK page (such as
    // synced Legado text or notifications) stays smooth at ~60 Hz with progressive reveal over
    // a few frames instead of stalling a single frame with multi-hundred-ms SPI NAND spikes.
    gfx.atlas.set_max_misses_per_frame(16);

    orange_boot::watchdog_feed();
    let mut gpu_opt = match Gpu25DCanvas::init() {
        Ok(gpu) => {
            let info = gpu.info();
            log_println!(
                "[GPU] GC265 online | id=0x{:04X} rev=0x{:04X} cid=0x{:04X} | {}MHz | Gc265Backend + A8 Atlas",
                info.chip_id,
                info.chip_rev,
                info.cid,
                info.freq_mhz
            );
            update_diag(|s| {
                s.gpu_hw = true;
                s.gpu_chip_id = info.chip_id as u16;
            });
            Some(gpu)
        }
        Err(e) => {
            log_println!("[GPU] init failed ({:?}) -> display UI idle", e);
            None
        }
    };

    // Yield briefly so bluetooth_task & imu_task stay responsive before NAND LittleFS mount.
    Timer::after(Duration::from_millis(20)).await;
    // Mount offline CJK TrueType font from SPI NAND `nand_font` (PSRAM or NAND-stream, safe ASCII fallback).
    let mounted_font = mount_offline_font(nand_ok).await;
    let font_ready = mounted_font.is_some();
    let font_ref: Option<&TtfFont> = mounted_font.as_ref().map(|m| &m.ttf);
    let font_data_ref: Option<&FirmwareFontData> = mounted_font.as_ref().map(|m| m.data);

    // Adapt per-frame cold glyph rasterization cap to the active font backing store:
    // - PSRAM (zero-latency RAM): 16 glyphs/frame hydrates a full screen in ~10 frames (< 2 ms/frame).
    // - SPI NAND streaming: 4 glyphs/frame fits inside the ~4–5 ms `scan_R` overlap window so
    //   continuous 60 Hz scrolling never stutters when new CJK lines enter the bottom fade zone.
    if let Some(ref mf) = mounted_font
        && !mf.in_psram
    {
        gfx.atlas.set_max_misses_per_frame(4);
    }

    // Construct OrangeAppSet + OrangeShell inside a `#[inline(never)]` helper so LLVM never
    // hoists one-time init temporaries into `display_ui_task`'s persistent async stack frame.
    let (apps, shell) = init_os_runtime();

    shell.system_mut().font_ready = font_ready;
    update_diag(|s| s.font_ready = font_ready);

    // Sync initial hardware display & IMU atomics from Shell defaults.
    let mut manual_brightness_override = false;
    let init_settings = shell.settings_sync();
    apply_hardware_setting(
        HardwareSetting::All(init_settings),
        &mut display,
        &mut manual_brightness_override,
    );
    // Allow smooth W1160 ambient adaptation after boot defaults unless the user overrides it.
    manual_brightness_override = false;
    if let Some(ref mf) = mounted_font {
        log_println!(
            "[OS] RayNeoOrange Shell active | app={:?} font='{}' ({}KiB {}) br={} dist={}",
            shell.active_app(),
            mf.name,
            mf.size_bytes / 1024,
            if mf.in_psram { "PSRAM" } else { "NAND" },
            init_settings.brightness,
            shell.system().distance_label()
        );
    } else {
        log_println!(
            "[OS] RayNeoOrange Shell active | app={:?} font=ASCII br={} dist={}",
            shell.active_app(),
            init_settings.brightness,
            shell.system().distance_label()
        );
    }

    let (fb_left, fb_right) = (&mut fb.left, &mut fb.right);
    let mut gpu_consec_errors: u8 = 0;
    let mut first_frame_logged = false;
    let mut first_idle_logged = false;
    let mut phone_clock_synced = false;
    let mut pending_event: Option<OsEvent> = None;
    let mut prebuilt_left: Option<PrebuiltLeftEye> = None;
    let mut last_tick_us = orange_hal::time::now_us();
    let mut fps_win_start_us = last_tick_us;
    let mut fps_win_frames: u32 = 0;

    loop {
        // 0. Fast Rust BLE OTA pause guard: give BLE 100% CPU & bus bandwidth during transfer.
        if FAST_OTA_ACTIVE.load(Ordering::Relaxed) {
            if prebuilt_left.take().is_some()
                && let Some(ref mut gpu) = gpu_opt
            {
                gpu.invalidate_tile_history();
            }
            if let Some(ref mut gpu) = gpu_opt {
                gpu.sleep();
            }
            display.end_streaming();
            Timer::after(Duration::from_millis(100)).await;
            last_tick_us = orange_hal::time::now_us();
            continue;
        }

        let mut prebuilt = prebuilt_left.take();
        let mut got_imu_motion = false;
        let mut tick_now_us = last_tick_us;

        if prebuilt.is_none() {
            // 1. Drain wakeup event + all queued OS events into OrangeShell & apps.
            if let Some(ev) = pending_event.take() {
                if matches!(ev, OsEvent::ImuMotion { .. }) {
                    got_imu_motion = true;
                }
                apply_os_event(
                    ev,
                    shell,
                    apps,
                    &mut display,
                    &mut phone_clock_synced,
                    &mut manual_brightness_override,
                );
            }
            while let Ok(ev) = OS_EVENT_CH.try_receive() {
                if matches!(ev, OsEvent::ImuMotion { .. }) {
                    got_imu_motion = true;
                }
                apply_os_event(
                    ev,
                    shell,
                    apps,
                    &mut display,
                    &mut phone_clock_synced,
                    &mut manual_brightness_override,
                );
            }

            // 2. Advance shell timers, springs, transitions, and active app.
            //    Keep wall-clock accurate across arbitrarily long static idle sleeps (>0.30s) while
            //    keeping spring/animation physics clamped to <=0.30s per step.
            let now_us = orange_hal::time::now_us();
            let raw_dt_s = (now_us.wrapping_sub(last_tick_us) as f32) * 1e-6;
            let dt_s = raw_dt_s.clamp(0.0, 0.30);
            last_tick_us = now_us;
            tick_now_us = now_us;
            if raw_dt_s > dt_s {
                shell.advance_clock(raw_dt_s - dt_s);
            }
            shell.tick(dt_s, apps);
        }

        // 3. Dispatch outbound hardware settings, BLE pushes, and stock rollback requests.
        dispatch_shell_outbound(shell, &mut display, &mut manual_brightness_override).await;

        // 4. Sync power-gating atomics & diagnostics telemetry.
        let should_power = shell.should_power_display();
        let active_app = shell.active_app();
        let pwr_state = shell.power_state();
        let need_motion = should_power
            && pwr_state == PowerState::Active
            && (shell.quick_panel().is_open() || {
                let caps = apps.capabilities(active_app);
                caps.imu_pointer || caps.uses_imu_spatial
            });

        SCREEN_ACTIVE_ATOMIC.store(should_power, Ordering::Relaxed);
        IMU_NEED_MOTION_ATOMIC.store(need_motion, Ordering::Relaxed);
        update_diag(|s| {
            s.active_app = active_app.as_u8();
            s.power_state = match pwr_state {
                PowerState::Off => 0,
                PowerState::Glance => 1,
                PowerState::Active => 2,
            };
        });

        // 5. Display Power-Off State: cut micro-LED rails & block with ZERO wakeups until input!
        //    Call `power_off()` BEFORE `end_streaming()` so LCDC IRQs are cleared while bus clocks
        //    are still ungated on real BEST1700 silicon.
        if !should_power {
            if prebuilt.take().is_some()
                && let Some(ref mut gpu) = gpu_opt
            {
                gpu.invalidate_tile_history();
            }
            if let Some(ref mut gpu) = gpu_opt {
                gpu.sleep();
            }
            if display.is_powered() {
                log_println!("[DISP] sleep -> panel power_off");
                display.power_off();
            }
            display.end_streaming();
            fps_win_frames = 0;
            fps_win_start_us = orange_hal::time::now_us();
            shell.system_mut().fps_x10 = 0;
            update_diag(|s| {
                s.fps_x10 = 0;
                s.frame_total_us = 0;
            });

            let sleep_enter_us = orange_hal::time::now_us();
            let wake_ev = OS_EVENT_CH.receive().await;
            let wake_now_us = orange_hal::time::now_us();
            let slept_s = (wake_now_us.wrapping_sub(sleep_enter_us) as f32) * 1e-6;
            if slept_s > 0.0 {
                shell.advance_clock(slept_s);
            }
            pending_event = Some(wake_ev);
            last_tick_us = wake_now_us;
            continue;
        }

        // 6. Display Power-On Recovery when waking from Off -> Glance/Active.
        if !display.is_powered() {
            prebuilt = None;
            orange_boot::watchdog_feed();
            match display.power_on() {
                Ok(()) => {
                    // Re-enable smooth W1160 ambient auto-brightness on fresh wake.
                    manual_brightness_override = false;
                    display.set_brightness(shell.system().brightness);
                    display.set_distance(distance_preset_from_u8(shell.system().distance_preset));
                    if let Some(ref mut gpu) = gpu_opt {
                        gpu.invalidate_tile_history();
                    }
                    // Reset `last_tick_us` after the ~175 ms blocking panel power-up so wake
                    // entrance springs (Glance split-slide / Active optical expand) play smoothly
                    // from frame 1 instead of jumping past 85% of their duration.
                    let post_wake_us = orange_hal::time::now_us();
                    let power_on_s = (post_wake_us.wrapping_sub(last_tick_us) as f32) * 1e-6;
                    if power_on_s > 0.0 {
                        shell.advance_clock(power_on_s);
                    }
                    last_tick_us = post_wake_us;
                    tick_now_us = post_wake_us;
                    log_println!(
                        "[DISP] wake -> panel power_on (br={} dist={})",
                        shell.system().brightness,
                        shell.system().distance_label()
                    );
                }
                Err(e) => {
                    log_println!("[DISP] wake power_on error: {:?}", e);
                    Timer::after(Duration::from_millis(250)).await;
                    continue;
                }
            }
        }

        if prebuilt.is_none() {
            // Keep live IMU angles fresh in the optional top-left Debug HUD even in apps that do
            // not request continuous `ImuMotion` delivery (e.g. Music or Glance).
            if shell.system().debug_hud && !got_imu_motion {
                let d = snapshot_diag();
                let sys = shell.system_mut();
                if d.imu_yaw_deg.is_finite() {
                    sys.imu_yaw_x10 = (d.imu_yaw_deg * 10.0).clamp(-3600.0, 3600.0) as i16;
                }
                if d.imu_pitch_deg.is_finite() {
                    sys.imu_pitch_x10 = (d.imu_pitch_deg * 10.0).clamp(-1800.0, 1800.0) as i16;
                }
            }

            // 7. True Dirty-Driven Zero-Redraw Gate: sleep GPU & QSPI clocks whenever scene is
            //    static and all cold glyphs have finished hydrating!
            let need_render = shell.needs_render(apps) || gfx.atlas.has_deferred_misses();
            if !need_render {
                if let Some(ref mut gpu) = gpu_opt {
                    gpu.sleep();
                }
                display.end_streaming();
                if first_frame_logged && !first_idle_logged {
                    first_idle_logged = true;
                    log_println!("[DISP] static scene -> GPU & QSPI clock-gated (zero redraw)");
                }
                if tick_now_us.wrapping_sub(fps_win_start_us) >= 500_000 {
                    fps_win_frames = 0;
                    fps_win_start_us = tick_now_us;
                    shell.system_mut().fps_x10 = 0;
                    update_diag(|s| s.fps_x10 = 0);
                }
                let sleep_ms = shell.recommended_sleep_ms().max(16) as u64;
                if let Either::First(ev) = select(
                    OS_EVENT_CH.receive(),
                    Timer::after(Duration::from_millis(sleep_ms)),
                )
                .await
                {
                    pending_event = Some(ev);
                }
                continue;
            }
        }

        // 8. Active 3-Way Pipelined Stereoscopic Render:
        //    Phase A: `scan_L(N)` || `replay_R(N)` (or `build_R+gpu_R+pack_R` on R0)
        //    Phase B: `scan_R(N)` || `prepare_L(N+1)` (overlaps next frame's tick/build/gpu/pack!)
        let frame_start_us = orange_hal::time::now_us();
        if let Some(ref mut gpu) = gpu_opt {
            display.begin_streaming();
            let left_res = match prebuilt {
                Some(p) => Ok(p),
                None => {
                    render_left_eye_into_gray4(
                        gpu,
                        fb_left,
                        &mut gfx,
                        font_ref,
                        font_data_ref,
                        shell,
                        apps,
                    )
                    .await
                }
            };
            let phase_a_res = match left_res {
                Ok(left) => {
                    present_left_and_render_right(
                        gpu,
                        &mut display,
                        &*fb_left,
                        fb_right,
                        &mut gfx,
                        font_ref,
                        font_data_ref,
                        shell,
                        apps,
                        left,
                    )
                    .await
                }
                Err(e) => Err(e),
            };

            match phase_a_res {
                Ok(pr) => {
                    gpu_consec_errors = 0;
                    shell.finish_frame(apps);
                    let had_deferred_misses = gfx.atlas.has_deferred_misses();

                    // Populate Debug HUD telemetry before Phase B builds Frame N+1 so the HUD
                    // reflects Frame N's latest timings immediately.
                    {
                        let sys = shell.system_mut();
                        sys.perf_build_us = pr.combined.build_us;
                        sys.perf_gpu_us = pr.combined.gpu_us;
                        sys.perf_pack_us = pr.combined.pack_us;
                        sys.perf_scan_us = pr.scan_l_us.saturating_mul(2);
                        sys.perf_draws = pr.combined.draw_calls;
                        sys.perf_replayed = pr.replayed;
                        sys.perf_atlas_hits = gfx.atlas.cache_hits();
                        sys.perf_atlas_misses = gfx.atlas.cache_misses();
                        sys.perf_atlas_evicts = gfx.atlas.evictions();
                    }

                    let pipeline_next = !FAST_OTA_ACTIVE.load(Ordering::Relaxed)
                        && shell.should_power_display()
                        && (had_deferred_misses
                            || shell.has_active_animations()
                            || pending_event.is_some()
                            || !OS_EVENT_CH.is_empty()
                            || (shell.power_state() == PowerState::Active
                                && !shell.quick_panel().is_open()
                                && apps.capabilities(shell.active_app()).continuous_render));

                    let mut next_gpu_err: Option<GpuError> = None;
                    if pipeline_next {
                        let (scan_r_res, next_left_res) = join(
                            display.present_eye_rows_async(
                                Eye::Right,
                                &*fb_right,
                                pr.scan_y0,
                                pr.scan_rows,
                            ),
                            prepare_next_left_eye(
                                gpu,
                                fb_left,
                                &mut gfx,
                                font_ref,
                                font_data_ref,
                                shell,
                                apps,
                                &mut pending_event,
                                &mut last_tick_us,
                                &mut phone_clock_synced,
                                had_deferred_misses,
                            ),
                        )
                        .await;
                        if let Err(e) = scan_r_res {
                            log_println!("[DISP] right present error: {:?}", e);
                        }
                        match next_left_res {
                            Ok((next_prebuilt, deferred_ambient)) => {
                                prebuilt_left = next_prebuilt;
                                if let Some(hw_pwm) = deferred_ambient
                                    && !manual_brightness_override
                                    && display.is_powered()
                                {
                                    display.set_brightness(hw_pwm);
                                }
                            }
                            Err(e) => {
                                next_gpu_err = Some(e);
                            }
                        }
                    } else if let Err(e) = display
                        .present_eye_rows_async(Eye::Right, &*fb_right, pr.scan_y0, pr.scan_rows)
                        .await
                    {
                        log_println!("[DISP] right present error: {:?}", e);
                    }

                    let scan_total_us = pr.scan_l_us.saturating_add(display.last_scan_us());
                    shell.system_mut().perf_scan_us = scan_total_us;
                    update_diag(|s| {
                        s.gpu_last_build_us = pr.combined.build_us;
                        s.gpu_last_us = pr.combined.gpu_us;
                        s.gpu_last_pack_us = pr.combined.pack_us;
                        s.disp_last_scan_us = scan_total_us;
                        s.gpu_last_draws = pr.combined.draw_calls;
                    });

                    if !first_frame_logged {
                        first_frame_logged = true;
                        log_println!(
                            "[DISP] first stereo frame rendered via Gc265Backend (draws={} build={}us gpu={}us pack={}us scan={}us replay={})",
                            pr.combined.draw_calls,
                            pr.combined.build_us,
                            pr.combined.gpu_us,
                            pr.combined.pack_us,
                            scan_total_us,
                            pr.replayed
                        );
                    }

                    let fc = display.frame_count();
                    if fc == 1 {
                        orange_boot::set_boot_stage(31);
                        log_println!("[DISP] first stereo frame scanned out (1080x220 Gray4)");
                    } else if fc == 2 {
                        orange_boot::set_boot_stage(32);
                    }

                    // Rolling 500 ms FPS telemetry meter.
                    fps_win_frames = fps_win_frames.saturating_add(1);
                    let end_us = orange_hal::time::now_us();
                    let elapsed_us = end_us.wrapping_sub(fps_win_start_us);
                    if elapsed_us >= 500_000 {
                        let fps_x10 = ((fps_win_frames as u64)
                            .saturating_mul(10_000_000)
                            / elapsed_us.max(1))
                        .min(9999) as u16;
                        let avg_frame_us = (elapsed_us / (fps_win_frames.max(1) as u64)) as u32;
                        shell.system_mut().fps_x10 = fps_x10;
                        update_diag(|s| {
                            s.fps_x10 = fps_x10;
                            s.frame_total_us = avg_frame_us;
                        });
                        fps_win_start_us = end_us;
                        fps_win_frames = 0;
                    }

                    if let Some(e) = next_gpu_err {
                        prebuilt_left = None;
                        gpu_consec_errors = gpu_consec_errors.saturating_add(1);
                        log_println!("[GPU] pipelined left-eye error ({:?}) -> recovering", e);
                        gpu.invalidate_tile_history();
                        gpu.sleep();
                        display.end_streaming();
                        if gpu_consec_errors >= 3 {
                            log_println!("[GPU] disabling HW GPU after 3 consecutive errors");
                            gpu_opt = None;
                            update_diag(|s| {
                                s.gpu_hw = false;
                                s.gpu_last_us = 0;
                                s.gpu_last_pack_us = 0;
                                s.gpu_last_draws = 0;
                            });
                        }
                        continue;
                    }

                    // Pace active animations & continuous apps (~60 Hz, microsecond precision)
                    // while staying instantaneously interruptible by incoming OS events.
                    // Skip pacing sleep while cold glyphs are hydrating so new CJK screens finish
                    // filling in 2-4 frames without artificial delay.
                    let still_hydrating = had_deferred_misses || gfx.atlas.has_deferred_misses();
                    if still_hydrating {
                        yield_now().await;
                    } else {
                        let target_us = (shell.recommended_sleep_ms() as u64) * 1_000;
                        let frame_us = end_us.wrapping_sub(frame_start_us);
                        if target_us > frame_us && target_us <= 50_000 {
                            if let Either::First(ev) = select(
                                OS_EVENT_CH.receive(),
                                Timer::after(Duration::from_micros(target_us - frame_us)),
                            )
                            .await
                            {
                                pending_event = Some(ev);
                            }
                        } else {
                            yield_now().await;
                        }
                    }
                }
                Err(e) => {
                    prebuilt_left = None;
                    gpu_consec_errors = gpu_consec_errors.saturating_add(1);
                    log_println!("[GPU] stereo frame error ({:?}) -> recovering", e);
                    gpu.invalidate_tile_history();
                    gpu.sleep();
                    display.end_streaming();
                    if gpu_consec_errors >= 3 {
                        log_println!("[GPU] disabling HW GPU after 3 consecutive errors");
                        gpu_opt = None;
                        update_diag(|s| {
                            s.gpu_hw = false;
                            s.gpu_last_us = 0;
                            s.gpu_last_pack_us = 0;
                            s.gpu_last_draws = 0;
                        });
                    }
                }
            }
        } else {
            // Hardware GPU unavailable; finish logical frame and sleep cleanly.
            shell.finish_frame(apps);
            let sleep_ms = shell.recommended_sleep_ms().max(33) as u64;
            if let Either::First(ev) =
                select(OS_EVENT_CH.receive(), Timer::after(Duration::from_millis(sleep_ms))).await
            {
                pending_event = Some(ev);
            }
        }
    }
}

// ============================================================================
// Main Entrypoint (called by `orange-boot` after MPU, Cache, Guard & Analog)
// ============================================================================
#[unsafe(no_mangle)]
pub extern "C" fn orange_main() -> ! {
    orange_boot::set_boot_stage(10);

    let analog = orange_boot::last_analog_report();
    log_println!(
        "[SAFETY] os={} | mpu={} ({} regs) | trial={:?} | analog={} | bt_blob={}",
        ORANGE_OS_VERSION,
        orange_boot::mpu::is_enabled(),
        orange_boot::mpu::region_count(),
        orange_boot::trial_state(),
        analog.state.as_str(),
        orange_bt::has_embedded_radio_blob()
    );

    // 1. Read-only storage & safety audit (NOR, SPI NAND bring-up, OTAV, Factory)
    let storage = orange_storage::audit_storage();
    storage.log_report();
    orange_boot::record_flight_slot(
        0x90,
        0x5331_304F, // "S10O"
        ((storage.nor_jedec_id[0] as u32) << 16)
            | ((storage.nor_jedec_id[1] as u32) << 8)
            | (storage.nor_jedec_id[2] as u32),
        if storage.nor_dual_chip { 1 } else { 0 },
        storage.ap_boot_magic,
    );
    orange_boot::set_boot_stage(20);

    log_println!("[MAIN] Spawning 5 Embassy tasks (watchdog, bt, display_ui, imu, sensors)...");
    unsafe {
        let executor = (*core::ptr::addr_of_mut!(EXECUTOR)).write(Executor::new());
        executor.run(|spawner: Spawner| {
            spawner.spawn(watchdog_task().unwrap());
            spawner.spawn(bluetooth_task().unwrap());
            spawner.spawn(display_ui_task(storage.nor_jedec_id, storage.nand_ok()).unwrap());
            spawner.spawn(imu_task().unwrap());
            spawner.spawn(sensors_task().unwrap());
        });
    }
}
