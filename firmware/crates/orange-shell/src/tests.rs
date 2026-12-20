use heapless::String;
use orange_anim::DefaultAnimBank;
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, AppRegistry, SettingDelta, ShellCmd, ShellCmdQueue,
    SystemSnapshot,
};
use orange_icons::Icon;
use orange_protocol::music::{MusicControl, MusicMessage};
use orange_protocol::nav::NavMessage;
use orange_protocol::notify::{
    NotificationDismiss, NotificationToast, NotifyAppKind, NotifyMessage,
};
use orange_protocol::reader::{ReaderMessage, ReaderProgress};
use orange_protocol::system::{ClockSync, HandoffCmd, PhoneState, SettingsSync, SystemMessage, WakeMode};
use orange_protocol::AppPayload;
use orange_ui::{
    DirtyTracker, HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, Tilt25D,
    VIEWPORT_CX, VIEWPORT_CY, depth, luma,
};

use crate::*;

// ============================================================================
// Mock RenderBackend & AppRegistry for Deterministic Host Testing
// ============================================================================

#[derive(Debug, Clone, Copy)]
struct RecordedStrokeLine {
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    stroke_w: f32,
    luma: u8,
    depth: f32,
}

#[derive(Default)]
struct RecordingBackend {
    clears: usize,
    text_draws: std::vec::Vec<(std::string::String, f32, f32, f32, u8)>,
    icon_draws: std::vec::Vec<(Icon, f32, f32, f32, u8)>,
    radial_dims: std::vec::Vec<(f32, f32, f32, f32, f32)>,
    fill_rects: std::vec::Vec<(RectF, f32, u8, u8, f32)>,
    fill_circles: std::vec::Vec<(f32, f32, f32, u8, u8, f32)>,
    stroke_lines: std::vec::Vec<RecordedStrokeLine>,
    icon_sizes: std::vec::Vec<(Icon, f32)>,
    arcs: usize,
    cur_depth: f32,
    eye_sign: f32,
    parallax_scale: f32,
}

impl RenderBackend for RecordingBackend {
    fn clear(&mut self, _luma: u8) {
        self.clears += 1;
    }

    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.eye_sign = eye_sign;
        self.parallax_scale = parallax_scale;
    }

    fn set_depth(&mut self, depth_px: f32) {
        self.cur_depth = depth_px;
    }

    fn set_clip(&mut self, _clip: Option<RectF>) {}
    fn set_tilt(&mut self, _tilt: Tilt25D) {}
    fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8) {
        self.fill_rects
            .push((r, radius, luma, alpha, self.cur_depth));
    }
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
    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        self.fill_circles
            .push((cx, cy, r, luma, alpha, self.cur_depth));
    }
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
        self.arcs += 1;
    }
    fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        _round_caps: bool,
        luma: u8,
        _alpha: u8,
    ) {
        self.stroke_lines.push(RecordedStrokeLine {
            x0,
            y0,
            x1,
            y1,
            stroke_w,
            luma,
            depth: self.cur_depth,
        });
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
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        _rot_rad: f32,
        _luma: u8,
        alpha: u8,
    ) {
        self.icon_draws.push((icon, cx, cy, self.cur_depth, alpha));
        self.icon_sizes.push((icon, size));
    }
    fn draw_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        _size_px: u8,
        _luma: u8,
        alpha: u8,
        _align: TextAlign,
    ) {
        self.text_draws
            .push((std::string::String::from(text), x, y, self.cur_depth, alpha));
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
        let chars = text.chars().count() as f32;
        (chars * (size_px as f32) * 0.65, size_px as f32)
    }
    fn apply_radial_dim(
        &mut self,
        cx: f32,
        cy: f32,
        outer_r: f32,
        inner_factor: f32,
        _alpha: u8,
    ) {
        self.radial_dims
            .push((cx, cy, outer_r, inner_factor, self.cur_depth));
    }
    fn apply_edge_fade(&mut self, _left: f32, _right: f32, _top: f32, _bottom: f32) {}
}

struct MockRegistry {
    entered: std::vec::Vec<AppId>,
    exited: std::vec::Vec<AppId>,
    rendered_last_frame: std::vec::Vec<AppId>,
    received_inputs: std::vec::Vec<(AppId, AppInput)>,
    protocol_count: usize,
    nav_continuous: bool,
    reader_allow_nod: bool,
    hub_counter: u32,
    pending_cmd: Option<ShellCmd>,
}

impl Default for MockRegistry {
    fn default() -> Self {
        Self {
            entered: std::vec::Vec::new(),
            exited: std::vec::Vec::new(),
            rendered_last_frame: std::vec::Vec::new(),
            received_inputs: std::vec::Vec::new(),
            protocol_count: 0,
            nav_continuous: true,
            reader_allow_nod: true,
            hub_counter: 0,
            pending_cmd: None,
        }
    }
}

impl AppRegistry for MockRegistry {
    fn capabilities(&self, id: AppId) -> AppCapabilities {
        match id {
            AppId::Hub => AppCapabilities {
                imu_pointer: false,
                uses_imu_spatial: true,
                continuous_render: false,
                allow_nod_confirm: false,
            },
            AppId::Nav => AppCapabilities {
                imu_pointer: false,
                uses_imu_spatial: true,
                continuous_render: self.nav_continuous,
                allow_nod_confirm: false,
            },
            AppId::Reader => AppCapabilities {
                imu_pointer: false,
                uses_imu_spatial: true,
                continuous_render: false,
                allow_nod_confirm: self.reader_allow_nod,
            },
            AppId::Music => AppCapabilities {
                imu_pointer: false,
                uses_imu_spatial: false,
                continuous_render: false,
                allow_nod_confirm: false,
            },
            AppId::Settings => AppCapabilities {
                imu_pointer: false,
                uses_imu_spatial: true,
                continuous_render: false,
                allow_nod_confirm: false,
            },
        }
    }

    fn on_enter(&mut self, id: AppId, _sys: &SystemSnapshot) {
        self.entered.push(id);
    }

    fn on_exit(&mut self, id: AppId) {
        self.exited.push(id);
    }

    fn on_input(
        &mut self,
        id: AppId,
        input: AppInput,
        _sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        self.received_inputs.push((id, input));
        if id == AppId::Hub && matches!(input, AppInput::CrownRotate(_)) {
            self.hub_counter += 1;
        }
        if let Some(cmd) = self.pending_cmd.take() {
            let _ = cmds.push(cmd);
        }
    }

    fn on_protocol(
        &mut self,
        payload: &AppPayload,
        _sys: &SystemSnapshot,
        cmds: &mut ShellCmdQueue,
    ) {
        self.protocol_count += 1;
        if let AppPayload::Nav(NavMessage::Stop) = payload {
            let _ = cmds.push(ShellCmd::SetLiveNavHint(String::new()));
        }
        if let AppPayload::Music(MusicMessage::Control(ctrl)) = payload {
            let _ = cmds.push(ShellCmd::SendMusicControl(*ctrl));
        }
        if let AppPayload::Reader(ReaderMessage::RequestChunk { book_id, offset }) = payload {
            let _ = cmds.push(ShellCmd::RequestReaderChunk {
                book_id: *book_id,
                offset: *offset,
            });
        }
    }

    fn tick(
        &mut self,
        _id: AppId,
        _dt_s: f32,
        _sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
    }

    fn state_hash(&self, id: AppId, hasher: &mut StateHasher) {
        hasher.write_u8(id.as_u8());
        if id == AppId::Hub {
            hasher.write_u32(self.hub_counter);
        }
    }

    fn render<B: RenderBackend>(
        &mut self,
        id: AppId,
        painter: &mut StereoPainter<'_, B>,
        _sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        _hits: &mut HitTable<32>,
    ) {
        self.rendered_last_frame.push(id);
        painter.draw_text(
            id.label(),
            VIEWPORT_CX,
            VIEWPORT_CY,
            16,
            luma::TEXT,
            255,
            TextAlign::Center,
        );
    }
}

fn hs<const N: usize>(s: &str) -> String<N> {
    let mut out = String::new();
    let _ = out.push_str(s);
    out
}

fn sample_toast(id: u32, app: NotifyAppKind, ttl_ms: u16) -> NotificationToast {
    NotificationToast {
        id,
        app,
        ttl_ms,
        sender: hs("微信 · 张三"),
        preview: hs("在复兴中路路口等你，到了发消息！"),
        icon_16x16: None,
    }
}

fn step_and_render(
    shell: &mut OrangeShell,
    reg: &mut MockRegistry,
    backend: &mut RecordingBackend,
    steps: usize,
    dt_s: f32,
) {
    for _ in 0..steps {
        shell.tick(dt_s, reg);
        if shell.needs_render(reg) {
            reg.rendered_last_frame.clear();
            let mut painter = StereoPainter::new(backend);
            shell.render(&mut painter, reg);
        }
    }
}

// ============================================================================
// 1. Glance Split-Slide Wake -> Idle Auto-Sleep -> should_power_display() == false
// ============================================================================

