use std::string::String as StdString;
use std::vec::Vec as StdVec;

use orange_anim::DefaultAnimBank;
use orange_app_sdk::{
    AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot,
};
use orange_icons::Icon;
use orange_ui::{
    HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, Tilt25D, VIEWPORT_CX,
    VIEWPORT_CY, depth, luma,
};

use crate::{CLOCK_NODE_INDEX, HUB_NODES, HubApp, wrap_deg_180};

#[derive(Debug, Clone, PartialEq)]
enum MockCmd {
    Clear(u8),
    SetEye(f32, f32),
    SetDepth(f32),
    SetClip(Option<RectF>),
    SetTilt(Tilt25D),
    FillRect,
    StrokeRect,
    FillLinearGradRect,
    FillCircle {
        cx: f32,
        cy: f32,
        r: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    StrokeCircle {
        cx: f32,
        cy: f32,
        r: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    StrokeArc,
    StrokeLine {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    FillPoly,
    StrokePolyline {
        pts: StdVec<(f32, f32)>,
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    DrawIcon {
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    DrawText {
        text: StdString,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
        depth: f32,
    },
    DrawTextSweep,
    RadialDim,
    EdgeFade(f32, f32, f32, f32),
}

#[derive(Default)]
struct MockBackend {
    cmds: StdVec<MockCmd>,
    current_depth: f32,
}

impl MockBackend {
    fn new() -> Self {
        Self::default()
    }

    fn has_any_card_rect(&self) -> bool {
        self.cmds.iter().any(|c| {
            matches!(
                c,
                MockCmd::FillRect | MockCmd::StrokeRect | MockCmd::FillLinearGradRect
            )
        })
    }

    fn find_icon(&self, target: Icon) -> Option<(f32, f32, f32, u8, u8, f32)> {
        self.cmds.iter().find_map(|c| match *c {
            MockCmd::DrawIcon {
                icon,
                cx,
                cy,
                size,
                luma,
                alpha,
                depth,
            } if icon == target => Some((cx, cy, size, luma, alpha, depth)),
            _ => None,
        })
    }

    fn has_text(&self, needle: &str) -> bool {
        self.cmds
            .iter()
            .any(|c| matches!(c, MockCmd::DrawText { text, .. } if text == needle))
    }

    fn text_cmd(&self, needle: &str) -> Option<(u8, u8, u8, f32)> {
        self.cmds.iter().find_map(|c| match c {
            MockCmd::DrawText {
                text,
                size_px,
                luma,
                alpha,
                depth,
                ..
            } if text == needle => Some((*size_px, *luma, *alpha, *depth)),
            _ => None,
        })
    }
}

impl RenderBackend for MockBackend {
    fn clear(&mut self, luma: u8) {
        self.cmds.push(MockCmd::Clear(luma));
    }

    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.cmds.push(MockCmd::SetEye(eye_sign, parallax_scale));
    }

    fn set_depth(&mut self, depth_px: f32) {
        self.current_depth = depth_px;
        self.cmds.push(MockCmd::SetDepth(depth_px));
    }

    fn set_clip(&mut self, clip: Option<RectF>) {
        self.cmds.push(MockCmd::SetClip(clip));
    }

    fn set_tilt(&mut self, tilt: Tilt25D) {
        self.cmds.push(MockCmd::SetTilt(tilt));
    }

    fn fill_rect(&mut self, _r: RectF, _radius: f32, _luma: u8, _alpha: u8) {
        self.cmds.push(MockCmd::FillRect);
    }

    fn stroke_rect(&mut self, _r: RectF, _radius: f32, _stroke_w: f32, _luma: u8, _alpha: u8) {
        self.cmds.push(MockCmd::StrokeRect);
    }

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
        self.cmds.push(MockCmd::FillLinearGradRect);
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        self.cmds.push(MockCmd::FillCircle {
            cx,
            cy,
            r,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32, luma: u8, alpha: u8) {
        self.cmds.push(MockCmd::StrokeCircle {
            cx,
            cy,
            r,
            stroke_w,
            luma,
            alpha,
            depth: self.current_depth,
        });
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
        self.cmds.push(MockCmd::StrokeArc);
    }

    fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        _stroke_w: f32,
        _round_caps: bool,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::StrokeLine {
            x0,
            y0,
            x1,
            y1,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn fill_poly(&mut self, _pts: &[(f32, f32)], _luma: u8, _alpha: u8) {
        self.cmds.push(MockCmd::FillPoly);
    }

    fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::StrokePolyline {
            pts: pts.to_vec(),
            stroke_w,
            closed,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn draw_icon(
        &mut self,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        _rot_rad: f32,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::DrawIcon {
            icon,
            cx,
            cy,
            size,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn draw_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.cmds.push(MockCmd::DrawText {
            text: StdString::from(text),
            x,
            y,
            size_px,
            luma,
            alpha,
            align,
            depth: self.current_depth,
        });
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
        self.cmds.push(MockCmd::DrawTextSweep);
    }

    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        (text.chars().count() as f32 * (size_px as f32) * 0.55, size_px as f32)
    }

    fn apply_radial_dim(
        &mut self,
        _cx: f32,
        _cy: f32,
        _outer_r: f32,
        _inner_factor: f32,
        _alpha: u8,
    ) {
        self.cmds.push(MockCmd::RadialDim);
    }

    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        self.cmds.push(MockCmd::EdgeFade(left, right, top, bottom));
    }
}

fn compute_hash(hub: &HubApp) -> u64 {
    let mut hasher = StateHasher::new();
    hub.state_hash(&mut hasher);
    hasher.finish()
}

fn settle_frames(
    hub: &mut HubApp,
    sys: &SystemSnapshot,
    anim: &mut DefaultAnimBank,
    frames: usize,
) -> MockBackend {
    let mut cmds = ShellCmdQueue::new();
    let mut backend = MockBackend::new();
    let mut hits = HitTable::<32>::new();
    for _ in 0..frames {
        anim.begin_frame(1.0 / 60.0);
        hub.tick(1.0 / 60.0, sys, anim, &mut cmds);
        backend = MockBackend::new();
        hits.clear();
        let mut painter = StereoPainter::new(&mut backend);
        hub.render(&mut painter, sys, anim, &mut hits);
        anim.end_frame();
    }
    backend
}

#[test]
fn capabilities_idle_power_saving_and_active_transition() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    assert_eq!(hub.id(), AppId::Hub);
    let cap_idle = hub.capabilities();
    assert!(!cap_idle.imu_pointer);
    assert!(cap_idle.uses_imu_spatial);
    assert!(!cap_idle.continuous_render);
    assert!(cap_idle.allow_nod_confirm);

    // Crown step activates spatial camera spring -> continuous_render flips true.
    hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert!(hub.capabilities().continuous_render);

    // After settling, continuous_render returns to false for zero idle power drain.
    for _ in 0..150 {
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert!(!hub.capabilities().continuous_render);
    assert!(!hub.camera().is_active());
}

#[test]
fn crown_cycles_through_clock_and_all_four_apps_both_directions() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    let expected_apps = [
        None,
        Some(AppId::Nav),
        Some(AppId::Music),
        Some(AppId::Reader),
        Some(AppId::Settings),
    ];

    // Forward full loop + wrap back to Center Clock
    for (idx, &expected_app) in expected_apps.iter().enumerate() {
        assert_eq!(hub.focused_index(), idx);
        assert_eq!(hub.focused_app(), expected_app);

        for _ in 0..140 {
            hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        }
        let (px, py) = hub.camera().pan();
        let node = HUB_NODES[idx];
        assert!((px - node.world_x).abs() < 0.05);
        assert!((py - node.world_y).abs() < 0.05);

        hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    }
    assert_eq!(hub.focused_index(), CLOCK_NODE_INDEX);
    assert_eq!(hub.focused_app(), None);

    // Reverse step wraps from Clock (0) -> Settings (4) -> Reader (3)
    hub.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert_eq!(hub.focused_app(), Some(AppId::Settings));
    hub.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert_eq!(hub.focused_app(), Some(AppId::Reader));
}

#[test]
fn confirm_launches_all_four_apps_and_recenters_clock() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();

    let targets = [
        (AppId::Nav, AppInput::CrownPress),
        (AppId::Music, AppInput::TempleTap),
        (AppId::Reader, AppInput::NodConfirm),
        (AppId::Settings, AppInput::CrownPress),
    ];

    for (expected_app, trigger) in targets {
        let mut cmds = ShellCmdQueue::new();
        hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        assert_eq!(hub.focused_app(), Some(expected_app));
        assert!(cmds.is_empty());

        let expected_anchor = hub.projected_node_anchor(hub.focused_index());
        // Before camera settles, anchor is the live off-center projected icon coordinate!
        assert!(
            (expected_anchor.0 - VIEWPORT_CX).abs() > 20.0
                || (expected_anchor.1 - VIEWPORT_CY).abs() > 20.0,
            "expected off-center live icon anchor before pan settles, got {expected_anchor:?}"
        );

        hub.on_input(trigger, &sys, &mut anim, &mut cmds);
        assert_eq!(cmds.len(), 1);
        match &cmds[0] {
            ShellCmd::OpenApp { app, anchor } => {
                assert_eq!(*app, expected_app);
                assert!((anchor.0 - expected_anchor.0).abs() < 1e-4);
                assert!((anchor.1 - expected_anchor.1).abs() < 1e-4);
            }
            other => panic!("expected OpenApp, got {:?}", other),
        }
    }

    // Wrap back to Center Clock; displace camera slightly and confirm -> smoothly recenters (no OpenApp).
    let mut cmds = ShellCmdQueue::new();
    hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(hub.focused_app(), None);
    hub.camera_mut().snap_to(24.0, -14.0);

    hub.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(cmds.is_empty(), "confirming clock must not launch an app");
    assert_eq!(hub.camera().target(), (0.0, 0.0));

    for _ in 0..140 {
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let (px, py) = hub.camera().pan();
    assert!(px.abs() < 0.01 && py.abs() < 0.01);
}

#[test]
fn imu_spatial_pan_and_magnetic_focus_snap() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Pan head near Nav (-148, -48): head left (+9.6° yaw -> -134.4 px), head up (+4.0° pitch -> -40.0 px).
    // First fast head swing, then head slows down -> magnetic snap locks to exact (-148, -48)!
    for _ in 0..12 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: 9.6,
                pitch_deg: 4.0,
                roll_deg: 0.0,
                yaw_rate_dps: 32.0,
                pitch_rate_dps: 10.0,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(hub.focused_app(), Some(AppId::Nav));

    // Head slows down near Nav -> magnetic lock pulls cleanly to (-148.0, -48.0) and settles!
    for _ in 0..130 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: 9.6,
                pitch_deg: 4.0,
                roll_deg: 0.0,
                yaw_rate_dps: 1.5,
                pitch_rate_dps: 0.5,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }

    let (px, py) = hub.camera().pan();
    assert!((px - (-148.0)).abs() < 0.05, "expected snap to -148, got {}", px);
    assert!((py - (-48.0)).abs() < 0.05, "expected snap to -48, got {}", py);
    assert!(!hub.capabilities().continuous_render, "settled magnetic snap must sleep GPU");

    // Launching via NodConfirm after IMU magnetic focus opens Nav!
    hub.on_input(AppInput::NodConfirm, &sys, &mut anim, &mut cmds);
    assert!(matches!(
        cmds.first(),
        Some(ShellCmd::OpenApp {
            app: AppId::Nav,
            anchor: (x, y),
        }) if (*x - VIEWPORT_CX).abs() < 0.01 && (*y - VIEWPORT_CY).abs() < 0.01
    ));

    // Crown rotation while IMU streams steady head pose must not be yanked back by steady IMU.
    cmds.clear();
    hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(hub.focused_app(), Some(AppId::Music));
    for _ in 0..130 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: 9.6,
                pitch_deg: 4.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.2,
                pitch_rate_dps: 0.1,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(hub.focused_app(), Some(AppId::Music));
    let (mx, my) = hub.camera().pan();
    assert!((mx - 148.0).abs() < 0.05 && (my - (-48.0)).abs() < 0.05);
}

#[test]
fn state_hash_is_stable_when_idle_and_sensitive_to_visible_changes() {
    let mut hub = HubApp::new();
    let mut sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    hub.on_enter(&sys);
    let h0 = compute_hash(&hub);

    // Idle ticks & second changes must NOT alter state_hash (zero idle wakeups).
    for sec in 1..60 {
        sys.second = sec;
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        assert_eq!(compute_hash(&hub), h0);
    }

    // Minute tick changes hash.
    sys.minute = (sys.minute + 1) % 60;
    hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    let h_min = compute_hash(&hub);
    assert_ne!(h_min, h0);

    // Toggling light_home changes hash.
    sys.light_home = true;
    hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    let h_light = compute_hash(&hub);
    assert_ne!(h_light, h_min);

    // Updating live nav hint changes hash.
    let _ = sys.live_nav_hint.push_str("前方200m右转");
    hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    let h_hint = compute_hash(&hub);
    assert_ne!(h_hint, h_light);

    // Changing focused index + panning camera changes hash.
    hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    let h_pan = compute_hash(&hub);
    assert_ne!(h_pan, h_hint);
}

#[test]
fn render_decardified_center_clock_and_focused_app_with_mock_backend() {
    let mut hub = HubApp::new();
    let mut sys = SystemSnapshot::default();
    let _ = sys.live_nav_hint.push_str("左转进入深南大道 · 180m");
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    hub.on_enter(&sys);
    let rest_frame = settle_frames(&mut hub, &sys, &mut anim, 5);

    // Strictly de-cardified: ZERO filled/stroked rectangular card boxes!
    assert!(!rest_frame.has_any_card_rect(), "Hub must never draw card rectangles");

    // Center clock typography + Chinese date + optional live hint rendered cleanly.
    assert!(rest_frame.has_text("18"));
    assert!(rest_frame.has_text(":"));
    assert!(rest_frame.has_text("47"));
    assert!(rest_frame.has_text("周日 · 12月20日"));
    assert!(rest_frame.has_text("左转进入深南大道 · 180m"));

    // All 4 surrounding OS Apps rendered as floating vector icons + Chinese labels.
    assert!(rest_frame.has_text("导航"));
    assert!(rest_frame.has_text("QQ音乐"));
    assert!(rest_frame.has_text("阅读"));
    assert!(rest_frame.has_text("设置"));

    let (_, _, nav_rest_size, nav_rest_luma, _, nav_rest_depth) = rest_frame
        .find_icon(Icon::AppNav)
        .expect("Nav icon must render");
    assert!(rest_frame.find_icon(Icon::AppMusic).is_some());
    assert!(rest_frame.find_icon(Icon::AppReader).is_some());
    assert!(rest_frame.find_icon(Icon::AppSettings).is_some());

    // Final command is waveguide edge fade (52, 52, 20, 18).
    assert_eq!(
        rest_frame.cmds.last(),
        Some(&MockCmd::EdgeFade(52.0, 52.0, 20.0, 18.0))
    );

    // Focus AppId::Settings (step -1 from Clock -> index 4) and settle springs.
    hub.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert_eq!(hub.focused_app(), Some(AppId::Settings));
    let focus_frame = settle_frames(&mut hub, &sys, &mut anim, 140);

    assert!(!focus_frame.has_any_card_rect(), "Focused app must still be borderless");

    let (sx, sy, set_focus_size, set_focus_luma, _, set_focus_depth) = focus_frame
        .find_icon(Icon::AppSettings)
        .expect("Settings icon must render at focus");

    // Focused icon sits at optical center, scaled up (0.82 -> 1.18), lifted in parallax (2.0 -> 5.5), brightened (110 -> 255).
    assert!((sx - VIEWPORT_CX).abs() < 1.0);
    assert!((sy - VIEWPORT_CY).abs() < 12.0);
    assert!(
        set_focus_size > nav_rest_size * 1.35,
        "focused icon ({}) should scale up vs resting ({})",
        set_focus_size,
        nav_rest_size
    );
    assert_eq!(nav_rest_luma, 110);
    assert_eq!(set_focus_luma, luma::BRIGHT);
    assert!(nav_rest_depth <= depth::SURFACE);
    assert!((set_focus_depth - 5.5).abs() < 0.1);

    // Optical halo ring + 4 minimal corner focus brackets + subtitle hint revealed on focus.
    assert!(
        focus_frame
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeCircle { alpha, .. } if *alpha > 80)),
        "focused app should reveal delicate optical halo ring"
    );
    let bracket_strokes = focus_frame
        .cmds
        .iter()
        .filter(|c| matches!(c, MockCmd::StrokePolyline { pts, alpha, .. } if pts.len() == 3 && *alpha > 80))
        .count();
    assert_eq!(bracket_strokes, 4, "expected 4 corner L-brackets from draw_center_focus_brackets");
    assert!(focus_frame.has_text("显示 · 交互 · 系统"));
    assert_eq!(
        focus_frame.cmds.last(),
        Some(&MockCmd::EdgeFade(52.0, 52.0, 20.0, 18.0))
    );
}

#[test]
fn light_home_keeps_surrounding_icons_very_faint_until_crown_or_head_turn() {
    let mut hub = HubApp::new();
    let mut sys = SystemSnapshot {
        light_home: true,
        ..SystemSnapshot::default()
    };
    let _ = sys.live_music_hint.push_str("七里香 · 周杰伦");
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    hub.on_enter(&sys);
    let airy_frame = settle_frames(&mut hub, &sys, &mut anim, 10);

    // Center clock & date remain bright and crisp; surrounding icons stay whisper-faint.
    let (_, clock_luma, clock_alpha, _) = airy_frame
        .text_cmd("18")
        .expect("clock hours must be rendered");
    assert_eq!(clock_luma, luma::BRIGHT);
    assert_eq!(clock_alpha, 255);
    assert!(airy_frame.has_text("周日 · 12月20日"));
    assert!(
        airy_frame.has_text("七里香 · 周杰伦"),
        "active live music hint must remain visible under the resting light_home clock"
    );
    assert!(
        !airy_frame.has_text("导航"),
        "airy light_home suppresses resting app labels until head turn or crown"
    );

    let (_, _, _, _, faint_alpha, _) = airy_frame
        .find_icon(Icon::AppNav)
        .expect("faint peripheral icon presence");
    assert!(
        faint_alpha < 35,
        "surrounding icon alpha ({}) should be very faint in light_home",
        faint_alpha
    );

    // Rotating crown immediately wakes the constellation and shows focused app + live subtitle!
    hub.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
    assert_eq!(hub.focused_app(), Some(AppId::Music));
    let crown_frame = settle_frames(&mut hub, &sys, &mut anim, 140);
    let (_, _, _, music_luma, music_alpha, _) = crown_frame
        .find_icon(Icon::AppMusic)
        .expect("focused Music icon after crown reveal");
    assert_eq!(music_luma, luma::BRIGHT);
    assert!(music_alpha > 200);
    assert!(crown_frame.has_text("QQ音乐"));
    assert!(crown_frame.has_text("七里香 · 周杰伦"));

    // Return to clock so light_home fades icons back down, then wake via IMU head turn!
    hub.recenter_to_clock();
    let recentered_frame = settle_frames(&mut hub, &sys, &mut anim, 140);
    let (_, _, _, _, recentered_alpha, _) = recentered_frame
        .find_icon(Icon::AppNav)
        .expect("faint icon after returning to light_home clock");
    assert!(recentered_alpha < 35);

    for _ in 0..90 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: 6.5,
                pitch_deg: 2.0,
                roll_deg: 0.0,
                yaw_rate_dps: 18.0,
                pitch_rate_dps: 4.0,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        let _ = settle_frames(&mut hub, &sys, &mut anim, 1);
    }
    let revealed_frame = settle_frames(&mut hub, &sys, &mut anim, 30);
    let (_, _, _, _, revealed_alpha, _) = revealed_frame
        .find_icon(Icon::AppNav)
        .expect("revealed Nav icon");
    assert!(
        revealed_alpha > 150,
        "head turn must reveal surrounding icons (got alpha={})",
        revealed_alpha
    );
    assert!(revealed_frame.has_text("导航"));
}

