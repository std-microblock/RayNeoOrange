//! End-to-end RayNeoOrange OS integration tests covering `OrangeShell`, `OrangeAppSet`,
//! `DirtyTracker`, `SoftBackend`, live interactive HTTP simulator (`--serve`), animation
//! progression filmstrips, universal zero-redraw convergence, unconditional `ShakeSleep`,
//! off-state Toast wake, bidirectional settings sync, and Quick Panel Crown + IMU anchoring.

use std::path::PathBuf;

use heapless::{String as HString, Vec as HVec};
use orange_app_music::compute_line_sweep_progress;
use orange_app_reader::ReaderMode;
use orange_app_sdk::AppId;
use orange_app_settings::SettingRow;
use orange_protocol::AppPayload;
use orange_protocol::music::{MusicLyricLine, MusicMessage, MusicMeta};
use orange_protocol::nav::{
    BuildingFootprint, Maneuver, NavDisplayMode, NavMessage, NavSummary, NavVectorFrame,
    RoutePoint,
};
use orange_protocol::notify::{NotificationToast, NotifyAppKind, NotifyMessage};
use orange_protocol::system::{
    ClockSync, HandoffCmd, PhoneState, SettingsSync, SystemMessage, WakeMode,
};
use orange_shell::{
    HardwareSetting, LONG_PRESS_MIN_SCREEN_SCALE, OrangeShell, PowerState, QuickAction,
    QuickPanel, ShellInput, ShellOutbound,
};
use orange_ui::{RectF, RenderBackend, TextAlign, luma};

use crate::{
    CANVAS_H, CANVAS_W, FRAME_DT_S, OrangeAppSet, SoftBackend, dump_all_scenes, render_mono,
    warmup_frames,
};

fn hstr<const N: usize>(s: &str) -> HString<N> {
    let mut out = HString::new();
    for ch in s.chars() {
        if out.push(ch).is_err() {
            break;
        }
    }
    out
}

fn make_clock_seeded_os() -> (OrangeShell, OrangeAppSet) {
    let mut shell = OrangeShell::new();
    let mut apps = OrangeAppSet::new();
    shell.on_system_message(
        SystemMessage::ClockSync(ClockSync {
            year: 2026,
            month: 12,
            day: 20,
            weekday: 7,
            hour: 18,
            minute: 47,
            second: 0,
        }),
        &mut apps,
    );
    shell.on_system_message(
        SystemMessage::PhoneState(PhoneState {
            battery_pct: 78,
            charging: false,
            screen_on: false,
            rssi_dbm: -56,
        }),
        &mut apps,
    );
    (shell, apps)
}

/// Step `OrangeShell` + `OrangeAppSet` until `shell.needs_render(&apps)` converges to `false`,
/// then assert it remains `false` across 10 subsequent quiet 60 Hz frames.
fn assert_converges_to_zero_redraw(
    label: &str,
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    backend: &SoftBackend,
    max_frames: usize,
) {
    let mut converged = false;
    for _ in 0..max_frames {
        warmup_frames(shell, apps, backend, 1, FRAME_DT_S);
        if !shell.needs_render(apps) {
            converged = true;
            break;
        }
    }
    assert!(
        converged,
        "{label}: expected shell.needs_render(&apps) to converge to false within {max_frames} frames \
         (has_active_animations={}, power={:?}, active_app={:?})",
        shell.has_active_animations(),
        shell.power_state(),
        shell.active_app(),
    );

    // Must remain strictly zero-redraw across 10 consecutive quiet frames (no oscillation/jitter).
    for quiet in 0..10 {
        shell.tick(FRAME_DT_S, apps);
        assert!(
            !shell.needs_render(apps),
            "{label}: unexpected redraw wakeup on quiet frame {quiet} after convergence \
             (has_active_animations={})",
            shell.has_active_animations()
        );
    }
}

fn sample_stationary_nav_packets(mode: NavDisplayMode) -> (NavSummary, NavVectorFrame) {
    let summary = NavSummary {
        maneuver: Maneuver::TurnRight,
        dist_to_turn_m: 120,
        remaining_m: 1_850,
        remaining_min: 14,
        near_junction: false,
        mode,
        road_name: hstr("复兴中路"),
        eta_text: hstr("19:01 到达"),
    };
    let mut route = HVec::new();
    let _ = route.push(RoutePoint { x_dm: 0, z_dm: 0 });
    let _ = route.push(RoutePoint { x_dm: 0, z_dm: 220 });
    let _ = route.push(RoutePoint { x_dm: 140, z_dm: 340 });

    let mut buildings = HVec::new();
    let _ = buildings.push(BuildingFootprint {
        cx_dm: -140,
        cz_dm: 180,
        w_dm: 90,
        d_dm: 110,
        h_dm: 140,
        yaw_cdeg: 0,
    });

    let frame = NavVectorFrame {
        seq: 1,
        heading_cdeg: 0,
        speed_cms: 0, // Strictly stationary!
        route,
        buildings,
        pois: HVec::new(),
    };
    (summary, frame)
}

fn sample_toast(id: u32, ttl_ms: u16) -> NotificationToast {
    NotificationToast {
        id,
        app: NotifyAppKind::WeChat,
        ttl_ms,
        sender: hstr("微信 · 林晓"),
        preview: hstr("测试消息到达通知"),
        icon_16x16: None,
    }
}

// ============================================================================
// Core OS Integration Tests
// ============================================================================

#[test]
fn boot_off_wake_glance_idle_auto_sleep_zero_power() {
    let mut backend = SoftBackend::new();
    let mut apps = OrangeAppSet::new();
    let mut shell = OrangeShell::new();

    // 1. Boots in Off with display unpowered and zero redraws needed.
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&apps));

    // 2. WakeGesture enters Glance with split-slide entrance and draws visible pixels.
    shell.handle_input(ShellInput::WakeGesture, &mut apps);
    assert_eq!(shell.power_state(), PowerState::Glance);
    assert!(shell.should_power_display());
    assert!(shell.needs_render(&apps));

    warmup_frames(&mut shell, &mut apps, &backend, 30, FRAME_DT_S);
    render_mono(&mut shell, &mut apps, &mut backend);
    assert!(
        backend.non_zero_pixels() > 150,
        "Glance bar must render visible waveguide pixels"
    );

    // 3. Idle past 5.0 s -> auto-sleeps to Off, finishes exit slide, gates display & render OFF!
    warmup_frames(&mut shell, &mut apps, &backend, 320, FRAME_DT_S);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&apps));
}

