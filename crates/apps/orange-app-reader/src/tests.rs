use std::cell::Cell;
use std::collections::BTreeSet;
use std::string::String as StdString;
use std::vec::Vec as StdVec;

use heapless::String as HString;
use orange_anim::DefaultAnimBank;
use orange_app_sdk::{
    AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot,
};
use orange_icons::Icon;
use orange_protocol::AppPayload;
use orange_protocol::reader::{BookMeta, BookTextChunk, ReaderMessage};
use orange_ui::{
    DirtyTracker, HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, Tilt25D,
    luma,
};

use crate::{
    BODY_FONT_PX, BOTTOM_PROGRESS_STROKE_W, BOTTOM_PROGRESS_TRACK_ALPHA, BOTTOM_PROGRESS_X0,
    BOTTOM_PROGRESS_X1, BOTTOM_PROGRESS_Y, CONTENT_W, CONTENT_X, EDGE_FADE_BOTTOM, EDGE_FADE_TOP,
    FONT_SIZE_LARGE_PX, FONT_SIZE_SMALL_PX, HUD_ALPHA_AWAKE, HUD_ALPHA_FADED, HUD_FADE_DELAY_S,
    LINE_HEIGHT, MAX_BASE_SPEED_PX_S, MIN_BASE_SPEED_PX_S, PITCH_DOWN_MAX_SPEED_PX_S,
    PITCH_UP_MAX_SPEED_PX_S, ROLL_MAX_SPEED_MULT, ROLL_REWIND_MULT, ReaderApp, ReaderHeadControl,
    ReaderMode, SAMPLE_CUE_TEXT, STANDBY_PROMPT, STANDBY_SUBTITLE, STANDBY_TITLE, TEXT_BUF_CAP,
    pitch_target_velocity, roll_target_multiplier,
};

fn hs<const N: usize>(s: &str) -> HString<N> {
    let mut out = HString::new();
    out.push_str(s).expect("string fits heapless capacity");
    out
}

fn imu_motion(pitch_deg: f32, roll_deg: f32, dt_s: f32) -> AppInput {
    AppInput::ImuMotion {
        yaw_deg: 0.0,
        pitch_deg,
        roll_deg,
        yaw_rate_dps: 0.0,
        pitch_rate_dps: 0.0,
        dt_s,
    }
}

fn hash_of(app: &ReaderApp) -> u64 {
    let mut h = StateHasher::new();
    app.state_hash(&mut h);
    h.finish()
}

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
    },
    StrokeCircle,
    StrokeArc {
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    },
    StrokeLine {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    },
    FillPoly,
    StrokePolyline,
    DrawIcon {
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        luma: u8,
        alpha: u8,
    },
    DrawText {
        text: StdString,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
    },
    DrawTextSweep,
    RadialDim,
    EdgeFade(f32, f32, f32, f32),
}

#[derive(Default)]
struct MockBackend {
    cmds: StdVec<MockCmd>,
    measure_calls: Cell<usize>,
}

impl MockBackend {
    fn new() -> Self {
        Self::default()
    }

    fn text_cmds(&self) -> impl Iterator<Item = (&str, f32, f32, u8, u8, u8, TextAlign)> {
        self.cmds.iter().filter_map(|c| match c {
            MockCmd::DrawText {
                text,
                x,
                y,
                size_px,
                luma,
                alpha,
                align,
            } => Some((text.as_str(), *x, *y, *size_px, *luma, *alpha, *align)),
            _ => None,
        })
    }

    fn rect_count(&self) -> usize {
        self.cmds
            .iter()
            .filter(|c| matches!(c, MockCmd::FillRect | MockCmd::StrokeRect))
            .count()
    }
}

impl RenderBackend for MockBackend {
    fn clear(&mut self, luma_v: u8) {
        self.cmds.push(MockCmd::Clear(luma_v));
    }

    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.cmds.push(MockCmd::SetEye(eye_sign, parallax_scale));
    }

    fn set_depth(&mut self, depth_px: f32) {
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

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma_v: u8, alpha: u8) {
        self.cmds.push(MockCmd::FillCircle {
            cx,
            cy,
            r,
            luma: luma_v,
            alpha,
        });
    }

    fn stroke_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _w: f32, _luma: u8, _alpha: u8) {
        self.cmds.push(MockCmd::StrokeCircle);
    }

    fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        luma_v: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::StrokeArc {
            cx,
            cy,
            r,
            start_rad,
            sweep_rad,
            stroke_w,
            luma: luma_v,
            alpha,
        });
    }

    fn stroke_line(
        &mut self,
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        _round_caps: bool,
        luma_v: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::StrokeLine {
            x0,
            y0,
            x1,
            y1,
            stroke_w,
            luma: luma_v,
            alpha,
        });
    }

    fn fill_poly(&mut self, _pts: &[(f32, f32)], _luma: u8, _alpha: u8) {
        self.cmds.push(MockCmd::FillPoly);
    }

    fn stroke_polyline(&mut self, _pts: &[(f32, f32)], _w: f32, _closed: bool, _l: u8, _a: u8) {
        self.cmds.push(MockCmd::StrokePolyline);
    }

    fn draw_icon(
        &mut self,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        _rot_rad: f32,
        luma_v: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::DrawIcon {
            icon,
            cx,
            cy,
            size,
            luma: luma_v,
            alpha,
        });
    }

    fn draw_text(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        luma_v: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.cmds.push(MockCmd::DrawText {
            text: StdString::from(text),
            x,
            y,
            size_px,
            luma: luma_v,
            alpha,
            align,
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
        self.measure_calls.set(self.measure_calls.get() + 1);
        let mut w = 0.0f32;
        for ch in text.chars() {
            w += crate::wrap::estimated_char_width(ch, size_px);
        }
        (w, size_px as f32)
    }

    fn apply_radial_dim(&mut self, _cx: f32, _cy: f32, _outer_r: f32, _inner: f32, _a: u8) {
        self.cmds.push(MockCmd::RadialDim);
    }

    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        self.cmds.push(MockCmd::EdgeFade(left, right, top, bottom));
    }
}

#[test]
fn default_offline_sample_wraps_cleanly_and_reports_capabilities() {
    let app = ReaderApp::new();
    assert_eq!(app.id(), AppId::Reader);
    assert!(app.is_sample());
    assert_eq!(app.title(), "《三体》");
    assert_eq!(app.chapter(), "第三章");
    assert_eq!(app.mode(), ReaderMode::PitchFollow);
    assert_eq!(app.scroll_y(), 0.0);
    assert_eq!(app.progress_permille(), 0);

    // Built-in poetic Chinese passage wraps to ~28 lines (24..=34) inside 380px sweet spot.
    let lines = app.line_count();
    assert!(
        (24..=34).contains(&lines),
        "expected ~28 wrapped lines, got {lines}"
    );
    assert!(app.max_scroll_y() > 350.0);
    for i in 0..lines {
        assert!(!app.line_text(i).unwrap().is_empty());
    }

    let caps = app.capabilities();
    assert!(!caps.imu_pointer);
    assert!(caps.uses_imu_spatial);
    assert!(!caps.allow_nod_confirm);
    assert!(!caps.continuous_render);
}