#[test]
fn glance_split_slide_wake_idle_auto_sleep_power_gate() {
    let mut shell = OrangeShell::new();
    let mut reg = MockRegistry::default();
    let mut backend = RecordingBackend::default();

    // Initially powered off with zero redraws
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&reg));

    // Seed an unread icon and a live nav footer hint for Glance
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(1, NotifyAppKind::WeChat, 4500)));
    shell.toast.clear_immediate(); // isolate pure Glance bar timing
    shell.system_mut().live_nav_hint = hs("前方120m右转 · 复兴中路");

    // WakeGesture -> enters Glance with split-slide entrance
    shell.handle_input(ShellInput::WakeGesture, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Glance);
    assert!(shell.should_power_display());
    assert!(shell.needs_render(&reg));
    assert!((shell.glance().left_offset_x() - (-GLANCE_SLIDE_OFFSET_PX)).abs() < 1e-3);
    assert!((shell.glance().right_offset_x() - GLANCE_SLIDE_OFFSET_PX).abs() < 1e-3);

    // Mid-entrance (~0.08s): EaseOutExpo moves quickly (> 40% already) and symmetrically!
    shell.tick(0.08, &mut reg);
    let left_mid = shell.glance().left_offset_x();
    let right_mid = shell.glance().right_offset_x();
    assert!(left_mid > -GLANCE_SLIDE_OFFSET_PX && left_mid < 0.0);
    assert!(right_mid < GLANCE_SLIDE_OFFSET_PX && right_mid > 0.0);
    assert!((left_mid + right_mid).abs() < 1e-4);
    assert!(shell.glance().opacity() > 0.4);

    // Finish entrance (0.40s total) & render final settled frame
    step_and_render(&mut shell, &mut reg, &mut backend, 25, 0.016);
    assert_eq!(shell.power_state(), PowerState::Glance);
    assert!(shell.glance().left_offset_x().abs() < 1e-3);
    assert!(shell.glance().right_offset_x().abs() < 1e-3);
    assert!((shell.glance().opacity() - 1.0).abs() < 1e-3);
    assert!(backend.icon_draws.iter().any(|(ic, ..)| *ic == Icon::WeChat));
    assert!(
        backend
            .text_draws
            .iter()
            .any(|(t, ..)| t.contains("前方120m右转"))
    );

    // Static Glance settles to zero GPU redraws while waiting for 4.5s timeout!
    assert!(!shell.needs_render(&reg));

    // Advance past 4.5s total idle time -> transitions to Off while slide-out plays
    for _ in 0..270 {
        shell.tick(0.016, &mut reg);
        if shell.power_state() == PowerState::Off {
            break;
        }
    }
    assert_eq!(shell.power_state(), PowerState::Off);
    // Display MUST stay powered while exit slide-out animation is still running!
    assert!(shell.should_power_display());
    assert!(shell.glance().is_animating());

    // Step midway through slide-out and verify left/right slide OUT nonlinearly + fade out
    shell.tick(0.10, &mut reg);
    assert!(shell.glance().left_offset_x() < -1.0);
    assert!(shell.glance().right_offset_x() > 1.0);
    assert!(shell.glance().opacity() < 0.95);
    assert!(shell.should_power_display());

    // Let exit animation complete -> display powers completely off with zero redraws!
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&reg));
}

#[test]
fn glance_promotes_smoothly_to_active_on_crown_or_temple_tap() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_glance();
    assert_eq!(shell.power_state(), PowerState::Glance);

    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert!(shell.transitions().is_active());
    assert_eq!(reg.entered, vec![AppId::Hub]);

    // Also verify CrownRotate wakes Glance -> Active
    let mut reg2 = MockRegistry::default();
    let mut shell2 = OrangeShell::new_glance();
    shell2.handle_input(ShellInput::CrownRotate(1), &mut reg2);
    assert_eq!(shell2.power_state(), PowerState::Active);
    assert_eq!(reg2.entered, vec![AppId::Hub]);
}

// ============================================================================
// 2. Unconditional ShakeSleep Even with Toast + QuickPanel + App Open
// ============================================================================

#[test]
fn shake_sleep_unconditionally_sleeps_from_app_quick_panel_and_toast() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Open Nav app, open Double-Click QuickPanel, and pop down a NotificationToast
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        42,
        NotifyAppKind::WeChat,
        4500,
    )));
    step_and_render(&mut shell, &mut reg, &mut backend, 10, 0.016);

    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Nav);
    assert!(shell.quick_panel().is_open());
    assert!(shell.pointer().enabled);
    assert!(shell.toast().is_visible());

    // Unconditional ShakeSleep!
    shell.handle_input(ShellInput::ShakeSleep, &mut reg);

    // Immediately transitions to Off, clears toast & QuickPanel, disables pointer, plays collapse
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.toast().is_visible());
    assert!(!shell.toast().is_presenting());
    assert!(!shell.quick_panel().is_open());
    assert!(!shell.pointer().enabled);
    assert!(shell.transitions().is_sleep_collapsing());
    assert!(shell.should_power_display());

    // Let brisk shake-damped collapse settle (~0.22s) -> display powers completely off!
    step_and_render(&mut shell, &mut reg, &mut backend, 25, 0.016);
    assert!(!shell.transitions().is_active());
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&reg));
}

// ============================================================================
// 3. Double-Click QuickPanel: ImuPointer, Hover Parallax Lift, TempleTap Trigger
// ============================================================================

#[test]
fn quick_panel_enables_imu_pointer_hover_parallax_and_temple_tap_actions() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // By default on Hub, IMU pointer is OFF
    assert!(!shell.pointer().enabled);
    assert!(!shell.quick_panel().is_open());

    // Establish baseline IMU pose (0, 0)
    shell.handle_input(
        ShellInput::ImuMotion {
            yaw_deg: 0.0,
            pitch_deg: 0.0,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: 0.016,
        },
        &mut reg,
    );

    // Double-click opens Quick Panel & enables IMU radial pointer!
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    assert!(shell.quick_panel().is_open());
    assert!(shell.pointer().enabled);

    // Aim head via IMU motion onto Brightness cell (center ~(120, 76.5) -> head left +8.3 deg, up +3.0 deg)
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    let target_yaw = (VIEWPORT_CX - bx) / orange_ui::ImuPointer::DEFAULT_YAW_PX_PER_DEG;
    let target_pitch = (VIEWPORT_CY - by) / orange_ui::ImuPointer::DEFAULT_PITCH_PX_PER_DEG;

    for _ in 0..20 {
        shell.handle_input(
            ShellInput::ImuMotion {
                yaw_deg: target_yaw,
                pitch_deg: target_pitch,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: 0.016,
            },
            &mut reg,
        );
        shell.tick(0.016, &mut reg);
    }

    // Verify hovered target, smooth hover spring > 0.85, and parallax lift toward depth::HOVER!
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::Brightness.widget_id())
    );
    let hover = shell.quick_panel().hover_factor(QuickAction::Brightness);
    let lifted_depth = shell.quick_panel().hover_depth(QuickAction::Brightness);
    assert!(hover > 0.85, "expected hover spring > 0.85, got {hover}");
    assert!(
        lifted_depth > depth::SURFACE + 3.0 && lifted_depth <= depth::HOVER + 1e-4,
        "expected parallax lift toward depth::HOVER, got {lifted_depth}"
    );
    // Unhovered control remains at base depth::SURFACE
    assert!(
        (shell.quick_panel().hover_depth(QuickAction::SleepNow) - depth::SURFACE).abs() < 1e-3
    );

    // Render and confirm radial dimming mask (inner_factor = 0.20) on depth::CURSOR was emitted
    let mut painter = StereoPainter::new(&mut backend);
    shell.render(&mut painter, &mut reg);
    assert!(backend.radial_dims.iter().any(|&(_, _, r, inner, d)| {
        (r - 25.0).abs() < 0.5 && (inner - 0.20).abs() < 1e-3 && (d - depth::CURSOR).abs() < 1e-3
    }));

    // TempleTap cycles Brightness (default 210 -> 95% (242) -> 40% (102) -> 70% (179))
    let _ = shell.drain_outbound();
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.system().brightness, BRIGHTNESS_HIGH_95);
    assert!(
        shell
            .drain_outbound()
            .contains(&ShellOutbound::ApplyHardwareSetting(
                HardwareSetting::Brightness(BRIGHTNESS_HIGH_95)
            ))
    );

    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.system().brightness, BRIGHTNESS_LOW_40);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.system().brightness, BRIGHTNESS_MID_70);

    // Hover FocusDepth & click -> cycles 1 (2.5m) -> 2 (5.0m) -> 0 (1.5m)
    let (fx, fy) = QuickPanel::cell_center(QuickAction::FocusDepth);
    shell.set_pointer_screen_pos(fx, fy, 0.016);
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::FocusDepth.widget_id())
    );
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.system().distance_preset, 2);
    assert_eq!(shell.system().distance_label(), "5.0m");

    // Hover WakeMode & click -> cycles HeadUp -> HeadDown -> Off
    let (wx, wy) = QuickPanel::cell_center(QuickAction::WakeMode);
    shell.set_pointer_screen_pos(wx, wy, 0.016);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.system().wake_mode, WakeMode::HeadDown);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.system().wake_mode, WakeMode::Off);

    // Hover LightHome & click -> toggles light_home
    let (lx, ly) = QuickPanel::cell_center(QuickAction::LightHome);
    shell.set_pointer_screen_pos(lx, ly, 0.016);
    assert!(!shell.system().light_home);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert!(shell.system().light_home);

    // Hover OpenSettings & click -> closes panel, disables pointer, opens Settings app!
    let (sx, sy) = QuickPanel::cell_center(QuickAction::OpenSettings);
    shell.set_pointer_screen_pos(sx, sy, 0.016);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert!(!shell.quick_panel().is_open());
    assert!(!shell.pointer().enabled);
    assert_eq!(shell.active_app(), AppId::Settings);
    assert!(shell.transitions().is_page_transition());

    // Re-open QuickPanel & click SleepNow -> sleeps immediately!
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    assert!(shell.quick_panel().is_open());
    let (slx, sly) = QuickPanel::cell_center(QuickAction::SleepNow);
    shell.set_pointer_screen_pos(slx, sly, 0.016);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.quick_panel().is_open());
}