#[test]
fn crown_hold_pose_wraps_yaw_across_180_deg_without_camera_jump() {
    assert!((wrap_deg_180(0.0)).abs() < 1e-5);
    assert!((wrap_deg_180(-179.9 - 179.8) - 0.3).abs() < 1e-4);
    assert!((wrap_deg_180(179.8 - (-179.9)) - (-0.3)).abs() < 1e-4);
    assert!((wrap_deg_180(540.0) - 180.0).abs() < 1e-4);
    assert_eq!(wrap_deg_180(f32::NAN), 0.0);

    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Establish initial IMU pose right near +180° boundary, then step via crown to Music (+148, -48).
    hub.on_input(
        AppInput::ImuMotion {
            yaw_deg: 179.8,
            pitch_deg: 0.0,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: 1.0 / 60.0,
        },
        &sys,
        &mut anim,
        &mut cmds,
    );
    assert!(hub.focus_app(AppId::Music));
    assert_eq!(hub.focused_app(), Some(AppId::Music));
    for _ in 0..140 {
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let (settled_x, settled_y) = hub.camera().pan();
    assert!((settled_x - 148.0).abs() < 0.05 && (settled_y - (-48.0)).abs() < 0.05);

    // Micro-tremor (+0.3°) crossing +179.8° -> -179.9° MUST stay inside crown_hold_pose!
    for _ in 0..30 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: -179.9,
                pitch_deg: 0.0,
                roll_deg: 0.0,
                yaw_rate_dps: 1.0,
                pitch_rate_dps: 0.0,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(
        hub.focused_app(),
        Some(AppId::Music),
        "crossing ±180° with 0.3° tremor must not break crown_hold_pose"
    );
    let (hold_x, hold_y) = hub.camera().pan();
    assert!(
        (hold_x - 148.0).abs() < 0.1 && (hold_y - (-48.0)).abs() < 0.1,
        "camera must not jump when yaw wraps across ±180°, got ({hold_x}, {hold_y})"
    );

    // Intentional +2.5° left turn across ±180° (179.8° -> -177.7°) pans smoothly leftward off Music (+148)
    // without jumping to either opposite wall!
    hub.on_input(
        AppInput::ImuMotion {
            yaw_deg: -177.7,
            pitch_deg: 0.0,
            roll_deg: 0.0,
            yaw_rate_dps: 18.0,
            pitch_rate_dps: 0.0,
            dt_s: 1.0 / 60.0,
        },
        &sys,
        &mut anim,
        &mut cmds,
    );
    let (tx, _) = hub.camera().target();
    assert!(
        (105.0..140.0).contains(&tx),
        "post-breakout +2.5° left pan across ±180° must move smoothly leftward off Music (~125), got tx={tx}"
    );
}

#[test]
fn clock_colon_stays_crisp_and_uniform_without_frozen_dimming_and_focus_glow_renders() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    hub.on_enter(&sys);

    // Advance arbitrary frames that previously would leave `cos(colon_phase)` frozen dim.
    for _ in 0..105 {
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let frame = settle_frames(&mut hub, &sys, &mut anim, 1);
    let (_, hh_luma, hh_alpha, _) = frame.text_cmd("18").expect("hour text missing");
    let (_, colon_luma, colon_alpha, _) = frame.text_cmd(":").expect("colon text missing");
    assert_eq!(colon_luma, hh_luma, "colon luminance must match clock digits");
    assert_eq!(colon_alpha, hh_alpha, "colon alpha must stay crisp (255)");
    assert_eq!(colon_alpha, 255);

    // Focusing an app reveals minimal focus glow underline & dot (still zero card rects).
    hub.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    let focus_frame = settle_frames(&mut hub, &sys, &mut anim, 140);
    assert!(!focus_frame.has_any_card_rect());
    assert!(
        focus_frame.cmds.iter().any(|c| matches!(
            c,
            MockCmd::StrokeLine {
                luma: luma::BRIGHT,
                alpha,
                depth: d,
                ..
            } if *alpha > 100 && (*d - 5.5).abs() < 0.1
        )),
        "focused app should display subtle minimal focus glow underline"
    );
    assert!(
        focus_frame.cmds.iter().any(|c| matches!(
            c,
            MockCmd::FillCircle {
                luma: luma::BRIGHT,
                alpha,
                depth: d,
                ..
            } if *alpha > 150 && (*d - 5.5).abs() < 0.1
        )),
        "focused app should display subtle minimal focus glow dot"
    );
}

#[test]
fn hub_virtual_screen_wall_reanchoring_moves_back_immediately() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    hub.on_enter(&sys);

    // Slam head hard LEFT (+70° yaw) and UP (+4° pitch) far past the left Hub boundary (-164 px).
    for deg in 1..=70 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: deg as f32,
                pitch_deg: 4.0,
                roll_deg: 0.0,
                yaw_rate_dps: 45.0,
                pitch_rate_dps: 0.0,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(hub.focused_app(), Some(AppId::Nav));
    let (wall_tx, _) = hub.camera().target();
    assert!(wall_tx <= -147.0, "expected camera clamped near Nav/left wall, got {wall_tx}");

    // Immediately turn head RIGHT by -5° (+70° -> +65°): camera MUST move substantially right
    // off Nav toward Center Clock instead of staying stuck until returning near 0°!
    for step in 1..=5 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: 70.0 - (step as f32),
                pitch_deg: 4.0,
                roll_deg: 0.0,
                yaw_rate_dps: -35.0,
                pitch_rate_dps: 0.0,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let (rev_tx, _) = hub.camera().target();
    assert!(
        rev_tx > -115.0,
        "reversing -5° right off left wall must immediately pan right off Nav, got rev_tx={rev_tx}"
    );
}