#[test]
fn pitch_follow_deadzone_zero_scroll_and_gpu_sleep() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Entering app locks the wearer's current comfortable pitch (-11.0°) on first IMU packet.
    app.on_enter(&sys);
    app.on_input(imu_motion(-11.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    assert!((app.zero_pitch_deg() - (-11.0)).abs() < 1e-4);
    assert!(app.is_in_pitch_deadzone());
    assert_eq!(app.scroll_y(), 0.0);
    assert!(!app.capabilities().continuous_render);

    let baseline_hash = hash_of(&app);

    // Move head anywhere inside comfortable [-6.0°, +3.0°] relative to -11.0° (i.e. -17.0°..-8.0°).
    for &abs_pitch in &[-17.0, -15.5, -13.0, -11.0, -9.5, -8.0] {
        app.on_input(imu_motion(abs_pitch, 1.5, 0.016), &sys, &mut anim, &mut cmds);
        app.tick(0.016, &sys, &mut anim, &mut cmds);
        assert_eq!(
            app.scroll_y(),
            0.0,
            "expected zero scroll in deadzone at abs_pitch={abs_pitch}"
        );
        assert_eq!(app.scroll_velocity(), 0.0);
        assert!(!app.capabilities().continuous_render);
        assert_eq!(
            hash_of(&app),
            baseline_hash,
            "deadzone head micro-jitter must not change state_hash"
        );
    }
    assert!(cmds.is_empty());
}

#[test]
fn pitch_follow_downward_convex_scroll_and_exponential_braking() {
    // Verify nonlinear convex velocity curve properties directly (synced 1:1 with orange-imu).
    assert_eq!(pitch_target_velocity(0.0), 0.0);
    assert_eq!(pitch_target_velocity(-6.0), 0.0);
    assert_eq!(pitch_target_velocity(3.0), 0.0);
    assert!(pitch_target_velocity(-6.6) > 0.0);
    assert!(pitch_target_velocity(3.6) < 0.0);
    assert!((pitch_target_velocity(-20.0) - PITCH_DOWN_MAX_SPEED_PX_S).abs() < 1e-4);
    assert!((pitch_target_velocity(15.0) - (-PITCH_UP_MAX_SPEED_PX_S)).abs() < 1e-4);

    let v_mild = pitch_target_velocity(-9.0);
    let v_mid = pitch_target_velocity(-14.0);
    let v_steep = pitch_target_velocity(-19.0);
    assert!(v_mild > 0.0 && v_mid > v_mild && v_steep > v_mid);
    // Strict convexity: midpoint sits strictly below linear chord between endpoints.
    assert!(
        v_mid < 0.5 * (v_mild + v_steep),
        "expected convex curve: v(-14)={v_mid} < avg({v_mild}, {v_steep})"
    );

    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    app.on_enter(&sys);
    app.on_input(imu_motion(-5.0, 0.0, 0.016), &sys, &mut anim, &mut cmds); // locks neutral = -5.0°

    // Pitch down -10° relative (-15.0° absolute) for ~1.0s -> gentle smooth downward scroll.
    for _ in 0..60 {
        app.on_input(imu_motion(-15.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
        app.tick(0.016, &sys, &mut anim, &mut cmds);
    }
    let y_after_mild = app.scroll_y();
    let v_after_mild = app.scroll_velocity();
    assert!(y_after_mild > 9.0, "expected downward scroll, got {y_after_mild}");
    assert!(v_after_mild > 11.0, "expected steady gentle velocity, got {v_after_mild}");
    assert!(app.capabilities().continuous_render);

    // Pitch further down (-18° relative = -23° absolute) -> noticeably faster scrolling!
    for _ in 0..20 {
        app.on_input(imu_motion(-23.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
        app.tick(0.016, &sys, &mut anim, &mut cmds);
    }
    let v_fast = app.scroll_velocity();
    assert!(
        v_fast > v_after_mild * 3.0,
        "deeper downward pitch should scroll significantly faster ({v_fast} vs {v_after_mild})"
    );

    // Lift head back into neutral deadzone (-5.0° absolute = 0° rel) -> exponential smooth brake!
    app.on_input(imu_motion(-5.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    let v_brake_1 = app.scroll_velocity();
    assert!(v_brake_1 > 0.0 && v_brake_1 < v_fast);

    app.on_input(imu_motion(-5.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    let v_brake_2 = app.scroll_velocity();
    assert!(v_brake_2 > 0.0 && v_brake_2 < v_brake_1);

    // Continue braking until smoothly settled to exact 0.0 and GPU sleep enabled.
    for _ in 0..90 {
        app.on_input(imu_motion(-5.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
        app.tick(0.016, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(!app.capabilities().continuous_render);

    // TempleTap in PitchFollow recalibrates neutral pitch to current posture (-14.0°).
    app.on_input(imu_motion(-14.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!((app.zero_pitch_deg() - (-14.0)).abs() < 1e-4);
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(app.is_in_pitch_deadzone());
}

#[test]
fn auto_roll_speed_level_accelerate_pause_and_rewind() {
    // Verify exact piecewise roll-to-multiplier curve.
    assert!((roll_target_multiplier(0.0) - 1.0).abs() < 1e-5);
    assert!((roll_target_multiplier(4.0) - 1.0).abs() < 1e-5);
    assert!((roll_target_multiplier(-4.0) - 1.0).abs() < 1e-5);
    assert!(roll_target_multiplier(12.0) > 1.5 && roll_target_multiplier(12.0) < ROLL_MAX_SPEED_MULT);
    assert!((roll_target_multiplier(22.0) - ROLL_MAX_SPEED_MULT).abs() < 1e-5);
    assert!((roll_target_multiplier(30.0) - ROLL_MAX_SPEED_MULT).abs() < 1e-5);
    assert!(roll_target_multiplier(-9.0) > 0.3 && roll_target_multiplier(-9.0) < 0.7);
    assert_eq!(roll_target_multiplier(-14.0), 0.0);
    assert_eq!(roll_target_multiplier(-15.5), 0.0);
    assert_eq!(roll_target_multiplier(-17.0), 0.0);
    assert!(roll_target_multiplier(-20.0) < 0.0 && roll_target_multiplier(-20.0) > ROLL_REWIND_MULT);
    assert!((roll_target_multiplier(-25.0) - ROLL_REWIND_MULT).abs() < 1e-5);

    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // CrownPress switches PitchFollow -> AutoRollSpeed, ramping scroll_velocity smoothly from 0.0.
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), ReaderMode::AutoRollSpeed);
    assert!(!app.is_paused());
    assert_eq!(
        app.scroll_velocity(),
        0.0,
        "toggling into AutoRollSpeed must ramp smoothly from 0.0 instead of snapping"
    );
    assert!(app.capabilities().continuous_render);

    // First frame ramps smoothly upward (strictly between 0 and target base speed).
    app.on_input(imu_motion(0.0, 2.0, 0.02), &sys, &mut anim, &mut cmds);
    app.tick(0.02, &sys, &mut anim, &mut cmds);
    let v_ramp_1 = app.scroll_velocity();
    assert!(
        v_ramp_1 > 0.0 && v_ramp_1 < app.base_speed_px_s() * 0.5,
        "expected gentle velocity ramp on first frame, got {v_ramp_1}"
    );

    // 1. Level head (roll = 2.0°) for 1.0s -> ramps up and settles to steady 1.0x upward scroll.
    for _ in 0..49 {
        app.on_input(imu_motion(0.0, 2.0, 0.02), &sys, &mut anim, &mut cmds);
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    assert!(
        (app.scroll_velocity() - app.base_speed_px_s()).abs() < 0.2,
        "expected velocity to converge to base speed {}, got {}",
        app.base_speed_px_s(),
        app.scroll_velocity()
    );
    let y_steady_start = app.scroll_y();
    for _ in 0..50 {
        app.on_input(imu_motion(0.0, 2.0, 0.02), &sys, &mut anim, &mut cmds);
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    let level_dist = app.scroll_y() - y_steady_start;
    assert!(
        (level_dist - app.base_speed_px_s()).abs() < 0.5,
        "expected ~{} px in 1s at steady 1.0x, got {level_dist}",
        app.base_speed_px_s()
    );

    // 2. Tilt head RIGHT (+22.0°) for 1.0s -> accelerates up to 2.6x!
    let y_before_fast = app.scroll_y();
    for _ in 0..50 {
        app.on_input(imu_motion(0.0, 22.0, 0.02), &sys, &mut anim, &mut cmds);
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    let fast_dist = app.scroll_y() - y_before_fast;
    assert!(
        app.roll_speed_multiplier() > 2.55,
        "expected ~2.6x multiplier, got {}",
        app.roll_speed_multiplier()
    );
    assert!(
        fast_dist > level_dist * 2.2,
        "right tilt should scroll >2.2x faster ({fast_dist} vs {level_dist})"
    );

    // 3. Tilt head LEFT into pause plateau (-15.5°) -> slows to 0.0x, holds steady, and sleeps GPU!
    for _ in 0..50 {
        app.on_input(imu_motion(0.0, -15.5, 0.02), &sys, &mut anim, &mut cmds);
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    assert!(app.roll_speed_multiplier().abs() < 0.01);
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(
        !app.capabilities().continuous_render,
        "roll-paused plateau (0.0x) must disable continuous_render"
    );
    let y_paused_tilt = app.scroll_y();
    for _ in 0..20 {
        app.on_input(imu_motion(0.0, -15.5, 0.02), &sys, &mut anim, &mut cmds);
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    assert!(
        (app.scroll_y() - y_paused_tilt).abs() < 0.01,
        "head tilted in -14°..-17° should pause scroll cleanly"
    );
    assert!(!app.capabilities().continuous_render);

    // 4. Tilt head further LEFT past -17° (-25.0°) -> gently rewinds at -0.35x!
    let y_before_rewind = app.scroll_y();
    for _ in 0..50 {
        app.on_input(imu_motion(0.0, -25.0, 0.02), &sys, &mut anim, &mut cmds);
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    assert!(
        app.scroll_y() < y_before_rewind - 2.0,
        "left tilt past -17° should gently rewind ({} < {})",
        app.scroll_y(),
        y_before_rewind
    );
    assert!(app.roll_speed_multiplier() < -0.32);

    // 5. TempleTap immediately toggles pause (GPU sleeps!) and smooth-ramp resume.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(app.is_paused());
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(!app.capabilities().continuous_render);

    let y_tapped_pause = app.scroll_y();
    for _ in 0..20 {
        app.tick(0.02, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(app.scroll_y(), y_tapped_pause);

    // Level head then unpause via TempleTap -> starts at 0.0 velocity and ramps smoothly!
    app.on_input(imu_motion(0.0, 0.0, 0.02), &sys, &mut anim, &mut cmds);
    app.tick(0.02, &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.is_paused());
    assert_eq!(
        app.scroll_velocity(),
        0.0,
        "TempleTap unpause must ramp velocity smoothly from 0.0"
    );
    assert!(app.capabilities().continuous_render);
    app.tick(0.02, &sys, &mut anim, &mut cmds);
    assert!(
        app.scroll_velocity() > 0.0 && app.scroll_velocity() < app.base_speed_px_s() * 0.5,
        "expected gradual velocity ramp after unpause, got {}",
        app.scroll_velocity()
    );
}

#[test]
fn crown_switches_modes_and_adjusts_scroll_and_speed() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // PitchFollow: CrownRotate queues a smooth Spring1D glide (no abrupt 22px frame-0 jump!).
    app.on_input(AppInput::CrownRotate(3), &sys, &mut anim, &mut cmds);
    assert_eq!(
        app.scroll_y(),
        0.0,
        "CrownRotate must glide smoothly via Spring1D instead of jumping instantaneously"
    );
    assert!((app.scroll_target_y() - 3.0 * LINE_HEIGHT).abs() < 1e-4);
    assert!(app.capabilities().continuous_render);

    // One frame moves partway nonlinearly.
    app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    assert!(app.scroll_y() > 0.0 && app.scroll_y() < 3.0 * LINE_HEIGHT);

    // Settle spring cleanly to exact 3.0 * LINE_HEIGHT, then GPU sleeps.
    for _ in 0..60 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert!((app.scroll_y() - 3.0 * LINE_HEIGHT).abs() < 1e-4);
    assert!(!app.capabilities().continuous_render);

    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    for _ in 0..60 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert!((app.scroll_y() - 2.0 * LINE_HEIGHT).abs() < 1e-4);

    // CrownPress -> AutoRollSpeed.
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), ReaderMode::AutoRollSpeed);

    let init_speed = app.base_speed_px_s();
    let init_y = app.scroll_y();
    app.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
    assert!(app.base_speed_px_s() > init_speed);
    assert!(app.scroll_target_y() > init_y);
    app.tick(0.05, &sys, &mut anim, &mut cmds);
    assert!(app.scroll_y() > init_y);

    // Speed clamps cleanly within [MIN_BASE_SPEED_PX_S, MAX_BASE_SPEED_PX_S].
    app.on_input(AppInput::CrownRotate(100), &sys, &mut anim, &mut cmds);
    assert_eq!(app.base_speed_px_s(), MAX_BASE_SPEED_PX_S);
    app.on_input(AppInput::CrownRotate(-200), &sys, &mut anim, &mut cmds);
    assert_eq!(app.base_speed_px_s(), MIN_BASE_SPEED_PX_S);

    // CrownPress back to PitchFollow locks current IMU pitch as neutral.
    app.on_input(imu_motion(-13.5, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), ReaderMode::PitchFollow);
    assert!((app.zero_pitch_deg() - (-13.5)).abs() < 1e-4);
    assert_eq!(app.scroll_velocity(), 0.0);
    // Let residual crown spring settle, then continuous_render must return false.
    for _ in 0..60 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert!(!app.capabilities().continuous_render);
}

#[test]
fn protocol_meta_chunk_ingestion_progress_reporting_and_prefetch() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // 1. Meta arrives -> replaces sample book & requests initial chunk at offset 0.
    let meta = AppPayload::Reader(ReaderMessage::Meta(BookMeta {
        book_id: 77,
        total_bytes: 2_400,
        cur_offset: 0,
        title: hs("《流浪地球》"),
        chapter: hs("第一章 刹车时代"),
    }));
    app.on_protocol(&meta, &sys, &mut cmds);
    assert!(!app.is_sample());
    assert_eq!(app.book_id(), 77);
    assert_eq!(app.title(), "《流浪地球》");
    assert_eq!(app.chapter(), "第一章 刹车时代");
    assert_eq!(app.line_count(), 0);
    assert!(matches!(
        cmds.first(),
        Some(ShellCmd::RequestReaderChunk {
            book_id: 77,
            offset: 0
        })
    ));
    cmds.clear();

    // Stale chunk for wrong book_id is ignored.
    let wrong_book = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
        book_id: 999,
        offset: 0,
        text: hs("不相关书籍内容"),
    }));
    app.on_protocol(&wrong_book, &sys, &mut cmds);
    assert_eq!(app.line_count(), 0);

    // 2. Feed 3 contiguous 330-byte Chinese chunks (~990 bytes total, ~16 wrapped lines).
    let unit = "　　地球发动机喷出幽蓝的等离子体光柱，将整片夜空映成无边无际的黎明。\n";
    let mut chunk_str: HString<360> = HString::new();
    for _ in 0..3 {
        chunk_str.push_str(unit).unwrap();
    }
    let chunk_bytes = chunk_str.len() as u32;
    assert!(chunk_bytes > 250 && chunk_bytes <= 360);

    for i in 0..3u32 {
        let chunk = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
            book_id: 77,
            offset: i * chunk_bytes,
            text: chunk_str.clone(),
        }));
        app.on_protocol(&chunk, &sys, &mut cmds);
    }
    let total_buffered = 3 * chunk_bytes;
    assert_eq!(app.buf_end_offset(), total_buffered);
    assert!(app.line_count() >= 12);

    // Overlapping duplicate chunk must not duplicate bytes.
    let dup = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
        book_id: 77,
        offset: chunk_bytes,
        text: chunk_str.clone(),
    }));
    app.on_protocol(&dup, &sys, &mut cmds);
    assert_eq!(app.buf_end_offset(), total_buffered);

    // 3. Scroll forward using crown -> emits throttled SendReaderProgress (>= 2%) AND RequestReaderChunk near end.
    let mut got_progress = false;
    let mut got_prefetch = false;
    let mut last_permille = 0u16;

    for _ in 0..16 {
        cmds.clear();
        app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
        app.tick(0.30, &sys, &mut anim, &mut cmds);
        for cmd in cmds.iter() {
            match cmd {
                ShellCmd::SendReaderProgress(p) => {
                    assert_eq!(p.book_id, 77);
                    assert!(p.progress_permille >= last_permille + 20);
                    last_permille = p.progress_permille;
                    got_progress = true;
                }
                ShellCmd::RequestReaderChunk { book_id, offset } => {
                    assert_eq!(*book_id, 77);
                    assert_eq!(*offset, total_buffered);
                    got_prefetch = true;
                }
                _ => {}
            }
        }
    }
    assert!(got_progress, "expected throttled SendReaderProgress emission");
    assert!(
        got_prefetch,
        "expected RequestReaderChunk prefetch when nearing end of buffered chunk"
    );

    // 4. Stream > 4 KiB of UTF-8 chunks to verify sliding-window compaction preserves UTF-8 validity!
    let mut offset = total_buffered;
    for _ in 0..18 {
        let chunk = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
            book_id: 77,
            offset,
            text: chunk_str.clone(),
        }));
        offset += chunk_bytes;
        app.on_protocol(&chunk, &sys, &mut cmds);
    }
    assert!(app.buf_start_offset() > 0, "sliding window should compact past 4 KiB");
    assert!(app.text().len() <= TEXT_BUF_CAP);
    assert!(!app.text().is_empty());
    assert!(app.line_count() > 0);
}

#[test]
fn mock_backend_renders_decardified_typography_and_both_mode_indicators() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();

    // --- 1. PitchFollow stationary inside deadzone ---
    app.on_enter(&sys);
    app.on_input(imu_motion(0.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    let mut backend = MockBackend::new();
    {
        anim.begin_frame(0.016);
        let mut painter = StereoPainter::new(&mut backend);
        app.render(&mut painter, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }

    // Zero boxed cards (`fill_rect` / `stroke_rect` == 0).
    assert_eq!(backend.rect_count(), 0, "reader UI must remain completely de-cardified");

    // Top/bottom waveguide fade applied with exact (0, 0, 38, 32).
    assert!(
        backend
            .cmds
            .contains(&MockCmd::EdgeFade(0.0, 0.0, EDGE_FADE_TOP, EDGE_FADE_BOTTOM)),
        "expected apply_edge_fade(0.0, 0.0, 38.0, 32.0)"
    );

    // Header title + chapter rendered in luma::BRIGHT, body lines in luma::TEXT at x = 80 with 22px spacing.
    assert!(
        backend
            .text_cmds()
            .any(|(t, x, _, _, l, _, _)| t == "《三体》 · 第三章" && (x - CONTENT_X).abs() < 0.5 && l == luma::BRIGHT),
        "expected minimal top header '《三体》 · 第三章' in luma::BRIGHT"
    );
    let body_ys: StdVec<f32> = backend
        .text_cmds()
        .filter(|(_, x, _, sz, l, _, _)| {
            (*x - CONTENT_X).abs() < 0.5 && *sz == BODY_FONT_PX && *l == luma::TEXT
        })
        .map(|(_, _, y, _, _, _, _)| y)
        .collect();
    assert!(body_ys.len() >= 6, "expected >= 6 visible body lines, got {}", body_ys.len());
    for pair in body_ys.windows(2) {
        assert!(
            (pair[1] - pair[0] - LINE_HEIGHT).abs() < 0.1,
            "expected 22px line height, got {} -> {}",
            pair[0],
            pair[1]
        );
    }

    // Pitch indicator is invisible when stationary inside deadzone (no vertical track at x=486).
    assert!(
        !backend
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeLine { x0, x1, .. } if (*x0 - 486.0).abs() < 1.0 && (*x1 - 486.0).abs() < 1.0)),
        "pitch-zone indicator should fade out when stationary inside deadzone"
    );

    // --- 2. PitchFollow actively pitching down -> right-margin pitch indicator appears ---
    for _ in 0..20 {
        app.on_input(imu_motion(-12.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
        anim.begin_frame(0.016);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
        backend = b;
    }
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeLine { x0, x1, .. } if (*x0 - 486.0).abs() < 1.0 && (*x1 - 486.0).abs() < 1.0)),
        "pitch-zone vertical hairline bar should appear when pitching down"
    );
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::FillCircle { cx, luma: l, .. } if (*cx - 486.0).abs() < 1.0 && *l == luma::BRIGHT)),
        "glowing pitch dot should appear on right margin"
    );

    // --- 3. AutoRollSpeed -> delicate bottom speed arc + multiplier label (dims when level, bright when tilted) ---
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    app.on_input(imu_motion(0.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);
    for _ in 0..35 {
        anim.begin_frame(0.016);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
        backend = b;
    }
    assert_eq!(backend.rect_count(), 0);
    let level_label = backend
        .text_cmds()
        .find(|(t, _, _, _, _, _, _)| *t == "1.0x")
        .expect("expected '1.0x' bottom speed multiplier when level");
    let level_alpha = level_label.5;
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeArc { sweep_rad, .. } if *sweep_rad > 0.0)),
        "expected delicate bottom speed arc in AutoRollSpeed"
    );
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::DrawIcon { icon: Icon::Play, .. })),
        "expected Play icon in AutoRollSpeed header"
    );

    // Tilt right (+22°) -> multiplier rises to 2.6x and bottom scale brightens above level alpha!
    for _ in 0..45 {
        app.on_input(imu_motion(0.0, 22.0, 0.016), &sys, &mut anim, &mut cmds);
        anim.begin_frame(0.016);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
        backend = b;
    }
    let tilted_label = backend
        .text_cmds()
        .find(|(t, _, _, _, _, _, _)| *t == "2.6x")
        .expect("expected '2.6x' multiplier when tilted right");
    assert!(
        tilted_label.5 > level_alpha + 60,
        "bottom scale should brighten when tilted ({} > {})",
        tilted_label.5,
        level_alpha
    );

    // Tap to pause -> shows Pause icon & "暂停" label.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    let mut paused_backend = MockBackend::new();
    {
        anim.begin_frame(0.016);
        let mut p = StereoPainter::new(&mut paused_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(paused_backend.text_cmds().any(|(t, _, _, _, _, _, _)| t == "暂停"));
    assert!(
        paused_backend
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::DrawIcon { icon: Icon::Pause, .. }))
    );
}

