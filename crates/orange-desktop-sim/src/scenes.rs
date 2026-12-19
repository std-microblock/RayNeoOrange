//! Deterministic 60 fps OS scenario runner dumping all 12 RayNeoOrange OS screens as
//! crisp monochrome green waveguide PNGs (`540×220` / 2× `1080×440`, plus `1080×220`
//! binocular Left/Right stereo side-by-side).

use std::io;
use std::path::{Path, PathBuf};

use heapless::String as HString;
use orange_app_sdk::{AppId, AppRegistry};
use orange_icons::Icon;
use orange_protocol::notify::{NotificationToast, NotifyAppKind, NotifyMessage};
use orange_protocol::system::{ClockSync, HandoffCmd, PhoneState, SystemMessage};
use orange_shell::{OrangeShell, QuickAction, QuickPanel, ShellInput};
use orange_ui::{RectF, RenderBackend, StereoPainter, TextAlign, Tilt25D};

use crate::app_set::OrangeAppSet;
use crate::png_out::{
    WAVEGUIDE_H, WAVEGUIDE_W, stereo_lr_side_by_side_rgb, write_rgb_png, write_waveguide_png,
};
use crate::soft_backend::SoftBackend;

/// Standard 60 Hz frame step (`1 / 60 s`).
pub const FRAME_DT_S: f32 = 1.0 / 60.0;

/// Summary metrics for one dumped PNG screen.
#[derive(Debug, Clone)]
pub struct SceneReport {
    pub name: &'static str,
    pub path: PathBuf,
    pub width: u32,
    pub height: u32,
    pub non_zero_pixels: usize,
    pub bright_pixels: usize,
    pub max_luma: u8,
    /// For stereo side-by-side captures: count of pixels differing between Left and Right eyes.
    pub stereo_diff_pixels: Option<usize>,
}

/// Lightweight zero-rasterization backend forwarding `measure_text` to [`SoftBackend`] so
/// intermediate 60 fps warmup frames advance every `AnimBank` spring, `HitTable`, and
/// `ReaderApp` line-wrapping state identically to full rendering in microseconds.
struct MeasureOnlyBackend<'a>(&'a SoftBackend);

impl RenderBackend for MeasureOnlyBackend<'_> {
    fn clear(&mut self, _luma: u8) {}
    fn set_eye(&mut self, _eye_sign: f32, _parallax_scale: f32) {}
    fn set_depth(&mut self, _depth_px: f32) {}
    fn set_clip(&mut self, _clip: Option<RectF>) {}
    fn set_tilt(&mut self, _tilt: Tilt25D) {}
    fn fill_rect(&mut self, _r: RectF, _radius: f32, _luma: u8, _alpha: u8) {}
    fn stroke_rect(&mut self, _r: RectF, _radius: f32, _stroke_w: f32, _luma: u8, _alpha: u8) {}
    fn fill_linear_grad_rect(
        &mut self,
        _r: RectF,
        _radius: f32,
        _p0: (f32, f32),
        _p1: (f32, f32),
        _luma0: u8,
        _luma1: u8,
        _alpha0: u8,
        _alpha1: u8,
    ) {
    }
    fn fill_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _luma: u8, _alpha: u8) {}
    fn stroke_circle(
        &mut self,
        _cx: f32,
        _cy: f32,
        _r: f32,
        _stroke_w: f32,
        _luma: u8,
        _alpha: u8,
    ) {
    }
    fn stroke_arc(
        &mut self,
        _cx: f32,
        _cy: f32,
        _r: f32,
        _start_rad: f32,
        _sweep_rad: f32,
        _stroke_w: f32,
        _luma: u8,
        _alpha: u8,
    ) {
    }
    fn stroke_line(
        &mut self,
        _x0: f32,
        _y0: f32,
        _x1: f32,
        _y1: f32,
        _stroke_w: f32,
        _round_caps: bool,
        _luma: u8,
        _alpha: u8,
    ) {
    }
    fn fill_poly(&mut self, _pts: &[(f32, f32)], _luma: u8, _alpha: u8) {}
    fn stroke_polyline(
        &mut self,
        _pts: &[(f32, f32)],
        _stroke_w: f32,
        _closed: bool,
        _luma: u8,
        _alpha: u8,
    ) {
    }
    fn draw_icon(
        &mut self,
        _icon: Icon,
        _cx: f32,
        _cy: f32,
        _size: f32,
        _rot_rad: f32,
        _luma: u8,
        _alpha: u8,
    ) {
    }
    fn draw_text(
        &mut self,
        _text: &str,
        _x: f32,
        _y: f32,
        _size_px: u8,
        _luma: u8,
        _alpha: u8,
        _align: TextAlign,
    ) {
    }
    fn draw_text_sweep(
        &mut self,
        _text: &str,
        _x: f32,
        _y: f32,
        _size_px: u8,
        _progress_01: f32,
        _feather_px: f32,
        _bright_luma: u8,
        _dim_luma: u8,
        _alpha: u8,
        _align: TextAlign,
    ) {
    }
    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        self.0.measure_text(text, size_px)
    }
    fn apply_radial_dim(&mut self, _cx: f32, _cy: f32, _outer_r: f32, _inner_factor: f32, _alpha: u8) {}
    fn apply_edge_fade(&mut self, _left: f32, _right: f32, _top: f32, _bottom: f32) {}
}