// ============================================================================
// 4. Long-Press Exit Charge Ring: Early Rebound, End Handoff, Exit App, Sleep Hub
// ============================================================================

#[test]
fn long_press_charge_ring_rebound_exit_handoff_exit_app_and_sleep_hub() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);

    // Start Nav via handoff
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    assert!(shell.system().handoff_active);
    assert_eq!(shell.active_app(), AppId::Nav);
    let _ = shell.drain_outbound();

    // --- Part A: Hold partway (0.40s < 0.85s) and release early -> spring rebound! ---
    for _ in 0..25 {
        shell.handle_input(
            ShellInput::CrownHoldProgress {
                holding: true,
                dt_s: 0.016,
            },
            &mut reg,
        );
        shell.tick(0.016, &mut reg);
    }
    let mid_prog = shell.charge_ring().display_progress();
    let mid_scale = shell.charge_ring().screen_scale();
    assert!(
        mid_prog > 0.75 && mid_prog < 0.90,
        "EaseOutCubic at ~47% should sit smoothly around 0.85 (not stalled at 96%), got {mid_prog}"
    );
    assert!(
        (LONG_PRESS_MIN_SCREEN_SCALE..0.96).contains(&mid_scale),
        "screen should gently scale toward 0.92, got {mid_scale}"
    );
    // Handoff NOT ended because released early
    assert!(shell.system().handoff_active);
    assert_eq!(shell.active_app(), AppId::Nav);

    // Release early and step spring rebound back to 0.0 / 1.0
    shell.handle_input(
        ShellInput::CrownHoldProgress {
            holding: false,
            dt_s: 0.016,
        },
        &mut reg,
    );
    for _ in 0..80 {
        shell.tick(0.016, &mut reg);
    }
    assert!(shell.charge_ring().display_progress() < 0.01);
    assert!((shell.charge_ring().screen_scale() - 1.0).abs() < 0.01);
    assert!(shell.system().handoff_active);

    // --- Part B: Hold full 0.85s while handoff_active -> ends handoff & returns to Hub! ---
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    for _ in 0..60 {
        shell.tick(0.016, &mut reg);
    }
    shell.handle_input(ShellInput::CrownLongPressEnd, &mut reg);

    assert!(!shell.system().handoff_active);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(shell.power_state(), PowerState::Active);
    let out = shell.drain_outbound();
    assert!(out.contains(&ShellOutbound::HandoffEndedByGlasses));

    // --- Part C: Open Reader (non-handoff), hold full 0.85s -> exits to Hub (no handoff msg) ---
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Reader,
        anchor: (180.0, 120.0),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Reader);
    assert!(!shell.system().handoff_active);
    let _ = shell.drain_outbound();

    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    for _ in 0..60 {
        shell.tick(0.016, &mut reg);
    }
    shell.handle_input(ShellInput::CrownLongPressEnd, &mut reg);

    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.transitions().mode(), ShellTransitionMode::CloseToHub);
    assert!(!shell.drain_outbound().contains(&ShellOutbound::HandoffEndedByGlasses));

    // --- Part D: Already on Hub, hold full 0.85s -> enters PowerState::Off sleep! ---
    for _ in 0..30 {
        shell.tick(0.016, &mut reg);
    }
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    for _ in 0..60 {
        shell.tick(0.016, &mut reg);
    }
    shell.handle_input(ShellInput::CrownLongPressEnd, &mut reg);

    assert_eq!(shell.power_state(), PowerState::Off);
    for _ in 0..30 {
        shell.tick(0.016, &mut reg);
    }
    assert!(!shell.should_power_display());
}

// ============================================================================
// 5. Ear-Touch Handoff Lifecycle: StartNav -> PauseByPhoneWake -> StopProjection
// ============================================================================

#[test]
fn handoff_start_nav_pause_by_phone_wake_and_stop_projection() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new();
    let mut backend = RecordingBackend::default();

    assert_eq!(shell.power_state(), PowerState::Off);

    // 1. StartNav: wakes directly into Active + Nav with handoff_active = true
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Nav);
    assert!(shell.system().handoff_active);
    assert!(!shell.is_handoff_paused());
    assert_eq!(shell.handoff_app(), Some(AppId::Nav));
    assert!(shell.should_power_display());

    // 2. PauseByPhoneWake: immediately sleeps glasses display (Off) while marking paused
    shell.on_system_message(
        SystemMessage::HandoffCmd(HandoffCmd::PauseByPhoneWake),
        &mut reg,
    );
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(shell.is_handoff_paused());
    assert!(shell.system().handoff_active);
    assert!(shell.phone_screen_on());

    // Settle sleep exit animation -> display physically powers down!
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&reg));

    // 3. StopProjection: clears handoff_active, resets active_app to Hub, stays Off!
    shell.on_system_message(
        SystemMessage::HandoffCmd(HandoffCmd::StopProjection),
        &mut reg,
    );
    assert!(!shell.system().handoff_active);
    assert!(!shell.is_handoff_paused());
    assert_eq!(shell.handoff_app(), None);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());

    // 4. Direct StartMusic -> StopProjection while awake returns cleanly to Hub
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartMusic), &mut reg);
    assert_eq!(shell.active_app(), AppId::Music);
    assert!(shell.system().handoff_active);
    shell.on_system_message(
        SystemMessage::HandoffCmd(HandoffCmd::StopProjection),
        &mut reg,
    );
    assert!(!shell.system().handoff_active);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(shell.power_state(), PowerState::Active);
}

// ============================================================================
// 6. DirtyTracker Power-Saving Render Gate
// ============================================================================

#[test]
fn dirty_tracker_gates_gpu_once_settled_and_wakes_immediately_on_change() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // During initial wake expand transition, needs_render() is true (~60 Hz)
    assert!(shell.needs_render(&reg));
    assert!(shell.recommended_sleep_ms() <= DirtyTracker::DEFAULT_ACTIVE_FRAME_MS);

    // Run until wake transition completes and render settled frame
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);

    // Now static & settled: needs_render() MUST be false so GPU sleeps up to 5000 ms!
    assert!(!shell.has_active_animations());
    assert!(!shell.needs_render(&reg));
    assert_eq!(shell.recommended_sleep_ms(), DirtyTracker::MAX_IDLE_SLEEP_MS);

    // Near minute boundary, recommended_sleep_ms() clamps cleanly for prompt HH:MM rollover
    shell.system_mut().second = 58;
    assert_eq!(shell.recommended_sleep_ms(), 2_000);
    shell.system_mut().second = 59;
    assert!(shell.recommended_sleep_ms() <= 1_000);
    shell.system_mut().second = 0;

    // Additional quiet ticks (not rolling a minute) still require ZERO redraws
    shell.tick(0.25, &mut reg);
    assert!(!shell.needs_render(&reg));

    // 1. State change via app input (CrownRotate updates hub_counter hash) -> flips true immediately!
    shell.handle_input(ShellInput::CrownRotate(1), &mut reg);
    assert!(shell.needs_render(&reg));
    assert_eq!(shell.recommended_sleep_ms(), 0);

    // Render that single dirty frame -> immediately returns to false!
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(!shell.needs_render(&reg));

    // 2. State change via inbound ClockSync minute tick -> flips true immediately!
    shell.on_system_message(
        SystemMessage::ClockSync(ClockSync {
            year: 2026,
            month: 12,
            day: 20,
            weekday: 7,
            hour: 18,
            minute: 48,
            second: 0,
        }),
        &mut reg,
    );
    assert!(shell.needs_render(&reg));

    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(!shell.needs_render(&reg));

    // 3. Continuous-render foreground app (Nav) keeps needs_render == true at full 60 Hz cadence
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    assert!(!shell.has_active_animations());
    assert!(shell.needs_render(&reg));
    assert_eq!(
        shell.recommended_sleep_ms(),
        DirtyTracker::DEFAULT_ACTIVE_FRAME_MS
    );
}

// ============================================================================
// 7. Additional Coverage: Cross-Page Dual Render, Toast + NodConfirm, TempleFolded, Protocol
// ============================================================================

#[test]
fn spatial_zoom_open_and_inverse_close_render_both_outgoing_and_incoming_apps() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    step_and_render(&mut shell, &mut reg, &mut backend, 25, 0.016);

    // Hub emits OpenApp { Nav, anchor } -> runs 0.30s SpatialZoom
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Nav,
        anchor: (140.0, 95.0),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Nav);
    assert_eq!(shell.transitions().mode(), ShellTransitionMode::OpenApp);
    assert!((shell.transitions().state().duration() - OPEN_APP_DURATION_S).abs() < 1e-5);

    // Mid-transition frame renders BOTH outgoing Hub and incoming Nav!
    shell.tick(0.10, &mut reg);
    reg.rendered_last_frame.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert_eq!(reg.rendered_last_frame, vec![AppId::Hub, AppId::Nav]);

    // After 0.30s settles, only Nav renders
    step_and_render(&mut shell, &mut reg, &mut backend, 20, 0.016);
    reg.rendered_last_frame.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert_eq!(reg.rendered_last_frame, vec![AppId::Nav]);

    // CloseApp triggers inverse shrink-back transition rendering BOTH incoming Hub & outgoing Nav!
    reg.pending_cmd = Some(ShellCmd::CloseApp);
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(shell.transitions().mode(), ShellTransitionMode::CloseToHub);
    assert_eq!(shell.transitions().last_launch_anchor(), (140.0, 95.0));

    shell.tick(0.10, &mut reg);
    reg.rendered_last_frame.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert_eq!(reg.rendered_last_frame, vec![AppId::Hub, AppId::Nav]);
}