#[test]
fn cjk_wrapper_handles_mixed_scripts_kinsoku_and_chunk_first_replacement() {
    let mut lines = heapless::Vec::new();
    let sample = "RayNeoOrange OS 是一款专为双目波导眼镜设计的极简系统，支持中文与 English 混排。\n第二段开启。";
    crate::wrap::wrap_lines_estimated(sample, 160.0, 16, &mut lines);
    assert!(lines.len() >= 3);
    // Closing punctuation should not appear as the leading char of a wrapped continuation line.
    for span in lines.iter().skip(1) {
        let s = span.slice(sample);
        if let Some(first) = s.chars().next() {
            assert!(
                !matches!(first, '，' | '。'),
                "closing punctuation '{first}' leaked to start of wrapped line: {s:?}"
            );
        }
    }

    // Arriving Chunk without prior Meta seamlessly replaces offline sample.
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut cmds = ShellCmdQueue::new();
    assert!(app.is_sample());
    let chunk = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
        book_id: 5,
        offset: 0,
        text: hs("第一行实时同步文本\n第二行实时同步文本"),
    }));
    app.on_protocol(&chunk, &sys, &mut cmds);
    assert!(!app.is_sample());
    assert_eq!(app.book_id(), 5);
    assert_eq!(app.line_count(), 2);
    assert_eq!(app.line_text(0), Some("第一行实时同步文本"));
    assert_eq!(app.line_text(1), Some("第二行实时同步文本"));
}