/// Advance the full OS loop (`tick` + `render` through `MeasureOnlyBackend`) for `frames`
/// frames at `dt_s` so every `AnimBank` spring, layout wrap, and transition runs authentically.
pub fn warmup_frames(
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    backend: &SoftBackend,
    frames: usize,
    dt_s: f32,
) {
    let mut noop = MeasureOnlyBackend(backend);
    for _ in 0..frames {
        shell.tick(dt_s, apps);
        if shell.needs_render(apps) {
            let mut painter = StereoPainter::new(&mut noop);
            shell.render(&mut painter, apps);
        }
    }
}

/// Render the current scene cleanly into `backend` (mono `eye_sign = 0.0`).
pub fn render_mono(shell: &mut OrangeShell, apps: &mut OrangeAppSet, backend: &mut SoftBackend) {
    let mut painter = StereoPainter::new(backend);
    shell.render_eye(&mut painter, 0.0, apps);
    shell.finish_frame(apps);
}

fn hstr<const N: usize>(s: &str) -> HString<N> {
    let mut out = HString::new();
    for ch in s.chars() {
        if out.push(ch).is_err() {
            break;
        }
    }
    out
}

/// Construct a freshly seeded [`OrangeShell`] + [`OrangeAppSet`] with realistic telemetry
/// (`2026-12-20 周日 18:47`, BLE connected, batteries, unread badges, font ready flag).
fn make_seeded_os(font_ready: bool) -> (OrangeShell, OrangeAppSet) {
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
            battery_pct: 74,
            charging: false,
            screen_on: false,
            rssi_dbm: -58,
        }),
        &mut apps,
    );

    let sys = shell.system_mut();
    sys.battery_left_pct = 82;
    sys.battery_right_pct = 80;
    sys.font_ready = font_ready;
    sys.unread_count = 2;
    sys.unread_apps = [
        NotifyAppKind::WeChat,
        NotifyAppKind::Calendar,
        NotifyAppKind::Generic,
        NotifyAppKind::Generic,
    ];
    sys.live_nav_hint = hstr("200米 右转进入 复兴中路");

    (shell, apps)
}

fn save_mono_scene(
    out_dir: &Path,
    name: &'static str,
    backend: &SoftBackend,
    scale: usize,
) -> io::Result<SceneReport> {
    let s = scale.max(1);
    let path = out_dir.join(name);
    write_waveguide_png(&path, backend.pixels(), WAVEGUIDE_W, WAVEGUIDE_H, s)?;
    Ok(SceneReport {
        name,
        path,
        width: (WAVEGUIDE_W * s) as u32,
        height: (WAVEGUIDE_H * s) as u32,
        non_zero_pixels: backend.non_zero_pixels(),
        bright_pixels: backend.bright_pixels(128),
        max_luma: backend.max_luma(),
        stereo_diff_pixels: None,
    })
}

