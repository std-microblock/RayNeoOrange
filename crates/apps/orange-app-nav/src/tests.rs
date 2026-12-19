use std::string::String as StdString;
use std::vec::Vec as StdVec;

use heapless::{String, Vec};
use orange_anim::DefaultAnimBank;
use orange_app_sdk::{AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot};
use orange_icons::Icon;
use orange_protocol::AppPayload;
use orange_protocol::nav::{
    BuildingFootprint, Maneuver, NavDisplayMode, NavMessage, NavSummary, NavVectorFrame, PoiLabel,
    RoutePoint,
};
use orange_ui::{
    DirtyTracker, HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, Tilt25D,
    VIEWPORT_H, VIEWPORT_W, depth,
};

use crate::proj::{Camera3D, NEAR_CLIP_Z, sort_boxes_back_to_front};
use crate::{NavApp, NavSource};

#[derive(Debug, Clone)]
#[allow(dead_code)]
enum DrawCmd {
    Clear(u8),
    SetEye(f32, f32),
    SetDepth(f32),
    SetClip(Option<RectF>),
    FillRect {
        r: RectF,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    StrokeRect {
        r: RectF,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    FillLinearGradRect {
        r: RectF,
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
        depth: f32,
    },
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
    StrokeArc {
        cx: f32,
        cy: f32,
        r: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    StrokeLine {
        x0: f32,
        y0: f32,
        x1: f32,
        y1: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    FillPoly {
        pts: StdVec<(f32, f32)>,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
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
        rot_rad: f32,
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
    EdgeFade(f32, f32, f32, f32),
}

#[derive(Default)]
struct MockBackend {
    cmds: StdVec<DrawCmd>,
    current_depth: f32,
}

impl MockBackend {
    fn new() -> Self {
        Self::default()
    }

    fn assert_all_finite(&self) {
        for cmd in &self.cmds {
            match cmd {
                DrawCmd::FillRect { r, depth, .. }
                | DrawCmd::StrokeRect { r, depth, .. }
                | DrawCmd::FillLinearGradRect { r, depth, .. } => {
                    assert!(
                        r.x.is_finite()
                            && r.y.is_finite()
                            && r.w.is_finite()
                            && r.h.is_finite()
                            && depth.is_finite(),
                        "non-finite rect cmd: {cmd:?}"
                    );
                }
                DrawCmd::StrokeLine {
                    x0,
                    y0,
                    x1,
                    y1,
                    stroke_w,
                    depth,
                    ..
                } => {
                    assert!(
                        x0.is_finite()
                            && y0.is_finite()
                            && x1.is_finite()
                            && y1.is_finite()
                            && stroke_w.is_finite()
                            && depth.is_finite(),
                        "non-finite line cmd: {cmd:?}"
                    );
                }
                DrawCmd::FillPoly { pts, depth, .. }
                | DrawCmd::StrokePolyline { pts, depth, .. } => {
                    assert!(depth.is_finite());
                    for &(x, y) in pts {
                        assert!(x.is_finite() && y.is_finite(), "non-finite poly pt: {cmd:?}");
                    }
                }
                DrawCmd::DrawIcon {
                    cx,
                    cy,
                    size,
                    rot_rad,
                    depth,
                    ..
                } => {
                    assert!(
                        cx.is_finite()
                            && cy.is_finite()
                            && size.is_finite()
                            && rot_rad.is_finite()
                            && depth.is_finite(),
                        "non-finite icon cmd: {cmd:?}"
                    );
                }
                DrawCmd::DrawText { x, y, depth, .. } => {
                    assert!(
                        x.is_finite() && y.is_finite() && depth.is_finite(),
                        "non-finite text cmd: {cmd:?}"
                    );
                }
                DrawCmd::EdgeFade(l, r, t, b) => {
                    assert!(l.is_finite() && r.is_finite() && t.is_finite() && b.is_finite());
                }
                _ => {}
            }
        }
    }
}

impl RenderBackend for MockBackend {
    fn clear(&mut self, luma: u8) {
        self.cmds.push(DrawCmd::Clear(luma));
    }

    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.cmds.push(DrawCmd::SetEye(eye_sign, parallax_scale));
    }

    fn set_depth(&mut self, depth_px: f32) {
        self.current_depth = depth_px;
        self.cmds.push(DrawCmd::SetDepth(depth_px));
    }

    fn set_clip(&mut self, clip: Option<RectF>) {
        self.cmds.push(DrawCmd::SetClip(clip));
    }

    fn set_tilt(&mut self, _tilt: Tilt25D) {}

    fn fill_rect(&mut self, r: RectF, _radius: f32, luma: u8, alpha: u8) {
        self.cmds.push(DrawCmd::FillRect {
            r,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn stroke_rect(&mut self, r: RectF, _radius: f32, _stroke_w: f32, luma: u8, alpha: u8) {
        self.cmds.push(DrawCmd::StrokeRect {
            r,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn fill_linear_grad_rect(
        &mut self,
        r: RectF,
        _radius: f32,
        _p0: (f32, f32),
        _p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
    ) {
        self.cmds.push(DrawCmd::FillLinearGradRect {
            r,
            luma0,
            luma1,
            alpha0,
            alpha1,
            depth: self.current_depth,
        });
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        self.cmds.push(DrawCmd::FillCircle {
            cx,
            cy,
            r,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32, luma: u8, alpha: u8) {
        self.cmds.push(DrawCmd::StrokeCircle {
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
        cx: f32,
        cy: f32,
        r: f32,
        _start_rad: f32,
        _sweep_rad: f32,
        _stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(DrawCmd::StrokeArc {
            cx,
            cy,
            r,
            luma,
            alpha,
            depth: self.current_depth,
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
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(DrawCmd::StrokeLine {
            x0,
            y0,
            x1,
            y1,
            stroke_w,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn fill_poly(&mut self, pts: &[(f32, f32)], luma: u8, alpha: u8) {
        self.cmds.push(DrawCmd::FillPoly {
            pts: pts.to_vec(),
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn stroke_polyline(
        &mut self,
        pts: &[(f32, f32)],
        stroke_w: f32,
        closed: bool,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(DrawCmd::StrokePolyline {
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
        rot_rad: f32,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(DrawCmd::DrawIcon {
            icon,
            cx,
            cy,
            size,
            rot_rad,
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
        self.cmds.push(DrawCmd::DrawText {
            text: text.into(),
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
        text: &str,
        x: f32,
        y: f32,
        size_px: u8,
        _progress_01: f32,
        _feather_px: f32,
        bright_luma: u8,
        _dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.draw_text(text, x, y, size_px, bright_luma, alpha, align);
    }

    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        let mut w = 0.0f32;
        for ch in text.chars() {
            w += if ch.is_ascii() {
                (size_px as f32) * 0.56
            } else {
                size_px as f32
            };
        }
        (w, size_px as f32)
    }

    fn apply_radial_dim(&mut self, _cx: f32, _cy: f32, _outer_r: f32, _inner_factor: f32, _alpha: u8) {}

    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        self.cmds.push(DrawCmd::EdgeFade(left, right, top, bottom));
    }
}

fn hs<const N: usize>(s: &str) -> String<N> {
    let mut out = String::new();
    out.push_str(s).unwrap();
    out
}

fn step_frames(
    app: &mut NavApp,
    sys: &SystemSnapshot,
    anim: &mut DefaultAnimBank,
    frames: usize,
    dt_s: f32,
) {
    let mut cmds = ShellCmdQueue::new();
    for _ in 0..frames {
        anim.begin_frame(dt_s);
        app.tick(dt_s, sys, anim, &mut cmds);
        anim.end_frame();
        cmds.clear();
    }
}

fn sample_live_summary(
    dist_to_turn_m: u32,
    near_junction: bool,
    mode: NavDisplayMode,
) -> NavSummary {
    NavSummary {
        maneuver: Maneuver::TurnLeft,
        dist_to_turn_m,
        remaining_m: 2_350,
        remaining_min: 7,
        near_junction,
        mode,
        road_name: hs("瑞金二路"),
        eta_text: hs("19:05 到达"),
    }
}

fn sample_live_frame(seq: u16, speed_cms: u16, heading_cdeg: i16) -> NavVectorFrame {
    let mut route = Vec::new();
    for i in 0..8 {
        let _ = route.push(RoutePoint {
            x_dm: 0,
            z_dm: i * 50,
        });
    }
    let mut buildings = Vec::new();
    let _ = buildings.push(BuildingFootprint {
        cx_dm: -120,
        cz_dm: 140,
        w_dm: 80,
        d_dm: 65,
        h_dm: 220,
        yaw_cdeg: 0,
    });
    let _ = buildings.push(BuildingFootprint {
        cx_dm: 125,
        cz_dm: 260,
        w_dm: 85,
        d_dm: 70,
        h_dm: 190,
        yaw_cdeg: 450,
    });
    let mut pois = Vec::new();
    let _ = pois.push(PoiLabel {
        x_dm: 75,
        z_dm: 180,
        name: hs("思南公馆"),
    });
    NavVectorFrame {
        seq,
        heading_cdeg,
        speed_cms,
        route,
        buildings,
        pois,
    }
}

// ============================================================================
// 1. 3D Perspective & Stereoscopic Projection Math Tests
// ============================================================================

#[test]
fn projection_handles_behind_camera_near_plane_and_non_finite_safely() {
    let cam = Camera3D::chase_cam(0.0, 0.0, 1.0);

    // Valid point ahead on the road projects cleanly onto viewport
    let p = cam.project_world(0.0, 0.0, 20.0).expect("point ahead should project");
    assert!(p.sx.is_finite() && p.sy.is_finite() && p.z_cam >= NEAR_CLIP_Z);
    assert!(p.sx >= 0.0 && p.sx <= VIEWPORT_W);
    assert!(p.sy >= 0.0 && p.sy <= VIEWPORT_H);

    // Points directly behind or on camera plane must return None (zero div-by-zero / NaN)
    assert!(cam.project_world(0.0, 16.0, -22.0).is_none());
    assert!(cam.project_world(0.0, 16.0, -22.01).is_none());
    assert!(cam.project_world(0.0, 0.0, -100.0).is_none());
    assert!(cam.cam_to_screen(0.0, 0.0, 0.0).is_none());
    assert!(cam.cam_to_screen(10.0, 5.0, -0.0001).is_none());
    assert!(cam.cam_to_screen(1.0, 1.0, NEAR_CLIP_Z - 0.01).is_none());

    // Non-finite inputs must cleanly return None
    assert!(cam.project_world(f32::NAN, 0.0, 20.0).is_none());
    assert!(cam.project_world(0.0, f32::INFINITY, 20.0).is_none());
    assert!(cam.project_world(0.0, 0.0, f32::NEG_INFINITY).is_none());

    // Segment crossing near plane from behind camera to ahead clips cleanly without NaN
    let clipped = cam
        .project_segment_world((0.0, 0.0, -60.0), (0.0, 0.0, 25.0))
        .expect("segment entering frustum must clip cleanly");
    assert!(clipped.0.sx.is_finite() && clipped.0.sy.is_finite());
    assert!(clipped.1.sx.is_finite() && clipped.1.sy.is_finite());
    assert!(clipped.0.z_cam >= NEAR_CLIP_Z - 1e-4);

    // Segment wholly behind camera is rejected
    assert!(
        cam.project_segment_world((0.0, 16.0, -60.0), (0.0, 16.0, -30.0))
            .is_none()
    );
}

#[test]
fn stereo_camera_shift_creates_authentic_depth_graded_binocular_disparity() {
    let left_cam = Camera3D::chase_cam(0.0, 1.0, 1.0);
    let right_cam = Camera3D::chase_cam(0.0, -1.0, 1.0);
    let mono_cam = Camera3D::chase_cam(0.0, 0.0, 1.0);

    // Near point vs far point straight ahead on the road
    let near_l = left_cam.project_world(0.0, 0.0, 8.0).unwrap();
    let near_r = right_cam.project_world(0.0, 0.0, 8.0).unwrap();
    let near_m = mono_cam.project_world(0.0, 0.0, 8.0).unwrap();

    let far_l = left_cam.project_world(0.0, 0.0, 55.0).unwrap();
    let far_r = right_cam.project_world(0.0, 0.0, 55.0).unwrap();

    let near_disp = near_l.sx - near_r.sx;
    let far_disp = far_l.sx - far_r.sx;

    // Nasal convergence: left eye (+1) sees near object shifted right relative to right eye (-1)
    assert!(near_disp > 1.0, "near binocular disparity too small: {near_disp}");
    assert!(
        near_disp > far_disp,
        "near disparity ({near_disp}) must exceed far disparity ({far_disp})"
    );
    // Vertical coordinate stays distortion-free (off-axis frustum shift = zero vertical keystoning)
    assert!((near_l.sy - near_r.sy).abs() < 1e-4);

    // Off-axis camera disparity matches `stereo_depth_px(z_cam)` mathematically!
    let expected_half_disp = mono_cam.stereo_depth_px(near_m.z_cam);
    assert!(
        ((near_l.sx - near_m.sx) - expected_half_disp).abs() < 0.05,
        "left shift {} should match stereo_depth_px {}",
        near_l.sx - near_m.sx,
        expected_half_disp
    );

    // Zero parallax scale collapses stereo disparity cleanly to zero
    let flat_l = Camera3D::chase_cam(0.0, 1.0, 0.0).project_world(0.0, 0.0, 8.0).unwrap();
    let flat_r = Camera3D::chase_cam(0.0, -1.0, 0.0).project_world(0.0, 0.0, 8.0).unwrap();
    assert!((flat_l.sx - flat_r.sx).abs() < 1e-5);
}

#[test]
fn painters_sort_orders_buildings_strictly_back_to_front() {
    let cam = Camera3D::chase_cam(0.0, 0.0, 1.0);
    let specs = [
        BuildingFootprint {
            cx_dm: -120,
            cz_dm: 120,
            w_dm: 80,
            d_dm: 60,
            h_dm: 180,
            yaw_cdeg: 0,
        },
        BuildingFootprint {
            cx_dm: 120,
            cz_dm: 420,
            w_dm: 90,
            d_dm: 70,
            h_dm: 240,
            yaw_cdeg: 0,
        },
        BuildingFootprint {
            cx_dm: -120,
            cz_dm: 260,
            w_dm: 85,
            d_dm: 65,
            h_dm: 200,
            yaw_cdeg: 1500,
        },
    ];
    let mut projected: StdVec<_> = specs
        .iter()
        .filter_map(|b| cam.project_building(b, 0.0, 0.0))
        .collect();
    assert_eq!(projected.len(), 3);

    sort_boxes_back_to_front(&mut projected);
    assert!(projected[0].center_z_cam >= projected[1].center_z_cam);
    assert!(projected[1].center_z_cam >= projected[2].center_z_cam);
    // Fog attenuation must be stronger (smaller visibility) for farthest building
    assert!(projected[0].fog_01 <= projected[2].fog_01);
}

// ============================================================================
// 2. NavMessage Protocol Ingestion & 60 fps Ego Interpolation
// ============================================================================

#[test]
fn protocol_ingestion_switches_from_demo_to_live_emits_hint_and_stops_cleanly() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    assert_eq!(app.id(), AppId::Nav);
    assert_eq!(app.source(), NavSource::Demo);
    assert_eq!(app.summary().road_name.as_str(), "复兴中路");
    assert!(app.capabilities().continuous_render);
    assert!(!app.capabilities().imu_pointer);
    assert!(app.capabilities().uses_imu_spatial);

    // First incoming NavMessage::Summary immediately switches Demo -> Live & updates live nav hint
    let live_sum = sample_live_summary(150, false, NavDisplayMode::Immersive3D);
    app.on_protocol(&AppPayload::Nav(NavMessage::Summary(live_sum)), &sys, &mut cmds);

    assert_eq!(app.source(), NavSource::Live);
    assert_eq!(app.summary().road_name.as_str(), "瑞金二路");
    assert_eq!(app.summary().dist_to_turn_m, 150);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveNavHint(hint) if hint.contains("左转") && hint.contains("瑞金二路")
    )));
    cmds.clear();

    // Local Crown override to Lite must NOT be overwritten by repeating 1 Hz Summary with same mode
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Lite);

    let repeat_sum = sample_live_summary(135, false, NavDisplayMode::Immersive3D);
    app.on_protocol(&AppPayload::Nav(NavMessage::Summary(repeat_sum)), &sys, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Lite);
    assert_eq!(app.summary().dist_to_turn_m, 135);
    cmds.clear();

    // Ingesting VectorFrame interpolates ego motion smoothly between 4 Hz updates
    let f1 = sample_live_frame(1, 300, 0);
    app.on_protocol(&AppPayload::Nav(NavMessage::VectorFrame(f1)), &sys, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 10, 1.0 / 60.0);
    let dz_mid = app.current_ego_dz_m();
    assert!(dz_mid > 0.35 && dz_mid < 0.70, "expected smooth forward advance, got {dz_mid}");

    // Second frame with slight heading shift folds error without jumping
    let f2 = sample_live_frame(2, 300, 500);
    app.on_protocol(&AppPayload::Nav(NavMessage::VectorFrame(f2)), &sys, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 15, 1.0 / 60.0);
    assert!(app.current_ego_dz_m().is_finite());
    cmds.clear();

    // NavMessage::Stop switches to Idle and clears live nav hint on Glance/Hub
    app.on_protocol(&AppPayload::Nav(NavMessage::Stop), &sys, &mut cmds);
    assert_eq!(app.source(), NavSource::Idle);
    assert!(cmds.iter().any(|c| matches!(c, ShellCmd::SetLiveNavHint(h) if h.is_empty())));
}

// ============================================================================
// 3. Crown Mode Switching, Power Saving, & IMU Parallax Recentering
// ============================================================================

#[test]
fn crown_switching_morphs_smoothly_and_lite_stationary_disables_continuous_render() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Feed stationary Live stream
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            240,
            false,
            NavDisplayMode::Immersive3D,
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Nav(NavMessage::VectorFrame(sample_live_frame(1, 0, 0))),
        &sys,
        &mut cmds,
    );
    cmds.clear();

    // Crown rotates -> Immersive3D -> Lite (mode_transitioning keeps continuous_render = true!)
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Lite);
    assert!(app.capabilities().continuous_render);

    // Mid-transition check: morph is strictly between 0.0 and 1.0
    step_frames(&mut app, &sys, &mut anim, 6, 1.0 / 60.0);
    let mid_morph = app.mode_morph();
    assert!(
        mid_morph > 0.05 && mid_morph < 0.99,
        "expected nonlinear morph mid-flight, got {mid_morph}"
    );

    // Let spring settle completely (~1.0 s)
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    assert!((app.mode_morph() - 1.0).abs() < 1e-3);

    // Critical battery-saving check: settled static Lite mode disables continuous_render!
    let caps = app.capabilities();
    assert!(!caps.imu_pointer);
    assert!(caps.uses_imu_spatial);
    assert!(
        !caps.continuous_render,
        "static stationary Lite mode must set continuous_render = false"
    );

    // DirtyTracker verifies GPU & display clocks stay asleep even with tiny IMU jitter in Lite mode
    let mut dirty = DirtyTracker::new();
    let mut h1 = StateHasher::new();
    app.state_hash(&mut h1);
    dirty.update(h1.finish(), anim.has_active(), app.capabilities().continuous_render);
    dirty.mark_rendered();

    app.on_input(
        AppInput::ImuMotion {
            yaw_deg: 2.5,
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
    let mut h2 = StateHasher::new();
    app.state_hash(&mut h2);
    dirty.update(h2.finish(), anim.has_active(), app.capabilities().continuous_render);
    assert!(!dirty.needs_render(), "static Lite mode must sleep GPU on IMU jitter");

    // Rotate crown back -> Lite -> Immersive3D
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Immersive3D);
    assert!(app.capabilities().continuous_render);
    step_frames(&mut app, &sys, &mut anim, 70, 1.0 / 60.0);
    assert!(app.mode_morph().abs() < 1e-3);
}

#[test]
fn imu_yaw_parallax_couples_and_recenters_on_crown_press_in_3d_mode() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Establish initial IMU yaw origin at 10 deg, then look right to 24 deg
    for yaw in [10.0f32, 24.0, 24.0, 24.0, 24.0] {
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: yaw,
                pitch_deg: 0.0,
                roll_deg: 0.0,
                yaw_rate_dps: 0.0,
                pitch_rate_dps: 0.0,
                dt_s: 0.05,
            },
            &sys,
            &mut anim,
            &mut cmds,
        );
    }
    step_frames(&mut app, &sys, &mut anim, 20, 1.0 / 60.0);
    assert!(
        app.head_yaw_deg() > 2.0,
        "head yaw should couple into 3D parallax, got {}",
        app.head_yaw_deg()
    );

    // CrownPress in 3D mode recenters parallax smoothly back toward 0
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    assert!(
        app.head_yaw_deg().abs() < 0.1,
        "head yaw should recenter to 0, got {}",
        app.head_yaw_deg()
    );
}

// ============================================================================
// 4. Lite Junction Banner Spring Pop-Down & Glide-Back
// ============================================================================

#[test]
fn lite_junction_banner_pops_down_with_snappy_spring_and_glides_away() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // Switch to Lite mode far from junction (220 m, near_junction = false)
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            220,
            false,
            NavDisplayMode::Lite,
        ))),
        &sys,
        &mut cmds,
    );
    step_frames(&mut app, &sys, &mut anim, 70, 1.0 / 60.0);
    assert!(!app.should_show_lite_junction_banner());
    assert!(app.banner_t().abs() < 1e-3);

    // Approach junction (dist_to_turn_m = 60 <= 80, near_junction = true) -> slides down (-44 -> 18)
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            60,
            true,
            NavDisplayMode::Lite,
        ))),
        &sys,
        &mut cmds,
    );
    assert!(app.should_show_lite_junction_banner());

    // Mid-flight check: banner is smoothly sliding down
    step_frames(&mut app, &sys, &mut anim, 5, 1.0 / 60.0);
    let mid_t = app.banner_t();
    assert!(mid_t > 0.05 && mid_t < 1.15, "mid banner spring t = {mid_t}");

    // Render settled banner and verify elevated depth & Y near 18 + banner content
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    assert!((app.banner_t() - 1.0).abs() < 1e-3);

    let mut backend = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut backend);
        app.render(&mut painter, &sys, &mut anim, &mut hits);
    }
    backend.assert_all_finite();

    // Verify elevated turn icon & distance appear inside the banner around y = 18..54
    let has_elevated_banner_icon = backend.cmds.iter().any(|c| {
        matches!(
            c,
            DrawCmd::DrawIcon {
                icon: Icon::NavTurnLeft,
                cy,
                depth: d,
                alpha,
                ..
            } if (*d - depth::ELEVATED).abs() < 1e-3 && *cy >= 24.0 && *cy <= 48.0 && *alpha > 200
        )
    });
    assert!(
        has_elevated_banner_icon,
        "Lite near-junction banner must draw elevated maneuver icon near y=18+17.5"
    );

    // Pass junction -> banner smoothly glides back up away to 0
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            350,
            false,
            NavDisplayMode::Lite,
        ))),
        &sys,
        &mut cmds,
    );
    step_frames(&mut app, &sys, &mut anim, 70, 1.0 / 60.0);
    assert!(!app.should_show_lite_junction_banner());
    assert!(app.banner_t().abs() < 1e-3);

    // TempleTap / CrownPress in Lite mode toggles junction preview manually!
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(app.should_show_lite_junction_banner());
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    assert!((app.banner_t() - 1.0).abs() < 1e-3);

    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert!(!app.should_show_lite_junction_banner());
}

// ============================================================================
// 5. MockBackend Full Rendering Verification (Immersive3D, Lite, Dual-Eye Stereo)
// ============================================================================

#[test]
fn mock_backend_renders_immersive_3d_shanghai_demo_with_all_elements() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut hits = HitTable::<32>::new();