#[test]
fn power_gating_disables_continuous_render_on_roll_pause_and_eof_or_top_clamp() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    app.on_enter(&sys);
    app.set_mode(ReaderMode::AutoRollSpeed);
    assert!(app.capabilities().continuous_render);

    // 1. Rewinding while clamped at top (scroll_y <= 0.1) must disable continuous_render.
    for _ in 0..30 {
        app.on_input(imu_motion(0.0, -25.0, 0.05), &sys, &mut anim, &mut cmds);
        app.tick(0.05, &sys, &mut anim, &mut cmds);
    }
    assert!(app.scroll_y() <= 0.1);
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(
        !app.capabilities().continuous_render,
        "AutoRollSpeed rewinding at top clamp must return continuous_render == false"
    );

    // 2. Scroll to middle, then enter roll pause plateau (-15.5°, target 0.0x) -> continuous_render == false!
    for _ in 0..30 {
        app.on_input(imu_motion(0.0, 0.0, 0.05), &sys, &mut anim, &mut cmds);
        app.tick(0.05, &sys, &mut anim, &mut cmds);
    }
    assert!(app.scroll_y() > 10.0 && app.scroll_y() < app.max_scroll_y() - 10.0);
    assert!(app.capabilities().continuous_render);

    for _ in 0..40 {
        app.on_input(imu_motion(0.0, -15.5, 0.05), &sys, &mut anim, &mut cmds);
        app.tick(0.05, &sys, &mut anim, &mut cmds);
    }
    assert_eq!(app.target_roll_multiplier(), 0.0);
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(
        !app.capabilities().continuous_render,
        "AutoRollSpeed on roll pause plateau (0.0x) must return continuous_render == false"
    );

    // 3. Scroll all the way to EOF (scroll_y >= max_scroll_y() - 0.1) -> continuous_render == false!
    for _ in 0..300 {
        app.on_input(imu_motion(0.0, 22.0, 0.05), &sys, &mut anim, &mut cmds);
        app.tick(0.05, &sys, &mut anim, &mut cmds);
    }
    assert!(
        (app.scroll_y() - app.max_scroll_y()).abs() <= 0.1,
        "expected EOF {}, got {}",
        app.max_scroll_y(),
        app.scroll_y()
    );
    assert_eq!(app.scroll_velocity(), 0.0);
    assert!(
        !app.capabilities().continuous_render,
        "AutoRollSpeed clamped at EOF must return continuous_render == false"
    );

    // Rewinding away from EOF wakes continuous_render again.
    app.on_input(imu_motion(0.0, -25.0, 0.05), &sys, &mut anim, &mut cmds);
    assert!(app.capabilities().continuous_render);
}

