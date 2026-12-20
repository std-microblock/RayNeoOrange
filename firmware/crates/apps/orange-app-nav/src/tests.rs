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
        radius: f32,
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
        round_caps: bool,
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
    /// Exact estimated Vivante GC265 command-buffer words matching `crates/orange-gpu` &
    /// `crates/orange-gpu-backend` (`GPU_CMD_WORDS = 12288` per eye on BES2700).
    fn estimated_gc265_words(&self) -> (usize, usize, usize, usize, usize) {
        let mut total = 0usize;
        let mut poly_words = 0usize;
        let mut line_words = 0usize;
        let mut icon_words = 0usize;
        let mut text_and_blit_words = 0usize;

        for cmd in &self.cmds {
            let w = match cmd {
                DrawCmd::Clear(_) => 20,
                DrawCmd::SetEye(..) | DrawCmd::SetDepth(_) | DrawCmd::SetClip(_) => 0,
                DrawCmd::FillRect { radius, .. } => {
                    if *radius <= 0.01 {
                        54
                    } else {
                        86
                    }
                }
                DrawCmd::StrokeRect { .. } => 130,
                DrawCmd::FillLinearGradRect { .. } => 114,
                DrawCmd::FillCircle { .. } => 74,
                DrawCmd::StrokeCircle { .. } => 106,
                DrawCmd::StrokeArc { .. } => 160,
                DrawCmd::StrokeLine { round_caps, .. } => {
                    let lw = if *round_caps { 80 } else { 54 };
                    line_words += lw;
                    lw
                }
                DrawCmd::FillPoly { pts, .. } => {
                    let v = pts.len().min(84);
                    let path_words = 3 * v + 2;
                    let padded = (path_words + 1) & !1;
                    let pw = 40 + padded;
                    poly_words += pw;
                    pw
                }
                DrawCmd::StrokePolyline { pts, closed, .. } => {
                    let mut segs = pts.len().saturating_sub(1);
                    if *closed && pts.len() >= 3 {
                        segs += 1;
                    }
                    let mut lw = 0usize;
                    let mut rem = segs;
                    while rem > 0 {
                        let batch = rem.min(6);
                        lw += 42 + 38 * batch;
                        rem -= batch;
                    }
                    line_words += lw;
                    lw
                }
                DrawCmd::DrawIcon { icon, .. } => {
                    let iw = match icon {
                        Icon::EgoArrow => 54,
                        Icon::PoiDiamond => 268,
                        Icon::NavTurnRight
                        | Icon::NavTurnLeft
                        | Icon::NavSlightRight
                        | Icon::NavSlightLeft => 320,
                        Icon::NavStraight => 156,
                        Icon::NavUturn => 348,
                        Icon::NavArrive => 304,
                        Icon::NavCompass => 234,
                        Icon::Battery => 220,
                        _ => 240,
                    };
                    icon_words += iw;
                    iw
                }
                DrawCmd::DrawText { text, .. } => {
                    let tw = text.chars().filter(|c| !c.is_whitespace()).count() * 46;
                    text_and_blit_words += tw;
                    tw
                }
                DrawCmd::EdgeFade(l, r, t, b) => {
                    let sides = usize::from(*l > 0.0)
                        + usize::from(*r > 0.0)
                        + usize::from(*t > 0.0)
                        + usize::from(*b > 0.0);
                    let ew = sides * 46;
                    text_and_blit_words += ew;
                    ew
                }
            };
            total += w;
        }
        (total, poly_words, line_words, icon_words, text_and_blit_words)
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

    fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8) {
        self.cmds.push(DrawCmd::FillRect {
            r,
            radius,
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
        round_caps: bool,
        luma: u8,
        alpha: u8,
    ) {
        self.cmds.push(DrawCmd::StrokeLine {
            x0,
            y0,
            x1,
            y1,
            stroke_w,
            round_caps,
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
    assert!(cam.project_world(0.0, cam.pos_y_m, cam.pos_z_m).is_none());
    assert!(cam.project_world(0.0, cam.pos_y_m, cam.pos_z_m - 0.01).is_none());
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

    // Local Crown override (`Immersive3D -> Map2D -> Lite`) must NOT be overwritten by repeating 1 Hz Summary
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Map2D);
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

    // Crown rotates backward -> Immersive3D -> Lite (mode_transitioning keeps continuous_render = true!)
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Lite);
    assert!(app.capabilities().continuous_render);

    // Mid-transition check: morph is strictly between 0.0 and 1.0, and IMU stays active while morphing
    step_frames(&mut app, &sys, &mut anim, 6, 1.0 / 60.0);
    let mid_morph = app.mode_morph();
    assert!(
        mid_morph > 0.05 && mid_morph < 0.99,
        "expected nonlinear morph mid-flight, got {mid_morph}"
    );
    assert!(
        app.capabilities().uses_imu_spatial,
        "IMU spatial parallax should remain active during 3D -> Lite transition"
    );

    // Let spring settle completely (~1.0 s)
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    assert!((app.mode_morph() - 1.0).abs() < 1e-3);

    // Critical battery-saving check: settled static Lite mode disables BOTH continuous_render & IMU!
    let caps = app.capabilities();
    assert!(!caps.imu_pointer);
    assert!(
        !caps.uses_imu_spatial,
        "settled Lite mode must disable uses_imu_spatial to gate IMU power"
    );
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

    // Rotate crown forward -> Lite -> Immersive3D
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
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

    // 1. Extruded 3D shaded building faces & crisp flat-cap architectural rims (ZERO round_caps bloat!)
    let poly_count = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::FillPoly { .. }))
        .count();
    let round_cap_lines = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::StrokeLine { round_caps: true, .. }))
        .count();
    let polyline_count = backend
        .cmds
        .iter()
        .filter(|c| matches!(c, DrawCmd::StrokePolyline { .. }))
        .count();
    assert!(poly_count >= 16, "expected shaded 3D buildings + route ribbon + chevrons, got {poly_count}");
    assert_eq!(round_cap_lines, 0, "Immersive3D must never emit round_caps=true lines");
    assert_eq!(polyline_count, 0, "Immersive3D must avoid round-cap stroke_polyline bloat");

    // 2. Seamless glowing route ribbon (outer translucent strips + bright core strips + 3 chevron triangles)
    // and near/mid architectural bright front-rim roof highlights.
    let first_outer_idx = backend
        .cmds
        .iter()
        .position(|c| matches!(c, DrawCmd::FillPoly { pts, luma: 119, alpha, .. } if pts.len() >= 4 && *alpha <= 60))
        .expect("expected outer soft translucent highway aura strip");
    let ego_idx = backend
        .cmds
        .iter()
        .position(|c| matches!(c, DrawCmd::DrawIcon { icon: Icon::EgoArrow, .. }))
        .expect("expected EgoArrow icon");

    let building_bright_rims = backend.cmds[..first_outer_idx]
        .iter()
        .filter(|c| matches!(c, DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() == 6))
        .count();
    let outer_ribbon_strips = backend.cmds[first_outer_idx..ego_idx]
        .iter()
        .filter(|c| matches!(c, DrawCmd::FillPoly { pts, luma: 119, alpha, .. } if pts.len() >= 4 && *alpha <= 60))
        .count();
    let bright_core_strips = backend.cmds[first_outer_idx..ego_idx]
        .iter()
        .filter(|c| matches!(c, DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() >= 4))
        .count();
    let chevron_tris = backend.cmds[first_outer_idx..ego_idx]
        .iter()
        .filter(|c| matches!(c, DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() == 3))
        .count();
    assert!(
        building_bright_rims >= 4,
        "expected crisp bright front-rim roof highlights on near/mid buildings, got {building_bright_rims}"
    );
    assert!(
        (1..=3).contains(&outer_ribbon_strips),
        "expected 1..=3 depth-sorted outer route aura strips, got {outer_ribbon_strips}"
    );
    assert!(
        (1..=3).contains(&bright_core_strips),
        "expected 1..=3 depth-sorted bright core highway strips, got {bright_core_strips}"
    );
    assert!(
        chevron_tris >= 3,
        "expected >= 3 bright chevron triangles (3 gliding route chevrons + turn beacon), got {chevron_tris}"
    );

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

    // 5. Quiet top-corner clock & battery whispers (drawn AFTER edge fade on depth::CHROME)
    let corner_clock_idx = backend
        .cmds
        .iter()
        .position(|c| {
            matches!(
                c,
                DrawCmd::DrawText {
                    text,
                    x,
                    y,
                    size_px: 11,
                    luma: 119,
                    alpha,
                    align: TextAlign::Left,
                    depth: d,
                } if text == "18:47 周日 20日"
                    && (*x - 14.0).abs() < 0.5
                    && (*y - 14.0).abs() < 0.5
                    && *alpha <= 185
                    && *alpha > 150
                    && (*d - depth::CHROME).abs() < 1e-3
            )
        })
        .expect("expected quiet top-left corner clock whisper '18:47 周日 20日'");
    assert!(
        corner_clock_idx > edge_fade_idx,
        "top-left corner clock whisper must be drawn AFTER apply_edge_fade"
    );

    let corner_bat_icon_idx = backend
        .cmds
        .iter()
        .position(|c| {
            matches!(
                c,
                DrawCmd::DrawIcon {
                    icon: Icon::Battery,
                    cy,
                    size,
                    luma: 119,
                    alpha,
                    depth: d,
                    ..
                } if (*cy - 14.0).abs() < 0.5
                    && (*size - 13.0).abs() < 0.5
                    && *alpha <= 185
                    && *alpha > 150
                    && (*d - depth::CHROME).abs() < 1e-3
            )
        })
        .expect("expected quiet top-right Icon::Battery whisper");
    assert!(corner_bat_icon_idx > edge_fade_idx);
    assert!(texts.contains(&"80%"), "missing top-right glasses battery '80%' in {texts:?}");

    // 6. Top focal turn header (drawn AFTER edge fade on depth::ELEVATED)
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

    // Switch to Lite mode (`Immersive3D -> Lite` via -1) and settle (far from junction: dist = 200m > 80m)
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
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
    assert!(
        !app.capabilities().uses_imu_spatial,
        "Idle Nav state must disable uses_imu_spatial to gate IMU power"
    );
}

