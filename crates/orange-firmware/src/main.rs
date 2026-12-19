#![no_std]
#![no_main]

use core::cell::RefCell;
use core::fmt::Write as _;
use core::sync::atomic::{AtomicBool, AtomicU8, AtomicU16, Ordering};
use critical_section::Mutex;
use embassy_executor::{Executor, Spawner};
use embassy_futures::join::join;
use embassy_futures::select::{Either, select};
use embassy_futures::yield_now;
use embassy_sync::blocking_mutex::raw::CriticalSectionRawMutex;
use embassy_sync::signal::Signal;
use embassy_time::{Duration, Timer};
use orange_boot as _; // Links BES v5 header, vector table, SP805 watchdog, MPU, ITCM analog_boot, panic handler
use orange_bt::{BleAppEvent, BtController, BtState, DiagProvider, rnlink};
use orange_display::{DisplayController, DistancePreset, Eye, take_stereo_buffers};
use orange_gpu::{DitherMode, Gpu25DCanvas};
use orange_hal::i2c::I2cBus;
use orange_hal::log_println;
use orange_imu::{
    HeadGesture, HeadUpDetector, ImuDriver, ImuKind, MountMatrix, SimMotionProfile,
    SpatialStabilizer, StabilizerConfig,
};
use orange_sensors::{InputEvent, SensorHub};
use orange_ui::{HudState, PAGE_COUNT, render_hud_eye_gpu_async};

/// Automatic trial rollback timeout (`None` = disabled / unlimited runtime).
///
/// Safety note: `OrangeBootMux` still burns the one-shot NOR trial latch (`0x30B5E000`) on entry,
/// and the 8s SP805 watchdog + 16-region MPU (NOR read-only) + BLE `0xF3 EndTrial` remain active,
/// so any hardware reset (10s button hold), remote `end_trial`, crash, or watchdog reset returns
/// immediately to Stock `1.0.8.13`.
/// Feature `test-short-trial` enables a 2.5 s timeout ONLY for automated Renode rollback tests.
#[cfg(not(feature = "test-short-trial"))]
const TRIAL_DURATION_MS: Option<u64> = None;
#[cfg(feature = "test-short-trial")]
const TRIAL_DURATION_MS: Option<u64> = Some(2_500);

/// Critical low-battery threshold (%) at which RayNeoOrange cleanly rolls back to Stock
/// so unattended glasses never over-discharge.
const CRITICAL_LOW_BATTERY_PCT: u8 = 10;

/// Maximum Rust payload staged in DTCM RAM for 5-second BLE Fast Rust OTA (`512 KiB`,
/// fits well inside the 760 KiB `0x30A9_2000..0x30B5_0000` NOR slot).
const FAST_OTA_MAX_RAM_BYTES: usize = 512 * 1024;
const FAST_OTA_CHUNK_HINT: usize = 200;
const FAST_OTA_WIN_HINT: usize = 8;

/// Build identifier surfaced in `0x09 kind=1 OsVersion` and `0xF3 kind=3 BootStatus`.
const ORANGE_OS_VERSION: &str = match option_env!("ORANGE_OS_VERSION") {
    Some(v) => v,
    None => "RayNeoOrange 0.1.0-fast",
};

static mut EXECUTOR: core::mem::MaybeUninit<Executor> = core::mem::MaybeUninit::uninit();
static mut FAST_OTA_BUF: [u8; FAST_OTA_MAX_RAM_BYTES] = [0u8; FAST_OTA_MAX_RAM_BYTES];
static FAST_OTA_ACTIVE: AtomicBool = AtomicBool::new(false);

/// Shared HUD state protected by single-core critical section.
static HUD_STATE: Mutex<RefCell<HudState>> = Mutex::new(RefCell::new(HudState {
    hour: 0,
    minute: 0,
    second: 0,
    year: 2026,
    month: 1,
    day: 1,
    battery_left_pct: 0,
    battery_right_pct: 0,
    battery_mv: 0,
    ble_connected: false,
    ble_ready: false,
    ble_status: "INIT",
    crown_pos: 0,
    active_page: 0,
    imu_pitch_deg: 0.0,
    imu_roll_deg: 0.0,
    imu_yaw_deg: 0.0,
    stabilizer_dx: 0,
    stabilizer_dy: 0,
    stabilizer_dx_f32: 0.0,
    stabilizer_dy_f32: 0.0,
    distance_mode: DistancePreset::Medium,
    temple_open: true,
    light_lux: 250,
    gpu_hw: false,
    gpu_chip_id: 0,
    gpu_freq_mhz: 0,
    gpu_last_build_us: 0,
    gpu_last_us: 0,
    gpu_last_pack_us: 0,
    disp_last_scan_us: 0,
    gpu_last_draws: 0,
    fps_x10: 0,
    frame_total_us: 0,
}));