#[test]
fn toast_overlay_spring_drop_nod_confirm_and_auto_dismiss() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Open Reader which opts into `allow_nod_confirm`
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Reader,
        anchor: (VIEWPORT_CX, VIEWPORT_CY),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);

    // Push incoming 0x15 Toast -> updates unread_apps & slides y: -58 -> 8
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        77,
        NotifyAppKind::Calendar,
        2000,
    )));
    assert_eq!(shell.system().unread_count, 1);
    assert_eq!(shell.system().unread_apps[0], NotifyAppKind::Calendar);
    assert!(shell.toast().is_presenting());
    assert!((shell.toast().current_y() - TOAST_HIDDEN_Y).abs() < 1e-3);

    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    assert!(
        (shell.toast().current_y() - TOAST_VISIBLE_Y).abs() < 1.5,
        "toast should settle near y=8, got {}",
        shell.toast().current_y()
    );

    // NodConfirm while toast is visible dismisses toast and does NOT deliver NodConfirm to Reader!
    reg.received_inputs.clear();
    shell.handle_input(ShellInput::NodConfirm, &mut reg);
    assert!(!shell.toast().is_presenting());
    assert_eq!(shell.toast().last_acknowledged_id(), Some(77));
    assert!(reg.received_inputs.is_empty());

    // NodConfirm when no toast is presenting routes to Reader (allow_nod_confirm == true)
    shell.handle_input(ShellInput::NodConfirm, &mut reg);
    assert_eq!(reg.received_inputs, vec![(AppId::Reader, AppInput::NodConfirm)]);

    // Verify TTL auto-dismissal & Dismiss(id)
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        88,
        NotifyAppKind::Sms,
        500,
    )));
    assert!(shell.toast().is_presenting());
    for _ in 0..80 {
        shell.tick(0.016, &mut reg);
    }
    assert!(!shell.toast().is_visible());

    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        99,
        NotifyAppKind::Lark,
        4500,
    )));
    shell.on_notify_message(NotifyMessage::Dismiss(NotificationDismiss { id: 99 }));
    assert!(!shell.toast().is_presenting());
}

#[test]
fn temple_folded_performs_immediate_hard_power_cut_and_blocks_inputs() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);

    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        5,
        NotifyAppKind::WeChat,
        4500,
    )));
    assert!(shell.should_power_display());

    // Folding temples cuts display power IMMEDIATELY (zero exit animation!)
    shell.handle_input(ShellInput::TempleFolded(true), &mut reg);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());
    assert!(!shell.needs_render(&reg));
    assert!(!shell.system().temple_open);

    // Wake gestures & crown presses ignored while folded
    shell.handle_input(ShellInput::WakeGesture, &mut reg);
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());

    // Unfolding temples allows normal WakeGesture again
    shell.handle_input(ShellInput::TempleFolded(false), &mut reg);
    assert!(shell.system().temple_open);
    shell.handle_input(ShellInput::WakeGesture, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Glance);
    assert!(shell.should_power_display());
}

#[test]
fn protocol_forwarding_settings_sync_and_outbound_commands() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let _ = shell.drain_outbound();

    // SettingsSync applies all settings and emits ApplyHardwareSetting::All
    let sync = SettingsSync {
        wake_mode: WakeMode::HeadDown,
        distance_preset: 2,
        brightness: 150,
        parallax_pct: 120,
        light_home: true,
        tap_sensitivity: 2,
        wake_angle_deg: 24,
        debug_hud: true,
    };
    shell.on_system_message(SystemMessage::SettingsSync(sync), &mut reg);
    assert_eq!(shell.settings_sync(), sync);
    assert!(
        shell
            .drain_outbound()
            .contains(&ShellOutbound::ApplyHardwareSetting(HardwareSetting::All(
                sync
            )))
    );

    // PhoneState updates battery/charging/BLE state
    shell.on_system_message(
        SystemMessage::PhoneState(PhoneState {
            battery_pct: 64,
            charging: true,
            screen_on: false,
            rssi_dbm: -58,
        }),
        &mut reg,
    );
    assert_eq!(shell.system().phone_battery_pct, 64);
    assert!(shell.system().phone_charging);
    assert!(shell.system().ble_connected);
    assert_eq!(shell.phone_rssi_dbm(), -58);

    // AppPayload forwards to background apps & queues outbound commands
    shell.on_app_payload(
        &AppPayload::Music(MusicMessage::Control(MusicControl::Next)),
        &mut reg,
    );
    shell.on_app_payload(
        &AppPayload::Reader(ReaderMessage::RequestChunk {
            book_id: 7,
            offset: 1024,
        }),
        &mut reg,
    );
    assert_eq!(reg.protocol_count, 2);
    let out = shell.drain_outbound();
    assert!(out.contains(&ShellOutbound::SendMusicControl(MusicControl::Next)));
    assert!(out.contains(&ShellOutbound::RequestReaderChunk {
        book_id: 7,
        offset: 1024,
    }));

    // Stock rollback and ReaderProgress via app commands
    reg.pending_cmd = Some(ShellCmd::UpdateSetting(SettingDelta::RequestStockRollback));
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    reg.pending_cmd = Some(ShellCmd::SendReaderProgress(ReaderProgress {
        book_id: 7,
        offset: 2048,
        progress_permille: 412,
    }));
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    let out2 = shell.drain_outbound();
    assert!(out2.contains(&ShellOutbound::RequestStockRollback));
    assert!(out2.contains(&ShellOutbound::SendReaderProgress(ReaderProgress {
        book_id: 7,
        offset: 2048,
        progress_permille: 412,
    })));
}

#[test]
fn quick_panel_crown_step_and_dual_eye_stereo_render_with_charge_ring() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Open QuickPanel and verify CrownRotate adjusts hovered tile (or steps focus if none hovered)
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    shell.set_pointer_screen_pos(bx, by, 0.016);
    let before_brightness = shell.system().brightness;
    shell.handle_input(ShellInput::CrownRotate(1), &mut reg);
    assert!(
        shell.system().brightness > before_brightness,
        "CrownRotate on hovered Brightness must increase brightness"
    );
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::Brightness.widget_id()),
        "CrownRotate on Brightness must keep Brightness hovered"
    );

    // Double-click again closes QuickPanel with spring animation
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    assert!(!shell.quick_panel().is_open());
    assert!(!shell.pointer().enabled);

    // Hold long-press briefly and render dual eyes (+1.0 Left, -1.0 Right)
    shell.handle_input(
        ShellInput::CrownHoldProgress {
            holding: true,
            dt_s: 0.30,
        },
        &mut reg,
    );
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render_eye(&mut painter, 1.0, &mut reg);
    }
    assert!((backend.eye_sign - 1.0).abs() < 1e-6);
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render_eye(&mut painter, -1.0, &mut reg);
    }
    assert!((backend.eye_sign - (-1.0)).abs() < 1e-6);
    assert!((backend.parallax_scale - 1.0).abs() < 1e-6);
    assert!(backend.arcs >= 2, "charge ring arc should render in both eyes");
    shell.finish_frame(&reg);
}

// ============================================================================
// 8. P0/P1 Regression Tests: Toast Wake from Off, Unclamped Clock, Transitions,
//    QuickPanel Crown Anchor, Smooth Sleep, Handoff Cleanup & Settings Sync
// ============================================================================

#[test]
fn toast_while_power_off_wakes_display_even_after_10us_tick() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new();
    let mut backend = RecordingBackend::default();

    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.should_power_display());

    // Inbound 0x15 notification arrives while display is Off
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        101,
        NotifyAppKind::WeChat,
        1500,
    )));
    // Firmware wake tick can be as small as ~10 us right after waking from OS_EVENT_CH!
    shell.tick(0.00001, &mut reg);

    assert!(
        shell.toast().is_visible(),
        "presenting toast must be visible on frame 0 even before y_spring moves 0.5 px"
    );
    assert!(
        shell.should_power_display(),
        "inbound toast MUST wake display from PowerState::Off after a 10 us tick"
    );
    assert!(shell.needs_render(&reg));

    // Toast drops down, presents for TTL, slides out, and then display powers back off cleanly.
    step_and_render(&mut shell, &mut reg, &mut backend, 200, 0.016);
    assert!(!shell.toast().is_visible());
    assert!(!shell.should_power_display());
}

#[test]
fn advance_clock_handles_unclamped_sleep_durations_and_calendar_rollover() {
    let mut shell = OrangeShell::new();
    shell.system_mut().year = 2024; // leap year
    shell.system_mut().month = 2;
    shell.system_mut().day = 28;
    shell.system_mut().weekday = 3; // Wed
    shell.system_mut().hour = 23;
    shell.system_mut().minute = 30;
    shell.system_mut().second = 10;

    // Sleep for 1h 2m 5.5s (3725.5 s) -> rolls across midnight onto Feb 29 (leap day)!
    shell.advance_clock(3725.5);
    assert_eq!(shell.system().year, 2024);
    assert_eq!(shell.system().month, 2);
    assert_eq!(shell.system().day, 29);
    assert_eq!(shell.system().weekday, 4); // Thu
    assert_eq!(shell.system().hour, 0);
    assert_eq!(shell.system().minute, 32);
    assert_eq!(shell.system().second, 15);
    assert_eq!(shell.uptime_secs(), 3725);

    // Remaining 0.5s carry ticks one more second cleanly
    shell.advance_clock(0.5);
    assert_eq!(shell.system().second, 16);
    assert_eq!(shell.uptime_secs(), 3726);

    // Advance 1 day from Feb 29 -> Mar 1
    shell.advance_clock(86_400.0);
    assert_eq!(shell.system().month, 3);
    assert_eq!(shell.system().day, 1);
    assert_eq!(shell.system().weekday, 5); // Fri

    // Non-finite / negative durations are safely ignored
    shell.advance_clock(-10.0);
    shell.advance_clock(f32::NAN);
    shell.advance_clock(f32::INFINITY);
    assert_eq!(shell.system().day, 1);
}

