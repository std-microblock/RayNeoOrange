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

#[derive(Default)]
struct RecordingBackend {
    clears: usize,
    text_draws: std::vec::Vec<(std::string::String, f32, f32, f32, u8)>,
    icon_draws: std::vec::Vec<(Icon, f32, f32, f32, u8)>,
    radial_dims: std::vec::Vec<(f32, f32, f32, f32, f32)>,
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
        self.arcs += 1;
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
        icon: Icon,
        cx: f32,
        cy: f32,
        _size: f32,
        _rot_rad: f32,
        _luma: u8,
        alpha: u8,
    ) {
        self.icon_draws.push((icon, cx, cy, self.cur_depth, alpha));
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

    // Aim head via IMU motion onto Brightness cell (center ~(120, 76.5) -> dyaw=-8.3 deg, dpitch=-3.0 deg)
    let (bx, by) = QuickPanel::cell_center(QuickAction::Brightness);
    let target_yaw = (bx - VIEWPORT_CX) / orange_ui::ImuPointer::DEFAULT_YAW_PX_PER_DEG;
    let target_pitch = (by - VIEWPORT_CY) / orange_ui::ImuPointer::DEFAULT_PITCH_PX_PER_DEG;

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
    assert!(mid_prog > 0.75, "EaseOutExpo at ~47% should exceed 0.75, got {mid_prog}");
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

    // Now static & settled: needs_render() MUST be false so GPU sleeps!
    assert!(!shell.has_active_animations());
    assert!(!shell.needs_render(&reg));
    assert_eq!(shell.recommended_sleep_ms(), DirtyTracker::DEFAULT_IDLE_SLEEP_MS);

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

    // 3. Continuous-render foreground app (Nav) keeps needs_render == true at 30 Hz cadence
    shell.on_system_message(SystemMessage::HandoffCmd(HandoffCmd::StartNav), &mut reg);
    step_and_render(&mut shell, &mut reg, &mut backend, 30, 0.016);
    assert!(!shell.has_active_animations());
    assert!(shell.needs_render(&reg));
    assert_eq!(
        shell.recommended_sleep_ms(),
        DirtyTracker::DEFAULT_CONTINUOUS_FRAME_MS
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

    // Open QuickPanel and step via CrownRotate
    shell.handle_input(ShellInput::CrownDoubleClick, &mut reg);
    shell.handle_input(ShellInput::CrownRotate(1), &mut reg);
    assert_eq!(
        shell.pointer().hovered(),
        Some(QuickAction::FocusDepth.widget_id())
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