#[test]
fn on_enter_resets_focus_to_center_clock_and_targets_origin() {
    let mut hub = HubApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Establish an IMU pose and focus Music (+148, -48) as if the user opened Music from Hub.
    hub.on_input(
        AppInput::ImuMotion {
            yaw_deg: 10.0,
            pitch_deg: -3.0,
            roll_deg: 0.0,
            yaw_rate_dps: 0.0,
            pitch_rate_dps: 0.0,
            dt_s: 1.0 / 60.0,
        },
        &sys,
        &mut anim,
        &mut cmds,
    );
    assert!(hub.focus_app(AppId::Music));
    assert_eq!(hub.focused_app(), Some(AppId::Music));
    for _ in 0..140 {
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let (pre_x, pre_y) = hub.camera().pan();
    assert!((pre_x - 148.0).abs() < 0.05 && (pre_y - (-48.0)).abs() < 0.05);

    // Returning to Hub via long-press invokes `on_enter`: MUST reset focus to Center Clock (0, 0).
    hub.on_exit();
    hub.on_enter(&sys);
    assert_eq!(hub.focused_index(), CLOCK_NODE_INDEX);
    assert_eq!(hub.focused_app(), None);
    assert_eq!(hub.camera().target(), (0.0, 0.0));

    // An immediate accidental tap or nod right after returning home must NOT re-open Music!
    cmds.clear();
    hub.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    hub.on_input(AppInput::NodConfirm, &sys, &mut anim, &mut cmds);
    assert!(
        cmds.is_empty(),
        "accidental tap/nod after returning to Hub must not re-open an app, got {cmds:?}"
    );

    // Steady IMU pose after re-entry must stay locked to (0, 0) rather than yanking back to Music.
    for _ in 0..140 {
        hub.on_input(
            AppInput::ImuMotion {
                yaw_deg: 10.0,
                pitch_deg: -3.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.1,
                pitch_rate_dps: 0.1,
                dt_s: 1.0 / 60.0,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
        hub.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(hub.focused_index(), CLOCK_NODE_INDEX);
    let (px, py) = hub.camera().pan();
    assert!(px.abs() < 0.05 && py.abs() < 0.05, "expected settled origin, got ({px}, {py})");
}

#[test]
fn light_home_displays_live_music_hint_immediately_at_rest() {
    let mut hub = HubApp::new();
    let mut sys = SystemSnapshot {
        light_home: true,
        ..SystemSnapshot::default()
    };
    let _ = sys.live_music_hint.push_str("♪ 晴天 - 周杰伦");
    let mut anim = DefaultAnimBank::new();

    hub.on_enter(&sys);
    // Zero head movement and zero crown rotation: resting immediately on Center Clock.
    let frame = settle_frames(&mut hub, &sys, &mut anim, 1);

    assert!(
        frame.has_text("♪ 晴天 - 周杰伦"),
        "live music hint must render immediately at rest even when light_home == true"
    );
    assert!(
        frame.find_icon(Icon::MusicNote).is_some(),
        "live music note icon must render beside hint at rest in light_home"
    );
    // Surrounding app icons still remain whisper-faint until head turn or crown rotation.
    let (_, _, _, _, nav_alpha, _) = frame
        .find_icon(Icon::AppNav)
        .expect("faint surrounding icon present");
    assert!(nav_alpha < 35, "surrounding icons must stay faint, got {nav_alpha}");
    assert!(!frame.has_text("导航"));
}