#[test]
fn wake_hub_crown_opens_all_four_apps() {
    let mut backend = SoftBackend::new();
    let mut apps = OrangeAppSet::new();
    let mut shell = OrangeShell::new();

    // Wake -> Glance -> CrownShortPress -> Active Hub
    shell.handle_input(ShellInput::WakeGesture, &mut apps);
    shell.handle_input(ShellInput::CrownShortPress, &mut apps);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Hub);
    warmup_frames(&mut shell, &mut apps, &backend, 25, FRAME_DT_S);

    // Hub spatial constellation order: 0=Clock, 1=Nav, 2=Music, 3=Reader, 4=Settings
    let targets = [
        (1i16, AppId::Nav),
        (2i16, AppId::Music),
        (3i16, AppId::Reader),
        (4i16, AppId::Settings),
    ];

    for (steps, expected_app) in targets {
        apps.hub.recenter_to_clock();
        shell.handle_input(ShellInput::CrownRotate(steps), &mut apps);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(
            shell.active_app(),
            expected_app,
            "CrownRotate({steps}) + CrownShortPress should open {expected_app:?}"
        );

        warmup_frames(&mut shell, &mut apps, &backend, 30, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, &mut backend);
        assert!(
            backend.non_zero_pixels() > 300,
            "{expected_app:?} must render rich non-empty pixels"
        );

        // Long-press >0.85s cleanly exits back to Hub
        shell.handle_input(ShellInput::CrownLongPressStart, &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 60, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownLongPressEnd, &mut apps);
        assert_eq!(shell.active_app(), AppId::Hub);
        warmup_frames(&mut shell, &mut apps, &backend, 25, FRAME_DT_S);
    }
}

#[test]
fn quick_panel_pointer_hover_and_temple_tap_mutates_settings() {
    let mut backend = SoftBackend::new();
    let mut apps = OrangeAppSet::new();
    let mut shell = OrangeShell::new_active(&mut apps);
    warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);

    let initial_brightness = shell.system().brightness;
    let initial_distance = shell.system().distance_preset;

    // Double-click opens Quick Control Panel & enables IMU radial pointer.
    shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
    assert!(shell.quick_panel().is_open());
    assert!(shell.pointer().enabled);

    // Hover over Brightness tile and tap temple -> mutates brightness!
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    for _ in 0..20 {
        shell.set_pointer_screen_pos(bx, by, FRAME_DT_S);
        warmup_frames(&mut shell, &mut apps, &backend, 1, FRAME_DT_S);
    }
    assert_eq!(shell.pointer().hovered(), Some(QuickAction::Brightness.widget_id()));
    shell.handle_input(ShellInput::TempleTap, &mut apps);
    assert_ne!(
        shell.system().brightness,
        initial_brightness,
        "TempleTap on Brightness tile must mutate brightness"
    );

    // Hover over FocusDepth tile and tap temple -> cycles distance preset!
    let (fx, fy) = QuickPanel::cell_center(QuickAction::FocusDepth);
    for _ in 0..20 {
        shell.set_pointer_screen_pos(fx, fy, FRAME_DT_S);
        warmup_frames(&mut shell, &mut apps, &backend, 1, FRAME_DT_S);
    }
    assert_eq!(shell.pointer().hovered(), Some(QuickAction::FocusDepth.widget_id()));
    shell.handle_input(ShellInput::TempleTap, &mut apps);
    assert_eq!(
        shell.system().distance_preset,
        (initial_distance + 1) % 3,
        "TempleTap on FocusDepth tile must cycle distance preset"
    );

    render_mono(&mut shell, &mut apps, &mut backend);
    assert!(backend.non_zero_pixels() > 500);
}

#[test]
fn handoff_start_nav_pause_by_phone_wake_and_stop_projection() {
    let mut backend = SoftBackend::new();
    let mut apps = OrangeAppSet::new();
    let mut shell = OrangeShell::new();

    // StartNav wakes glasses directly into NavApp with handoff_active = true.
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut apps);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Nav);
    assert!(shell.system().handoff_active);
    warmup_frames(&mut shell, &mut apps, &backend, 30, FRAME_DT_S);
    render_mono(&mut shell, &mut apps, &mut backend);
    assert!(backend.non_zero_pixels() > 500);

    // Phone screen wakes up -> PauseByPhoneWake sleeps glasses display cleanly!
    shell.on_system_message(
        SystemMessage::HandoffCmd(HandoffCmd::PauseByPhoneWake),
        &mut apps,
    );
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(shell.is_handoff_paused());
    warmup_frames(&mut shell, &mut apps, &backend, 30, FRAME_DT_S);
    assert!(!shell.should_power_display());

    // StopProjection clears handoff and resets foreground app back to Hub while staying asleep.
    shell.on_system_message(
        SystemMessage::HandoffCmd(HandoffCmd::StopProjection),
        &mut apps,
    );
    assert!(!shell.system().handoff_active);
    assert!(!shell.is_handoff_paused());
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
}

#[test]
fn shake_sleep_unconditionally_sleeps_from_quick_panel_plus_toast() {
    let backend = SoftBackend::new();
    let mut apps = OrangeAppSet::new();
    let mut shell = OrangeShell::new_active(&mut apps);
    warmup_frames(&mut shell, &mut apps, &backend, 20, FRAME_DT_S);

    // Open Quick Panel AND pop a top Toast simultaneously.
    shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(77, 4500)));
    warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
    assert!(shell.quick_panel().is_open());
    assert!(shell.toast().is_visible());

    // ShakeSleep MUST unconditionally dismiss Quick Panel & Toast and power off display!
    shell.handle_input(ShellInput::ShakeSleep, &mut apps);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.quick_panel().is_open());
    assert!(!shell.toast().is_visible());
    assert!(!shell.pointer().enabled);

    warmup_frames(&mut shell, &mut apps, &backend, 25, FRAME_DT_S);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&apps));
}

#[test]
fn soft_backend_radial_dim_edge_fade_and_text_sweep_primitives() {
    let mut backend = SoftBackend::new();

    // 1. Radial dimming: center 0.20x, outside outer_r unchanged 1.00x
    backend.clear(200);
    backend.apply_radial_dim(270.0, 110.0, 25.0, 0.20, 255);
    let center_px = backend.pixels()[110 * CANVAS_W + 270];
    let outer_px = backend.pixels()[110 * CANVAS_W + 310];
    assert!(
        (35..=45).contains(&center_px),
        "expected ~40 at radial center, got {center_px}"
    );
    assert_eq!(outer_px, 200, "pixels outside outer_r must remain unchanged");

    // 2. Edge fade: border goes near 0, center stays 200
    backend.clear(200);
    backend.apply_edge_fade(40.0, 40.0, 20.0, 20.0);
    assert!(backend.pixels()[110 * CANVAS_W] < 10);
    assert!(backend.pixels()[110 * CANVAS_W + (CANVAS_W - 1)] < 10);
    assert!(backend.pixels()[270] < 10);
    assert!(backend.pixels()[(CANVAS_H - 1) * CANVAS_W + 270] < 10);
    assert_eq!(backend.pixels()[110 * CANVAS_W + 270], 200);

    // 3. Per-pixel text sweep: left half brighter than right half
    backend.clear(0);
    backend.draw_text_sweep(
        "随记忆一直晃到现在",
        270.0,
        110.0,
        18,
        0.50,
        24.0,
        luma::BRIGHT,
        luma::DIM,
        255,
        TextAlign::Center,
    );
    let mut left_max = 0u8;
    let mut right_max = 0u8;
    for y in 95..125 {
        for x in 180..255 {
            left_max = left_max.max(backend.pixels()[y * CANVAS_W + x]);
        }
        for x in 285..360 {
            right_max = right_max.max(backend.pixels()[y * CANVAS_W + x]);
        }
    }
    assert!(
        left_max >= 200 && right_max > 50 && left_max > right_max + 60,
        "expected bright left ({left_max}) > dim right ({right_max})"
    );

    // 4. Scissor clip prevents drawing outside clip rect
    backend.clear(0);
    backend.set_clip(Some(RectF::new(100.0, 50.0, 40.0, 40.0)));
    backend.fill_rect(RectF::new(0.0, 0.0, 540.0, 220.0), 0.0, 255, 255);
    backend.set_clip(None);
    assert_eq!(backend.pixels()[10 * CANVAS_W + 10], 0);
    assert_eq!(backend.pixels()[70 * CANVAS_W + 120], 255);
}