// ============================================================================
// 6. GC265 Command-Buffer Word Budget Verification (< 6,800w << 12,288w)
// ============================================================================

#[test]
fn corner_whispers_avoid_wide_turn_header_and_fade_in_lite_mode() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // Super-wide road name forces the centered turn header close to top corners -> whispers fade out cleanly
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(NavSummary {
            maneuver: Maneuver::SlightRight,
            dist_to_turn_m: 12_450,
            remaining_m: 28_600,
            remaining_min: 38,
            near_junction: false,
            mode: NavDisplayMode::Immersive3D,
            road_name: hs("超长测试道路名称上海徐汇复兴中路"),
            eta_text: hs("19:25 到达"),
        })),
        &sys,
        &mut cmds,
    );

    let mut wide_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut wide_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    wide_backend.assert_all_finite();

    assert!(
        !wide_backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::DrawIcon { icon: Icon::Battery, .. })),
        "corner battery whisper must fade completely out when turn header is wide"
    );
    assert!(
        !wide_backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::DrawText { text, .. } if text.contains("18:47"))),
        "corner clock whisper must fade completely out when turn header is wide"
    );

    // Normal road name in mid-morph toward Lite reduces corner whisper alpha smoothly
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            200,
            false,
            NavDisplayMode::Immersive3D,
        ))),
        &sys,
        &mut cmds,
    );
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 5, 1.0 / 60.0);
    let mut morph_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut morph_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    for cmd in &morph_backend.cmds {
        if let DrawCmd::DrawIcon {
            icon: Icon::Battery,
            alpha,
            ..
        } = cmd
        {
            assert!(
                *alpha < 185,
                "corner whispers must fade smoothly during 3D -> Lite morph, got alpha={alpha}"
            );
        }
    }
}