static BRIGHTNESS_LEVEL: AtomicU16 = AtomicU16::new(200);
static IMU_WHO_AM_I: AtomicU8 = AtomicU8::new(0);
static IMU_PROFILE_TOGGLE: AtomicBool = AtomicBool::new(false);
static UI_DIRTY: Signal<CriticalSectionRawMutex, ()> = Signal::new();

fn update_hud(f: impl FnOnce(&mut HudState)) {
    critical_section::with(|cs| {
        let mut s = HUD_STATE.borrow(cs).borrow_mut();
        f(&mut s);
    });
}

fn snapshot_hud() -> HudState {
    critical_section::with(|cs| *HUD_STATE.borrow(cs).borrow())
}

// ============================================================================
// BLE 0xF3 Remote Diagnostics & Fast Rust OTA Provider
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
        let st = snapshot_hud();
        if st.battery_left_pct > 0 {
            st.battery_left_pct
        } else {
            82
        }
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
        let st = snapshot_hud();
        let _ = write!(
            out,
            "{{\"up_ms\":{},\"page\":{},\"crown\":{},\"bat_l\":{},\"bat_r\":{},\"mv\":{},\"dist\":\"{}\",\"disp_px\":{},\"temple_open\":{},\"lux\":{},\"imu_p\":{:.1},\"imu_r\":{:.1},\"fps\":{}.{},\"frame_us\":{},\"gpu_hw\":{},\"gpu_id\":{},\"build_us\":{},\"gpu_us\":{},\"pack_us\":{},\"scan_us\":{},\"gpu_draws\":{}}}",
            orange_hal::time::now_ms(),
            st.active_page,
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
            st.gpu_last_draws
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
        let bat = snapshot_hud().battery_left_pct;
        if bat > 0 && bat < 20 {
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
            // Benign duplicate packet (e.g. retransmit): reply with current cursor if requested.
            if want_ack {
                let _ = write!(out, "{{\"ok\":1,\"next\":{}}}", self.ota.received);
                return true;
            }
            false
        } else {
            // Out-of-order gap (Write-Without-Response packet dropped): immediately rewind peer.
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
// Task 1: Watchdog & Optional Trial / Low-Battery Safety Guard
// ============================================================================
#[embassy_executor::task]
async fn watchdog_task() {
    let mut beat: u32 = 0;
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

        let st = snapshot_hud();
        if st.battery_left_pct > 0 && st.battery_left_pct <= CRITICAL_LOW_BATTERY_PCT {
            log_println!(
                "[TRIAL] critical low battery ({}%) -> clean reset to stock fallback",
                st.battery_left_pct
            );
            orange_boot::end_trial_and_rollback();
        }

        let rem_s = match TRIAL_DURATION_MS {
            Some(dur) => orange_boot::trial_remaining_ms(dur) / 1000,
            None => 0,
        };
        let mut gpu_tag: heapless::String<48> = heapless::String::new();
        if st.gpu_hw {
            let _ = write!(
                gpu_tag,
                "HW(b={} g={} p={} s={})",
                st.gpu_last_build_us, st.gpu_last_us, st.gpu_last_pack_us, st.disp_last_scan_us
            );
        } else {
            let _ = gpu_tag.push_str("CPU");
        }
        log_println!(
            "[SYS] beat={} up={}ms rem={}s page={} dist={} bat={}%/{}% ble={} imu=({:.1},{:.1}) fps={}.{} gpu={}",
            beat,
            orange_hal::time::now_ms(),
            rem_s,
            st.active_page,
            st.distance_mode.short_label(),
            st.battery_left_pct,
            st.battery_right_pct,
            st.ble_status,
            st.imu_pitch_deg,
            st.imu_roll_deg,
            st.fps_x10 / 10,
            st.fps_x10 % 10,
            gpu_tag.as_str(),
        );
        beat = beat.wrapping_add(1);
        Timer::after(Duration::from_millis(500)).await;
    }
}

// ============================================================================
// Task 2: Real BT Radio Core, BLE GATT 0xB81D Server & 0xF3 Log Service
// ============================================================================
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
            let status_str = match bt.state() {
                BtState::Advertising => "ADV",
                BtState::Connected => "CONN",
                BtState::ControllerReady => "HCI",
                BtState::Uninitialized => "OFF",
            };
            log_println!(
                "[BT] online | hci_ver={} mfg=0x{:04X} adv={} state={}",
                info.hci_version,
                info.manufacturer,
                info.ble_advertising,
                status_str
            );

            let mut frame_buf = [0u8; 64];
            if let Ok(len) = rnlink::encode_data_frame(
                1,
                rnlink::Business::Telemetry,
                false,
                b"ORANGE-OK",
                &mut frame_buf,
            ) && let Ok((decoded, _)) = rnlink::decode_frame(&frame_buf[..len])
            {
                log_println!(
                    "[BT] RNLink codec loopback OK | biz={:?} seq={} payload={}B",
                    decoded.business,
                    decoded.sequence,
                    decoded.payload.len()
                );
            }

            update_hud(|s| {
                s.ble_ready = true;
                s.ble_connected = bt.state() == BtState::Connected;
                s.ble_status = status_str;
            });
            UI_DIRTY.signal(());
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
            update_hud(|s| {
                s.ble_ready = false;
                s.ble_status = "ERR";
            });
            UI_DIRTY.signal(());
        }
    }

    let mut diag = OrangeDiagProvider::default();
    loop {
        if let Some(ev) = bt.poll_ble_step(&mut diag).await {
            match ev {
                BleAppEvent::Connected { handle } => {
                    log_println!("[BT] BLE connected handle=0x{:04X}", handle);
                }
                BleAppEvent::Disconnected { handle, reason } => {
                    diag.abort_ota();
                    log_println!(
                        "[BT] BLE disconnected handle=0x{:04X} reason=0x{:02X}",
                        handle,
                        reason
                    );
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
                BleAppEvent::AppMessage { business, payload } => {
                    log_println!(
                        "[BT] RNLink msg biz={:?} len={}B",
                        business,
                        payload.len()
                    );
                }
            }
            let st = bt.state();
            update_hud(|s| {
                s.ble_connected = st == BtState::Connected;
                s.ble_status = match st {
                    BtState::Connected => "CONN",
                    BtState::Advertising => "ADV",
                    BtState::ControllerReady => "HCI",
                    BtState::Uninitialized => "OFF",
                };
            });
            UI_DIRTY.signal(());
        }
    }
}