#[test]
fn all_fifteen_dumped_screens_and_filmstrips_are_valid_non_empty_pngs() {
    let mut backend = SoftBackend::new();
    let out_dir: PathBuf = std::env::temp_dir().join("rayneo_orange_desktop_sim_test_frames");
    let _ = std::fs::remove_dir_all(&out_dir);

    let reports = dump_all_scenes(&mut backend, &out_dir, 1).expect("dump_all_scenes failed");
    assert_eq!(reports.len(), 15, "expected 12 screens + 3 animation filmstrips");

    for rep in &reports {
        assert!(
            rep.non_zero_pixels > 150,
            "{} must produce visible green pixels (got {})",
            rep.name,
            rep.non_zero_pixels
        );
        assert!(
            rep.max_luma >= 150,
            "{} must have crisp luminous highlights (max_luma={})",
            rep.name,
            rep.max_luma
        );
        let bytes = std::fs::read(&rep.path).expect("PNG file must exist");
        assert_eq!(
            &bytes[..8],
            &[137, 80, 78, 71, 13, 10, 26, 10],
            "{} must start with valid PNG signature",
            rep.name
        );
        let w = u32::from_be_bytes(bytes[16..20].try_into().unwrap());
        let h = u32::from_be_bytes(bytes[20..24].try_into().unwrap());
        assert_eq!((w, h), (rep.width, rep.height));
    }

    // Verify 12_nav_3d_stereo_lr.png exact binocular stereo dimensions & disparity
    let stereo = &reports[11];
    assert_eq!(stereo.name, "12_nav_3d_stereo_lr.png");
    assert_eq!((stereo.width, stereo.height), (1080, 220));
    let diff = stereo.stereo_diff_pixels.expect("stereo diff must be measured");
    assert!(
        diff > 1000,
        "Left and Right eyes must exhibit true binocular stereo disparity (diff={diff})"
    );

    // Verify all 3 vertical 4-panel animation filmstrips (540×880)
    let expected_filmstrips = [
        "13_anim_glance_split.png",
        "14_anim_music_sweep.png",
        "15_anim_charge_ring.png",
    ];
    for (rep, expected_name) in reports[12..15].iter().zip(expected_filmstrips.iter()) {
        assert_eq!(rep.name, *expected_name);
        assert_eq!(
            (rep.width, rep.height),
            (540, 880),
            "{expected_name} must be a 540x880 vertical 4-panel contact strip"
        );
        assert!(
            rep.non_zero_pixels > 600,
            "{expected_name} must render visible pixels across all 4 frames"
        );
    }

    let _ = std::fs::remove_dir_all(&out_dir);
}

// ============================================================================
// Exhaustive End-to-End Power & UX Regression Suite
// ============================================================================