#[test]
fn reading_hud_auto_fades_after_3s_and_wakes_on_interaction_with_clean_clock_gating() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    app.on_enter(&sys);
    app.on_input(imu_motion(0.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);

    // Initial render: HUD awake at alpha 190, zero active animations -> static reading clock-gates!
    let mut backend = MockBackend::new();
    {
        anim.begin_frame(0.016);
        let mut p = StereoPainter::new(&mut backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(!app.is_hud_dimmed());
    assert!(
        !anim.has_active(),
        "initial static reading frame must have anim.has_active() == false"
    );
    let header_awake = backend
        .text_cmds()
        .find(|(t, _, _, _, _, _, _)| *t == "《三体》 · 第三章")
        .expect("header present");
    assert_eq!(header_awake.5, HUD_ALPHA_AWAKE);

    // Still awake just before 3.0s (e.g. 2.5s of idle ticks).
    for _ in 0..10 {
        app.tick(0.25, &sys, &mut anim, &mut cmds);
    }
    assert!(!app.is_hud_dimmed());

    // Crossing 3.0s uninterrupted reading triggers auto-fade!
    for _ in 0..3 {
        app.tick(0.25, &sys, &mut anim, &mut cmds);
    }
    assert!(HUD_FADE_DELAY_S <= 3.01 && app.is_hud_dimmed());

    // First frame after fade trigger activates the smooth fade tween.
    {
        anim.begin_frame(1.0 / 60.0);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(anim.has_active(), "fade tween must animate smoothly");

    // Advance 1.0s (> 0.65s fade duration): HUD settles at alpha 60 and anim.has_active() == false!
    for _ in 0..60 {
        anim.begin_frame(1.0 / 60.0);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
        backend = b;
    }
    let header_faded = backend
        .text_cmds()
        .find(|(t, _, _, _, _, _, _)| *t == "《三体》 · 第三章")
        .expect("header present after fade");
    assert_eq!(header_faded.5, HUD_ALPHA_FADED);
    assert!(
        !anim.has_active(),
        "completed HUD fade tween must leave anim.has_active() == false"
    );

    // DirtyTracker confirms static reading clock-gates completely after fade settles!
    let settled_hash = hash_of(&app);
    dirty.update(
        settled_hash,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();
    app.tick(0.25, &sys, &mut anim, &mut cmds);
    dirty.update(
        hash_of(&app),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    assert!(
        !dirty.needs_render(),
        "static reading after HUD auto-fade must perform zero redraws"
    );

    // Crown rotation wakes HUD smoothly back to 190 and settles cleanly!
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert!(!app.is_hud_dimmed());
    for _ in 0..60 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        anim.begin_frame(1.0 / 60.0);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
        backend = b;
    }
    let header_woken = backend
        .text_cmds()
        .find(|(t, _, _, _, _, _, _)| *t == "《三体》 · 第三章")
        .expect("header present after wake");
    assert_eq!(header_woken.5, HUD_ALPHA_AWAKE);
    assert!(!anim.has_active());
    assert!(!app.capabilities().continuous_render);

    // Re-fade, then verify TempleTap and CrownPress (mode switch) also wake HUD!
    for _ in 0..14 {
        app.tick(0.25, &sys, &mut anim, &mut cmds);
    }
    assert!(app.is_hud_dimmed());
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.is_hud_dimmed());

    for _ in 0..14 {
        app.tick(0.25, &sys, &mut anim, &mut cmds);
    }
    assert!(app.is_hud_dimmed());
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert!(!app.is_hud_dimmed());
}

#[test]
fn reader_head_control_matches_orange_imu_constants_and_curves_1_to_1() {
    let mut ctrl = ReaderHeadControl::new();
    assert!(!ctrl.is_calibrated());
    assert_eq!(ctrl.zero_pitch_deg(), 0.0);

    // 1. Pitch deadzone [-6.0°, +3.0°] strictly returns 0.0
    for &p in &[-6.0_f32, -4.5, -2.0, 0.0, 1.5, 3.0] {
        assert_eq!(ctrl.pitch_scroll_velocity(p), 0.0);
    }
    // 2. Pitch full endpoints (-20.0° -> +1.0, +15.0° -> -0.55) and quadratic convexity
    assert!((ctrl.pitch_scroll_velocity(-20.0) - 1.0).abs() < 1e-5);
    assert!((ctrl.pitch_scroll_velocity(-25.0) - 1.0).abs() < 1e-5);
    assert!((ctrl.pitch_scroll_velocity(15.0) - (-0.55)).abs() < 1e-5);
    assert!((ctrl.pitch_scroll_velocity(20.0) - (-0.55)).abs() < 1e-5);
    let mid = ctrl.pitch_scroll_velocity(-13.0); // u = 0.5 -> u^2 = 0.25
    assert!((mid - 0.25).abs() < 1e-5, "expected exact u^2 = 0.25 at -13°, got {mid}");

    // 3. calibrate_zero shifts neutral pitch cleanly
    ctrl.calibrate_zero(-8.0);
    assert!(ctrl.is_calibrated());
    assert_eq!(ctrl.pitch_scroll_velocity(-14.0), 0.0);
    assert_eq!(ctrl.pitch_scroll_velocity(-5.0), 0.0);
    assert!(ctrl.pitch_scroll_velocity(-15.0) > 0.0);
    assert!(ctrl.pitch_scroll_velocity(-4.0) < 0.0);

    // 4. Roll endpoints (+20.0° -> 2.6x, -14..-17° -> 0.0x, -24.0° -> -0.35x)
    for &r in &[-4.0_f32, -2.0, 0.0, 2.5, 4.0] {
        assert_eq!(ctrl.roll_speed_multiplier(r), 1.0);
    }
    assert!((ctrl.roll_speed_multiplier(20.0) - 2.6).abs() < 1e-5);
    assert!((ctrl.roll_speed_multiplier(12.0) - 1.8).abs() < 1e-5); // smoothstep(0.5) = 0.5 -> 1 + 0.8
    assert!((ctrl.roll_speed_multiplier(-9.0) - 0.5).abs() < 1e-5); // 1 - smoothstep(0.5) = 0.5
    assert_eq!(ctrl.roll_speed_multiplier(-14.0), 0.0);
    assert_eq!(ctrl.roll_speed_multiplier(-17.0), 0.0);
    assert!((ctrl.roll_speed_multiplier(-24.0) - (-0.35)).abs() < 1e-5);

    // 5. NaN safety
    assert_eq!(ctrl.pitch_scroll_velocity(f32::NAN), 0.0);
    assert_eq!(ctrl.roll_speed_multiplier(f32::NAN), 1.0);
}

#[test]
fn bottom_progress_hairline_tracks_reading_progress_and_hud_auto_fade() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();

    app.on_enter(&sys);
    app.on_input(imu_motion(0.0, 0.0, 0.016), &sys, &mut anim, &mut cmds);

    // Scroll partway down via crown so progress > 0.
    app.on_input(AppInput::CrownRotate(8), &sys, &mut anim, &mut cmds);
    for _ in 0..60 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let expected_prog = app.progress_01();
    assert!(expected_prog > 0.20 && expected_prog < 0.85);
    let expected_fill_x1 =
        BOTTOM_PROGRESS_X0 + (BOTTOM_PROGRESS_X1 - BOTTOM_PROGRESS_X0) * expected_prog;

    // 1. HUD awake -> faint track at alpha=40, glowing luma::BRIGHT fill at HUD_ALPHA_AWAKE (190)!
    let mut backend = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert_eq!(backend.rect_count(), 0);
    assert!(
        backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::StrokeLine {
                x0,
                y0,
                x1,
                y1,
                stroke_w,
                alpha,
                ..
            } if (*x0 - BOTTOM_PROGRESS_X0).abs() < 0.1
                && (*x1 - BOTTOM_PROGRESS_X1).abs() < 0.1
                && (*y0 - BOTTOM_PROGRESS_Y).abs() < 0.1
                && (*y1 - BOTTOM_PROGRESS_Y).abs() < 0.1
                && (*stroke_w - BOTTOM_PROGRESS_STROKE_W).abs() < 0.05
                && *alpha == BOTTOM_PROGRESS_TRACK_ALPHA
        )),
        "expected 1.5px bottom progress track spanning x=40..500 at y=214 with alpha=40"
    );
    assert!(
        backend.cmds.iter().any(|c| matches!(
            c,
            MockCmd::StrokeLine {
                x0,
                y0,
                x1,
                y1,
                stroke_w,
                luma: l,
                alpha,
            } if (*x0 - BOTTOM_PROGRESS_X0).abs() < 0.1
                && (*x1 - expected_fill_x1).abs() < 1.0
                && (*y0 - BOTTOM_PROGRESS_Y).abs() < 0.1
                && (*y1 - BOTTOM_PROGRESS_Y).abs() < 0.1
                && (*stroke_w - BOTTOM_PROGRESS_STROKE_W).abs() < 0.05
                && *l == luma::BRIGHT
                && *alpha == HUD_ALPHA_AWAKE
        )),
        "expected glowing 1.5px bottom progress fill in luma::BRIGHT at awake HUD alpha"
    );

    // 2. Uninterrupted reading > 3.0s -> HUD fades to 60 and bottom progress hairline fades smoothly too!
    for _ in 0..14 {
        app.tick(0.25, &sys, &mut anim, &mut cmds);
    }
    assert!(app.is_hud_dimmed());
    for _ in 0..60 {
        anim.begin_frame(1.0 / 60.0);
        let mut b = MockBackend::new();
        let mut p = StereoPainter::new(&mut b);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
        backend = b;
    }
    assert!(!anim.has_active());
    let faded_fill = backend
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::StrokeLine {
                x0,
                y0,
                stroke_w,
                luma: l,
                alpha,
                ..
            } if (*x0 - BOTTOM_PROGRESS_X0).abs() < 0.1
                && (*y0 - BOTTOM_PROGRESS_Y).abs() < 0.1
                && (*stroke_w - BOTTOM_PROGRESS_STROKE_W).abs() < 0.05
                && *l == luma::BRIGHT =>
            {
                Some(*alpha)
            }
            _ => None,
        })
        .expect("faded bottom progress fill missing");
    assert_eq!(faded_fill, HUD_ALPHA_FADED);

    let faded_track = backend
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::StrokeLine {
                x0,
                x1,
                y0,
                stroke_w,
                luma: l,
                alpha,
                ..
            } if (*x0 - BOTTOM_PROGRESS_X0).abs() < 0.1
                && (*x1 - BOTTOM_PROGRESS_X1).abs() < 0.1
                && (*y0 - BOTTOM_PROGRESS_Y).abs() < 0.1
                && (*stroke_w - BOTTOM_PROGRESS_STROKE_W).abs() < 0.05
                && *l == luma::SUBTLE =>
            {
                Some(*alpha)
            }
            _ => None,
        })
        .expect("faded bottom progress track missing");
    assert!(
        faded_track > 0 && faded_track < BOTTOM_PROGRESS_TRACK_ALPHA / 2,
        "bottom track alpha must dim smoothly with HUD auto-fade, got {faded_track}"
    );
}