/// Drive `OrangeShell` + `OrangeAppSet` + `SoftBackend` through all 12 showcase screens
/// and write every crisp monochrome green waveguide PNG into `out_dir`.
///
/// - Screens `01`..`11` are rendered at `(540 * scale) × (220 * scale)` (`scale = 2` -> `1080×440`).
/// - Screen `12_nav_3d_stereo_lr.png` is always exact `1080 × 220` (Left + Right eyes side-by-side).
pub fn dump_all_scenes(
    backend: &mut SoftBackend,
    out_dir: &Path,
    scale: usize,
) -> io::Result<Vec<SceneReport>> {
    std::fs::create_dir_all(out_dir)?;
    let font_ready = backend.has_ttf();
    let mut reports = Vec::with_capacity(12);

    // ------------------------------------------------------------------------
    // 01_glance.png — Settled split-slide Glance with clock, unread icons, batteries & live hint
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.handle_input(ShellInput::WakeGesture, &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 30, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(out_dir, "01_glance.png", backend, scale)?);
    }

    // ------------------------------------------------------------------------
    // 02_hub_center.png — 4-in-1 Spatial Hub centered on clock + 4 surrounding vector icons
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.handle_input(ShellInput::WakeGesture, &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 42, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(out_dir, "02_hub_center.png", backend, scale)?);
    }

    // ------------------------------------------------------------------------
    // 03_hub_focus_nav.png — Spatial Hub panned/focused onto 导航 icon with halo & reticle
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.system_mut().live_nav_hint.clear();
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 30, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 54, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(out_dir, "03_hub_focus_nav.png", backend, scale)?);
    }

    // ------------------------------------------------------------------------
    // 04_nav_3d.png — 3D wireframe city navigation with route glow, POIs, turn header, ETA
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 20, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(shell.active_app(), AppId::Nav);
        warmup_frames(&mut shell, &mut apps, backend, 60, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(out_dir, "04_nav_3d.png", backend, scale)?);

        // --------------------------------------------------------------------
        // 05_nav_lite_junction.png — Light-disturbance nav with top junction banner popped in
        // --------------------------------------------------------------------
        shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
        if !apps.nav.should_show_lite_junction_banner() {
            shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        }
        warmup_frames(&mut shell, &mut apps, backend, 54, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(
            out_dir,
            "05_nav_lite_junction.png",
            backend,
            scale,
        )?);
    }

    // ------------------------------------------------------------------------
    // 06_reader_pitch.png — 《阅读》 Chinese passage with right-margin pitch meter active
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.on_system_message(
            SystemMessage::HandoffCmd(HandoffCmd::StartReader),
            &mut apps,
        );
        assert_eq!(shell.active_app(), AppId::Reader);
        warmup_frames(&mut shell, &mut apps, backend, 30, FRAME_DT_S);
        // Calibrate neutral pitch at 0 deg, then pitch gently down to -11.5 deg to scroll & show meter.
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
        for _ in 0..42 {
            shell.handle_input(
                ShellInput::ImuMotion {
                    yaw_deg: 0.0,
                    pitch_deg: -11.5,
                    roll_deg: 0.0,
                    yaw_rate_dps: 0.0,
                    pitch_rate_dps: 0.0,
                    dt_s: FRAME_DT_S,
                },
                &mut apps,
            );
            warmup_frames(&mut shell, &mut apps, backend, 1, FRAME_DT_S);
        }
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(out_dir, "06_reader_pitch.png", backend, scale)?);
    }

    // ------------------------------------------------------------------------
    // 07_music_lyrics_sweep.png — QQ Music spring-scrolled lyrics + mid-char gradient sweep
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.on_system_message(
            SystemMessage::HandoffCmd(HandoffCmd::StartMusic),
            &mut apps,
        );
        assert_eq!(shell.active_app(), AppId::Music);
        // Jump into line 3 ("随记忆一直晃到现在", start 38_300ms) so lines -2..+2 fill the stage
        // and the karaoke sweep cuts smoothly right through the center character "直" (~52%).
        apps.music.set_position_ms(39_250);
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(
            out_dir,
            "07_music_lyrics_sweep.png",
            backend,
            scale,
        )?);
    }

    // ------------------------------------------------------------------------
    // 08_settings.png — Virtual large-screen Settings list centered on 波导亮度
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);
        // Step Hub focus to Settings (index 4) and open it.
        shell.handle_input(ShellInput::CrownRotate(4), &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 10, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(shell.active_app(), AppId::Settings);
        warmup_frames(&mut shell, &mut apps, backend, 30, FRAME_DT_S);
        // Scroll 2 rows down to 波导亮度 so rows curve symmetrically above and below center.
        shell.handle_input(ShellInput::CrownRotate(2), &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 42, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(out_dir, "08_settings.png", backend, scale)?);
    }

    // ------------------------------------------------------------------------
    // 09_quick_panel_pointer.png — Double-Click Quick Panel + IMU radial dimming pointer hover
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 30, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
        let (cx, cy) = QuickPanel::cell_center(QuickAction::FocusDepth);
        // Position cursor slightly off-center over the glowing FocusDepth tile so the radial
        // dimming halo visibly softens the icon/label right beneath the crisp cursor ring!
        for _ in 0..42 {
            shell.set_pointer_screen_pos(cx + 9.0, cy - 6.0, FRAME_DT_S);
            warmup_frames(&mut shell, &mut apps, backend, 1, FRAME_DT_S);
        }
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(
            out_dir,
            "09_quick_panel_pointer.png",
            backend,
            scale,
        )?);
    }

    // ------------------------------------------------------------------------
    // 10_toast_overlay.png — Top notification Toast dropped cleanly over Hub
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 36, FRAME_DT_S);
        shell.on_notify_message(NotifyMessage::Toast(NotificationToast {
            id: 101,
            app: NotifyAppKind::WeChat,
            ttl_ms: 4500,
            sender: hstr("微信 · 林晓"),
            preview: hstr("在复兴中路全家便利店门口等你，到了说一声！"),
        }));
        warmup_frames(&mut shell, &mut apps, backend, 36, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(
            out_dir,
            "10_toast_overlay.png",
            backend,
            scale,
        )?);
    }

    // ------------------------------------------------------------------------
    // 11_long_press_exit.png — Long-press charge ring mid-charge scaling down active Nav app
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(shell.active_app(), AppId::Nav);
        warmup_frames(&mut shell, &mut apps, backend, 48, FRAME_DT_S);
        // Hold crown for ~0.16 s (EaseOutExpo ~73% arc + screen gently scaled down ~0.94x).
        shell.handle_input(ShellInput::CrownLongPressStart, &mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 10, FRAME_DT_S);
        render_mono(&mut shell, &mut apps, backend);
        reports.push(save_mono_scene(
            out_dir,
            "11_long_press_exit.png",
            backend,
            scale,
        )?);
    }

    // ------------------------------------------------------------------------
    // 12_nav_3d_stereo_lr.png — Left & Right eyes side-by-side (1080×220) stereo disparity
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 20, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownRotate(1), &mut apps);
        shell.handle_input(ShellInput::CrownShortPress, &mut apps);
        assert_eq!(shell.active_app(), AppId::Nav);
        warmup_frames(&mut shell, &mut apps, backend, 60, FRAME_DT_S);

        // Render Left eye (+1.0)
        {
            let mut painter = StereoPainter::new(&mut *backend);
            shell.render_eye(&mut painter, 1.0, &mut apps);
        }
        let left_l8 = backend.snapshot_l8();

        // Render Right eye (-1.0)
        {
            let mut painter = StereoPainter::new(&mut *backend);
            shell.render_eye(&mut painter, -1.0, &mut apps);
        }
        let right_l8 = backend.snapshot_l8();
        shell.finish_frame(&apps);

        let diff_pixels = left_l8
            .iter()
            .zip(right_l8.iter())
            .filter(|&(&l, &r)| l != r)
            .count();
        let non_zero = left_l8.iter().filter(|&&v| v > 0).count()
            + right_l8.iter().filter(|&&v| v > 0).count();
        let bright = left_l8.iter().filter(|&&v| v >= 128).count()
            + right_l8.iter().filter(|&&v| v >= 128).count();
        let max_luma = left_l8
            .iter()
            .chain(right_l8.iter())
            .copied()
            .max()
            .unwrap_or(0);

        let stereo_rgb = stereo_lr_side_by_side_rgb(&left_l8, &right_l8, WAVEGUIDE_W, WAVEGUIDE_H);
        let path = out_dir.join("12_nav_3d_stereo_lr.png");
        write_rgb_png(
            &path,
            (WAVEGUIDE_W * 2) as u32,
            WAVEGUIDE_H as u32,
            &stereo_rgb,
        )?;

        reports.push(SceneReport {
            name: "12_nav_3d_stereo_lr.png",
            path,
            width: (WAVEGUIDE_W * 2) as u32,
            height: WAVEGUIDE_H as u32,
            non_zero_pixels: non_zero,
            bright_pixels: bright,
            max_luma,
            stereo_diff_pixels: Some(diff_pixels),
        });
    }

    // Drain any queued outbound events cleanly just as firmware would.
    let _ = apps_capabilities_sanity_check();

    Ok(reports)
}

fn apps_capabilities_sanity_check() -> usize {
    let apps = OrangeAppSet::new();
    AppId::ALL
        .iter()
        .map(|&id| usize::from(apps.capabilities(id).uses_imu_spatial))
        .sum()
}