    let mut backend = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut backend);
        app.render(&mut painter, &sys, &mut anim, &mut hits);
    }
    backend.assert_all_finite();

    // 1. Extruded 3D shaded building faces & wireframe roof outlines
    let poly_count = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::FillPoly { .. }))
        .count();
    let polyline_count = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::StrokePolyline { closed: true, .. }))
        .count();
    assert!(poly_count >= 10, "expected shaded 3D building faces, got {poly_count}");
    assert!(
        polyline_count >= 5,
        "expected crisp wireframe building roofs, got {polyline_count}"
    );

    // 2. Multi-pass glowing route ribbon (wide glow pass + bright core pass)
    let wide_glow_segs = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::StrokeLine { stroke_w, .. } if *stroke_w > 5.0))
        .count();
    let bright_core_segs = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::StrokeLine { luma, .. } if *luma >= 220))
        .count();
    assert!(wide_glow_segs >= 4, "expected wide route glow segments, got {wide_glow_segs}");
    assert!(bright_core_segs >= 4, "expected bright route core segments, got {bright_core_segs}");

    // 3. POI diamonds & Chinese labels (`全家便利店`, `星巴克`)
    let poi_icons = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::DrawIcon { icon: Icon::PoiDiamond, .. }))
        .count();
    assert_eq!(poi_icons, 2, "expected 2 POI diamond markers");

    let texts: StdVec<&str> = backend
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::DrawText { text, .. } => Some(text.as_str()),
            _ => None,
        })
        .collect();
    assert!(texts.contains(&"全家便利店"), "missing 全家便利店 in {texts:?}");
    assert!(texts.contains(&"星巴克"), "missing 星巴克 in {texts:?}");

    // 4. Crisp ego arrow & soft edge fade (30, 30, 64, 24)
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::DrawIcon { icon: Icon::EgoArrow, .. }))
    );
    let edge_fade_idx = backend
        .cmds
        .iter()
        .position(|c| {
            matches!(
                c,
                DrawCmd::EdgeFade(l, r, t, b)
                    if (*l - 30.0).abs() < 0.1
                        && (*r - 30.0).abs() < 0.1
                        && (*t - 64.0).abs() < 0.1
                        && (*b - 24.0).abs() < 0.1
            )
        })
        .expect("expected apply_edge_fade(30, 30, 64, 24)");

    // 5. Top focal turn header (drawn AFTER edge fade on depth::ELEVATED)
    let turn_icon_idx = backend
        .cmds
        .iter()
        .position(|c| {
            matches!(
                c,
                DrawCmd::DrawIcon {
                    icon: Icon::NavTurnRight,
                    depth: d,
                    ..
                } if (*d - depth::ELEVATED).abs() < 1e-3
            )
        })
        .expect("expected elevated NavTurnRight icon");
    assert!(
        turn_icon_idx > edge_fade_idx,
        "top turn header must be drawn AFTER apply_edge_fade"
    );

    assert!(texts.contains(&"200米"), "missing 200米 in {texts:?}");
    assert!(texts.contains(&"右转进入 复兴中路"), "missing 右转进入 复兴中路 in {texts:?}");
    assert!(
        texts.contains(&"18:50 到达 · 1.4公里 · 3分钟"),
        "missing bottom ETA line in {texts:?}"
    );
}