#[test]
fn font_size_cycle_preserves_scroll_ratio_rewraps_and_keeps_power_gating_clean() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();

    assert_eq!(app.font_size_px(), BODY_FONT_PX);
    let lines_16 = app.line_count();

    // Scroll to ~50% through the passage at default 16px.
    app.on_input(AppInput::CrownRotate(10), &sys, &mut anim, &mut cmds);
    for _ in 0..60 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    let ratio_before = app.scroll_y() / app.max_scroll_y();
    assert!((0.30..=0.70).contains(&ratio_before));

    // Cycle 16 -> 18px: wraps to MORE lines, renders at 18px, preserves normalized scroll ratio!
    app.cycle_font_size();
    assert_eq!(app.font_size_px(), FONT_SIZE_LARGE_PX);
    assert!(app.line_count() > lines_16, "18px must wrap to more lines than 16px");
    let ratio_18 = app.scroll_y() / app.max_scroll_y();
    assert!(
        (ratio_18 - ratio_before).abs() < 0.02,
        "expected preserved scroll ratio at 18px ({ratio_18} vs {ratio_before})"
    );
    let mut b18 = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b18);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(b18.text_cmds().any(|(_, x, _, sz, l, _, _)| {
        (x - CONTENT_X).abs() < 0.5 && sz == FONT_SIZE_LARGE_PX && l == luma::TEXT
    }));

    // Cycle 18 -> 14px via AppInput::NodConfirm: wraps to FEWER lines, renders at 14px, preserves ratio!
    app.on_input(AppInput::NodConfirm, &sys, &mut anim, &mut cmds);
    assert_eq!(app.font_size_px(), FONT_SIZE_SMALL_PX);
    assert!(app.line_count() < lines_16, "14px must wrap to fewer lines than 16px");
    let ratio_14 = app.scroll_y() / app.max_scroll_y();
    assert!(
        (ratio_14 - ratio_before).abs() < 0.04,
        "expected preserved scroll ratio at 14px ({ratio_14} vs {ratio_before})"
    );
    let mut b14 = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b14);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(b14.text_cmds().any(|(_, x, _, sz, l, _, _)| {
        (x - CONTENT_X).abs() < 0.5 && sz == FONT_SIZE_SMALL_PX && l == luma::TEXT
    }));

    // Cycle 14 -> 16px returns cleanly to default.
    app.cycle_font_size();
    assert_eq!(app.font_size_px(), BODY_FONT_PX);
    assert_eq!(app.line_count(), lines_16);
    assert!(!app.capabilities().allow_nod_confirm);

    // CrownPress STILL toggles PitchFollow <-> AutoRollSpeed cleanly, and EOF remains power-gated!
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), ReaderMode::AutoRollSpeed);
    app.on_input(AppInput::CrownRotate(200), &sys, &mut anim, &mut cmds);
    for _ in 0..80 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    }
    assert!(!app.capabilities().continuous_render);

    // Cycling font size right at EOF keeps reader clamped at EOF with continuous_render == false!
    app.cycle_font_size();
    assert_eq!(app.font_size_px(), FONT_SIZE_LARGE_PX);
    assert!((app.scroll_y() - app.max_scroll_y()).abs() < 0.1);
    assert!(!app.capabilities().continuous_render);
}

#[test]
fn sample_mode_renders_honest_sample_cue_and_hides_it_for_real_books() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();

    app.on_enter(&sys);
    assert!(app.is_sample());

    // 1. Sample passage in PitchFollow displays the subtle footer sample cue cleanly.
    let mut b_pitch = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b_pitch);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert_eq!(b_pitch.rect_count(), 0);
    assert!(
        b_pitch
            .text_cmds()
            .any(|(t, _, _, _, l, a, align)| t == SAMPLE_CUE_TEXT
                && l == luma::DIM
                && a > 0
                && align == TextAlign::Center),
        "expected honest sample cue '{SAMPLE_CUE_TEXT}' in PitchFollow mode"
    );

    // 2. Sample passage in AutoRollSpeed keeps the cue left-aligned clear of the speed arc.
    app.set_mode(ReaderMode::AutoRollSpeed);
    let mut b_auto = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b_auto);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(
        b_auto
            .text_cmds()
            .any(|(t, x, _, _, _, a, align)| t == SAMPLE_CUE_TEXT
                && (x - BOTTOM_PROGRESS_X0).abs() < 0.5
                && a > 0
                && align == TextAlign::Left),
        "expected sample cue left-aligned clear of speed arc in AutoRollSpeed mode"
    );

    // 3. Switching to a real imported Companion book clears `is_sample` and removes the cue!
    app.on_protocol(
        &AppPayload::Reader(ReaderMessage::Meta(BookMeta {
            book_id: 42,
            total_bytes: 512,
            cur_offset: 0,
            title: hs("《沙丘》"),
            chapter: hs("第一章"),
        })),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
            book_id: 42,
            offset: 0,
            text: hs("厄拉科斯星球的沙海在暮色中微微发亮。"),
        })),
        &sys,
        &mut cmds,
    );
    assert!(!app.is_sample());

    let mut b_real = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b_real);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(
        !b_real.text_cmds().any(|(t, ..)| t == SAMPLE_CUE_TEXT),
        "real Companion book must not display the offline sample cue"
    );
}

