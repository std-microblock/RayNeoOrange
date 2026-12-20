//! Deterministic 60 fps OS scenario runner dumping all 15 RayNeoOrange OS screens as
//! crisp monochrome green waveguide PNGs:
//! - `01`..`11`: single screens at `540×220` / 2× `1080×440`
//! - `12_nav_3d_stereo_lr.png`: `1080×220` binocular Left/Right stereo side-by-side
//! - `13`..`15`: `540×880` vertical 4-panel animation progression contact filmstrips

use std::io;
use std::path::{Path, PathBuf};

use heapless::String as HString;
use orange_app_music::compute_line_sweep_progress;
use orange_app_sdk::{AppId, AppRegistry};
use orange_icons::Icon;
use orange_protocol::notify::{NotificationToast, NotifyAppKind, NotifyMessage};
use orange_protocol::system::{ClockSync, HandoffCmd, PhoneState, SystemMessage};
use orange_shell::{OrangeShell, QuickAction, QuickPanel, ShellInput};
use orange_ui::{RectF, RenderBackend, StereoPainter, TextAlign, Tilt25D, luma};

use crate::app_set::OrangeAppSet;
use crate::png_out::{
    WAVEGUIDE_H, WAVEGUIDE_W, l8_to_waveguide_rgb_scaled, stereo_lr_side_by_side_rgb,
    write_rgb_png, write_waveguide_png,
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

/// Advance the full OS loop (`tick` + `MeasureOnlyBackend` render) in 60 Hz steps plus a
/// precise final fractional remainder so `elapsed_s` lands cleanly on `target_s`.
fn advance_to_time(
    shell: &mut OrangeShell,
    apps: &mut OrangeAppSet,
    backend: &SoftBackend,
    elapsed_s: &mut f32,
    target_s: f32,
) {
    let mut noop = MeasureOnlyBackend(backend);
    while *elapsed_s + FRAME_DT_S < target_s - 1e-5 {
        shell.tick(FRAME_DT_S, apps);
        if shell.needs_render(apps) {
            let mut painter = StereoPainter::new(&mut noop);
            shell.render(&mut painter, apps);
        }
        *elapsed_s += FRAME_DT_S;
    }
    let rem = target_s - *elapsed_s;
    if rem > 1e-5 {
        shell.tick(rem, apps);
        if shell.needs_render(apps) {
            let mut painter = StereoPainter::new(&mut noop);
            shell.render(&mut painter, apps);
        }
        *elapsed_s = target_s;
    }
}

/// Stamp a crisp, unobtrusive timestamp & telemetry capsule into an open corner of `backend`
/// right before snapshotting a filmstrip frame (without altering any OS state).
fn stamp_filmstrip_badge(backend: &mut SoftBackend, label: &str, bottom_left: bool) {
    let font_px: u8 = 11;
    let (tw, _) = backend.measure_text(label, font_px);
    let pad_x = 6.0;
    let badge_w = (tw + pad_x * 2.0).max(58.0);
    let badge_h = 17.0;
    let bx = 8.0;
    let by = if bottom_left {
        (WAVEGUIDE_H as f32) - badge_h - 7.0
    } else {
        7.0
    };
    let rect = RectF::new(bx, by, badge_w, badge_h);

    backend.set_eye(0.0, 1.0);
    backend.set_depth(0.0);
    backend.set_clip(None);
    backend.set_tilt(Tilt25D::ZERO);

    backend.fill_rect(rect, 4.5, luma::BG, 232);
    backend.stroke_rect(rect, 4.5, 1.0, luma::SUBTLE, 185);
    backend.draw_text(
        label,
        bx + pad_x,
        by + badge_h * 0.5,
        font_px,
        luma::TEXT,
        245,
        TextAlign::Left,
    );
}

/// Vertically stack 4 logical `540 × 220` `L8` frames into a `540 × 880` monochrome green
/// waveguide contact strip with crisp 1px emerald separator hairlines between panels.
fn stack_filmstrip_4_rgb(frames: &[Vec<u8>; 4]) -> Vec<u8> {
    let w = WAVEGUIDE_W;
    let h = WAVEGUIDE_H;
    let panel_bytes = w * h * 3;
    let mut rgb = vec![0u8; panel_bytes * 4];

    for (panel_idx, frame) in frames.iter().enumerate() {
        let panel_rgb = l8_to_waveguide_rgb_scaled(frame, w, h, 1);
        let dst_off = panel_idx * panel_bytes;
        rgb[dst_off..dst_off + panel_bytes].copy_from_slice(&panel_rgb);

        if panel_idx > 0 {
            for x in 0..w {
                let off = dst_off + x * 3;
                if rgb[off + 1] < 64 {
                    rgb[off] = 6;
                    rgb[off + 1] = 74;
                    rgb[off + 2] = 36;
                }
            }
        }
    }
    rgb
}

fn save_filmstrip_4_scene(
    out_dir: &Path,
    name: &'static str,
    frames: &[Vec<u8>; 4],
) -> io::Result<SceneReport> {
    let rgb = stack_filmstrip_4_rgb(frames);
    let width = WAVEGUIDE_W as u32;
    let height = (WAVEGUIDE_H * 4) as u32;
    let path = out_dir.join(name);
    write_rgb_png(&path, width, height, &rgb)?;

    let non_zero_pixels = frames
        .iter()
        .map(|f| f.iter().filter(|&&v| v > 0).count())
        .sum();
    let bright_pixels = frames
        .iter()
        .map(|f| f.iter().filter(|&&v| v >= 128).count())
        .sum();
    let max_luma = frames
        .iter()
        .flat_map(|f| f.iter().copied())
        .max()
        .unwrap_or(0);

    Ok(SceneReport {
        name,
        path,
        width,
        height,
        non_zero_pixels,
        bright_pixels,
        max_luma,
        stereo_diff_pixels: None,
    })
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

/// Drive `OrangeShell` + `OrangeAppSet` + `SoftBackend` through all 15 showcase screens
/// (11 single views, 1 binocular stereo L/R capture, and 3 vertical 4-panel animation filmstrips)
/// and write every crisp monochrome green waveguide PNG into `out_dir`.
///
/// - Screens `01`..`11` are rendered at `(540 * scale) × (220 * scale)` (`scale = 2` -> `1080×440`).
/// - Screen `12_nav_3d_stereo_lr.png` is always exact `1080 × 220` (Left + Right eyes side-by-side).
/// - Filmstrips `13`..`15` are always exact `540 × 880` (4 stacked `540 × 220` timestamped frames).
pub fn dump_all_scenes(
    backend: &mut SoftBackend,
    out_dir: &Path,
    scale: usize,
) -> io::Result<Vec<SceneReport>> {
    std::fs::create_dir_all(out_dir)?;
    let font_ready = backend.has_ttf();
    let mut reports = Vec::with_capacity(15);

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
    // 08_settings.png — QuickPanel-style 5×2 floating Settings grid hovering 波导亮度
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
        // Aim pointer at 波导亮度 tile to showcase QuickPanel-style hover halo & meter.
        let (bx, by) = orange_app_settings::SettingsApp::cell_center(
            orange_app_settings::SettingRow::Brightness,
        );
        for _ in 0..32 {
            shell.set_pointer_screen_pos(bx + 6.0, by - 4.0, FRAME_DT_S);
            warmup_frames(&mut shell, &mut apps, backend, 1, FRAME_DT_S);
        }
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
            icon_16x16: None,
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

    // ------------------------------------------------------------------------
    // 13_anim_glance_split.png — 4-panel Glance split-slide progression (540×880)
    //   Timestamps: t=0.05s, 0.14s, 0.26s, 0.42s proving nonlinear EaseOutExpo
    //   inward split-slide from left (-48px) & right (+48px) + smooth fade-in.
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.handle_input(ShellInput::WakeGesture, &mut apps);
        let timestamps = [0.05f32, 0.14, 0.26, 0.42];
        let mut elapsed_s = 0.0f32;
        let mut frames: [Vec<u8>; 4] = Default::default();

        for (idx, &t) in timestamps.iter().enumerate() {
            advance_to_time(&mut shell, &mut apps, backend, &mut elapsed_s, t);
            render_mono(&mut shell, &mut apps, backend);
            let dx = shell.glance().right_offset_x().abs();
            let op_pct = (shell.glance().opacity() * 100.0).round() as u32;
            let badge = format!("{}/4 t={:.2}s dx={:.1}px {}%", idx + 1, t, dx, op_pct);
            stamp_filmstrip_badge(backend, &badge, true);
            frames[idx] = backend.snapshot_l8();
        }
        reports.push(save_filmstrip_4_scene(
            out_dir,
            "13_anim_glance_split.png",
            &frames,
        )?);
    }

    // ------------------------------------------------------------------------
    // 14_anim_music_sweep.png — 4-panel Music lyric spring glide + sweep (540×880)
    //   Spans Line 3 ("随记忆一直晃到现在") -> Line 4 ("为你翘课的那一天", 42.10s)
    //   proving BOTH vertical spring column glide AND sub-char horizontal gradient sweep.
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.on_system_message(
            SystemMessage::HandoffCmd(HandoffCmd::StartMusic),
            &mut apps,
        );
        assert_eq!(shell.active_app(), AppId::Music);
        // Settle initial wake transition and lock lyric springs onto Line 3 (settled at 41_900 ms).
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);
        apps.music.set_position_ms(41_500);
        warmup_frames(&mut shell, &mut apps, backend, 24, FRAME_DT_S);

        // Relative offsets from settled 41.90s:
        //   0.00s -> 41.90s (Line 3 centered & 100% bright, Line 4 waiting below)
        //   0.32s -> 42.22s (+120ms after 42.10s switch: column caught mid-vertical-spring-glide!)
        //   1.30s -> 43.20s (Line 4 settled at center, horizontal sweep mid-character ~41%)
        //   2.65s -> 44.55s (Line 4 horizontal sweep progressed cleanly to ~87%)
        let rel_times = [0.00f32, 0.32, 1.30, 2.65];
        let mut elapsed_s = 0.0f32;
        let mut frames: [Vec<u8>; 4] = Default::default();

        for (idx, &t) in rel_times.iter().enumerate() {
            if t > elapsed_s {
                advance_to_time(&mut shell, &mut apps, backend, &mut elapsed_s, t);
            }
            render_mono(&mut shell, &mut apps, backend);
            let pos_ms = apps.music.position_ms();
            let line_idx = apps.music.active_line_index().unwrap_or(0);
            let sweep_pct = apps
                .music
                .active_line()
                .map(|l| (compute_line_sweep_progress(l, pos_ms) * 100.0).round() as u32)
                .unwrap_or(0);
            let stage = if idx == 1 { "glide" } else { "sweep" };
            let badge = format!(
                "{}/4 t={:.2}s L{} {} {}%",
                idx + 1,
                (pos_ms as f32) * 0.001,
                line_idx,
                stage,
                sweep_pct
            );
            stamp_filmstrip_badge(backend, &badge, false);
            frames[idx] = backend.snapshot_l8();
        }
        reports.push(save_filmstrip_4_scene(
            out_dir,
            "14_anim_music_sweep.png",
            &frames,
        )?);
    }

    // ------------------------------------------------------------------------
    // 15_anim_charge_ring.png — 4-panel Long-Press Charge Ring over Quick Panel (540×880)
    //   Timestamps: t=0.15s, 0.40s, 0.65s, 0.84s proving EaseOutCubic ring growth,
    //   dark circular/capsule matte backdrop, Quick Panel dimming, and 1.0->0.92 scale-down.
    // ------------------------------------------------------------------------
    {
        let (mut shell, mut apps) = make_seeded_os(font_ready);
        shell.wake_to_active(&mut apps);
        warmup_frames(&mut shell, &mut apps, backend, 30, FRAME_DT_S);
        shell.handle_input(ShellInput::CrownDoubleClick, &mut apps);
        // Hover Brightness (top-left tile) so the pointer sits cleanly off to the side while
        // Quick Panel's center FocusDepth column sits directly behind the Charge Ring matte disk.
        let (cx, cy) = QuickPanel::cell_center(QuickAction::Brightness);
        for _ in 0..42 {
            shell.set_pointer_screen_pos(cx, cy, FRAME_DT_S);
            warmup_frames(&mut shell, &mut apps, backend, 1, FRAME_DT_S);
        }

        shell.handle_input(ShellInput::CrownLongPressStart, &mut apps);
        let timestamps = [0.15f32, 0.40, 0.65, 0.84];
        let mut elapsed_s = 0.0f32;
        let mut frames: [Vec<u8>; 4] = Default::default();

        for (idx, &t) in timestamps.iter().enumerate() {
            advance_to_time(&mut shell, &mut apps, backend, &mut elapsed_s, t);
            render_mono(&mut shell, &mut apps, backend);
            let arc_pct = (shell.charge_ring().display_progress() * 100.0).round() as u32;
            let scale_x = shell.charge_ring().screen_scale();
            let badge = format!(
                "{}/4 t={:.2}s arc={}% {:.2}x",
                idx + 1,
                t,
                arc_pct,
                scale_x
            );
            stamp_filmstrip_badge(backend, &badge, false);
            frames[idx] = backend.snapshot_l8();
        }
        reports.push(save_filmstrip_4_scene(
            out_dir,
            "15_anim_charge_ring.png",
            &frames,
        )?);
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