#[test]
fn dense_3d_scene_stays_well_under_gc265_command_buffer_budget() {
    use core::f32::consts::FRAC_PI_2;

    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // --- A. Built-in Shanghai Demo Scene ---
    let mut demo_app = NavApp::new();
    let mut demo_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut demo_backend);
        demo_app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    demo_backend.assert_all_finite();
    let (demo_total, demo_poly, demo_line, demo_icon, demo_text) =
        demo_backend.estimated_gc265_words();
    eprintln!(
        "[GC265 Demo] total={demo_total}w (poly={demo_poly}w, line={demo_line}w, icon={demo_icon}w, text+fade={demo_text}w)"
    );
    assert!(
        demo_total < 6_800,
        "Shanghai demo exceeded GC265 word budget: {demo_total}w >= 6800w (hardware cap 12288w)"
    );
    assert!(
        demo_poly + demo_line < 3_800,
        "Shanghai demo 3D vector geometry too heavy: {}w",
        demo_poly + demo_line
    );

    // --- B. Full Dense 3D Scene (16 buildings + 24 max-protocol route pts + 4 max-protocol POIs + turn header + ETA bar) ---
    let mut app = NavApp::new();
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(NavSummary {
            maneuver: Maneuver::TurnRight,
            dist_to_turn_m: 197,
            remaining_m: 1_420,
            remaining_min: 4,
            near_junction: false,
            mode: NavDisplayMode::Immersive3D,
            road_name: hs("复兴中路"),
            eta_text: hs("18:50 到达"),
        })),
        &sys,
        &mut cmds,
    );

    // 24 dense route waypoints (protocol MAX_ROUTE_POINTS = 24) with straight stem, 90° arc, and cross-street
    let mut route = Vec::new();
    for i in 0..10 {
        let _ = route.push(RoutePoint {
            x_dm: 0,
            z_dm: -10 + i * 36,
        });
    }
    for i in 1..=8 {
        let ang = ((i as f32) / 8.0) * FRAC_PI_2;
        let x_dm = (60.0 * (1.0 - libm::cosf(ang))) as i16;
        let z_dm = (324.0 + 60.0 * libm::sinf(ang)) as i16;
        let _ = route.push(RoutePoint { x_dm, z_dm });
    }
    for i in 1..=6 {
        let _ = route.push(RoutePoint {
            x_dm: 60 + i * 38,
            z_dm: 384,
        });
    }
    assert_eq!(route.len(), 24);

    // 16 visible extruded buildings flanking both sides of the canyon + cross-street skyline
    let mut buildings = Vec::new();
    let specs: [(i16, i16, u16, u16, u16, i16); 16] = [
        (-120, 45, 82, 66, 185, 0),
        (122, 70, 80, 64, 195, 0),
        (-126, 175, 90, 72, 245, 0),
        (124, 200, 86, 68, 255, 0),
        (-230, 210, 84, 70, 260, 0),
        (-118, 315, 78, 64, 170, 0),
        (215, 290, 82, 64, 205, -300),
        (-130, 445, 92, 72, 280, 0),
        (132, 470, 88, 70, 240, 0),
        (-235, 430, 84, 72, 295, 0),
        (-105, 550, 92, 70, 270, 0),
        (15, 560, 98, 72, 310, 500),
        (145, 555, 88, 68, 240, 0),
        (260, 540, 86, 66, 210, 0),
        (-122, 650, 84, 68, 215, 0),
        (126, 665, 82, 66, 190, 0),
    ];
    for &(cx_dm, cz_dm, w_dm, d_dm, h_dm, yaw_cdeg) in &specs {
        let _ = buildings.push(BuildingFootprint {
            cx_dm,
            cz_dm,
            w_dm,
            d_dm,
            h_dm,
            yaw_cdeg,
        });
    }
    assert_eq!(buildings.len(), 16);

    // 4 well-separated POIs (protocol MAX_POIS = 4)
    let mut pois = Vec::new();
    let _ = pois.push(PoiLabel {
        x_dm: 74,
        z_dm: 185,
        name: hs("全家便利店"),
    });
    let _ = pois.push(PoiLabel {
        x_dm: -82,
        z_dm: 280,
        name: hs("星巴克"),
    });
    let _ = pois.push(PoiLabel {
        x_dm: 92,
        z_dm: 430,
        name: hs("思南公馆"),
    });
    let _ = pois.push(PoiLabel {
        x_dm: -96,
        z_dm: 520,
        name: hs("瑞金医院"),
    });
    assert_eq!(pois.len(), 4);

    app.on_protocol(
        &AppPayload::Nav(NavMessage::VectorFrame(NavVectorFrame {
            seq: 42,
            heading_cdeg: 0,
            speed_cms: 320,
            route,
            buildings,
            pois,
        })),
        &sys,
        &mut cmds,
    );

    let mut dense_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut dense_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    dense_backend.assert_all_finite();

    let (dense_total, dense_poly, dense_line, dense_icon, dense_text) =
        dense_backend.estimated_gc265_words();
    eprintln!(
        "[GC265 Dense 16B/24R/4P] total={dense_total}w (poly={dense_poly}w, line={dense_line}w, icon={dense_icon}w, text+fade={dense_text}w)"
    );

    // Zero round-cap stroke lines or stroke_polyline calls anywhere in 3D mode
    let round_caps_used = dense_backend
        .cmds
        .iter()
        .filter(|c| {
            matches!(
                c,
                DrawCmd::StrokeLine {
                    round_caps: true,
                    ..
                } | DrawCmd::StrokePolyline { .. }
            )
        })
        .count();
    assert_eq!(
        round_caps_used, 0,
        "3D render must eliminate all round_caps=true lines and stroke_polyline calls"
    );

    // Massive safety margin under hardware `GPU_CMD_WORDS = 12288`
    assert!(
        dense_total < 6_800,
        "Dense 3D scene exceeded GC265 word budget: {dense_total}w >= 6800w (hardware cap 12288w)"
    );
    assert!(
        dense_poly + dense_line < 3_800,
        "Dense 3D geometry subtotal too heavy: {}w",
        dense_poly + dense_line
    );

    // --- C. Sweep across the entire 60s Shanghai Demo cycle (every 5s) ---
    let mut sweep_app = NavApp::new();
    let mut max_demo_words = demo_total;
    for step in 0..12 {
        step_frames(&mut sweep_app, &sys, &mut anim, 300, 1.0 / 60.0); // +5s
        let mut b = MockBackend::new();
        {
            let mut p = StereoPainter::new(&mut b);
            sweep_app.render(&mut p, &sys, &mut anim, &mut hits);
        }
        b.assert_all_finite();
        let (tot, ..) = b.estimated_gc265_words();
        if tot > max_demo_words {
            max_demo_words = tot;
        }
        assert!(
            tot < 6_800,
            "Demo frame at t={}s exceeded GC265 budget: {tot}w >= 6800w",
            (step + 1) * 5
        );
    }
    eprintln!("[GC265 Demo 60s Sweep] max_total={max_demo_words}w (hardware cap 12288w)");
}