#[test]
fn charge_ring_ease_out_cubic_and_sleep_collapse_preserves_screen_scale() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Settle initial wake transition on Hub
    step_and_render(&mut shell, &mut reg, &mut backend, 25, 0.016);

    // Hold for 0.35 s: EaseOutCubic should sit around ~0.79 (visibly progressing, not 95% stalled)
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    shell.tick(0.35, &mut reg);
    let p_350ms = shell.charge_ring().display_progress();
    assert!(
        (0.72..0.84).contains(&p_350ms),
        "expected smooth EaseOutCubic progress (~0.79) at 0.35 s, got {p_350ms}"
    );

    // Complete hold to 0.85 s -> triggers SleepCollapse starting seamlessly from 0.92!
    shell.tick(0.52, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert_eq!(
        shell.transitions().mode(),
        ShellTransitionMode::SleepCollapse { shaken: false }
    );
    let frame0_scale = shell.transitions().incoming_visual_props().scale;
    assert!(
        (frame0_scale - LONG_PRESS_MIN_SCREEN_SCALE).abs() < 1e-3,
        "SleepCollapse must start from charge_ring.screen_scale() (0.92), got {frame0_scale}"
    );
    // Charge ring itself is reset so root_props doesn't double-scale
    assert!((shell.charge_ring().screen_scale() - 1.0).abs() < 1e-4);
}

#[test]
fn quick_panel_crown_rotate_anchors_imu_and_sleep_avoids_background_flash() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Establish initial head pose (15 deg yaw, -4 deg pitch)
    shell.handle_input(
        ShellInput::ImuMotion {
            yaw_deg: 15.0,
            pitch_deg: -4.0,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: 0.016,
        },
        &mut reg,
    );

    // Open Quick Panel and let open spring reach 1.0
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    step_and_render(&mut shell, &mut reg, &mut backend, 35, 0.016);
    assert!(shell.quick_panel().open_progress() > 0.98);

    // At viewport center (270, 110), pointer hovers FocusDepth (index 1); rotating crown +1
    // adjusts FocusDepth directly (1 -> 2) without pulling hover off-target!
    let before_dist = shell.system().distance_preset;
    shell.handle_input(ShellInput::CrownRotate(1), &mut reg);
    assert_eq!(shell.system().distance_preset, (before_dist + 1).min(2));
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::FocusDepth.widget_id())
    );

    // Subsequent ImuMotion at the original head pose (+ tiny noise) must keep FocusDepth hovered!
    for _ in 0..10 {
        shell.handle_input(
            ShellInput::ImuMotion {
                yaw_deg: 15.08,
                pitch_deg: -4.04,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: 0.016,
            },
            &mut reg,
        );
        shell.tick(0.016, &mut reg);
    }
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::FocusDepth.widget_id()),
        "ImuMotion must keep Quick Panel hover stable against stationary jitter"
    );

    // Activate QuickAction::SleepNow -> Quick Panel fades smoothly instead of close_immediate()
    let (slx, sly) = QuickPanel::cell_center(QuickAction::SleepNow);
    shell.set_pointer_screen_pos(slx, sly, 0.016);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.quick_panel().is_open());
    assert!(
        shell.quick_panel().is_visible(),
        "Quick Panel should fade out smoothly on SleepNow instead of close_immediate()"
    );

    // Render frame 0 and mid-collapse: background Hub label must NEVER flash 100% bright!
    for step in 0..12 {
        backend.text_draws.clear();
        {
            let mut painter = StereoPainter::new(&mut backend);
            shell.render(&mut painter, &mut reg);
        }
        for (txt, _, _, _, alpha) in &backend.text_draws {
            if txt == AppId::Hub.label() {
                assert!(
                    *alpha <= 25,
                    "background app flashed bright (alpha={alpha}) on SleepNow frame {step}"
                );
            }
        }
        shell.tick(0.016, &mut reg);
    }
}

#[test]
fn long_press_sleep_inside_quick_panel_preserves_dim_and_scale() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    step_and_render(&mut shell, &mut reg, &mut backend, 35, 0.016);
    assert!(shell.quick_panel().is_open());

    // Long-Press Sleep from inside Quick Panel
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    for _ in 0..55 {
        shell.tick(0.016, &mut reg);
    }
    assert_eq!(shell.power_state(), PowerState::Off);
    assert!(!shell.quick_panel().is_open());
    assert!(shell.quick_panel().is_visible());

    // Background app stays dimmed (<= 25 alpha) on frame 0 and collapse starts from ~0.92 scale
    backend.text_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    for (txt, _, _, _, alpha) in &backend.text_draws {
        if txt == AppId::Hub.label() {
            assert!(
                *alpha <= 25,
                "background app flashed bright (alpha={alpha}) on Long-Press Sleep inside Quick Panel"
            );
        }
    }
    assert!(shell.transitions().incoming_visual_props().scale <= 0.93);
}

#[test]
fn glance_to_active_via_open_app_and_wake_home_smoothly_exits_glance() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_glance();
    for _ in 0..25 {
        shell.tick(0.016, &mut reg);
    }
    assert!(shell.glance().progress() > 0.95);

    // StartNav promotes Glance -> Active via open_app_internal -> Glance smoothly slides out!
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Nav);
    assert!(
        shell.glance().is_visible() && shell.glance().is_animating(),
        "open_app_internal from Glance must animate Glance out instead of hide_immediate()"
    );

    // Settle, then sleep while still on Nav, wake to Glance, and trigger HandoffCmd::WakeHome
    for _ in 0..25 {
        shell.tick(0.016, &mut reg);
    }
    shell.sleep(false);
    for _ in 0..25 {
        shell.tick(0.016, &mut reg);
    }
    shell.wake_to_glance();
    for _ in 0..25 {
        shell.tick(0.016, &mut reg);
    }
    assert_eq!(shell.power_state(), PowerState::Glance);
    assert_eq!(shell.active_app(), AppId::Nav);
    assert!(shell.glance().progress() > 0.95);

    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::WakeHome), &mut reg);
    assert_eq!(shell.power_state(), PowerState::Active);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert!(
        shell.glance().is_visible() && shell.glance().is_animating(),
        "HandoffCmd::WakeHome from Glance must animate Glance out instead of hide_immediate()"
    );
}

#[test]
fn shake_sleep_and_temple_folded_clear_handoff_and_local_settings_emit_sync() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);

    // 1. ShakeSleep while handoff_active emits HandoffEndedByGlasses + GlassesStatus(handoff=false)
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    assert!(shell.system().handoff_active);
    let _ = shell.drain_outbound();

    shell.handle_input(ShellInput::ShakeSleep, &mut reg);
    assert!(!shell.system().handoff_active);
    assert_eq!(shell.handoff_app(), None);
    let out_shake = shell.drain_outbound();
    assert!(out_shake.contains(&ShellOutbound::HandoffEndedByGlasses));
    assert!(out_shake.iter().any(|ev| matches!(
        ev,
        ShellOutbound::PushGlassesStatus(st) if !st.handoff_active
    )));

    // 2. TempleFolded(true) while handoff_active emits HandoffEndedByGlasses + GlassesStatus
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartMusic), &mut reg);
    assert!(shell.system().handoff_active);
    let _ = shell.drain_outbound();

    shell.handle_input(ShellInput::TempleFolded(true), &mut reg);
    assert!(!shell.system().handoff_active);
    assert_eq!(shell.handoff_app(), None);
    let out_fold = shell.drain_outbound();
    assert!(out_fold.contains(&ShellOutbound::HandoffEndedByGlasses));
    assert!(out_fold.iter().any(|ev| matches!(
        ev,
        ShellOutbound::PushGlassesStatus(st) if !st.handoff_active && !st.worn && !st.screen_on
    )));

    // Unfold and wake for settings sync check
    shell.handle_input(ShellInput::TempleFolded(false), &mut reg);
    shell.wake_to_active(&mut reg);
    let _ = shell.drain_outbound();

    // 3. Local setting change from SettingsApp emits both ApplyHardwareSetting and SyncSettings
    reg.pending_cmd = Some(ShellCmd::UpdateSetting(SettingDelta::ToggleLightHome));
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert!(shell.system().light_home);
    let expected_sync = shell.settings_sync();
    let out_app = shell.drain_outbound();
    assert!(out_app.contains(&ShellOutbound::ApplyHardwareSetting(
        HardwareSetting::LightHome(true)
    )));
    assert!(out_app.contains(&ShellOutbound::SyncSettings(expected_sync)));

    // 4. Local setting change from Quick Panel also emits SyncSettings
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    shell.set_pointer_screen_pos(bx, by, 0.016);
    let _ = shell.drain_outbound();
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    let out_qp = shell.drain_outbound();
    assert!(out_qp.contains(&ShellOutbound::SyncSettings(shell.settings_sync())));

    // 5. Inbound SettingsSync from phone must NOT echo SyncSettings back (no BLE loop)
    let _ = shell.drain_outbound();
    shell.on_system_message(SystemMessage::SettingsSync(expected_sync), &mut reg);
    let out_inbound = shell.drain_outbound();
    assert!(!out_inbound
        .iter()
        .any(|ev| matches!(ev, ShellOutbound::SyncSettings(_))));
}