#[test]
fn universal_zero_redraw_convergence_across_all_eleven_static_screens() {
    let backend = SoftBackend::new();

    // 1. Hub center (clock centered)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        assert_eq!(shell.active_app(), AppId::Hub);
        assert_converges_to_zero_redraw("Hub center", &mut shell, &mut apps, &backend, 90);
        assert!(shell.should_power_display());
    }

    // 2. Hub focused (Nav icon magnetically focused via crown)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 30, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
        assert_eq!(apps.hub.focused_app(), Some(AppId::Nav));
        assert_converges_to_zero_redraw("Hub focused", &mut shell, &mut apps, &backend, 120);
        assert!(shell.should_power_display());
    }

    // 3. Glance (settled after 0.34 s split-slide entrance, before 4.5 s timeout)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.handle_input(ShellInput::WakeGesture, &mut apps);
        assert_eq!(shell.power_state(), PowerState::Glance);
        assert_converges_to_zero_redraw("Glance", &mut shell, &mut apps, &backend, 60);
        assert_eq!(shell.power_state(), PowerState::Glance);
        assert!(shell.should_power_display());
    }

    // 4. Settings (scrolled onto Brightness row)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(4), &mut apps);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(shell.active_app(), AppId::Settings);
        shell.handle_input(ShellInput::CrownRotate(2), &mut apps);
        assert_eq!(apps.settings.selected_row(), SettingRow::Brightness);
        assert_converges_to_zero_redraw("Settings", &mut shell, &mut apps, &backend, 120);
        assert!(shell.should_power_display());
    }

    // 5. Paused Music (paused via CrownShortPress, pause pulse settled)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartMusic), &mut apps);
        assert_eq!(shell.active_app(), AppId::Music);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert!(apps.music.playing());
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert!(!apps.music.playing());
        assert_converges_to_zero_redraw("Paused Music", &mut shell, &mut apps, &backend, 160);
        assert!(shell.should_power_display());
    }

    // 6. Live End-of-Track Music (playing == true in live mode, reaches duration_ms & clamps)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartMusic), &mut apps);
        shell.on_app_payload(
            &AppPayload::Music(MusicMessage::Meta(MusicMeta {
                playing: true,
                volume_pct: 70,
                duration_ms: 180_000,
                position_ms: 179_850,
                title: hstr("晴天"),
                artist: hstr("周杰伦"),
            })),
            &mut apps,
        );
        shell.on_app_payload(
            &AppPayload::Music(MusicMessage::LyricLine(MusicLyricLine {
                line_index: 0,
                start_ms: 175_000,
                dur_ms: 4_500,
                text: hstr("刮风这天我试过握着你手"),
                syllables: HVec::new(),
            })),
            &mut apps,
        );
        // Step past 180_000 ms so playback clamps at EOF while playing remains true!
        assert_converges_to_zero_redraw(
            "Live End-of-Track Music",
            &mut shell,
            &mut apps,
            &backend,
            150,
        );
        assert!(apps.music.live_mode());
        assert!(apps.music.playing());
        assert_eq!(apps.music.position_ms(), 180_000);
    }

    // 7. Stationary Nav 3D (speed_cms == 0 in live mode + immune to tiny IMU jitter)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut apps);
        let (summary, frame) = sample_stationary_nav_packets(NavDisplayMode::Immersive3D);
        shell.on_app_payload(&AppPayload::Nav(NavMessage::Summary(summary)), &mut apps);
        shell.on_app_payload(&AppPayload::Nav(NavMessage::VectorFrame(frame)), &mut apps);
        assert_converges_to_zero_redraw(
            "Stationary Nav 3D",
            &mut shell,
            &mut apps,
            &backend,
            120,
        );

        // Stationary MEMS yaw jitter below deadzone (±0.08 deg < 0.25 deg) must not wake GPU!
        shell.handle_input(
            ShellInput::ImuMotion {
                yaw_deg: 0.0,
                pitch_deg: 0.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: FRAME_DT_S,
            },
            &mut apps,
        );
        for i in 0..8 {
            let jitter = if i % 2 == 0 { 0.08 } else { -0.08 };
            shell.handle_input(
                ShellInput::ImuMotion {
                    yaw_deg: jitter,
                    pitch_deg: 0.02,
                    roll_deg: 0.0,
                    yaw_rate_dps: 0.1,
                    pitch_rate_dps: 0.0,
                    dt_s: FRAME_DT_S,
                },
                &mut apps,
            );
            shell.tick(FRAME_DT_S, &mut apps);
            assert!(
                !shell.needs_render(&apps),
                "Stationary Nav 3D woke GPU on sub-deadzone IMU yaw jitter ({jitter} deg)"
            );
        }
    }

    // 8. Stationary Nav Lite (NavDisplayMode::Lite + speed_cms == 0)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut apps);
        let (summary, frame) = sample_stationary_nav_packets(NavDisplayMode::Lite);
        shell.on_app_payload(&AppPayload::Nav(NavMessage::Summary(summary)), &mut apps);
        shell.on_app_payload(&AppPayload::Nav(NavMessage::VectorFrame(frame)), &mut apps);
        assert_eq!(apps.nav.mode(), NavDisplayMode::Lite);
        assert_converges_to_zero_redraw(
            "Stationary Nav Lite",
            &mut shell,
            &mut apps,
            &backend,
            120,
        );
    }

    // 9. Paused Reader (AutoRollSpeed toggled paused + PitchFollow inside deadzone)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartReader), &mut apps);
        assert_eq!(shell.active_app(), AppId::Reader);
        // PitchFollow inside comfortable deadzone converges cleanly.
        assert_converges_to_zero_redraw(
            "Reader PitchFollow idle",
            &mut shell,
            &mut apps,
            &backend,
            90,
        );

        // Switch to AutoRollSpeed (`CrownShortPress`) and pause (`TempleTap`).
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(apps.reader.mode(), ReaderMode::AutoRollSpeed);
        shell.handle_input(ShellInput::TempleTap, &mut apps);
        assert!(apps.reader.is_paused());
        assert_converges_to_zero_redraw(
            "Paused Reader",
            &mut shell,
            &mut apps,
            &backend,
            300,
        );
    }

    // 10. EOF Reader (AutoRollSpeed UNPAUSED clamped cleanly at bottom of passage!)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartReader), &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        // Switch to unpaused AutoRollSpeed and scroll straight to EOF via crown detents.
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(apps.reader.mode(), ReaderMode::AutoRollSpeed);
        assert!(!apps.reader.is_paused());
        shell.handle_input(ShellInput::CrownRotate(200), &mut apps);
        assert_converges_to_zero_redraw(
            "EOF Reader",
            &mut shell,
            &mut apps,
            &backend,
            320,
        );
        assert!(
            (apps.reader.scroll_y() - apps.reader.max_scroll_y()).abs() < 0.25,
            "EOF Reader must be clamped at max_scroll_y ({} vs {})",
            apps.reader.scroll_y(),
            apps.reader.max_scroll_y()
        );
        assert!(!apps.reader.is_paused());
    }

    // 11. Quick Panel idle (open, pointer settled)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
        assert!(shell.quick_panel().is_open());
        assert_converges_to_zero_redraw(
            "Quick Panel idle",
            &mut shell,
            &mut apps,
            &backend,
            120,
        );
        assert!(shell.quick_panel().is_open());
    }
}

#[test]
fn unconditional_shake_sleep_from_every_os_state_clears_handoff_and_powers_off() {
    let backend = SoftBackend::new();

    let verify_shake_sleeps = |state_name: &str,
                               shell: &mut OrangeShell,
                               apps: &mut OrangeAppSet,
                               expect_handoff_ended: bool| {
        let _ = shell.drain_outbound();
        shell.handle_input(ShellInput::ShakeSleep, apps);

        assert_eq!(
            shell.power_state(),
            PowerState::Off,
            "ShakeSleep from {state_name} must enter PowerState::Off immediately"
        );
        assert!(
            !shell.system().handoff_active,
            "ShakeSleep from {state_name} must clear handoff_active"
        );
        assert_eq!(
            shell.handoff_app(),
            None,
            "ShakeSleep from {state_name} must clear handoff_app"
        );
        assert!(
            !shell.quick_panel().is_open(),
            "ShakeSleep from {state_name} must close Quick Panel"
        );
        assert!(
            !shell.toast().is_visible(),
            "ShakeSleep from {state_name} must clear Toast"
        );
        assert!(
            !shell.pointer().enabled,
            "ShakeSleep from {state_name} must disable IMU pointer"
        );

        let outbound = shell.drain_outbound();
        if expect_handoff_ended {
            assert!(
                outbound.contains(&ShellOutbound::HandoffEndedByGlasses),
                "ShakeSleep from {state_name} with active handoff must emit HandoffEndedByGlasses"
            );
        }

        // Brisk shake-damped exit settles cleanly to display off & zero redraws.
        warmup_frames(shell, apps, &backend, 35, FRAME_DT_S);
        assert!(
            !shell.should_power_display(),
            "ShakeSleep from {state_name} must power display completely off after exit settles"
        );
        assert!(
            !shell.needs_render(apps),
            "ShakeSleep from {state_name} must reach zero redraws after exit settles"
        );
    };

    // 1. Hub
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.active_app(), AppId::Hub);
        verify_shake_sleeps("Hub", &mut shell, &mut apps, false);
    }

    // 2. Nav (with handoff_active = true)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.active_app(), AppId::Nav);
        assert!(shell.system().handoff_active);
        verify_shake_sleeps("Nav", &mut shell, &mut apps, true);
    }

    // 3. Music (with handoff_active = true)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartMusic), &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.active_app(), AppId::Music);
        assert!(shell.system().handoff_active);
        verify_shake_sleeps("Music", &mut shell, &mut apps, true);
    }

    // 4. Reader (with handoff_active = true & active AutoRollSpeed)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartReader), &mut apps);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.active_app(), AppId::Reader);
        assert!(shell.system().handoff_active);
        verify_shake_sleeps("Reader", &mut shell, &mut apps, true);
    }

    // 5. Settings
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(4), &mut apps);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.active_app(), AppId::Settings);
        verify_shake_sleeps("Settings", &mut shell, &mut apps, false);
    }

    // 6. Quick Panel (open over active handoff Nav app)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut apps);
        shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert!(shell.quick_panel().is_open());
        assert!(shell.system().handoff_active);
        verify_shake_sleeps("Quick Panel", &mut shell, &mut apps, true);
    }

    // 7. Glance (including while a handoff was paused by phone wake)
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut apps);
        shell.on_system_message(
            SystemMessage::HandoffCmd(HandoffCmd::PauseByPhoneWake),
            &mut apps,
        );
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::WakeGesture, &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.power_state(), PowerState::Glance);
        assert!(shell.system().handoff_active);
        verify_shake_sleeps("Glance", &mut shell, &mut apps, true);
    }

    // 8a. Toast over Active screen
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        shell.on_notify_message(NotifyMessage::Toast(sample_toast(801, 4500)));
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert!(shell.toast().is_visible());
        verify_shake_sleeps("Active Toast", &mut shell, &mut apps, false);
    }

    // 8b. Toast waking from PowerState::Off
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_notify_message(NotifyMessage::Toast(sample_toast(802, 4500)));
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(shell.power_state(), PowerState::Off);
        assert!(shell.toast().is_visible());
        assert!(shell.should_power_display());
        verify_shake_sleeps("Off-State Toast", &mut shell, &mut apps, false);
    }
}