#[test]
fn render_tight_culling_cached_layout_small_font_presets_and_unique_glyph_budget() {
    let mut app = ReaderApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();

    // All Reader typography presets must stay within GlyphAtlas small bucket (<= 22 px).
    assert!(FONT_SIZE_SMALL_PX <= 22);
    assert!(BODY_FONT_PX <= 22);
    assert!(FONT_SIZE_LARGE_PX <= 22);
    assert!(crate::HEADER_FONT_PX <= 22);
    assert!(crate::HUD_FONT_PX <= 22);

    app.on_enter(&sys);

    // Frame 1: initial layout_dirty == true triggers O(1)-probed fast rewrap once (no per-char SPI NAND reads!).
    let mut b0 = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b0);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    let first_frame_measures = b0.measure_calls.get();
    assert!(
        (1..=12).contains(&first_frame_measures),
        "expected O(1) measure_text calls on initial layout_dirty rewrap (<= 12), got {first_frame_measures}"
    );

    // Subsequent scrolling frames across all 3 font presets (16, 18, 14 px):
    // - NEVER re-run rewrap_with_backend (measure_calls <= 4 per frame!)
    // - NEVER vary font size dynamically during scroll
    // - ONLY emit body lines intersecting clip [26.0, 208.0]
    // - Keep unique visible small glyphs well inside the 315-slot small atlas!
    for &expected_sz in &[BODY_FONT_PX, FONT_SIZE_LARGE_PX, FONT_SIZE_SMALL_PX] {
        if app.font_size_px() != expected_sz {
            app.cycle_font_size();
            assert_eq!(app.font_size_px(), expected_sz);
            // Warm the single dirty rewrap frame for the newly selected font size.
            let mut warm = MockBackend::new();
            anim.begin_frame(1.0 / 60.0);
            let mut p = StereoPainter::new(&mut warm);
            app.render(&mut p, &sys, &mut anim, &mut hits);
            anim.end_frame();
        }

        let mut max_unique_body_chars = 0usize;
        let mut max_unique_total_small_glyphs = 0usize;
        let clip_top = 26.0f32;
        let clip_bot = BOTTOM_PROGRESS_Y - 6.0;
        let half_h = f32::from(expected_sz) * 0.6;

        // Sweep across the entire passage via smooth crown scroll steps.
        for step in 0..18 {
            if step > 0 {
                app.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
                for _ in 0..20 {
                    app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
                }
            }

            let mut b = MockBackend::new();
            {
                anim.begin_frame(1.0 / 60.0);
                let mut p = StereoPainter::new(&mut b);
                app.render(&mut p, &sys, &mut anim, &mut hits);
                anim.end_frame();
            }

            assert!(
                b.measure_calls.get() <= 4,
                "steady/scrolling frame @ {expected_sz}px re-measured too much ({} calls); rewrap must not run!",
                b.measure_calls.get()
            );

            let mut body_chars: BTreeSet<char> = BTreeSet::new();
            let mut all_small_keys: BTreeSet<(char, u8)> = BTreeSet::new();
            let mut drawn_body_lines = 0usize;

            for (text, x, y, sz, l, _, _) in b.text_cmds() {
                assert!(sz <= 22, "Reader text size {sz}px exceeded small atlas bucket");
                for ch in text.chars() {
                    if !matches!(ch, ' ' | '\u{00A0}' | '\u{3000}') {
                        all_small_keys.insert((ch, sz));
                    }
                }
                if (x - CONTENT_X).abs() < 0.5 && l == luma::TEXT {
                    assert_eq!(sz, expected_sz, "body font size must stay constant during scroll");
                    assert!(
                        y + half_h >= clip_top - 0.1 && y - half_h <= clip_bot + 0.1,
                        "off-screen body line drawn at y={y} outside clip [{clip_top}, {clip_bot}]"
                    );
                    drawn_body_lines += 1;
                    for ch in text.chars() {
                        if !matches!(ch, ' ' | '\u{00A0}' | '\u{3000}') {
                            body_chars.insert(ch);
                        }
                    }
                }
            }

            assert!(drawn_body_lines >= 6 && drawn_body_lines <= 10);
            max_unique_body_chars = max_unique_body_chars.max(body_chars.len());
            max_unique_total_small_glyphs = max_unique_total_small_glyphs.max(all_small_keys.len());
        }

        if expected_sz == BODY_FONT_PX {
            assert!(
                max_unique_body_chars <= 180,
                "16px visible body unique chars ({max_unique_body_chars}) exceeded 180"
            );
        }
        assert!(
            max_unique_total_small_glyphs <= 250,
            "{expected_sz}px total unique small glyphs ({max_unique_total_small_glyphs}) must stay comfortably inside 315-slot atlas"
        );
    }
}

/// Realistic proportional SourceHanSansCN / Source Sans Pro width model used to verify that
/// O(1)-probed line wrapping never overflows `CONTENT_W` on mixed CJK + proportional ASCII text.
fn source_han_char_width(ch: char, size_px: u8) -> f32 {
    let sz = f32::from(size_px.max(1));
    let units = match ch {
        '\r' | '\n' => 0.0,
        ' ' | '\u{00A0}' => 250.0,
        '\t' => 1000.0,
        'i' | 'l' | 'j' | '.' | ',' | ':' | ';' | '\'' => 260.0,
        'I' | '|' | '!' => 280.0,
        'f' | 'r' | 't' | '(' | ')' | '[' | ']' | '{' | '}' | '-' => 340.0,
        '/' | '\\' | '`' => 370.0,
        '0'..='9' => 556.0,
        'a' | 'e' | 'c' | 's' | 'v' | 'x' | 'y' | 'z' | 'k' => 510.0,
        'b' | 'd' | 'g' | 'h' | 'n' | 'o' | 'p' | 'q' | 'u' => 565.0,
        'A'..='Z' if !matches!(ch, 'I' | 'M' | 'W') => 695.0,
        'm' | 'M' => 845.0,
        'w' => 755.0,
        'W' => 880.0,
        '@' => 900.0,
        '%' => 835.0,
        '&' => 670.0,
        c if c.is_ascii() => 540.0,
        '·' => 500.0,
        _ => 1000.0,
    };
    sz * (units / 1000.0)
}

#[derive(Default)]
struct ProportionalFontBackend {
    measure_calls: Cell<usize>,
}

impl RenderBackend for ProportionalFontBackend {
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
    fn stroke_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _w: f32, _luma: u8, _alpha: u8) {}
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
    fn stroke_polyline(&mut self, _pts: &[(f32, f32)], _w: f32, _closed: bool, _l: u8, _a: u8) {}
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
        self.measure_calls.set(self.measure_calls.get() + 1);
        let mut w = 0.0f32;
        for ch in text.chars() {
            w += source_han_char_width(ch, size_px);
        }
        (w, f32::from(size_px))
    }
    fn apply_radial_dim(&mut self, _cx: f32, _cy: f32, _outer_r: f32, _inner: f32, _a: u8) {}
    fn apply_edge_fade(&mut self, _left: f32, _right: f32, _top: f32, _bottom: f32) {}
}