#[test]
fn toast_and_charge_ring_matte_backdrops_and_quick_panel_hold_dimming() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Open Quick Panel and settle
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    step_and_render(&mut shell, &mut reg, &mut backend, 35, 0.016);

    // 1. Pop down a Notification Toast over Quick Panel -> padded dark matte backdrop is drawn
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        202,
        NotifyAppKind::WeChat,
        4500,
    )));
    step_and_render(&mut shell, &mut reg, &mut backend, 35, 0.016);

    backend.fill_rects.clear();
    backend.text_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    let has_padded_toast_matte = backend.fill_rects.iter().any(|&(r, _, lu, alpha, d)| {
        lu == luma::BG
            && alpha >= 225
            && (d - depth::ELEVATED).abs() < 1e-3
            && r.w >= TOAST_W + 7.5
            && r.h >= TOAST_H + 7.5
    });
    assert!(
        has_padded_toast_matte,
        "Toast must render a padded dark matte backdrop on depth::ELEVATED"
    );

    // Clear toast so we isolate Long-Press Charge Ring over Quick Panel
    shell.on_notify_message(NotifyMessage::Dismiss(NotificationDismiss { id: 202 }));
    step_and_render(&mut shell, &mut reg, &mut backend, 35, 0.016);

    // 2. Hold Long-Press over open Quick Panel (0.55 s -> high progress before completion)
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    shell.tick(0.55, &mut reg);
    let p = shell.charge_ring().display_progress();
    assert!(p > 0.85);

    backend.fill_rects.clear();
    backend.fill_circles.clear();
    backend.text_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }

    // Quick Panel's center "焦距" label MUST be dimmed strongly (`<= 0.35 * 250`) during hold
    let focus_label_alpha = backend
        .text_draws
        .iter()
        .find(|(txt, ..)| txt == "焦距")
        .map(|&(_, _, _, _, a)| a)
        .expect("Quick Panel should still render dimmed behind charge ring");
    assert!(
        focus_label_alpha <= 90,
        "Quick Panel '焦距' text must dim strongly during hold, got alpha={focus_label_alpha}"
    );

    // Charge ring MUST emit a dark matte circular disk (`r >= 35 px`) and dark matte caption pill
    let has_ring_matte_disk = backend.fill_circles.iter().any(|&(_, _, r, lu, alpha, d)| {
        lu == luma::BG && alpha >= 180 && (d - depth::HOVER).abs() < 1e-3 && r >= 34.0
    });
    assert!(
        has_ring_matte_disk,
        "Charge ring must draw a dark circular matte disk on depth::HOVER"
    );

    let has_caption_matte_pill = backend.fill_rects.iter().any(|&(r, rad, lu, alpha, d)| {
        lu == luma::BG
            && alpha >= 190
            && (d - depth::HOVER).abs() < 1e-3
            && rad >= 8.0
            && r.w >= 60.0
            && r.h >= 16.0
    });
    assert!(
        has_caption_matte_pill,
        "Charge ring must draw a dark matte capsule pill behind its caption on depth::HOVER"
    );
}

#[test]
fn quick_panel_click_pulse_bounces_icon_and_converges_cleanly_with_brightness_meter() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Open Quick Panel and settle completely (hovering FocusDepth initially, so Brightness is unhovered).
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    let (fx, fy) = QuickPanel::cell_center(QuickAction::FocusDepth);
    shell.set_pointer_screen_pos(fx, fy, 1.0 / 60.0);
    step_and_render(&mut shell, &mut reg, &mut backend, 60, 1.0 / 60.0);
    assert!(shell.quick_panel().is_open());
    assert!(!shell.quick_panel().is_animating());
    assert!(!shell.needs_render(&reg));

    // Render while Brightness (index 0) is unhovered -> verify 26 px × 1.5 px luminance meter is DIM.
    let bright_cell = QuickPanel::cell_rect(QuickAction::Brightness);
    let expected_meter_y = bright_cell.bottom() + 3.0;
    let expected_fill_w =
        quick_panel::BRIGHTNESS_METER_W * (shell.system().brightness as f32 / 255.0);

    backend.stroke_lines.clear();
    backend.fill_rects.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(
        backend.stroke_lines.iter().any(|l| {
            (l.y0 - expected_meter_y).abs() < 0.2
                && (l.y1 - expected_meter_y).abs() < 0.2
                && ((l.x1 - l.x0) - quick_panel::BRIGHTNESS_METER_W).abs() < 0.2
                && (l.stroke_w - 1.0).abs() < 0.1
                && l.luma == luma::FAINT
        }),
        "expected unhovered 26 px brightness meter track hairline"
    );
    assert!(
        backend.stroke_lines.iter().any(|l| {
            (l.y0 - expected_meter_y).abs() < 0.2
                && (l.y1 - expected_meter_y).abs() < 0.2
                && ((l.x1 - l.x0) - expected_fill_w).abs() < 0.3
                && (l.stroke_w - quick_panel::BRIGHTNESS_METER_STROKE_W).abs() < 0.1
                && l.luma == luma::DIM
        }),
        "expected unhovered 1.5 px brightness meter fill proportional to sys.brightness / 255.0"
    );
    // Only the single full-viewport scrim rect is filled; zero card boxes around tiles!
    assert_eq!(backend.fill_rects.len(), 1);

    // Aim at Brightness tile and settle hover -> luminance meter brightens toward luma::BRIGHT!
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    for _ in 0..45 {
        shell.set_pointer_screen_pos(bx, by, 1.0 / 60.0);
        step_and_render(&mut shell, &mut reg, &mut backend, 1, 1.0 / 60.0);
    }
    assert!(!shell.quick_panel().is_animating());

    backend.stroke_lines.clear();
    backend.icon_sizes.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    let hovered_base_icon_sz = backend
        .icon_sizes
        .iter()
        .find_map(|&(ic, sz)| (ic == Icon::Brightness).then_some(sz))
        .expect("Brightness icon missing");
    assert!(
        backend.stroke_lines.iter().any(|l| {
            (l.y0 - l.y1).abs() < 0.1
                && l.y0 > bright_cell.bottom() + 2.0
                && l.stroke_w >= quick_panel::BRIGHTNESS_METER_STROKE_W
                && l.luma >= luma::TEXT
                && l.depth > depth::SURFACE + 2.0
        }),
        "hovered Brightness luminance meter must brighten and lift in parallax"
    );

    // Click Brightness via TempleTap (routes through QuickPanel::activate_widget) -> fires click_pulse!
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    assert_eq!(shell.quick_panel().last_clicked_index(), Some(0));
    assert!(shell.quick_panel().is_click_pulse_active());
    assert!(shell.quick_panel().is_animating());
    assert!(shell.needs_render(&reg));

    // Sample first 0.35 s (21 frames at 60 Hz): verify ~1.16x icon bounce on Brightness only!
    let mut max_pulse = 1.0f32;
    let mut max_icon_sz = hovered_base_icon_sz;
    for _ in 0..21 {
        shell.tick(1.0 / 60.0, &mut reg);
        let s = shell.quick_panel().click_pulse_scale(QuickAction::Brightness);
        if s > max_pulse {
            max_pulse = s;
        }
        assert!(
            (shell.quick_panel().click_pulse_scale(QuickAction::FocusDepth) - 1.0).abs() < 1e-6,
            "unclicked tiles must stay at 1.0 scale"
        );
        backend.icon_sizes.clear();
        {
            let mut painter = StereoPainter::new(&mut backend);
            shell.render(&mut painter, &mut reg);
        }
        if let Some(sz) = backend
            .icon_sizes
            .iter()
            .find_map(|&(ic, sz)| (ic == Icon::Brightness).then_some(sz))
            && sz > max_icon_sz
        {
            max_icon_sz = sz;
        }
    }
    assert!(
        (1.13..=1.20).contains(&max_pulse),
        "expected QuickPanel click_pulse peak around ~1.16x, got {max_pulse}"
    );
    assert!(
        max_icon_sz > hovered_base_icon_sz * 1.12,
        "expected clicked Brightness icon to bounce visibly (base={hovered_base_icon_sz}, peak={max_icon_sz})"
    );
    let at_350ms = shell.quick_panel().click_pulse_scale(QuickAction::Brightness);
    assert!(
        (at_350ms - 1.0).abs() < 0.03,
        "expected click_pulse to visually settle near 1.0 within 0.35s, got {at_350ms}"
    );

    // Advance until full spring convergence -> is_animating() == false and zero idle redraws!
    step_and_render(&mut shell, &mut reg, &mut backend, 60, 1.0 / 60.0);
    assert!(!shell.quick_panel().is_click_pulse_active());
    assert!(!shell.quick_panel().is_animating());
    assert_eq!(shell.quick_panel().last_clicked_index(), None);
    assert!(!shell.needs_render(&reg));
}