#[test]
fn off_state_inbound_toast_wakes_display_even_after_10us_tick() {
    let mut backend = SoftBackend::new();
    let (mut shell, mut apps) = make_clock_seeded_os();

    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&apps));

    // Inbound BLE Notification Toast arrives while display is Off.
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(901, 1500)));
    // Simulate firmware waking from WFI / OS_EVENT_CH with a tiny 10 µs first tick!
    shell.tick(10e-6, &mut apps);

    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(
        shell.toast().is_visible(),
        "Toast must report visible immediately after a 10 µs tick"
    );
    assert!(
        shell.should_power_display(),
        "Off-state inbound Toast MUST wake waveguide display after a 10 µs tick"
    );
    assert!(
        shell.needs_render(&apps),
        "Off-state inbound Toast MUST schedule rendering immediately"
    );

    // Step forward so Toast slides visibly into view and renders crisp waveguide pixels.
    warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
    render_mono(&mut shell, &mut apps, &mut backend);
    assert!(
        backend.non_zero_pixels() > 150,
        "Woken Off-state Toast must render visible pixels"
    );

    // After 1.5 s TTL + slide-out spring completes, display powers back off cleanly!
    warmup_frames(&mut shell, &mut apps, &backend, 140, FRAME_DT_S);
    assert!(!shell.toast().is_visible());
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&apps));
}

#[test]
fn bidirectional_local_settings_sync_emits_without_echo_loop() {
    let backend = SoftBackend::new();
    let (mut shell, mut apps) = make_clock_seeded_os();

    // Open real SettingsApp from Hub (`CrownRotate(4)` + `CrownShortPress`).
    shell.wake_to_active(&mut apps);
    warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
    shell.handle_input(ShellInput::CrownRotate(4), &mut apps);
    shell.handle_input(ShellInput::CrownShortPress, &mut apps);
    assert_eq!(shell.active_app(), AppId::Settings);
    warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
    let _ = shell.drain_outbound();

    // Hover SettingRow::LightHome inside the QuickPanel-style SettingsApp grid and toggle it!
    let (lx, ly) = orange_app_settings::SettingsApp::cell_center(SettingRow::LightHome);
    shell.set_pointer_screen_pos(lx, ly, FRAME_DT_S);
    warmup_frames(&mut shell, &mut apps, &backend, 4, FRAME_DT_S);
    assert_eq!(apps.settings.hovered_row(), Some(SettingRow::LightHome));
    assert_eq!(apps.settings.selected_row(), SettingRow::LightHome);
    assert!(!shell.system().light_home);

    shell.handle_input(ShellInput::CrownShortPress, &mut apps);
    assert!(shell.system().light_home);
    let expected_local_sync = shell.settings_sync();

    let out_local = shell.drain_outbound();
    assert!(
        out_local.contains(&ShellOutbound::ApplyHardwareSetting(
            HardwareSetting::LightHome(true)
        )),
        "SettingsApp toggle must emit ApplyHardwareSetting::LightHome(true)"
    );
    assert!(
        out_local.contains(&ShellOutbound::SyncSettings(expected_local_sync)),
        "SettingsApp local toggle MUST emit ShellOutbound::SyncSettings back to companion phone"
    );

    // Inbound SystemMessage::SettingsSync from companion phone applies cleanly WITHOUT echoing SyncSettings!
    let remote_sync = SettingsSync {
        wake_mode: WakeMode::HeadDown,
        distance_preset: 2,
        brightness: 145,
        parallax_pct: 120,
        light_home: false,
        tap_sensitivity: 2,
        wake_angle_deg: 24,
        debug_hud: false,
    };
    shell.on_system_message(SystemMessage::SettingsSync(remote_sync), &mut apps);
    assert_eq!(shell.settings_sync(), remote_sync);

    let out_remote = shell.drain_outbound();
    assert!(
        out_remote.contains(&ShellOutbound::ApplyHardwareSetting(HardwareSetting::All(
            remote_sync
        ))),
        "Inbound SettingsSync must apply hardware settings"
    );
    assert!(
        !out_remote
            .iter()
            .any(|ev| matches!(ev, ShellOutbound::SyncSettings(_))),
        "Inbound SettingsSync MUST NOT echo ShellOutbound::SyncSettings (would cause BLE loop!)"
    );

    // SettingsApp renders updated remote values and converges cleanly to zero redraws.
    assert_converges_to_zero_redraw(
        "Settings after remote sync",
        &mut shell,
        &mut apps,
        &backend,
        120,
    );
}