// ============================================================================
// 7. P0-2 IMU Angular Deadzone, Lite IMU Power Gating & Stationary Zero-Redraw
// ============================================================================

#[test]
fn stationary_imu_mems_jitter_and_zero_speed_keep_gpu_and_imu_asleep() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // Feed stationary Live stream (`speed_cms = 0`) in Immersive3D mode
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            180,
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

    // Let springs settle completely
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    let caps = app.capabilities();
    assert!(caps.uses_imu_spatial, "3D mode needs IMU spatial parallax");
    assert!(
        !caps.continuous_render,
        "stationary Live 3D mode (speed == 0) must settle continuous_render = false"
    );

    // Establish initial IMU yaw near ±180° wrap seam
    app.on_input(
        AppInput::ImuMotion {
            yaw_deg: 179.92,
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

    let mut dirty = DirtyTracker::new();
    let mut h0 = StateHasher::new();
    app.state_hash(&mut h0);
    dirty.update(h0.finish(), anim.has_active(), app.capabilities().continuous_render);
    dirty.mark_rendered();

    // Feed continuous stationary MEMS jitter (< 0.25°), including across the ±180° wrap boundary!
    for &jitter_yaw in &[179.98f32, -179.90, 179.80, -179.95, 179.90, 179.75] {
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: jitter_yaw,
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
        step_frames(&mut app, &sys, &mut anim, 1, 1.0 / 60.0);
        let mut h = StateHasher::new();
        app.state_hash(&mut h);
        dirty.update(h.finish(), anim.has_active(), app.capabilities().continuous_render);
        assert!(
            !app.capabilities().continuous_render,
            "MEMS jitter {jitter_yaw} deg must never wake continuous_render"
        );
        assert!(
            !dirty.needs_render(),
            "MEMS jitter {jitter_yaw} deg must cause zero GPU redraws"
        );
    }

    // Real intentional head turn (> 0.25°) wakes spring smoothly, then settles back to sleep!
    app.on_input(
        AppInput::ImuMotion {
            yaw_deg: -170.0, // +10.08° wrapped delta from 179.92°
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
    assert!(app.capabilities().continuous_render);
    step_frames(&mut app, &sys, &mut anim, 90, 1.0 / 60.0);
    assert!(app.head_yaw_deg() > 3.0);
    assert!(
        !app.capabilities().continuous_render,
        "head_yaw_spring must converge and return continuous_render to false"
    );

    // Subsequent jitter around -170.0° (< 0.25°) must also stay completely asleep!
    let mut h_settled = StateHasher::new();
    app.state_hash(&mut h_settled);
    dirty.update(
        h_settled.finish(),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();

    for &jitter_yaw in &[-170.12f32, -169.84, -170.20, -169.80] {
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: jitter_yaw,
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
        step_frames(&mut app, &sys, &mut anim, 1, 1.0 / 60.0);
        let mut h = StateHasher::new();
        app.state_hash(&mut h);
        dirty.update(h.finish(), anim.has_active(), app.capabilities().continuous_render);
        assert!(!app.capabilities().continuous_render);
        assert!(!dirty.needs_render());
    }

    // Verify stationary route chevrons stay frozen (identical chevron geometry across frames)
    let mut b1 = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut b1);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    step_frames(&mut app, &sys, &mut anim, 30, 1.0 / 60.0);
    let mut b2 = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut b2);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    let tris1: StdVec<StdVec<(f32, f32)>> = b1
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() == 3 => Some(pts.clone()),
            _ => None,
        })
        .collect();
    let tris2: StdVec<StdVec<(f32, f32)>> = b2
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() == 3 => Some(pts.clone()),
            _ => None,
        })
        .collect();
    assert_eq!(tris1, tris2, "stationary route chevrons must stay completely frozen");

    // Verify moving route chevrons DO glide forward smoothly when speed > 0
    app.on_protocol(
        &AppPayload::Nav(NavMessage::VectorFrame(sample_live_frame(2, 350, 0))),
        &sys,
        &mut cmds,
    );
    step_frames(&mut app, &sys, &mut anim, 2, 1.0 / 60.0);
    let mut bm1 = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut bm1);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    step_frames(&mut app, &sys, &mut anim, 18, 1.0 / 60.0);
    let mut bm2 = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut bm2);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    let mtris1: StdVec<StdVec<(f32, f32)>> = bm1
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() == 3 => Some(pts.clone()),
            _ => None,
        })
        .collect();
    let mtris2: StdVec<StdVec<(f32, f32)>> = bm2
        .cmds
        .iter()
        .filter_map(|c| match c {
            DrawCmd::FillPoly { pts, luma: 255, .. } if pts.len() == 3 => Some(pts.clone()),
            _ => None,
        })
        .collect();
    assert_ne!(mtris1, mtris2, "moving route chevrons must glide smoothly forward");
}