// ============================================================================
// Task 3: 6-Axis IMU & 3DoF Spring-Damped Spatial Stabilizer (50 Hz)
// ============================================================================
#[embassy_executor::task]
async fn imu_task() {
    Timer::after(Duration::from_millis(2_500)).await;
    orange_boot::watchdog_feed();
    let mut imu = ImuDriver::probe_or_simulated(I2cBus::Bus1, SimMotionProfile::WalkingJitter);
    IMU_WHO_AM_I.store(imu.who_am_i(), Ordering::Relaxed);
    orange_boot::set_boot_stage(40);
    log_println!(
        "[IMU] active kind={} who_am_i=0x{:02X}",
        imu.kind().as_str(),
        imu.who_am_i()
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
    let mut headup = HeadUpDetector::default();
    let mut last_profile_flag = false;
    let mut last_sample_us = orange_hal::time::now_us();
    let mut prev_sig_pitch: f32 = 0.0;
    let mut prev_sig_roll: f32 = 0.0;
    let mut prev_sig_yaw: f32 = 0.0;

    loop {
        let want_nod = IMU_PROFILE_TOGGLE.load(Ordering::Relaxed);
        if want_nod != last_profile_flag {
            last_profile_flag = want_nod;
            let prof = if want_nod {
                SimMotionProfile::HeadNodDemo
            } else {
                SimMotionProfile::WalkingJitter
            };
            imu.simulated_mut()
                .set_profile(prof, orange_hal::time::now_us());
            log_println!("[IMU] switched sim profile -> {:?}", prof);
        }

        let now_us = orange_hal::time::now_us();
        let dt_s = ((now_us.wrapping_sub(last_sample_us) as f32) * 1e-6).clamp(0.002, 0.05);
        last_sample_us = now_us;

        if let Ok(raw) = imu.read_sample() {
            let (att, _hud_off) = stabilizer.update(raw, dt_s);

            if let Some(gesture) = headup.update_from_sample(att, &stabilizer.last_body_sample()) {
                match gesture {
                    HeadGesture::HeadUp => log_println!("[IMU] gesture: HEAD UP (wake)"),
                    HeadGesture::HeadDown => log_println!("[IMU] gesture: HEAD DOWN"),
                }
            }

            let active_page = critical_section::with(|cs| {
                let mut s = HUD_STATE.borrow(cs).borrow_mut();
                s.imu_pitch_deg = att.pitch_deg;
                s.imu_roll_deg = att.roll_deg;
                s.imu_yaw_deg = att.yaw_deg;
                s.stabilizer_dx = 0;
                s.stabilizer_dy = 0;
                s.stabilizer_dx_f32 = 0.0;
                s.stabilizer_dy_f32 = 0.0;
                s.active_page
            });

            // Only wake display loop on attitude changes when viewing IMU or Diagnostics pages
            let page = active_page % PAGE_COUNT;
            if (page == orange_ui::PAGE_IMU || page == orange_ui::PAGE_DIAG)
                && ((att.pitch_deg - prev_sig_pitch).abs() >= 0.2
                    || (att.roll_deg - prev_sig_roll).abs() >= 0.2
                    || (att.yaw_deg - prev_sig_yaw).abs() >= 0.3)
            {
                prev_sig_pitch = att.pitch_deg;
                prev_sig_roll = att.roll_deg;
                prev_sig_yaw = att.yaw_deg;
                UI_DIRTY.signal(());
            }
        }

        Timer::after(Duration::from_millis(20)).await;
    }
}

// ============================================================================
// Task 4: Crown, Button, Temple Hall, Batteries, LED, Ambient Light, RTC
// ============================================================================
#[embassy_executor::task]
async fn sensors_task() {
    Timer::after(Duration::from_millis(3_500)).await;
    orange_boot::watchdog_feed();
    let mut hub = SensorHub::init_all();
    orange_boot::watchdog_feed();
    let _ = hub.set_status_led_rgb(48, 16, 0);

    let telem = hub.read_telemetry();
    orange_boot::set_boot_stage(50);
    let crown_id = telem.crown_ids.map(|c| c.2 as u32).unwrap_or(0);
    let crown_bus_tag: u32 = match hub.crown().map(|c| c.bus()) {
        Some(I2cBus::Bus0) => 0x10,
        Some(I2cBus::Bus1) => 0x20,
        Some(_) => 0x30,
        None => 0x00,
    };
    let pmu_id1 = orange_sensors::read_pmu_ids().map(|(_, id1)| id1 as u32).unwrap_or(0);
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

    apply_telemetry(&telem);
    UI_DIRTY.signal(());

    loop {
        match select(
            hub.wait_input_events(),
            Timer::after(Duration::from_millis(250)),
        )
        .await
        {
            Either::First(events) => {
                for ev in events {
                    handle_input_event(ev);
                }
                UI_DIRTY.signal(());
            }
            Either::Second(()) => {
                let telem = hub.read_telemetry();
                apply_telemetry(&telem);
                UI_DIRTY.signal(());
            }
        }
    }
}

fn apply_telemetry(t: &orange_sensors::SensorTelemetry) {
    update_hud(|s| {
        s.year = t.rtc.year;
        s.month = t.rtc.month;
        s.day = t.rtc.day;
        s.hour = t.rtc.hour;
        s.minute = t.rtc.minute;
        s.second = t.rtc.second;
        s.battery_left_pct = t.batteries.left.soc_pct;
        s.battery_right_pct = t.batteries.right.soc_pct;
        s.battery_mv = t.batteries.min_voltage_mv();
        s.temple_open = !t.temple_folded;
        s.light_lux = t.ambient_lux;
    });
}

fn handle_input_event(ev: InputEvent) {
    match ev {
        InputEvent::CrownRotate(steps) => {
            update_hud(|s| {
                s.crown_pos = s.crown_pos.saturating_add(steps as i32);
                let next =
                    ((s.active_page as i32 + steps as i32).rem_euclid(PAGE_COUNT as i32)) as u8;
                s.active_page = next;
            });
            let st = snapshot_hud();
            log_println!(
                "[INPUT] CrownRotate({}) -> page={} crown_pos={}",
                steps,
                st.active_page,
                st.crown_pos
            );
        }
        InputEvent::ButtonClick => {
            update_hud(|s| {
                s.distance_mode = s.distance_mode.next();
            });
            let st = snapshot_hud();
            log_println!(
                "[INPUT] ButtonClick -> distance={} ({} px disparity)",
                st.distance_mode.label(),
                st.distance_mode.disparity_px()
            );
        }
        InputEvent::ButtonDoubleClick => {
            let prev = IMU_PROFILE_TOGGLE.fetch_xor(true, Ordering::Relaxed);
            log_println!("[INPUT] ButtonDoubleClick -> imu_nod_demo={}", !prev);
        }
        InputEvent::ButtonLongPress => {
            let cur = BRIGHTNESS_LEVEL.load(Ordering::Relaxed);
            let next = match cur {
                0..=100 => 180,
                101..=210 => 255,
                _ => 90,
            };
            BRIGHTNESS_LEVEL.store(next, Ordering::Relaxed);
            log_println!("[INPUT] ButtonLongPress -> brightness={}", next);
        }
        InputEvent::TempleOpened => {
            log_println!("[INPUT] TempleOpened");
            update_hud(|s| s.temple_open = true);
        }
        InputEvent::TempleClosed => {
            log_println!("[INPUT] TempleClosed");
            update_hud(|s| s.temple_open = false);
        }
    }
}

// ============================================================================
// Task 5: Dual-Eye Display & HUD Rendering Loop
// ============================================================================
#[embassy_executor::task]
async fn display_ui_task(nor_jedec_id: [u8; 3]) {
    // Let watchdog_task and bluetooth_task bring up live BLE 0xB81D + 0xF3 first so even if
    // real-silicon display init hits a hardware quirk, wireless diagnostics stay reachable.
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

    // Bring up the BEST1700 Vivante GC265 2.5D Vector GPU now that Display PSC domain is active.
    orange_boot::watchdog_feed();
    let mut gpu_opt = match Gpu25DCanvas::init() {
        Ok(gpu) => {
            let info = gpu.info();
            log_println!(
                "[GPU] GC265 online | id=0x{:04X} rev=0x{:04X} cid=0x{:04X} | {}MHz | 2.5D subpixel L8->Gray4 (dot-free)",
                info.chip_id,
                info.chip_rev,
                info.cid,
                info.freq_mhz
            );
            update_hud(|s| {
                s.gpu_hw = true;
                s.gpu_chip_id = info.chip_id as u16;
                s.gpu_freq_mhz = info.freq_mhz as u16;
            });
            Some(gpu)
        }
        Err(e) => {
            log_println!("[GPU] init failed ({:?}) -> using CPU fallback", e);
            None
        }
    };
    orange_boot::watchdog_feed();
    let mut gpu_consec_errors: u8 = 0;
    let mut gpu_first_frame_logged = false;

    let mut last_brightness = display.brightness();
    let mut left_primed = false;
    let mut primed_state = snapshot_hud();
    let mut primed_left_stats = orange_gpu::GpuFrameStats::default();
    let mut fps_win_start_us = orange_hal::time::now_us();
    let mut fps_win_frames: u32 = 0;

    let (fb_left, fb_right) = (&mut fb.left, &mut fb.right);

    loop {
        if FAST_OTA_ACTIVE.load(Ordering::Relaxed) {
            // Pause QSPI display scanouts while Fast Rust BLE OTA is receiving chunks so BLE gets 100% CPU.
            left_primed = false;
            if let Some(ref mut gpu) = gpu_opt {
                gpu.sleep();
            }
            display.end_streaming();
            Timer::after(Duration::from_millis(100)).await;
            continue;
        }

        let target_brightness = BRIGHTNESS_LEVEL.load(Ordering::Relaxed) as u8;
        if target_brightness != last_brightness {
            display.set_brightness(target_brightness);
            last_brightness = target_brightness;
        }

        if let Some(ref mut gpu) = gpu_opt {
            display.begin_streaming();

            // Prime Left eye once on startup or after Fast OTA / GPU error recovery.
            if !left_primed {
                primed_state = snapshot_hud();
                display.set_distance(primed_state.distance_mode);
                match render_hud_eye_gpu_async(
                    gpu,
                    fb_left.as_bytes_mut(),
                    &primed_state,
                    1.0,
                    DitherMode::Round,
                )
                .await
                {
                    Ok(ls) => {
                        primed_left_stats = ls;
                    }
                    Err(e) => {
                        gpu_consec_errors = gpu_consec_errors.saturating_add(1);
                        log_println!("[GPU] left prime error ({:?}) -> CPU fallback", e);
                        gpu.invalidate_tile_history();
                        gpu.sleep();
                        display.end_streaming();
                        if gpu_consec_errors >= 3 {
                            log_println!("[GPU] disabling HW GPU after 3 consecutive errors");
                            gpu_opt = None;
                            update_hud(|s| {
                                s.gpu_hw = false;
                                s.gpu_last_us = 0;
                                s.gpu_last_pack_us = 0;
                                s.gpu_last_draws = 0;
                            });
                        }
                        continue;
                    }
                }
            }

            // Half A (OVERLAPPED): LCDC DMA scans Left eye (fb_left) || GC265 GPU + SWAR Pack renders Right eye (fb_right)
            display.set_distance(primed_state.distance_mode);
            let (scan_l_res, render_r_res) = join(
                display.present_eye_async(Eye::Left, &*fb_left),
                render_hud_eye_gpu_async(
                    gpu,
                    fb_right.as_bytes_mut(),
                    &primed_state,
                    -1.0,
                    DitherMode::Round,
                ),
            )
            .await;
            if let Err(e) = scan_l_res {
                log_println!("[DISP] left present error: {:?}", e);
            }
            let scan_l_us = display.last_scan_us();

            let right_stats = match render_r_res {
                Ok(rs) => {
                    gpu_consec_errors = 0;
                    let total_build_us = primed_left_stats.build_us.saturating_add(rs.build_us);
                    let total_gpu_us = primed_left_stats.gpu_us.saturating_add(rs.gpu_us);
                    let total_pack_us = primed_left_stats.pack_us.saturating_add(rs.pack_us);
                    let total_draws = primed_left_stats.draw_calls.saturating_add(rs.draw_calls);
                    update_hud(|s| {
                        s.gpu_last_build_us = total_build_us;
                        s.gpu_last_us = total_gpu_us;
                        s.gpu_last_pack_us = total_pack_us;
                        s.gpu_last_draws = total_draws;
                    });
                    if !gpu_first_frame_logged {
                        gpu_first_frame_logged = true;
                        log_println!(
                            "[DISP] first stereo frame rendered via GC265 GPU (draws={} build={}us gpu={}us pack={}us)",
                            total_draws,
                            total_build_us,
                            total_gpu_us,
                            total_pack_us
                        );
                    }
                    rs
                }
                Err(e) => {
                    gpu_consec_errors = gpu_consec_errors.saturating_add(1);
                    left_primed = false;
                    log_println!("[GPU] right frame error ({:?}) -> recovering", e);
                    gpu.invalidate_tile_history();
                    gpu.sleep();
                    display.end_streaming();
                    if gpu_consec_errors >= 3 {
                        log_println!("[GPU] disabling HW GPU after 3 consecutive errors");
                        gpu_opt = None;
                        update_hud(|s| {
                            s.gpu_hw = false;
                            s.gpu_last_us = 0;
                            s.gpu_last_pack_us = 0;
                            s.gpu_last_draws = 0;
                        });
                    }
                    continue;
                }
            };
            let _ = right_stats;

            yield_now().await;

            // If Fast OTA or brightness change is pending, finish Right eye scanout cleanly without overlapping next Left.
            let pending_pause = FAST_OTA_ACTIVE.load(Ordering::Relaxed)
                || (BRIGHTNESS_LEVEL.load(Ordering::Relaxed) as u8 != last_brightness);
            if pending_pause {
                if let Err(e) = display.present_eye_async(Eye::Right, &*fb_right).await {
                    log_println!("[DISP] right present error: {:?}", e);
                }
                left_primed = false;
            } else {
                // Half B (OVERLAPPED): LCDC DMA scans Right eye (fb_right) || GC265 GPU + SWAR Pack renders NEXT frame Left eye (fb_left)
                let next_state = snapshot_hud();
                let (scan_r_res, render_next_l_res) = join(
                    display.present_eye_async(Eye::Right, &*fb_right),
                    render_hud_eye_gpu_async(
                        gpu,
                        fb_left.as_bytes_mut(),
                        &next_state,
                        1.0,
                        DitherMode::Round,
                    ),
                )
                .await;
                if let Err(e) = scan_r_res {
                    log_println!("[DISP] right present error: {:?}", e);
                }
                let scan_total_us = scan_l_us.saturating_add(display.last_scan_us());
                update_hud(|s| {
                    s.disp_last_scan_us = scan_total_us;
                });
                match render_next_l_res {
                    Ok(next_ls) => {
                        primed_state = next_state;
                        primed_left_stats = next_ls;
                        left_primed = true;
                    }
                    Err(e) => {
                        gpu_consec_errors = gpu_consec_errors.saturating_add(1);
                        left_primed = false;
                        log_println!("[GPU] next-left frame error ({:?}) -> recovering", e);
                        gpu.invalidate_tile_history();
                        gpu.sleep();
                        display.end_streaming();
                        if gpu_consec_errors >= 3 {
                            log_println!("[GPU] disabling HW GPU after 3 consecutive errors");
                            gpu_opt = None;
                            update_hud(|s| {
                                s.gpu_hw = false;
                                s.gpu_last_us = 0;
                                s.gpu_last_pack_us = 0;
                                s.gpu_last_draws = 0;
                            });
                        }
                    }
                }
            }

            let fc = display.frame_count();
            if fc == 1 {
                orange_boot::set_boot_stage(31);
                log_println!("[DISP] first stereo frame scanned out (1080x220 Gray4)");
            } else if fc == 2 {
                orange_boot::set_boot_stage(32);
            }

            // Rolling 500 ms hardware FPS meter (exact 6 MHz CMU crystal timestamp).
            fps_win_frames = fps_win_frames.saturating_add(1);
            let now_us = orange_hal::time::now_us();
            let elapsed_us = now_us.wrapping_sub(fps_win_start_us);
            if elapsed_us >= 500_000 {
                let fps_x10 = ((fps_win_frames as u64)
                    .saturating_mul(10_000_000)
                    / elapsed_us.max(1))
                .min(9999) as u16;
                let avg_frame_us = (elapsed_us / (fps_win_frames.max(1) as u64)) as u32;
                update_hud(|s| {
                    s.fps_x10 = fps_x10;
                    s.frame_total_us = avg_frame_us;
                });
                fps_win_start_us = now_us;
                fps_win_frames = 0;
            }

            yield_now().await;
        } else {
            // CPU software fallback path
            let state = snapshot_hud();
            display.set_distance(state.distance_mode);
            orange_ui::render_hud(fb_left, fb_right, &state);
            if let Err(e) = display.present_async(&*fb_left, &*fb_right).await {
                log_println!("[DISP] present error: {:?}", e);
            } else if display.frame_count() == 1 {
                orange_boot::set_boot_stage(31);
                log_println!("[DISP] first stereo frame scanned out (1080x220 Gray4)");
            } else if display.frame_count() == 2 {
                orange_boot::set_boot_stage(32);
            }
            fps_win_frames = fps_win_frames.saturating_add(1);
            let now_us = orange_hal::time::now_us();
            let elapsed_us = now_us.wrapping_sub(fps_win_start_us);
            if elapsed_us >= 500_000 {
                let fps_x10 = ((fps_win_frames as u64)
                    .saturating_mul(10_000_000)
                    / elapsed_us.max(1))
                .min(9999) as u16;
                let avg_frame_us = (elapsed_us / (fps_win_frames.max(1) as u64)) as u32;
                update_hud(|s| {
                    s.fps_x10 = fps_x10;
                    s.frame_total_us = avg_frame_us;
                });
                fps_win_start_us = now_us;
                fps_win_frames = 0;
            }
            let _ = select(UI_DIRTY.wait(), Timer::after(Duration::from_millis(33))).await;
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
        "[SAFETY] mpu={} ({} regs) | trial={:?} | analog={} | bt_blob={}",
        orange_boot::mpu::is_enabled(),
        orange_boot::mpu::region_count(),
        orange_boot::trial_state(),
        analog.state.as_str(),
        orange_bt::has_embedded_radio_blob()
    );

    // 1. Read-only storage & safety audit (NOR, 1.0.8.13 layout, OTAV, Factory)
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
            spawner.spawn(display_ui_task(storage.nor_jedec_id).unwrap());
            spawner.spawn(imu_task().unwrap());
            spawner.spawn(sensors_task().unwrap());
        });
    }
}