#[test]
fn quick_panel_crown_rotate_reanchors_imu_against_stationary_jitter() {
    let backend = SoftBackend::new();
    let (mut shell, mut apps) = make_clock_seeded_os();
    shell.wake_to_active(&mut apps);
    warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);

    // Establish realistic non-zero head pose before opening Quick Panel.
    let base_yaw = 14.0f32;
    let base_pitch = -4.5f32;
    shell.handle_input(
        ShellInput::ImuMotion {
            yaw_deg: base_yaw,
            pitch_deg: base_pitch,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: FRAME_DT_S,
        },
        &mut apps,
    );

    // Open Quick Panel and settle (`ImuPointer` starts centered on `FocusDepth`).
    shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
    warmup_frames(&mut shell, &mut apps, &backend, 36, FRAME_DT_S);
    assert!(shell.quick_panel().is_open());

    // Move pointer off-center to Brightness and rotate crown to adjust brightness directly
    // while keeping hover anchored against stationary MEMS IMU jitter.
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    shell.set_pointer_screen_pos(bx, by, FRAME_DT_S);
    shell.handle_input(
        ShellInput::ImuMotion {
            yaw_deg: base_yaw,
            pitch_deg: base_pitch,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: FRAME_DT_S,
        },
        &mut apps,
    );
    let initial_b = shell.system().brightness;
    shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
    assert!(shell.system().brightness > initial_b);
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::Brightness.widget_id())
    );
    // Re-anchor pointer on LightHome using the same flow and verify stationary jitter holds it.
    let (lx, ly) = QuickPanel::cell_center(QuickAction::LightHome);
    shell.set_pointer_screen_pos(lx, ly, FRAME_DT_S);
    shell.handle_input(
        ShellInput::ImuMotion {
            yaw_deg: base_yaw,
            pitch_deg: base_pitch,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: FRAME_DT_S,
        },
        &mut apps,
    );
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::LightHome.widget_id())
    );

    // Pump 30 frames of stationary MEMS IMU jitter around (base_yaw, base_pitch):
    // pointer MUST remain anchored on LightHome and NEVER snap back to viewport center!
    for i in 0..30 {
        let sign = if i % 2 == 0 { 1.0 } else { -1.0 };
        shell.handle_input(
            ShellInput::ImuMotion {
                yaw_deg: base_yaw + sign * 0.08,
                pitch_deg: base_pitch - sign * 0.05,
                roll_deg: 0.0,
                yaw_rate_dps: sign * 0.25,
                pitch_rate_dps: -sign * 0.15,
                dt_s: FRAME_DT_S,
            },
            &mut apps,
        );
        warmup_frames(&mut shell, &mut apps, &backend, 1, FRAME_DT_S);
        assert_eq!(
            shell.pointer().hovered(),
            Some(QuickAction::LightHome.widget_id()),
            "Stationary IMU jitter on frame {i} must not pull CrownRotate focus off LightHome"
        );
    }

    // Verify a deliberate large head turn rightward STILL moves pointer naturally onto another tile.
    for _ in 0..24 {
        shell.handle_input(
            ShellInput::ImuMotion {
                yaw_deg: base_yaw + 10.0,
                pitch_deg: base_pitch,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: FRAME_DT_S,
            },
            &mut apps,
        );
        warmup_frames(&mut shell, &mut apps, &backend, 1, FRAME_DT_S);
    }
    assert_ne!(
        shell.pointer().hovered(),
        Some(QuickAction::LightHome.widget_id()),
        "Deliberate head yaw turn should still move pointer away from Crown-anchored tile"
    );
}

#[test]
fn animation_filmstrip_trajectories_match_glance_music_and_charge_ring_physics() {
    let mut backend = SoftBackend::new();

    // 1. Glance split-slide nonlinear EaseOutExpo progression at t=0.05, 0.14, 0.26, 0.42s
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.handle_input(ShellInput::WakeGesture, &mut apps);
        let mut prev_right = f32::INFINITY;
        let mut prev_op = -1.0f32;
        let mut elapsed = 0.0f32;
        for &target in &[0.05f32, 0.14, 0.26, 0.42] {
            let dt = target - elapsed;
            shell.tick(dt, &mut apps);
            elapsed = target;
            let lx = shell.glance().left_offset_x();
            let rx = shell.glance().right_offset_x();
            let op = shell.glance().opacity();
            assert!((lx + rx).abs() < 1e-4, "left/right split-slide must stay symmetric");
            assert!(rx <= prev_right + 1e-4, "right slide offset must decrease monotonically");
            assert!(op >= prev_op - 1e-4, "opacity must increase monotonically");
            prev_right = rx;
            prev_op = op;
        }
        assert!(shell.glance().right_offset_x().abs() < 1e-3);
        assert!((shell.glance().opacity() - 1.0).abs() < 1e-3);
    }

    // 2. Music vertical spring glide + horizontal sweep progression across Line 3 -> Line 4
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartMusic), &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        apps.music.set_position_ms(41_500);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        assert_eq!(apps.music.active_line_index(), Some(3));

        // Cross Line 4 start (42_100 ms) into mid-glide (42_220 ms)
        warmup_frames(&mut shell, &mut apps, &backend, 19, FRAME_DT_S);
        assert_eq!(apps.music.active_line_index(), Some(4));
        assert!(
            shell.anim_bank().has_active(),
            "lyric column springs must be actively gliding right after line transition"
        );
        let sweep_early = compute_line_sweep_progress(
            apps.music.active_line().unwrap(),
            apps.music.position_ms(),
        );

        // Advance to mid-line sweep (~43_200 ms) and late-line sweep (~44_550 ms)
        warmup_frames(&mut shell, &mut apps, &backend, 59, FRAME_DT_S);
        let sweep_mid = compute_line_sweep_progress(
            apps.music.active_line().unwrap(),
            apps.music.position_ms(),
        );
        render_mono(&mut shell, &mut apps, &mut backend);
        assert!(backend.non_zero_pixels() > 300);

        warmup_frames(&mut shell, &mut apps, &backend, 81, FRAME_DT_S);
        let sweep_late = compute_line_sweep_progress(
            apps.music.active_line().unwrap(),
            apps.music.position_ms(),
        );
        assert!(
            sweep_early < 0.15 && (0.30..0.55).contains(&sweep_mid) && sweep_late > 0.75,
            "expected smooth monotonic sweep across Line 4 (early={sweep_early}, mid={sweep_mid}, late={sweep_late})"
        );
    }

    // 3. Charge Ring EaseOutCubic progression over Quick Panel at t=0.15, 0.40, 0.65, 0.84s
    {
        let (mut shell, mut apps) = make_clock_seeded_os();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
        warmup_frames(&mut shell, &mut apps, &backend, 36, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownLongPressStart, &mut apps);

        let mut prev_prog = 0.0f32;
        let mut prev_scale = 1.0f32;
        let mut elapsed = 0.0f32;
        for &target in &[0.15f32, 0.40, 0.65, 0.84] {
            let dt = target - elapsed;
            shell.tick(dt, &mut apps);
            elapsed = target;
            let prog = shell.charge_ring().display_progress();
            let scale = shell.charge_ring().screen_scale();
            assert!(prog > prev_prog, "EaseOutCubic charge must grow strictly at t={target}");
            assert!(scale < prev_scale, "viewport scale-down must shrink strictly at t={target}");
            assert_eq!(
                shell.power_state(),
                PowerState::Active,
                "must stay Active before 0.85 s completion (at t={target})"
            );
            prev_prog = prog;
            prev_scale = scale;
        }
        assert!(prev_prog > 0.99);
        assert!((prev_scale - LONG_PRESS_MIN_SCREEN_SCALE).abs() < 0.005);
    }
}

// ============================================================================
// Live Interactive 60 fps HTTP Simulator (`--serve`) Tests
// ============================================================================