#[test]
fn new_standby_starts_without_fake_demo_activates_on_live_nav_and_returns_to_standby_on_stop() {
    let mut app = NavApp::new_standby();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // Standby starts completely inactive with no fake Shanghai demo route or buildings.
    assert_eq!(app.source(), NavSource::Idle);
    assert!(!app.is_active());
    assert!(app.summary().road_name.is_empty());
    assert!(app.vector_frame().route.is_empty());
    assert!(app.vector_frame().buildings.is_empty());
    assert!(app.vector_frame().pois.is_empty());
    assert!(!app.capabilities().continuous_render);
    assert!(!app.capabilities().uses_imu_spatial);

    // Entering NavApp or tapping/rotating crown in standby must NOT launch fake demo route.
    app.on_enter(&sys);
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    step_frames(&mut app, &sys, &mut anim, 5, 1.0 / 60.0);
    assert_eq!(app.source(), NavSource::Idle);
    assert!(!app.is_active());
    assert!(cmds.is_empty(), "standby must not emit fake live_nav_hint");

    // Standby render displays crisp prompt with zero 3D corridor/buildings or fake "复兴中路".
    let mut standby_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut standby_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    standby_backend.assert_all_finite();
    assert!(standby_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text == "未在导航"
    )));
    assert!(standby_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text == "手机打开高德或百度导航后自动同步"
    )));
    assert!(
        !standby_backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::FillPoly { .. })),
        "standby must not draw demo 3D corridor or buildings"
    );
    assert!(!standby_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text.contains("复兴中路")
    )));

    // Real live NavMessage::Summary + VectorFrame seamlessly activate live 3D guidance!
    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            160,
            false,
            NavDisplayMode::Immersive3D,
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Nav(NavMessage::VectorFrame(sample_live_frame(1, 280, 0))),
        &sys,
        &mut cmds,
    );
    assert_eq!(app.source(), NavSource::Live);
    assert!(app.is_active());
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveNavHint(h) if h.contains("瑞金二路")
    )));
    cmds.clear();

    let mut live_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut live_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    live_backend.assert_all_finite();
    assert!(
        live_backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::FillPoly { .. })),
        "live 3D guidance must render 3D buildings and route"
    );
    assert!(live_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text.contains("瑞金二路")
    )));

    // Crown switch to Map2D then Lite guidance also works cleanly during live navigation.
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Map2D);
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.mode(), NavDisplayMode::Lite);
    step_frames(&mut app, &sys, &mut anim, 60, 1.0 / 60.0);
    let mut lite_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut lite_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    assert!(lite_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text.contains("沿瑞金二路")
    )));

    // NavMessage::Stop returns cleanly to standby and clears live_nav_hint.
    app.on_protocol(&AppPayload::Nav(NavMessage::Stop), &sys, &mut cmds);
    assert_eq!(app.source(), NavSource::Idle);
    assert!(!app.is_active());
    assert!(app.summary().road_name.is_empty());
    assert!(app.vector_frame().buildings.is_empty());
    assert!(!app.capabilities().continuous_render);
    assert!(!app.capabilities().uses_imu_spatial);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveNavHint(h) if h.is_empty()
    )));

    let mut stopped_backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut stopped_backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    assert!(stopped_backend.cmds.iter().any(|c| matches!(
        c,
        DrawCmd::DrawText { text, .. } if text == "未在导航"
    )));
}