#[test]
fn fast_rewrap_uses_o1_measure_text_calls_for_long_cjk_and_ascii_passage() {
    let mut app = ReaderApp::new_standby();
    let sys = SystemSnapshot {
        font_ready: true,
        ..SystemSnapshot::default()
    };
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();

    // Stream a ~2.2 KiB mixed Chinese + full-variety ASCII passage (> 550 CJK chars + ASCII!).
    app.on_protocol(
        &AppPayload::Reader(ReaderMessage::Meta(BookMeta {
            book_id: 108,
            total_bytes: 4096,
            cur_offset: 0,
            title: hs("《深空巡航日志与遥远星海观测全集》"),
            chapter: hs("Chapter 12 · 2026 轨道跃迁"),
        })),
        &sys,
        &mut cmds,
    );
    cmds.clear();

    let para_a = "　　星舰 RayNeo-X3 在 2026 年完成了第 42 次轨道校准，主控屏幕亮起幽绿波导微光：Signal=98.6%, Δv=142.5m/s，所有航道参数全部锁定。远方银河如一条静默的河流，缓缓横贯黑暗深空。\n";
    let para_b = "　　“如果光年之外存在回声，那一定是某位守望者写下的注脚。”日志编号 LOG_07/A-Z (WWW@orbit.io) 记录着每一次微小的脉冲波动，字里行间透出沉静与克制。\n";
    let mut offset = 0u32;
    for i in 0..10u32 {
        let s = if (i & 1) == 0 { para_a } else { para_b };
        let chunk = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
            book_id: 108,
            offset,
            text: hs(s),
        }));
        offset += s.len() as u32;
        app.on_protocol(&chunk, &sys, &mut cmds);
    }

    let cjk_count = app
        .text()
        .chars()
        .filter(|&c| crate::wrap::is_cjk_breakable(c))
        .count();
    let ascii_count = app.text().chars().filter(char::is_ascii).count();
    assert!(
        cjk_count >= 500,
        "test passage must have >= 500 CJK chars, got {cjk_count}"
    );
    assert!(
        ascii_count >= 150,
        "test passage must include rich ASCII mix, got {ascii_count}"
    );

    // Frame 1 cold wrap on proportional SourceHanSansCN metrics: O(1) measure_text calls (<= 20)!
    let mut b1 = ProportionalFontBackend::default();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b1);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    let frame1_calls = b1.measure_calls.get();
    assert!(
        frame1_calls <= 20,
        "wrapping {cjk_count} CJK + {ascii_count} ASCII chars must invoke measure_text O(1) times (<= 20), got {frame1_calls}"
    );
    assert!(app.line_count() >= 25);

    // Verify EVERY wrapped line fits cleanly inside CONTENT_W across all 3 font presets (16, 18, 14 px)!
    for &expected_sz in &[BODY_FONT_PX, FONT_SIZE_LARGE_PX, FONT_SIZE_SMALL_PX] {
        if app.font_size_px() != expected_sz {
            app.cycle_font_size();
            let mut bf = ProportionalFontBackend::default();
            anim.begin_frame(1.0 / 60.0);
            let mut p = StereoPainter::new(&mut bf);
            app.render(&mut p, &sys, &mut anim, &mut hits);
            anim.end_frame();
            assert!(
                bf.measure_calls.get() <= 20,
                "font-size rewrap @ {expected_sz}px must invoke measure_text <= 20 times, got {}",
                bf.measure_calls.get()
            );
        }

        for idx in 0..app.line_count() {
            let line = app.line_text(idx).unwrap();
            let actual_w: f32 = line
                .chars()
                .map(|ch| source_han_char_width(ch, expected_sz))
                .sum();
            let ends_with_closing = line.chars().last().is_some_and(|c| {
                matches!(
                    c,
                    '，' | '。' | '！' | '？' | '、' | '；' | '：' | '）' | '】' | '》' | '」'
                        | '』' | '”' | '’' | '…' | '—' | ',' | '.' | '!' | '?' | ';' | ':' | ')'
                        | ']'
                )
            });
            let max_allowed = if ends_with_closing {
                CONTENT_W + 4.0
            } else {
                CONTENT_W + 0.5
            };
            assert!(
                actual_w <= max_allowed,
                "wrapped line {idx} @ {expected_sz}px overflowed column ({actual_w:.1} > {max_allowed:.1}): {line:?}"
            );
        }
    }

    // Frame 2 steady render must NOT re-wrap (`<= 4` measure_text calls).
    let mut b2 = ProportionalFontBackend::default();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b2);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(
        b2.measure_calls.get() <= 4,
        "steady frame must not re-wrap, got {} measure_text calls",
        b2.measure_calls.get()
    );

    // Appending another chunk at the same font size reuses cached ASCII probes (<= 8 calls)!
    let extra = AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
        book_id: 108,
        offset,
        text: hs(para_a),
    }));
    app.on_protocol(&extra, &sys, &mut cmds);
    let mut b3 = ProportionalFontBackend::default();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b3);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(
        b3.measure_calls.get() <= 4,
        "incremental chunk rewrap at same font size should reuse cached probes (<= 4), got {}",
        b3.measure_calls.get()
    );
}

#[test]
fn new_standby_starts_clean_without_fake_novel_and_transitions_on_legado_sync() {
    let mut app = ReaderApp::new_standby();
    let sys = SystemSnapshot {
        font_ready: true,
        ..SystemSnapshot::default()
    };
    let mut anim = DefaultAnimBank::new();
    let mut hits: HitTable<32> = HitTable::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    // 1. Standby starts completely clean: no fake offline sample novel, zero idle wakeups.
    assert!(app.is_standby());
    assert!(!app.is_sample());
    assert_eq!(app.title(), STANDBY_TITLE);
    assert!(app.chapter().is_empty());
    assert!(app.text().is_empty());
    assert_eq!(app.line_count(), 0);
    assert_eq!(app.progress_permille(), 0);
    let caps = app.capabilities();
    assert!(!caps.continuous_render);
    assert!(!caps.uses_imu_spatial);
    assert!(!caps.imu_pointer);
    assert!(!caps.allow_nod_confirm);

    // Entering, receiving controls, and ticking in standby stays rock-steady with zero ShellCmds.
    app.on_enter(&sys);
    let standby_hash = hash_of(&app);
    dirty.update(standby_hash, false, app.capabilities().continuous_render);
    dirty.mark_rendered();

    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::CrownRotate(2), &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::NodConfirm, &sys, &mut anim, &mut cmds);
    app.on_input(imu_motion(-15.0, 12.0, 0.05), &sys, &mut anim, &mut cmds);
    for _ in 0..20 {
        app.tick(0.25, &sys, &mut anim, &mut cmds);
    }
    assert!(app.is_standby());
    assert!(cmds.is_empty(), "standby must not emit spurious BLE commands");
    assert_eq!(hash_of(&app), standby_hash);
    dirty.update(
        hash_of(&app),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    assert!(
        !dirty.needs_render(),
        "standby must clock-gate with zero redraws"
    );

    // 2. Render standby: crisp Chinese Legado prompt, zero cards, zero fake novel chapters, zero measure_text!
    let mut b_standby = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b_standby);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert_eq!(b_standby.rect_count(), 0);
    assert!(!anim.has_active());
    assert_eq!(b_standby.measure_calls.get(), 0);
    assert!(
        b_standby
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::DrawIcon { icon: Icon::AppReader, .. }))
    );
    assert!(b_standby.text_cmds().any(|(t, ..)| t == STANDBY_TITLE));
    assert!(b_standby.text_cmds().any(|(t, ..)| t == STANDBY_PROMPT));
    assert!(b_standby.text_cmds().any(|(t, ..)| t == STANDBY_SUBTITLE));
    assert!(
        !b_standby
            .text_cmds()
            .any(|(t, ..)| t.contains("三体") || t.contains("第三章") || t == SAMPLE_CUE_TEXT),
        "standby must never display fake offline sample novel text"
    );

    // 3. Legado Meta arrives -> leaves standby, requests initial chunk, enables head control!
    app.on_protocol(
        &AppPayload::Reader(ReaderMessage::Meta(BookMeta {
            book_id: 901,
            total_bytes: 1_500,
            cur_offset: 0,
            title: hs("《诡秘之主》"),
            chapter: hs("第一章 绯红"),
        })),
        &sys,
        &mut cmds,
    );
    assert!(!app.is_standby());
    assert!(!app.is_sample());
    assert_eq!(app.book_id(), 901);
    assert_eq!(app.title(), "《诡秘之主》");
    assert_eq!(app.chapter(), "第一章 绯红");
    assert!(app.capabilities().uses_imu_spatial);
    assert_ne!(hash_of(&app), standby_hash);
    assert!(matches!(
        cmds.first(),
        Some(ShellCmd::RequestReaderChunk {
            book_id: 901,
            offset: 0
        })
    ));
    cmds.clear();

    // 4. Legado Chunk arrives -> renders real synced chapters cleanly with zero sample cue!
    app.on_protocol(
        &AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
            book_id: 901,
            offset: 0,
            text: hs("　　痛！好痛！头好痛！\n　　光怪陆离满是低语的梦境迅速破碎，熟睡中的周明瑞只觉脑袋抽痛异常，仿佛被人用棒子狠狠抡了一下。\n"),
        })),
        &sys,
        &mut cmds,
    );
    assert!(app.line_count() >= 3);

    let mut b_active = MockBackend::new();
    {
        anim.begin_frame(1.0 / 60.0);
        let mut p = StereoPainter::new(&mut b_active);
        app.render(&mut p, &sys, &mut anim, &mut hits);
        anim.end_frame();
    }
    assert!(b_active.measure_calls.get() <= 12);
    assert!(
        b_active
            .text_cmds()
            .any(|(t, ..)| t == "《诡秘之主》 · 第一章 绯红")
    );
    assert!(
        b_active
            .text_cmds()
            .any(|(t, ..)| t.contains("痛！好痛！"))
    );
    assert!(
        !b_active
            .text_cmds()
            .any(|(t, ..)| t == STANDBY_PROMPT || t == SAMPLE_CUE_TEXT)
    );

    // 5. Chunk-first arrival directly on a fresh standby instance also transitions cleanly!
    let mut app_chunk_first = ReaderApp::new_standby();
    assert!(app_chunk_first.is_standby());
    app_chunk_first.on_protocol(
        &AppPayload::Reader(ReaderMessage::Chunk(BookTextChunk {
            book_id: 902,
            offset: 0,
            text: hs("第一行贴耳流转章节内容\n第二行贴耳流转章节内容"),
        })),
        &sys,
        &mut cmds,
    );
    assert!(!app_chunk_first.is_standby());
    assert!(!app_chunk_first.is_sample());
    assert_eq!(app_chunk_first.book_id(), 902);
    assert_eq!(app_chunk_first.line_count(), 2);
}
