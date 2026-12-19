//! Host PC software [`orange_ui::RenderBackend`] rasterizer, full 5-app [`OrangeAppSet`],
//! deterministic 12-screen waveguide PNG dumper, and end-to-end OS integration tests for
//! **RayNeoOrange OS**.

pub mod app_set;
pub mod png_out;
pub mod scenes;
pub mod soft_backend;

pub use app_set::OrangeAppSet;
pub use scenes::{FRAME_DT_S, SceneReport, dump_all_scenes, render_mono, warmup_frames};
pub use soft_backend::{CANVAS_H, CANVAS_W, LoadedFont, SoftBackend};

#[cfg(test)]
mod tests {
    use std::path::PathBuf;

    use heapless::String as HString;
    use orange_app_sdk::AppId;
    use orange_protocol::notify::{NotificationToast, NotifyAppKind, NotifyMessage};
    use orange_protocol::system::{HandoffCmd, SystemMessage};
    use orange_shell::{OrangeShell, PowerState, QuickAction, QuickPanel, ShellInput};
    use orange_ui::{RectF, RenderBackend, TextAlign, luma};

    use super::*;

    fn hstr<const N: usize>(s: &str) -> HString<N> {
        let mut out = HString::new();
        let _ = out.push_str(s);
        out
    }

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
            // Ensure we start from Hub centered on Clock (index 0)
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
        shell.on_notify_message(NotifyMessage::Toast(NotificationToast {
            id: 77,
            app: NotifyAppKind::WeChat,
            ttl_ms: 4500,
            sender: hstr("微信"),
            preview: hstr("测试震动熄屏"),
        }));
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
    fn all_twelve_dumped_screens_are_valid_non_empty_pngs_with_stereo_disparity() {
        let mut backend = SoftBackend::new();
        let out_dir: PathBuf = std::env::temp_dir().join("rayneo_orange_desktop_sim_test_frames");
        let _ = std::fs::remove_dir_all(&out_dir);

        let reports = dump_all_scenes(&mut backend, &out_dir, 1).expect("dump_all_scenes failed");
        assert_eq!(reports.len(), 12);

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

        let stereo = reports.last().unwrap();
        assert_eq!(stereo.name, "12_nav_3d_stereo_lr.png");
        assert_eq!((stereo.width, stereo.height), (1080, 220));
        let diff = stereo.stereo_diff_pixels.expect("stereo diff must be measured");
        assert!(
            diff > 1000,
            "Left and Right eyes must exhibit true binocular stereo disparity (diff={diff})"
        );

        let _ = std::fs::remove_dir_all(&out_dir);
    }
}