#[test]
fn map_2d_mode_renders_top_down_vector_map_and_compass() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            120,
            false,
            NavDisplayMode::Map2D,
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Nav(NavMessage::VectorFrame(sample_live_frame(1, 0, 4500))),
        &sys,
        &mut cmds,
    );
    step_frames(&mut app, &sys, &mut anim, 70, 1.0 / 60.0);

    assert_eq!(app.mode(), NavDisplayMode::Map2D);
    assert!((app.map_2d_morph() - 1.0).abs() < 1e-3);
    assert!(
        app.capabilities().uses_imu_spatial,
        "Map2D must enable IMU spatial tracking so the 2D map rotates with the wearer's head"
    );
    assert!(!app.capabilities().continuous_render);

    // Turning head +90° right in Map2D must smoothly track head yaw and rotate the 2D map + compass!
    app.on_input(
        AppInput::ImuMotion {
            yaw_deg: 0.0,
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
    for _ in 0..80 {
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: 90.0,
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
        step_frames(&mut app, &sys, &mut anim, 1, 1.0 / 60.0);
    }
    assert!(
        (app.head_yaw_deg() - 90.0).abs() < 3.0,
        "Map2D head yaw should track full 90° turn, got {}",
        app.head_yaw_deg()
    );

    let mut backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    backend.assert_all_finite();

    // Must render compass ring, "N", compass HUD (45° + 90° = 135° 东南), route/building polygons, and no round_caps.
    assert!(
        backend.cmds.iter().any(|c| matches!(c, DrawCmd::StrokeCircle { .. })),
        "Map2D must draw compass ring"
    );
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::DrawText { text, .. } if text == "N")),
        "Map2D must render North compass indicator"
    );
    assert!(
        backend
            .cmds
            .iter()
            .any(|c| matches!(c, DrawCmd::DrawText { text, .. } if text.contains("东南") && text.contains("135°"))),
        "Map2D compass HUD must reflect heading + head yaw (45° + 90° = 135° 东南)"
    );
    assert!(
        backend.cmds.iter().any(|c| matches!(c, DrawCmd::FillPoly { .. })),
        "Map2D must render 2D route and building polygons"
    );
    assert!(
        !backend.cmds.iter().any(|c| matches!(c, DrawCmd::StrokeLine { round_caps: true, .. })),
        "Map2D must never emit round_caps=true lines"
    );
}