#[test]
fn debug_hud_setting_delta_sync_render_and_idle_power_gating() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Settle initial wake transition on Hub with debug_hud = false (default)
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    assert!(!shell.system().debug_hud);
    assert!(!shell.needs_render(&reg));

    // When debug_hud == false, mutating perf & IMU telemetry MUST NOT wake static idle power gate!
    {
        let sys = shell.system_mut();
        sys.fps_x10 = 512;
        sys.perf_build_us = 4_800;
        sys.perf_gpu_us = 3_600;
        sys.perf_pack_us = 4_000;
        sys.perf_scan_us = 10_700;
        sys.perf_replayed = true;
        sys.perf_atlas_hits = 1_420;
        sys.perf_atlas_misses = 24;
        sys.perf_atlas_evicts = 0;
        sys.imu_yaw_x10 = 123;
        sys.imu_pitch_x10 = -42;
        sys.battery_left_pct = 86;
    }
    // Note: battery_left_pct changed, so render once to absorb battery change, then mutate perf only
    step_and_render(&mut shell, &mut reg, &mut backend, 1, 0.016);
    assert!(!shell.needs_render(&reg));
    {
        let sys = shell.system_mut();
        sys.fps_x10 = 599;
        sys.perf_build_us = 9_200;
        sys.perf_atlas_misses = 99;
        sys.imu_yaw_x10 = -85;
        sys.imu_pitch_x10 = 45;
    }
    assert!(
        !shell.needs_render(&reg),
        "perf/IMU counters must NOT wake GPU when debug_hud == false"
    );

    // Restore exact telemetry for visual verification and open Music app
    {
        let sys = shell.system_mut();
        sys.fps_x10 = 512;
        sys.perf_build_us = 4_800;
        sys.perf_gpu_us = 3_600;
        sys.perf_pack_us = 4_000;
        sys.perf_scan_us = 10_700;
        sys.perf_replayed = true;
        sys.perf_atlas_hits = 1_420;
        sys.perf_atlas_misses = 24;
        sys.perf_atlas_evicts = 0;
        sys.imu_yaw_x10 = 123;
        sys.imu_pitch_x10 = -42;
    }
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Music,
        anchor: (VIEWPORT_CX, VIEWPORT_CY),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    let _ = shell.drain_outbound();

    // ToggleDebugHud via Settings app -> flips true, emits SyncSettings, marks dirty
    reg.pending_cmd = Some(ShellCmd::UpdateSetting(SettingDelta::ToggleDebugHud));
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert!(shell.system().debug_hud);
    assert!(shell.settings_sync().debug_hud);
    assert!(shell.needs_render(&reg));
    let out = shell.drain_outbound();
    assert!(out.contains(&ShellOutbound::SyncSettings(shell.settings_sync())));

    // Render and verify top-left pill + exact 2 ASCII-only lines drawn LAST on depth::ELEVATED
    backend.fill_rects.clear();
    backend.text_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    let last_rect = backend
        .fill_rects
        .last()
        .copied()
        .expect("debug HUD matte pill must be drawn");
    assert_eq!(last_rect.0, RectF::new(6.0, 4.0, 248.0, 26.0));
    assert!((last_rect.1 - 4.0).abs() < 1e-4);
    assert_eq!(last_rect.2, luma::BG);
    assert_eq!(last_rect.3, 180);
    assert!((last_rect.4 - depth::ELEVATED).abs() < 1e-4);

    assert!(backend.text_draws.len() >= 2);
    let l1 = &backend.text_draws[backend.text_draws.len() - 2];
    let l2 = &backend.text_draws[backend.text_draws.len() - 1];
    assert_eq!(l1.0, "51.2FPS B4.8 G3.6 P4.0 S10.7 R1");
    assert!((l1.1 - 11.0).abs() < 1e-4 && (l1.2 - 11.5).abs() < 1e-4);
    assert_eq!(l2.0, "Mus ATL 1420/24/0 IMU +12,-4 86%");
    assert!((l2.1 - 11.0).abs() < 1e-4 && (l2.2 - 23.0).abs() < 1e-4);
    assert!(l1.0.is_ascii() && l2.0.is_ascii());

    // When debug_hud == true, sub-quantization jitter does NOT wake static scenes...
    assert!(!shell.needs_render(&reg));
    shell.system_mut().perf_build_us = 4_950; // same / 500 bucket (9)
    shell.system_mut().imu_yaw_x10 = 124; // same / 5 bucket (24)
    assert!(!shell.needs_render(&reg));
    // ...while meaningful changes DO refresh the HUD!
    shell.system_mut().fps_x10 = 584;
    assert!(shell.needs_render(&reg));
    step_and_render(&mut shell, &mut reg, &mut backend, 1, 0.016);
    assert!(!shell.needs_render(&reg));

    // SetDebugHud(false) via SettingDelta disables HUD and syncs to phone
    let _ = shell.drain_outbound();
    reg.pending_cmd = Some(ShellCmd::UpdateSetting(SettingDelta::SetDebugHud(false)));
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert!(!shell.system().debug_hud);
    let out_off = shell.drain_outbound();
    assert!(out_off.contains(&ShellOutbound::SyncSettings(shell.settings_sync())));

    // Inbound SettingsSync enables debug_hud cleanly WITHOUT echoing SyncSettings back!
    let mut incoming = shell.settings_sync();
    incoming.debug_hud = true;
    shell.on_system_message(SystemMessage::SettingsSync(incoming), &mut reg);
    assert!(shell.system().debug_hud);
    let out_in = shell.drain_outbound();
    assert!(!out_in
        .iter()
        .any(|ev| matches!(ev, ShellOutbound::SyncSettings(_))));

    // Debug HUD hides cleanly during PowerState::Off sleep collapse, and appears in Glance!
    shell.sleep(false);
    backend.text_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(
        !backend.text_draws.iter().any(|(t, ..)| t.contains("FPS")),
        "Debug HUD must not render while PowerState::Off"
    );

    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    shell.wake_to_glance();
    backend.text_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(
        backend.text_draws.iter().any(|(t, ..)| t.contains("FPS")),
        "Debug HUD must render in PowerState::Glance when enabled"
    );
}

#[test]
fn long_press_and_close_app_return_to_hub_invokes_on_enter_hub() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);

    // 1. Open Music from Hub -> on_exit(Hub), on_enter(Music)
    reg.entered.clear();
    reg.exited.clear();
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Music,
        anchor: (180.0, 110.0),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Music);
    assert_eq!(reg.exited, vec![AppId::Hub]);
    assert_eq!(reg.entered, vec![AppId::Music]);

    // Long-press exit from Music -> MUST call on_exit(Music) AND on_enter(AppId::Hub)!
    reg.entered.clear();
    reg.exited.clear();
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    for _ in 0..60 {
        shell.tick(0.016, &mut reg);
    }
    shell.handle_input(ShellInput::CrownLongPressEnd, &mut reg);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(reg.exited, vec![AppId::Music]);
    assert_eq!(
        reg.entered,
        vec![AppId::Hub],
        "Long-press return to Hub MUST invoke registry.on_enter(AppId::Hub) so HubApp resets focus to Center Clock"
    );

    // 2. Handoff StartNav -> Long-press End Handoff -> MUST call on_exit(Nav) AND on_enter(AppId::Hub)!
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    assert_eq!(shell.active_app(), AppId::Nav);
    reg.entered.clear();
    reg.exited.clear();
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    for _ in 0..60 {
        shell.tick(0.016, &mut reg);
    }
    shell.handle_input(ShellInput::CrownLongPressEnd, &mut reg);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(reg.exited, vec![AppId::Nav]);
    assert_eq!(reg.entered, vec![AppId::Hub]);

    // 3. Open Settings -> ShellCmd::CloseApp -> MUST call on_exit(Settings) AND on_enter(AppId::Hub)!
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Settings,
        anchor: (360.0, 110.0),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Settings);
    reg.entered.clear();
    reg.exited.clear();
    reg.pending_cmd = Some(ShellCmd::CloseApp);
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Hub);
    assert_eq!(reg.exited, vec![AppId::Settings]);
    assert_eq!(reg.entered, vec![AppId::Hub]);
}

#[test]
fn stray_discrete_inputs_are_consumed_during_active_long_press_hold() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);

    // Open Music so discrete inputs have a clear target.
    reg.pending_cmd = Some(ShellCmd::OpenApp {
        app: AppId::Music,
        anchor: (200.0, 110.0),
    });
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(shell.active_app(), AppId::Music);
    reg.received_inputs.clear();

    // Begin holding crown -> stray inputs while charging must be consumed.
    shell.handle_input(ShellInput::CrownLongPressStart, &mut reg);
    shell.handle_input(ShellInput::CrownRotate(1), &mut reg);
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    shell.handle_input(ShellInput::TempleTap, &mut reg);
    shell.handle_input(ShellInput::NodConfirm, &mut reg);
    assert!(reg.received_inputs.is_empty());
    assert!(!shell.quick_panel().is_open());

    // Complete hold -> returns to Hub; stray inputs before release must still be consumed.
    for _ in 0..60 {
        shell.tick(0.016, &mut reg);
    }
    assert_eq!(shell.active_app(), AppId::Hub);
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    shell.handle_input(ShellInput::CrownRotate(1), &mut reg);
    assert!(reg.received_inputs.is_empty());
    assert!(!shell.quick_panel().is_open());

    // After releasing the hold, normal clicks are routed again.
    shell.handle_input(ShellInput::CrownLongPressEnd, &mut reg);
    shell.handle_input(ShellInput::CrownShortPress, &mut reg);
    assert_eq!(reg.received_inputs.len(), 1);
    assert_eq!(reg.received_inputs[0].0, AppId::Hub);
    assert!(matches!(reg.received_inputs[0].1, AppInput::CrownPress));
}