#[test]
fn live_server_serves_embedded_html_viewer_and_rejects_bad_routes() {
    let mut sim = crate::LiveSimulator::new(SoftBackend::new());

    let idx = sim.handle_http_request("GET", "/");
    assert_eq!(idx.status_code, 200);
    assert_eq!(idx.content_type, Some("text/html; charset=utf-8"));
    let html = std::str::from_utf8(&idx.body).expect("index must be valid UTF-8");
    assert!(html.contains("<canvas id=\"waveguide\""));
    assert!(html.contains("/api/frame"));
    assert!(html.contains("/api/input"));
    assert!(html.contains("CLOCK-GATED / ZERO REDRAW"));
    assert!(html.contains("3D 导航"));
    assert!(html.contains("QQ 音乐"));

    let not_found = sim.handle_http_request("GET", "/does-not-exist");
    assert_eq!(not_found.status_code, 404);

    let wrong_method = sim.handle_http_request("POST", "/api/frame");
    assert_eq!(wrong_method.status_code, 405);

    let bad_input = sim.handle_http_request("POST", "/api/input?kind=invalid_xyz");
    assert_eq!(bad_input.status_code, 400);
}

#[test]
fn live_server_clock_gating_converges_to_zero_redraw_and_wakes_on_crown_rotate() {
    let mut sim = crate::LiveSimulator::new(SoftBackend::new());

    // Initial wake-to-active transition renders crisp non-empty 540×220 L8 bytes.
    let first = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
    assert_eq!(first.status_code, 200);
    assert_eq!(first.content_type, Some("application/octet-stream"));
    assert_eq!(first.body.len(), CANVAS_W * CANVAS_H);
    assert_eq!(first.header("X-Rendered"), Some("1"));
    assert_eq!(first.header("X-Power"), Some("Active"));
    assert_eq!(first.header("X-App"), Some("Hub"));
    assert_eq!(first.header("X-Display-On"), Some("1"));
    assert!(
        first.body.iter().any(|&v| v > 0),
        "first live Hub frame must contain visible waveguide pixels"
    );

    // Step 60 Hz frames until DirtyTracker settles and triggers real clock-gating (X-Rendered: 0).
    let mut saw_clock_gated = false;
    for _ in 0..90 {
        let resp = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
        if resp.header("X-Rendered") == Some("0") {
            assert_eq!(resp.status_code, 204);
            assert!(resp.body.is_empty());
            assert_eq!(resp.header("X-Display-On"), Some("1"));
            assert_eq!(resp.header("X-Power"), Some("Active"));
            assert_eq!(resp.header("X-App"), Some("Hub"));
            saw_clock_gated = true;
            break;
        }
    }
    assert!(
        saw_clock_gated,
        "LiveSimulator must converge to X-Rendered: 0 clock-gating on static Hub"
    );

    // 10 more idle ticks must all stay strictly zero-redraw and raise X-Skipped-Pct.
    let mut last_skip_pct = 0.0f64;
    for _ in 0..10 {
        let resp = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
        assert_eq!(resp.status_code, 204);
        assert_eq!(resp.header("X-Rendered"), Some("0"));
        last_skip_pct = resp
            .header("X-Skipped-Pct")
            .unwrap()
            .parse::<f64>()
            .unwrap();
        let atlas_hit = resp
            .header("X-Atlas-HitPct")
            .unwrap()
            .parse::<f64>()
            .unwrap();
        assert!(atlas_hit > 0.0, "GlyphAtlas must report positive hit rate");
    }
    assert!(last_skip_pct > 5.0);

    // Inject crown_rotate(+1): immediately wakes rendering (X-Rendered: 1) and focuses Nav!
    let inp = sim.handle_http_request("POST", "/api/input?kind=crown_rotate&v1=1");
    assert_eq!(inp.status_code, 200);
    assert_eq!(sim.apps().hub.focused_app(), Some(AppId::Nav));

    let wake_frame = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
    assert_eq!(wake_frame.status_code, 200);
    assert_eq!(wake_frame.header("X-Rendered"), Some("1"));
    assert_eq!(wake_frame.body.len(), CANVAS_W * CANVAS_H);

    // Must reconverge cleanly back to zero-redraw once focus spring settles.
    let mut reconverged = false;
    for _ in 0..120 {
        let resp = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
        if resp.header("X-Rendered") == Some("0") {
            reconverged = true;
            break;
        }
    }
    assert!(reconverged, "Hub must reconverge to X-Rendered: 0 after crown rotate settles");
}