#[test]
fn drone_3d_full_360_head_turn_reveals_side_buildings_true_compass_and_poi_knockout() {
    let mut app = NavApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut hits = HitTable::<32>::new();

    // Place a building and shop directly to the RIGHT (+X = +32m, Z = 0m) of ego, heading North (0°).
    let mut frame = NavVectorFrame {
        seq: 1,
        heading_cdeg: 0,
        speed_cms: 0,
        route: Vec::new(),
        buildings: Vec::new(),
        pois: Vec::new(),
    };
    frame.route.push(RoutePoint { x_dm: 0, z_dm: 0 }).unwrap();
    frame.route.push(RoutePoint { x_dm: 0, z_dm: 400 }).unwrap();
    frame
        .buildings
        .push(BuildingFootprint {
            cx_dm: 320,
            cz_dm: 0,
            w_dm: 100,
            d_dm: 100,
            h_dm: 220,
            yaw_cdeg: 0,
        })
        .unwrap();
    frame
        .pois
        .push(PoiLabel {
            x_dm: 260,
            z_dm: 0,
            name: String::try_from("星巴克").unwrap(),
        })
        .unwrap();

    app.on_protocol(
        &AppPayload::Nav(NavMessage::Summary(sample_live_summary(
            180,
            false,
            NavDisplayMode::Immersive3D,
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(&AppPayload::Nav(NavMessage::VectorFrame(frame)), &sys, &mut cmds);

    // Establish IMU origin at 0°, then turn head +90° right (facing East 90°).
    app.on_input(
        AppInput::ImuMotion {
            yaw_deg: 0.0,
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
    for _ in 0..80 {
        app.on_input(
            AppInput::ImuMotion {
                yaw_deg: 90.0,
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
        step_frames(&mut app, &sys, &mut anim, 1, 1.0 / 60.0);
    }

    assert!(
        (app.head_yaw_deg() - 90.0).abs() < 3.0,
        "drone head yaw should track full 90° turn, got {}",
        app.head_yaw_deg()
    );

    let mut backend = MockBackend::new();
    {
        let mut p = StereoPainter::new(&mut backend);
        app.render(&mut p, &sys, &mut anim, &mut hits);
    }
    backend.assert_all_finite();

    // Right-side building & shop should now be clearly rendered in view, with blank knockout plate!
    assert!(
        backend.cmds.iter().any(|c| matches!(c, DrawCmd::FillPoly { .. })),
        "turning head +90° right must reveal the right-side 3D building"
    );
    assert!(
        backend.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::DrawText { text, .. } if text == "星巴克"
        )),
        "turning head +90° right must show right-side shop label"
    );
    assert!(
        backend.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::FillRect { luma: 0, alpha, .. } if *alpha >= 200
        )),
        "shop label must render a dark knockout blank plate behind text"
    );
    assert!(
        backend.cmds.iter().any(|c| matches!(
            c,
            DrawCmd::DrawText { text, .. } if text.contains("东") && text.contains("90°")
        )),
        "compass HUD must show East 90° when heading North and looking +90° right"
    );
}