#[test]
fn toast_countdown_progress_bar_animates_smoothly_at_60hz_then_returns_to_idle() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    // Settle initial wake transition on static Hub -> zero idle redraws
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 1.0 / 60.0);
    assert!(!shell.has_active_animations());
    assert!(!shell.needs_render(&reg));
    assert_eq!(shell.recommended_sleep_ms(), DirtyTracker::MAX_IDLE_SLEEP_MS);

    // Push a 2.0 s notification toast and let its slide-in spring settle completely at TOAST_VISIBLE_Y
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        301,
        NotifyAppKind::WeChat,
        2000,
    )));
    step_and_render(&mut shell, &mut reg, &mut backend, 50, 1.0 / 60.0);

    assert!(shell.toast().is_presenting());
    assert!(
        (shell.toast().current_y() - TOAST_VISIBLE_Y).abs() < 1e-3,
        "slide-in spring should already be settled at TOAST_VISIBLE_Y, got {}",
        shell.toast().current_y()
    );
    assert!(shell.toast().remaining_s() > 1.0);

    // Even AFTER the slide-in spring has settled, the bottom countdown hairline MUST keep
    // animation active, mutate the fine-grained state hash every 60 Hz frame, stay at <=16 ms
    // sleep cadence, and shrink smoothly on every frame!
    let mut prev_hash = shell.compute_state_hash(&reg);
    let mut prev_bar_w = f32::INFINITY;
    for frame in 0..20 {
        shell.tick(1.0 / 60.0, &mut reg);
        assert!(
            shell.toast().is_animating(),
            "toast must report is_animating() == true while visibly counting down (frame {frame})"
        );
        assert!(
            shell.has_active_animations(),
            "shell must report has_active_animations() == true during countdown (frame {frame})"
        );
        let cur_hash = shell.compute_state_hash(&reg);
        assert_ne!(
            cur_hash, prev_hash,
            "state hash must invalidate on every 60 Hz frame as bar_w_q4 shrinks (frame {frame})"
        );
        prev_hash = cur_hash;
        assert!(
            shell.needs_render(&reg),
            "needs_render() must be true on every 60 Hz countdown frame (frame {frame})"
        );
        assert!(
            shell.recommended_sleep_ms() <= DirtyTracker::DEFAULT_ACTIVE_FRAME_MS,
            "recommended_sleep_ms() must stay at 60 Hz (<=16 ms) during countdown, got {}",
            shell.recommended_sleep_ms()
        );

        backend.stroke_lines.clear();
        {
            let mut painter = StereoPainter::new(&mut backend);
            shell.render(&mut painter, &mut reg);
        }
        // After rendering, recommended_sleep_ms() must stay at 16 ms (~60 Hz) for smooth pacing.
        assert_eq!(
            shell.recommended_sleep_ms(),
            DirtyTracker::DEFAULT_ACTIVE_FRAME_MS
        );
        // Bottom countdown hairline is drawn at y = TOAST_VISIBLE_Y + TOAST_H - 1.5 with luma::DIM
        let bar_line = backend
            .stroke_lines
            .iter()
            .find(|l| {
                (l.y0 - (TOAST_VISIBLE_Y + TOAST_H - 1.5)).abs() < 0.2
                    && l.luma == luma::DIM
                    && (l.depth - depth::ELEVATED).abs() < 1e-3
            })
            .expect("bottom TTL countdown hairline must be rendered");
        let bar_w = bar_line.x1 - bar_line.x0;
        assert!(
            bar_w < prev_bar_w - 0.5,
            "countdown hairline must shrink smoothly each frame (prev={prev_bar_w}, cur={bar_w})"
        );
        prev_bar_w = bar_w;
    }

    // Advance through remaining TTL + slide-out until hidden, then confirm clean return to idle!
    step_and_render(&mut shell, &mut reg, &mut backend, 140, 1.0 / 60.0);
    assert!(!shell.toast().is_visible());
    assert!(!shell.toast().is_presenting());
    assert!(!shell.toast().is_animating());
    assert!(!shell.has_active_animations());
    assert!(!shell.needs_render(&reg));
    assert_eq!(shell.recommended_sleep_ms(), DirtyTracker::MAX_IDLE_SLEEP_MS);
}

#[test]
fn toast_renders_merged_16x16_bitmap_icon_and_falls_back_when_none_or_empty() {
    let mut reg = MockRegistry::default();
    let mut shell = OrangeShell::new_active(&mut reg);
    let mut backend = RecordingBackend::default();

    step_and_render(&mut shell, &mut reg, &mut backend, 30, 1.0 / 60.0);

    // 1. Real 16x16 MSB-first monochrome bitmap with known horizontal runs:
    //    - Row 0:  0b1111_0000_0000_1111 -> 2 merged runs: [0..4), [12..16)
    //    - Row 5:  0b0011_1111_1111_1100 -> 1 merged run:  [2..14)
    //    - Row 15: 0b1000_0000_0000_0001 -> 2 single runs: [0..1), [15..16)
    //    Total: 5 merged `fill_rect` calls (instead of 22 individual pixel rects) and 0 `draw_icon`.
    let mut bits = [0u8; 32];
    bits[0] = 0xF0;
    bits[1] = 0x0F;
    bits[5 * 2] = 0x3F;
    bits[5 * 2 + 1] = 0xFC;
    bits[15 * 2] = 0x80;
    bits[15 * 2 + 1] = 0x01;

    let mut toast_with_bmp = sample_toast(401, NotifyAppKind::WeChat, 4500);
    toast_with_bmp.icon_16x16 = Some(bits);
    shell.on_notify_message(NotifyMessage::Toast(toast_with_bmp));
    step_and_render(&mut shell, &mut reg, &mut backend, 50, 1.0 / 60.0);
    assert!((shell.toast().current_y() - TOAST_VISIBLE_Y).abs() < 1e-3);

    backend.fill_rects.clear();
    backend.icon_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }

    assert!(
        backend.icon_draws.is_empty(),
        "real 16x16 bitmap icon must NOT invoke NotifyAppKind vector icon fallback"
    );

    let bmp_rects: std::vec::Vec<RectF> = backend
        .fill_rects
        .iter()
        .filter_map(|&(r, rad, lu, alpha, d)| {
            if lu == luma::BRIGHT
                && alpha == 255
                && rad.abs() < 1e-4
                && (d - depth::ELEVATED).abs() < 1e-3
            {
                Some(r)
            } else {
                None
            }
        })
        .collect();

    let pitch = TOAST_ICON_PIXEL_PITCH;
    let rect_x = VIEWPORT_CX - TOAST_W * 0.5;
    let icon_cx = rect_x + 24.0;
    let icon_cy = TOAST_VISIBLE_Y + TOAST_H * 0.5;
    let ox = icon_cx - 8.0 * pitch;
    let oy = icon_cy - 8.0 * pitch;

    let expected = [
        RectF::new(ox + 0.0 * pitch, oy + 0.0 * pitch, 4.0 * pitch, pitch),
        RectF::new(ox + 12.0 * pitch, oy + 0.0 * pitch, 4.0 * pitch, pitch),
        RectF::new(ox + 2.0 * pitch, oy + 5.0 * pitch, 12.0 * pitch, pitch),
        RectF::new(ox + 0.0 * pitch, oy + 15.0 * pitch, 1.0 * pitch, pitch),
        RectF::new(ox + 15.0 * pitch, oy + 15.0 * pitch, 1.0 * pitch, pitch),
    ];
    assert_eq!(
        bmp_rects.len(),
        expected.len(),
        "expected exactly 5 merged horizontal fill_rect runs, got {bmp_rects:?}"
    );
    for (got, exp) in bmp_rects.iter().zip(expected.iter()) {
        assert!((got.x - exp.x).abs() < 1e-3 && (got.y - exp.y).abs() < 1e-3);
        assert!((got.w - exp.w).abs() < 1e-3 && (got.h - exp.h).abs() < 1e-3);
    }

    // Mutating the 16x16 bitmap invalidates state_hash cleanly
    let hash_a = shell.compute_state_hash(&reg);
    let mut bits_b = bits;
    bits_b[2] = 0xFF;
    let mut toast_b = sample_toast(401, NotifyAppKind::WeChat, 4500);
    toast_b.icon_16x16 = Some(bits_b);
    shell.on_notify_message(NotifyMessage::Toast(toast_b));
    let hash_b = shell.compute_state_hash(&reg);
    assert_ne!(hash_a, hash_b, "changing icon_16x16 bytes must invalidate state hash");

    // 2. `icon_16x16: None` cleanly falls back to NotifyAppKind vector icon (`Icon::WeChat`)
    shell.on_notify_message(NotifyMessage::Toast(sample_toast(
        402,
        NotifyAppKind::WeChat,
        4500,
    )));
    step_and_render(&mut shell, &mut reg, &mut backend, 50, 1.0 / 60.0);

    backend.fill_rects.clear();
    backend.icon_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(
        backend.icon_draws.iter().any(|&(ic, ..)| ic == Icon::WeChat),
        "icon_16x16: None must fall back to NotifyAppKind vector icon"
    );
    assert!(
        !backend
            .fill_rects
            .iter()
            .any(|&(_, rad, lu, _, d)| lu == luma::BRIGHT && rad.abs() < 1e-4 && (d - depth::ELEVATED).abs() < 1e-3),
        "fallback vector path must not emit bitmap pixel fill_rects"
    );

    // 3. All-zero `Some([0u8; 32])` bitmap also falls back gracefully instead of drawing a blank hole
    let mut empty_bmp_toast = sample_toast(403, NotifyAppKind::Lark, 4500);
    empty_bmp_toast.icon_16x16 = Some([0u8; 32]);
    shell.on_notify_message(NotifyMessage::Toast(empty_bmp_toast));
    step_and_render(&mut shell, &mut reg, &mut backend, 50, 1.0 / 60.0);

    backend.icon_draws.clear();
    {
        let mut painter = StereoPainter::new(&mut backend);
        shell.render(&mut painter, &mut reg);
    }
    assert!(
        backend.icon_draws.iter().any(|&(ic, ..)| ic == Icon::Message),
        "all-zero icon_16x16 bitmap must fall back cleanly to NotifyAppKind vector icon"
    );
}