#[test]
fn live_server_shake_sleep_wake_toast_handoff_music_nav_stereo_reader_settings() {
    let mut sim = crate::LiveSimulator::new(SoftBackend::new());

    // 1. ShakeSleep -> Off -> exit settles -> Display-On: 0 & zero-redraw.
    let r = sim.handle_http_request("POST", "/api/input?kind=shake_sleep");
    assert_eq!(r.status_code, 200);
    assert_eq!(r.header("X-Power"), Some("Off"));

    let mut powered_off = false;
    for _ in 0..45 {
        let f = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
        if f.header("X-Display-On") == Some("0") {
            assert_eq!(f.header("X-Rendered"), Some("0"));
            assert_eq!(f.header("X-Power"), Some("Off"));
            // Blanking transition frame sends zeroed buffer so browser clears immediately.
            assert_eq!(f.status_code, 200);
            assert!(f.body.iter().all(|&v| v == 0));
            powered_off = true;
            break;
        }
    }
    assert!(powered_off, "ShakeSleep must power display off after brisk collapse");

    // Subsequent Off frame returns 204 No Content with zero redraw.
    let off_idle = sim.handle_http_request("GET", "/api/frame?dt_ms=999&stereo=0");
    assert_eq!(off_idle.status_code, 204);
    assert_eq!(off_idle.header("X-Display-On"), Some("0"));
    assert_eq!(off_idle.header("X-Rendered"), Some("0"));

    // 2. WakeGesture -> Glance -> visible pixels.
    let wake = sim.handle_http_request("POST", "/api/input?kind=wake_gesture");
    assert_eq!(wake.status_code, 200);
    assert_eq!(wake.header("X-Power"), Some("Glance"));
    let gf = sim.handle_http_request("GET", "/api/frame?dt_ms=25&stereo=0");
    assert_eq!(gf.status_code, 200);
    assert_eq!(gf.header("X-Rendered"), Some("1"));
    assert_eq!(gf.header("X-Power"), Some("Glance"));
    assert!(gf.body.iter().filter(|&&v| v > 0).count() > 80);

    // 3. Push mock WeChat Toast overlay.
    let toast = sim.handle_http_request("POST", "/api/input?kind=toast");
    assert_eq!(toast.status_code, 200);
    assert_eq!(toast.header("X-Toast-Visible"), Some("1"));
    let tf = sim.handle_http_request("GET", "/api/frame?dt_ms=20&stereo=0");
    assert_eq!(tf.status_code, 200);
    assert_eq!(tf.header("X-Rendered"), Some("1"));

    // 4. Handoff QQ Music -> Active + Music + Handoff=1 + continuous sweep rendering.
    let hm = sim.handle_http_request("POST", "/api/input?kind=handoff_music");
    assert_eq!(hm.status_code, 200);
    assert_eq!(hm.header("X-Power"), Some("Active"));
    assert_eq!(hm.header("X-App"), Some("Music"));
    assert_eq!(hm.header("X-Handoff"), Some("1"));
    let mf = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
    assert_eq!(mf.status_code, 200);
    assert_eq!(mf.header("X-App"), Some("Music"));
    assert_eq!(mf.body.len(), CANVAS_W * CANVAS_H);
    assert!(mf.body.iter().filter(|&&v| v > 0).count() > 250);

    // 5. Handoff 3D Nav + Stereo L/R (1080×220) -> real binocular disparity between L and R halves!
    let hn = sim.handle_http_request("POST", "/api/input?kind=handoff_nav");
    assert_eq!(hn.status_code, 200);
    assert_eq!(hn.header("X-App"), Some("Nav"));
    for _ in 0..25 {
        let _ = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=1");
    }
    let sf = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=1");
    assert_eq!(sf.status_code, 200);
    assert_eq!(sf.header("X-Stereo"), Some("1"));
    assert_eq!(sf.header("X-Width"), Some("1080"));
    assert_eq!(sf.body.len(), CANVAS_W * 2 * CANVAS_H);

    let mut stereo_diff = 0usize;
    for y in 0..CANVAS_H {
        let row = &sf.body[y * CANVAS_W * 2..(y + 1) * CANVAS_W * 2];
        for x in 0..CANVAS_W {
            if row[x] != row[CANVAS_W + x] {
                stereo_diff += 1;
            }
        }
    }
    assert!(
        stereo_diff > 500,
        "Stereo L/R frame must show true binocular disparity (diff={stereo_diff})"
    );

    // 6. Handoff Reader + IMU downward pitch scrolls text smoothly!
    let hr = sim.handle_http_request("POST", "/api/input?kind=handoff_reader");
    assert_eq!(hr.status_code, 200);
    assert_eq!(hr.header("X-App"), Some("Reader"));
    let _ = sim.handle_http_request("POST", "/api/input?kind=imu&v1=0&v2=0&v3=0");
    let _ = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
    let _ = sim.handle_http_request("POST", "/api/input?kind=imu&v1=0&v2=-14&v3=0");
    for _ in 0..25 {
        let _ = sim.handle_http_request("GET", "/api/frame?dt_ms=16.67&stereo=0");
    }
    assert!(
        sim.apps().reader.scroll_y() > 5.0,
        "Reader PitchFollow must scroll downward when pitched to -14 deg (scroll_y={})",
        sim.apps().reader.scroll_y()
    );

    // 7. Open Settings + Double-click Quick Panel + Hold 0.85s exit + Reset.
    let hs = sim.handle_http_request("POST", "/api/input?kind=handoff_settings");
    assert_eq!(hs.status_code, 200);
    assert_eq!(hs.header("X-App"), Some("Settings"));

    let qp = sim.handle_http_request("POST", "/api/input?kind=crown_double_click");
    assert_eq!(qp.header("X-Quick-Panel"), Some("1"));
    assert_eq!(qp.header("X-Pointer-Active"), Some("1"));

    let hold_on = sim.handle_http_request("POST", "/api/input?kind=crown_hold&v1=1");
    assert_eq!(hold_on.status_code, 200);
    for _ in 0..25 {
        let _ = sim.handle_http_request("GET", "/api/frame?dt_ms=40&stereo=0");
    }
    let _ = sim.handle_http_request("POST", "/api/input?kind=crown_hold&v1=0");
    assert_eq!(sim.shell().active_app(), AppId::Hub);

    let tog = sim.handle_http_request("POST", "/api/input?kind=toggle_stereo");
    assert_eq!(tog.header("X-Stereo"), Some("1"));

    let rst = sim.handle_http_request("POST", "/api/input?kind=reset");
    assert_eq!(rst.status_code, 200);
    assert_eq!(sim.total_frames(), 0);
    assert_eq!(sim.shell().active_app(), AppId::Hub);
}

#[test]
fn live_server_tcp_keepalive_wire_roundtrip() {
    use std::io::{BufRead, BufReader, Read, Write};
    use std::net::{TcpListener, TcpStream};
    use std::sync::{Arc, Mutex};
    use std::thread;

    let listener = TcpListener::bind(("127.0.0.1", 0)).expect("bind ephemeral loopback port");
    let addr = listener.local_addr().unwrap();
    let sim = Arc::new(Mutex::new(crate::LiveSimulator::new(SoftBackend::new())));
    let sim_srv = Arc::clone(&sim);

    let srv = thread::spawn(move || {
        let (stream, _) = listener.accept().expect("accept client");
        crate::live_server::handle_client_stream(stream, sim_srv);
    });

    let mut client = TcpStream::connect(addr).expect("connect to live server");
    let mut reader = BufReader::new(client.try_clone().unwrap());

    // Helper reading one HTTP/1.1 response (status line, headers, body).
    let mut read_resp = |req: &str| -> (u16, Vec<(String, String)>, Vec<u8>) {
        client.write_all(req.as_bytes()).unwrap();
        client.flush().unwrap();

        let mut status_line = String::new();
        reader.read_line(&mut status_line).unwrap();
        let code: u16 = status_line
            .split_whitespace()
            .nth(1)
            .unwrap()
            .parse()
            .unwrap();

        let mut headers = Vec::new();
        let mut content_len = 0usize;
        loop {
            let mut h = String::new();
            reader.read_line(&mut h).unwrap();
            let trimmed = h.trim_end_matches(['\r', '\n']);
            if trimmed.is_empty() {
                break;
            }
            if let Some((k, v)) = trimmed.split_once(':') {
                let k = k.trim().to_string();
                let v = v.trim().to_string();
                if k.eq_ignore_ascii_case("Content-Length") {
                    content_len = v.parse().unwrap_or(0);
                }
                headers.push((k, v));
            }
        }

        let mut body = vec![0u8; content_len];
        if content_len > 0 {
            reader.read_exact(&mut body).unwrap();
        }
        (code, headers, body)
    };

    // 1. GET / over keep-alive
    let (code1, _, body1) = read_resp("GET / HTTP/1.1\r\nHost: 127.0.0.1\r\n\r\n");
    assert_eq!(code1, 200);
    assert!(std::str::from_utf8(&body1).unwrap().contains("RayNeoOrange OS"));

    // 2. POST /api/input?kind=handoff_music over the SAME TCP connection
    let (code2, h2, _) =
        read_resp("POST /api/input?kind=handoff_music HTTP/1.1\r\nHost: 127.0.0.1\r\nContent-Length: 0\r\n\r\n");
    assert_eq!(code2, 200);
    assert!(h2.iter().any(|(k, v)| k == "X-App" && v == "Music"));

    // 3. GET /api/frame over the SAME TCP connection (then close)
    let (code3, h3, body3) = read_resp(
        "GET /api/frame?dt_ms=16.67&stereo=0 HTTP/1.1\r\nHost: 127.0.0.1\r\nConnection: close\r\n\r\n",
    );
    assert_eq!(code3, 200);
    assert_eq!(body3.len(), CANVAS_W * CANVAS_H);
    assert!(h3.iter().any(|(k, v)| k == "X-Rendered" && v == "1"));
    assert!(h3.iter().any(|(k, v)| k == "X-App" && v == "Music"));

    drop(reader);
    drop(client);
    srv.join().expect("server thread exited cleanly");
}