#[test]
fn mock_backend_renders_ultra_transparent_lite_mode_and_dual_eye_stereo_shift() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // First verify dual-eye explicit stereoscopic 3D rendering shifts near POIs between eyes
    let mut left_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut left_backend);
        app.render_for_eye(&mut p, &sys, &mut anim, &mut hits, 1.0);
    }
    let mut right_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut right_backend);
        app.render_for_eye(&mut p, &sys, &mut anim, &mut hits, -1.0);
    }
    left_backend.assert_all_finite();
    right_backend.assert_all_finite();

    let left_poi_x = left_backend
        .cmds
        .iter()
        .find_map(|c| match c {
            DrawCmd::DrawIcon {
                icon: Icon::PoiDiamond,
                cx,
                ..
            } => Some(*cx),
            _ => None,
        })
        .expect("left eye POI diamond");
    let right_poi_x = right_backend
        .cmds
        .iter()
        .find_map(|c| match c {
            DrawCmd::DrawIcon {
                icon: Icon::PoiDiamond,
                cx,
                ..
            } => Some(*cx),
            _ => None,
        })
        .expect("right eye POI diamond");
    assert!(
        left_poi_x > right_poi_x + 0.5,
        "left eye POI ({left_poi_x}) must shift right vs right eye ({right_poi_x})"
    );

    // Switch to Lite mode and settle (far from junction: dist = 200m > 80m)
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 70, 1.0 / 60.0);

    let mut lite_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut lite_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    lite_backend.assert_all_finite();

    // >90% FOV completely clear: zero buildings, zero edge fade, single bottom text line!
    assert!(
        !lite_backend.cmds.iter().any(|c| matches!(c, DrawCmd::FillPoly { .. })),
        "Lite mode must not draw 3D building polygons"
    );
    assert!(
        !lite_backend.cmds.iter().any(|c| matches!(c, DrawCmd::EdgeFade(..))),
        "Lite mode must not draw edge fade"
    );
    let lite_texts: StdVec<(&str, f32)> = lite_backend
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::DrawText { text, y, .. } => Some((text.as_str(), *y)),
            _ => None,
        })
        .collect();
    assert_eq!(lite_texts.len(), 1, "cruising Lite mode should emit a single minimal line");
    assert!(lite_texts[0].0.contains("沿复兴中路"));
    assert!(lite_texts[0].0.contains("后右转"));
    assert!(lite_texts[0].0.contains("18:50 到达"));
    assert!(lite_texts[0].1 >= 195.0, "Lite line must sit cleanly at the bottom");
}

#[test]
fn extreme_protocol_values_and_idle_state_render_without_panics_or_nans() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    let mut route = Vec::new();
    let _ = route.push(RoutePoint {
        x_dm: i16::MIN,
        z_dm: i16::MIN,
    });
    let _ = route.push(RoutePoint {
        x_dm: i16::MAX,
        z_dm: i16::MAX,
    });
    let mut buildings = Vec::new();
    let _ = buildings.push(BuildingFootprint {
        cx_dm: 0,
        cz_dm: -220, // Directly on camera Z
        w_dm: 0,
        d_dm: 0,
        h_dm: 0,
        yaw_cdeg: i16::MIN,
    });
    let _ = buildings.push(BuildingFootprint {
        cx_dm: i16::MAX,
        cz_dm: i16::MIN,
        w_dm: u16::MAX,
        d_dm: u16::MAX,
        h_dm: u16::MAX,
        yaw_cdeg: i16::MAX,
    });
    let mut pois = Vec::new();
    let _ = pois.push(PoiLabel {
        x_dm: 0,
        z_dm: -220,
        name: hs("极端坐标测试"),
    });

    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(NavSummary {
            maneuver: Maneuver::Arrive,
            dist_to_turn_m: u32::MAX,
            remaining_m: u32::MAX,
            remaining_min: u16::MAX,
            near_junction: false,
            mode: NavDisplayMode::Immersive3D,
            road_name: hs("超长测试道路名称上海徐汇复兴中路"),
            eta_text: String::new(),
        })),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Nav(NavMessage::VectorFrame(NavVectorFrame {
            seq: u16::MAX,
            heading_cdeg: i16::MIN,
            speed_cms: u16::MAX,
            route,
            buildings,
            pois,
        })),
        &sys,
        &mut cmds,
    );

    let mut backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    backend.assert_all_finite();

    // Stop -> Idle render is also finite and non-continuous
    app.on_protocol(&AppPayload::Nav(NavMessage::Stop), &sys, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 5, 1.0 / 60.0);
    assert!(!app.capabilities().continuous_render);

    let mut idle_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut idle_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    idle_backend.assert_all_finite();
    assert!(idle_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text == "导航已结束"
    )));
}
