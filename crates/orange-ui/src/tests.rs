use std::string::String;
use std::vec::Vec;

use orange_anim::{AnimId, DefaultAnimBank};
use orange_icons::Icon;

use crate::backend::{
    MAX_LAYER_DEPTH, RectF, RenderBackend, StereoPainter, TextAlign, Tilt25D, VIEWPORT_CX,
    VIEWPORT_CY, VIEWPORT_H, VIEWPORT_W, VisualProps, depth, luma,
};
use crate::dirty::{DirtyTracker, StateHasher};
use crate::layout::{
    ColLayout, GridLayout, RowLayout, StackAnchor, draw_hairline_divider, draw_minimal_battery,
    draw_progress_line, draw_ring_gauge, draw_status_pill_minimal,
};
use crate::pointer::{
    HitTable, HitTarget, IMU_DEADZONE_SETTLE_S, ImuPointer, WidgetId, wrap_deg_180,
};
use crate::spatial::{SpatialCamera, draw_center_focus_brackets};
use crate::widget_id;

#[derive(Debug, Clone, PartialEq)]
enum MockCmd {
    Clear(u8),
    SetEye(f32, f32),
    SetDepth(f32),
    SetClip(Option<RectF>),
    SetTilt(Tilt25D),
    FillRect {
        r: RectF,
        radius: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    StrokeRect {
        r: RectF,
        radius: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    FillLinearGradRect {
        r: RectF,
        radius: f32,
        p0: (f32, f32),
        p1: (f32, f32),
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
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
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
        pts: Vec<(f32, f32)>,
        luma: u8,
        alpha: u8,
        depth: f32,
    },
    StrokePolyline {
        pts: Vec<(f32, f32)>,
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
        text: String,
        x: f32,
        y: f32,
        size_px: u8,
        luma: u8,
        alpha: u8,
        align: TextAlign,
        depth: f32,
    },
    DrawTextSweep {
        text: String,
        x: f32,
        y: f32,
        size_px: u8,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
        depth: f32,
    },
    RadialDim {
        cx: f32,
        cy: f32,
        outer_r: f32,
        inner_factor: f32,
        alpha: u8,
        depth: f32,
    },
    EdgeFade(f32, f32, f32, f32),
}

#[derive(Default)]
struct MockBackend {
    cmds: Vec<MockCmd>,
    current_depth: f32,
    current_clip: Option<RectF>,
    current_eye: (f32, f32),
    draw_calls: usize,
}

impl MockBackend {
    fn new() -> Self {
        Self::default()
    }
}

impl RenderBackend for MockBackend {
    fn clear(&mut self, luma: u8) {
        self.cmds.push(MockCmd::Clear(luma));
    }

    fn set_eye(&mut self, eye_sign: f32, parallax_scale: f32) {
        self.current_eye = (eye_sign, parallax_scale);
        self.cmds.push(MockCmd::SetEye(eye_sign, parallax_scale));
    }

    fn set_depth(&mut self, depth_px: f32) {
        self.current_depth = depth_px;
        self.cmds.push(MockCmd::SetDepth(depth_px));
    }

    fn set_clip(&mut self, clip: Option<RectF>) {
        self.current_clip = clip;
        self.cmds.push(MockCmd::SetClip(clip));
    }

    fn set_tilt(&mut self, tilt: Tilt25D) {
        self.cmds.push(MockCmd::SetTilt(tilt));
    }

    fn fill_rect(&mut self, r: RectF, radius: f32, luma: u8, alpha: u8) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::FillRect {
            r,
            radius,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn stroke_rect(&mut self, r: RectF, radius: f32, stroke_w: f32, luma: u8, alpha: u8) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::StrokeRect {
            r,
            radius,
            stroke_w,
            luma,
            alpha,
            depth: self.current_depth,
        });
    }

    fn fill_linear_grad_rect(
        &mut self,
        r: RectF,
        radius: f32,
        p0: (f32, f32),
        p1: (f32, f32),
        luma0: u8,
        luma1: u8,
        alpha0: u8,
        alpha1: u8,
    ) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::FillLinearGradRect {
            r,
            radius,
            p0,
            p1,
            luma0,
            luma1,
            alpha0,
            alpha1,
            depth: self.current_depth,
        });
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma: u8, alpha: u8) {
        self.draw_calls += 1;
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
        self.draw_calls += 1;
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
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        stroke_w: f32,
        luma: u8,
        alpha: u8,
    ) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::StrokeArc {
            cx,
            cy,
            r,
            start_rad,
            sweep_rad,
            stroke_w,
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
        self.draw_calls += 1;
        self.cmds.push(MockCmd::StrokeLine {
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
        self.draw_calls += 1;
        self.cmds.push(MockCmd::FillPoly {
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
        self.draw_calls += 1;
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
        rot_rad: f32,
        luma: u8,
        alpha: u8,
    ) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::DrawIcon {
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
        self.draw_calls += 1;
        self.cmds.push(MockCmd::DrawText {
            text: String::from(text),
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
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::DrawTextSweep {
            text: String::from(text),
            x,
            y,
            size_px,
            progress_01,
            feather_px,
            bright_luma,
            dim_luma,
            alpha,
            align,
            depth: self.current_depth,
        });
    }

    fn measure_text(&self, text: &str, size_px: u8) -> (f32, f32) {
        let chars = text.chars().count() as f32;
        (chars * (size_px as f32) * 0.6, size_px as f32)
    }

    fn apply_radial_dim(&mut self, cx: f32, cy: f32, outer_r: f32, inner_factor: f32, alpha: u8) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::RadialDim {
            cx,
            cy,
            outer_r,
            inner_factor,
            alpha,
            depth: self.current_depth,
        });
    }

    fn apply_edge_fade(&mut self, left: f32, right: f32, top: f32, bottom: f32) {
        self.draw_calls += 1;
        self.cmds.push(MockCmd::EdgeFade(left, right, top, bottom));
    }
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

#[test]
fn rect_geometry_and_constants() {
    assert_eq!(VIEWPORT_W, 540.0);
    assert_eq!(VIEWPORT_H, 220.0);
    assert_eq!(depth::CHROME, 0.5);
    assert_eq!(depth::SURFACE, 2.0);
    assert_eq!(depth::ELEVATED, 4.0);
    assert_eq!(depth::HOVER, 5.8);
    assert_eq!(depth::CURSOR, 7.0);
    assert_eq!(luma::BG, 0);
    assert_eq!(luma::FAINT, 34);
    assert_eq!(luma::SUBTLE, 68);
    assert_eq!(luma::DIM, 119);
    assert_eq!(luma::TEXT, 187);
    assert_eq!(luma::BRIGHT, 255);

    let r = RectF::new(10.0, 20.0, 100.0, 40.0);
    assert_eq!(r.center(), (60.0, 40.0));
    assert!(r.contains(10.0, 20.0));
    assert!(r.contains(60.0, 40.0));
    assert!(r.contains(110.0, 60.0));
    assert!(!r.contains(9.9, 40.0));
    assert!(!r.contains(60.0, 60.1));

    let inset = r.inset(5.0, 4.0);
    assert_eq!(inset, RectF::new(15.0, 24.0, 90.0, 32.0));
    assert!(r.inset(60.0, 4.0).is_empty());

    let other = RectF::new(60.0, 30.0, 80.0, 50.0);
    assert_eq!(r.intersect(other), Some(RectF::new(60.0, 30.0, 50.0, 30.0)));
    assert_eq!(r.intersect(RectF::new(200.0, 200.0, 10.0, 10.0)), None);
    assert!(approx(r.distance_to_point(60.0, 40.0), 0.0, 1e-6));
    assert!(approx(r.distance_to_point(113.0, 64.0), 5.0, 1e-4));
}

#[test]
fn visual_props_combine_semantics() {
    let parent = VisualProps {
        depth: 2.0,
        opacity: 0.8,
        offset_x: 10.0,
        offset_y: -5.0,
        scale: 1.5,
        tilt: Tilt25D::new(0.1, -0.2, 0.05),
    };
    let child = VisualProps {
        depth: 1.5,
        opacity: 0.5,
        offset_x: 25.0,
        offset_y: 12.0,
        scale: 0.5,
        tilt: Tilt25D::new(0.05, 0.1, -0.05),
    };

    let c = parent.combine(&child);
    assert!(approx(c.depth, 3.5, 1e-5));
    assert!(approx(c.opacity, 0.4, 1e-5));
    assert!(approx(c.offset_x, 35.0, 1e-5));
    assert!(approx(c.offset_y, 7.0, 1e-5));
    assert!(approx(c.scale, 0.75, 1e-5));
    assert!(approx(c.tilt.pitch_rad, 0.15, 1e-5));
    assert!(approx(c.tilt.yaw_rad, -0.1, 1e-5));
    assert!(approx(c.tilt.roll_rad, 0.0, 1e-5));

    // Identity is a neutral element
    assert_eq!(VisualProps::IDENTITY.combine(&parent), parent);
    assert_eq!(parent.combine(&VisualProps::IDENTITY), parent);
}

#[test]
fn stereo_painter_layer_stack_transforms_and_culls() {
    let mut mock = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut mock);
        painter.clear(luma::BG);
        painter.set_eye(1.0, 1.0);

        let outer = VisualProps::IDENTITY
            .with_depth(depth::SURFACE)
            .with_opacity(0.5)
            .with_offset(10.0, 20.0)
            .with_scale(2.0);

        painter.with_layer(outer, |p| {
            assert_eq!(p.layer_depth(), 1);
            p.fill_rect(RectF::new(5.0, 4.0, 10.0, 8.0), 2.0, luma::TEXT, 200);

            let inner = VisualProps::IDENTITY
                .with_depth(depth::ELEVATED)
                .with_opacity(0.5)
                .with_offset(3.0, -2.0)
                .with_scale(0.5);
            p.with_layer(inner, |p2| {
                assert_eq!(p2.layer_depth(), 2);
                // Combined: depth=6.0, opacity=0.25, offset=(13, 18), scale=1.0
                p2.fill_circle(10.0, 12.0, 6.0, luma::BRIGHT, 200);
                p2.draw_text_sweep(
                    "Lyric",
                    100.0,
                    50.0,
                    18,
                    0.5,
                    12.0,
                    luma::BRIGHT,
                    luma::DIM,
                    255,
                    TextAlign::Center,
                );
            });

            // Zero-opacity layer must cull draw calls completely
            p.with_opacity(0.0, |p_hidden| {
                p_hidden.fill_rect(RectF::new(0.0, 0.0, 50.0, 50.0), 0.0, luma::BRIGHT, 255);
                p_hidden.draw_icon(Icon::AppMusic, 20.0, 20.0, 24.0, 0.0, luma::BRIGHT, 255);
            });
        });

        assert_eq!(painter.layer_depth(), 0);
        assert!(approx(painter.current().depth, 0.0, 1e-6));
        painter.apply_edge_fade(12.0, 12.0, 8.0, 8.0);
    }

    assert_eq!(mock.draw_calls, 4); // outer fill_rect + inner fill_circle + sweep + edge_fade

    // Verify outer transformed rect: x=5*2+10=20, y=4*2+20=28, w=20, h=16, radius=4, alpha=100, depth=2.0
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::FillRect { r, radius, luma, alpha, depth }
            if approx(r.x, 20.0, 1e-4)
            && approx(r.y, 28.0, 1e-4)
            && approx(r.w, 20.0, 1e-4)
            && approx(r.h, 16.0, 1e-4)
            && approx(*radius, 4.0, 1e-4)
            && *luma == luma::TEXT
            && *alpha == 100
            && approx(*depth, 2.0, 1e-4)
    )));

    // Verify inner transformed circle: cx=10*1+13=23, cy=12*1+18=30, r=6, alpha=50, depth=6.0
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::FillCircle { cx, cy, r, luma, alpha, depth }
            if approx(*cx, 23.0, 1e-4)
            && approx(*cy, 30.0, 1e-4)
            && approx(*r, 6.0, 1e-4)
            && *luma == luma::BRIGHT
            && *alpha == 50
            && approx(*depth, 6.0, 1e-4)
    )));

    // Verify text sweep transformed and scaled opacity (255 * 0.25 = 64)
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep { text, x, y, progress_01, alpha, depth, .. }
            if text == "Lyric"
            && approx(*x, 113.0, 1e-4)
            && approx(*y, 68.0, 1e-4)
            && approx(*progress_01, 0.5, 1e-4)
            && *alpha == 64
            && approx(*depth, 6.0, 1e-4)
    )));

    // Depth restored to 0.0 after popping back to root
    assert!(approx(mock.current_depth, 0.0, 1e-5));
}

#[test]
fn stereo_painter_clip_stack_and_overflow_safety() {
    let mut mock = MockBackend::new();
    let mut painter = StereoPainter::new(&mut mock);

    painter.with_clip(RectF::new(10.0, 10.0, 100.0, 100.0), |p| {
        assert_eq!(p.current_clip(), Some(RectF::new(10.0, 10.0, 100.0, 100.0)));
        p.with_clip(RectF::new(60.0, 50.0, 100.0, 100.0), |p2| {
            assert_eq!(p2.current_clip(), Some(RectF::new(60.0, 50.0, 50.0, 60.0)));
        });
        assert_eq!(p.current_clip(), Some(RectF::new(10.0, 10.0, 100.0, 100.0)));
    });
    assert_eq!(painter.current_clip(), None);

    // Push past MAX_LAYER_DEPTH and pop all cleanly without panic or state corruption
    for _ in 0..(MAX_LAYER_DEPTH + 4) {
        painter.push_layer(VisualProps::IDENTITY.with_depth(1.0));
    }
    assert_eq!(painter.layer_depth(), MAX_LAYER_DEPTH + 4);
    for _ in 0..(MAX_LAYER_DEPTH + 4) {
        painter.pop_layer();
    }
    assert_eq!(painter.layer_depth(), 0);
    assert!(approx(painter.current().depth, 0.0, 1e-6));

    // Long transformed polyline (> 64 vertices) chunks cleanly with zero heap allocation
    let mut long_pts = [(0.0f32, 0.0f32); 100];
    for (i, slot) in long_pts.iter_mut().enumerate() {
        *slot = (i as f32, (i as f32) * 0.5);
    }
    let before = painter.backend().draw_calls;
    painter.with_offset(5.0, 3.0, |p| {
        p.stroke_polyline(&long_pts, 1.5, true, luma::TEXT, 255);
    });
    // 2 chunks (64 + 37 pts) + 1 closing segment
    assert_eq!(painter.backend().draw_calls - before, 3);
}

#[test]
fn hit_table_depth_priority_and_idempotency() {
    let mut hits: HitTable<4> = HitTable::new();
    let bg_id = widget_id!("bg_card");
    let fg_id = widget_id!("fg_btn");
    let anim_roundtrip = WidgetId::from_anim_id(AnimId::from_str("fg_btn"));
    assert_eq!(fg_id, anim_roundtrip);

    assert!(hits.register(HitTarget::new(
        bg_id,
        RectF::new(100.0, 50.0, 120.0, 80.0),
        depth::SURFACE,
    )));
    assert!(hits.register(HitTarget::new(
        fg_id,
        RectF::new(140.0, 70.0, 60.0, 40.0),
        depth::ELEVATED,
    )));

    // Overlapping point hits higher depth foreground widget
    let hit = hits.hit_test(160.0, 85.0).expect("must hit fg");
    assert_eq!(hit.id, fg_id);

    // Non-overlapping region hits background
    let hit_bg = hits.hit_test(110.0, 60.0).expect("must hit bg");
    assert_eq!(hit_bg.id, bg_id);

    // Re-registering same ID updates in-place (dual-eye safe)
    assert!(hits.push(
        fg_id,
        RectF::new(140.0, 70.0, 60.0, 40.0),
        depth::CHROME,
        0.6,
    ));
    assert_eq!(hits.len(), 2);
    // Now bg (depth::SURFACE) has higher depth than fg (depth::CHROME)
    assert_eq!(hits.hit_test(160.0, 85.0).unwrap().id, bg_id);

    // Empty space misses
    assert!(hits.hit_test(10.0, 10.0).is_none());
}

#[test]
fn imu_pointer_disabled_by_default_magnetic_snap_hover_spring_and_draw() {
    let mut ptr = ImuPointer::new();
    assert!(!ptr.enabled, "ImuPointer MUST start disabled by default");

    let mut hits: HitTable<8> = HitTable::new();
    let tile_id = widget_id!("qp_brightness");
    let tile_rect = RectF::new(200.0, 80.0, 80.0, 60.0); // center (240, 110)
    hits.register(HitTarget::new(tile_id, tile_rect, depth::ELEVATED).with_magnet(0.5));

    // When disabled, updates & draws are no-ops
    assert_eq!(ptr.update_with_raw_pos(210.0, 90.0, 1.0 / 60.0, &hits), None);
    let mut mock_off = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut mock_off);
        ptr.draw(&mut painter);
    }
    assert_eq!(mock_off.draw_calls, 0);

    // Enable pointer and move inside tile off-center at (210, 90)
    ptr.set_enabled(true);
    let mut anim = DefaultAnimBank::new();

    // Prime hover slot while unhovered -> settled at 0.0
    anim.begin_frame(1.0 / 60.0);
    let h0 = ptr.hover_factor(&mut anim, tile_id);
    anim.end_frame();
    assert!(approx(h0, 0.0, 1e-5));
    assert!(!anim.has_active());

    // Simulate 1.2 seconds of hovering at raw (210, 90) with magnet = 0.5 -> expected target (225, 100)
    let mut hover_mid = 0.0;
    for frame in 0..72 {
        let hovered = ptr.update_with_raw_pos(210.0, 90.0, 1.0 / 60.0, &hits);
        assert_eq!(hovered, Some(tile_id));
        anim.begin_frame(1.0 / 60.0);
        let h = ptr.hover_factor(&mut anim, tile_id);
        anim.end_frame();
        if frame == 6 {
            hover_mid = h;
        }
    }

    // Hover spring rises smoothly through (0, 1) and converges near 1.0
    assert!(hover_mid > 0.05 && hover_mid < 0.99);
    let h_settled = ptr.hover_factor(&mut anim, tile_id);
    assert!(approx(h_settled, 1.0, 0.02));

    // Cursor magnetically settled at lerp((210, 90), (240, 110), 0.5) = (225, 100)
    let (px, py) = ptr.position();
    assert!(approx(px, 225.0, 0.25), "expected ~225.0, got {px}");
    assert!(approx(py, 100.0, 0.25), "expected ~100.0, got {py}");

    // Verify draw emits radial dim + crisp ring + center dot on depth::CURSOR
    let mut mock_on = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut mock_on);
        ptr.draw(&mut painter);
    }
    assert!(mock_on.cmds.iter().any(|c| matches!(
        c,
        MockCmd::RadialDim { outer_r, inner_factor, depth, .. }
            if approx(*outer_r, 25.0, 1e-4)
            && approx(*inner_factor, 0.20, 1e-4)
            && approx(*depth, depth::CURSOR, 1e-4)
    )));
    assert!(mock_on.cmds.iter().any(|c| matches!(
        c,
        MockCmd::StrokeCircle { r, stroke_w, depth, .. }
            if approx(*r, 7.2, 1e-4)
            && approx(*stroke_w, 1.6, 1e-4)
            && approx(*depth, depth::CURSOR, 1e-4)
    )));
    assert!(mock_on.cmds.iter().any(|c| matches!(
        c,
        MockCmd::FillCircle { r, depth, .. }
            if approx(*r, 1.4, 1e-4)
            && approx(*depth, depth::CURSOR, 1e-4)
    )));

    // Move away and confirm hover spring settles cleanly back to 0.0
    for _ in 0..90 {
        let hovered = ptr.update_with_raw_pos(30.0, 30.0, 1.0 / 60.0, &hits);
        assert_eq!(hovered, None);
        anim.begin_frame(1.0 / 60.0);
        let _ = ptr.hover_factor(&mut anim, tile_id);
        anim.end_frame();
    }
    assert!(!anim.has_active());
    assert!(approx(ptr.hover_factor(&mut anim, tile_id), 0.0, 1e-4));
}

#[test]
fn spatial_camera_projection_imu_snap_and_reticle() {
    let mut cam = SpatialCamera::new();
    cam.set_bounds(Some(RectF::new(-300.0, -100.0, 600.0, 200.0)));

    // Centered focused vs unfocused projection
    let focused = cam.project_item(0.0, 0.0, 1.0);
    let unfocused = cam.project_item(0.0, 0.0, 0.0);
    assert!(approx(focused.screen_x, VIEWPORT_CX, 1e-4));
    assert!(approx(focused.screen_y, VIEWPORT_CY, 1e-4));
    assert!(approx(focused.yaw_tilt, 0.0, 1e-5));
    assert!(approx(focused.focus_01, 1.0, 1e-5));
    assert!(approx(focused.opacity, 1.0, 1e-5));
    assert!(focused.depth > unfocused.depth);
    assert!(focused.scale > unfocused.scale);

    // Peripheral item curves inward, tilts inward, recedes in depth
    let right_item = cam.project_item(180.0, 0.0, 0.0);
    assert!(right_item.screen_x > VIEWPORT_CX);
    assert!(right_item.screen_x - VIEWPORT_CX < 180.0);
    assert!(right_item.yaw_tilt < 0.0);
    assert!(right_item.depth < focused.depth);
    assert!(right_item.is_visible());

    // Far off-screen item is cleanly edge-clipped to opacity 0.0
    let clipped = cam.project_item(500.0, 0.0, 0.0);
    assert!(!clipped.is_visible());
    assert!(approx(clipped.opacity, 0.0, 1e-5));

    // IMU pan moves smoothly and respects bounds:
    // Right-handed silicon gaze: head right (-10° yaw) -> +140 px, head up (+4° pitch) -> -40 px.
    for _ in 0..90 {
        cam.update_from_imu(-10.0, 4.0, 1.0 / 60.0);
    }
    let (px, py) = cam.pan();
    assert!(approx(px, 140.0, 0.5), "expected ~140.0, got {px}");
    assert!(approx(py, -40.0, 0.5), "expected ~-40.0, got {py}");

    // Magnetic snap to nearest spatial anchor
    let anchors = [(-150.0, 0.0), (0.0, 0.0), (150.0, 0.0)];
    let snapped = cam.snap_to_nearest(&anchors, 80.0);
    assert_eq!(snapped, Some(2));
    for _ in 0..90 {
        cam.step(1.0 / 60.0);
    }
    assert!(!cam.is_active());
    assert!(approx(cam.pan().0, 150.0, 0.1));
    assert!(approx(cam.pan().1, 0.0, 0.1));

    // Optical center focus brackets emit 4 corner polylines
    let mut mock = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut mock);
        draw_center_focus_brackets(&mut painter, 96.0, 72.0, luma::BRIGHT, 220);
    }
    let poly_count = mock
        .cmds
        .iter()
        .filter(|c| matches!(c, MockCmd::StrokePolyline { closed: false, .. }))
        .count();
    assert_eq!(poly_count, 4);
}

#[test]
fn layout_helpers_and_decardified_primitives() {
    let container = RectF::new(0.0, 0.0, 220.0, 100.0);

    // RowLayout
    let mut row = RowLayout::new(container, 10.0);
    let a = row.next(50.0);
    let b = row.next(60.0);
    let c = row.next_right(40.0);
    assert_eq!(a, RectF::new(0.0, 0.0, 50.0, 100.0));
    assert_eq!(b, RectF::new(60.0, 0.0, 60.0, 100.0));
    assert_eq!(c, RectF::new(180.0, 0.0, 40.0, 100.0));
    assert_eq!(row.remaining(), RectF::new(130.0, 0.0, 40.0, 100.0));

    // ColLayout
    let mut col = ColLayout::new(container, 10.0);
    assert_eq!(col.next(20.0), RectF::new(0.0, 0.0, 220.0, 20.0));
    assert_eq!(col.next_bottom(30.0), RectF::new(0.0, 70.0, 220.0, 30.0));
    assert_eq!(col.remaining(), RectF::new(0.0, 30.0, 220.0, 30.0));

    // GridLayout (2x2 with 20px gap)
    let grid = GridLayout::new(RectF::new(0.0, 0.0, 220.0, 120.0), 2, 2, 20.0, 20.0);
    assert_eq!(grid.cell_size(), (100.0, 50.0));
    assert_eq!(grid.cell(0, 0), RectF::new(0.0, 0.0, 100.0, 50.0));
    assert_eq!(grid.cell(1, 1), RectF::new(120.0, 70.0, 100.0, 50.0));
    assert_eq!(grid.cell_index(3), grid.cell(1, 1));
    assert_eq!(grid.cell_span(0, 0, 2, 1), RectF::new(0.0, 0.0, 220.0, 50.0));

    // StackAnchor
    let centered = container.place_aligned(40.0, 20.0, StackAnchor::Center);
    assert_eq!(centered, RectF::new(90.0, 40.0, 40.0, 20.0));
    let br = container.place_aligned(40.0, 20.0, StackAnchor::BottomRight);
    assert_eq!(br, RectF::new(180.0, 80.0, 40.0, 20.0));

    // De-cardified optical primitives execute cleanly without heavy bordered card boxes
    let mut mock = MockBackend::new();
    {
        let mut painter = StereoPainter::new(&mut mock);
        draw_hairline_divider(&mut painter, 20.0, 28.0, 520.0, 28.0, luma::SUBTLE, 180);
        draw_minimal_battery(&mut painter, 480.0, 8.0, 28.0, 12.0, 75, true, luma::TEXT, 255);
        draw_progress_line(&mut painter, 40.0, 190.0, 460.0, 0.6, 2.0, luma::SUBTLE, luma::BRIGHT, 255);
        draw_ring_gauge(&mut painter, 120.0, 110.0, 28.0, 3.0, 0.72, luma::SUBTLE, luma::BRIGHT, 255);
        draw_status_pill_minimal(
            &mut painter,
            RectF::new(200.0, 90.0, 140.0, 32.0),
            Some(Icon::Bluetooth),
            "CONNECTED",
            14,
            0.85,
            255,
        );
    }
    assert!(mock.draw_calls >= 12);
    assert!(mock.cmds.iter().any(|c| matches!(c, MockCmd::StrokeArc { .. })));
    assert!(mock.cmds.iter().any(|c| matches!(c, MockCmd::DrawIcon { icon: Icon::Bluetooth, .. })));
    assert!(mock.cmds.iter().any(|c| matches!(c, MockCmd::DrawIcon { icon: Icon::BatteryCharging, .. })));
}

#[test]
fn dirty_tracker_power_gating_and_state_hasher() {
    let mut dirty = DirtyTracker::new();

    // First frame always renders immediately
    assert!(dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), 0);

    let mut h1 = StateHasher::new();
    h1.write_u8(12);
    h1.write_str("12:30");
    h1.write_f32_quantized(10.02, 0.5);
    let hash_a = h1.finish();

    // Sub-quantization float jitter produces identical hash
    let mut h2 = StateHasher::new();
    h2.write_u8(12);
    h2.write_str("12:30");
    h2.write_f32_quantized(10.18, 0.5);
    assert_eq!(hash_a, h2.finish());

    // Commit first frame -> idle with GPU & display clocks OFF
    dirty.update(hash_a, false, false);
    dirty.mark_rendered();
    dirty.update(hash_a, false, false);
    assert!(!dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), DirtyTracker::DEFAULT_IDLE_SLEEP_MS);

    // Active animation wakes up at 60 Hz cadence (~16 ms)
    dirty.update(hash_a, true, false);
    assert!(dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), DirtyTracker::DEFAULT_ACTIVE_FRAME_MS);

    // Once animation settles -> back to sleep
    dirty.update(hash_a, false, false);
    assert!(!dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), DirtyTracker::DEFAULT_IDLE_SLEEP_MS);

    // Continuous render (3D Nav / live lyrics) runs at steady ~30 Hz cadence (~33 ms)
    dirty.update(hash_a, false, true);
    assert!(dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), DirtyTracker::DEFAULT_CONTINUOUS_FRAME_MS);

    // State change demands immediate wakeup (0 ms)
    dirty.update(hash_a.wrapping_add(1), false, false);
    assert!(dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), 0);
    dirty.mark_rendered();
    assert!(!dirty.needs_render());

    // Explicit force_redraw works once and clears on mark_rendered()
    dirty.mark_dirty();
    assert!(dirty.needs_render());
    assert_eq!(dirty.recommended_sleep_ms(), 0);
    dirty.mark_rendered();
    assert!(!dirty.needs_render());

    // Smart next-minute idle sleep (P1-1): sleeps up to MAX_IDLE_SLEEP_MS (5000 ms) when
    // static and clamps cleanly as the wall-clock minute boundary approaches.
    assert_eq!(DirtyTracker::DEFAULT_IDLE_SLEEP_MS, 2_000);
    assert_eq!(DirtyTracker::MAX_IDLE_SLEEP_MS, 5_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(0), 5_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(30), 5_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(55), 5_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(56), 4_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(57), 3_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(58), 2_000);
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(59), 1_000);
    let hash_b = hash_a.wrapping_add(1);
    dirty.update(hash_b, true, false);
    assert_eq!(
        dirty.recommended_sleep_ms_with_next_minute(10),
        DirtyTracker::DEFAULT_ACTIVE_FRAME_MS
    );
    dirty.update(hash_b, false, true);
    assert_eq!(
        dirty.recommended_sleep_ms_with_next_minute(10),
        DirtyTracker::DEFAULT_CONTINUOUS_FRAME_MS
    );
    dirty.mark_dirty();
    assert_eq!(dirty.recommended_sleep_ms_with_next_minute(10), 0);
}

#[test]
fn wrap_deg_180_and_imu_seam_continuity() {
    assert!(approx(wrap_deg_180(0.0), 0.0, 1e-5));
    assert!(approx(wrap_deg_180(179.0), 179.0, 1e-5));
    assert!(approx(wrap_deg_180(-180.0), -180.0, 1e-5));
    assert!(approx(wrap_deg_180(180.0), -180.0, 1e-5));
    assert!(approx(wrap_deg_180(181.0), -179.0, 1e-5));
    assert!(approx(wrap_deg_180(-181.0), 179.0, 1e-5));
    assert!(approx(wrap_deg_180(-358.0), 2.0, 1e-4));
    assert!(approx(wrap_deg_180(358.0), -2.0, 1e-4));
    assert!(approx(wrap_deg_180(720.0), 0.0, 1e-4));
    assert!(approx(wrap_deg_180(-540.0), -180.0, 1e-4));
    assert!(approx(wrap_deg_180(f32::NAN), 0.0, 1e-5));
    assert!(approx(wrap_deg_180(f32::INFINITY), 0.0, 1e-5));

    // ImuPointer across ±180° yaw seam: origin 179° -> yaw -179° is +2° left (-36 px), not -358° right!
    let mut ptr = ImuPointer::new();
    let hits: HitTable<4> = HitTable::new();
    ptr.set_enabled(true);
    ptr.recenter(179.0, 0.0);
    for _ in 0..45 {
        ptr.update_from_imu(-179.0, 0.0, 1.0 / 60.0, &hits);
    }
    let expected_x = VIEWPORT_CX - 2.0 * ImuPointer::DEFAULT_YAW_PX_PER_DEG;
    assert!(
        approx(ptr.position().0, expected_x, 0.5),
        "expected ~{expected_x}, got {}",
        ptr.position().0
    );

    // SpatialCamera across ±180° yaw seam: origin 179° -> yaw -179° is +2° left (-28 px)!
    let mut cam = SpatialCamera::new();
    cam.recenter_imu(179.0, 0.0);
    for _ in 0..90 {
        cam.update_from_imu(-179.0, 0.0, 1.0 / 60.0);
    }
    let expected_pan = -2.0 * SpatialCamera::DEFAULT_YAW_PX_PER_DEG;
    assert!(
        approx(cam.pan().0, expected_pan, 0.5),
        "expected ~{expected_pan}, got {}",
        cam.pan().0
    );
}

#[test]
fn imu_deadzone_hysteresis_and_set_anchor_pos() {
    let mut ptr = ImuPointer::new();
    let hits: HitTable<4> = HitTable::new();
    ptr.set_enabled(true);
    ptr.recenter(10.0, -2.0);

    // 1. Stationary micro-jitter (< 0.28°) is ignored -> zero cursor motion & is_active() == false
    for i in 0..20 {
        let jitter = if i % 2 == 0 { 0.18 } else { -0.18 };
        ptr.update_from_imu(10.0 + jitter, -2.0 + jitter * 0.5, 1.0 / 60.0, &hits);
    }
    assert!(!ptr.is_imu_moving());
    assert!(!ptr.is_active());
    assert!(approx(ptr.position().0, VIEWPORT_CX, 1e-4));
    assert!(approx(ptr.position().1, VIEWPORT_CY, 1e-4));

    // 2. Breakout past 0.28° (+yaw = head left -> cursor moves left) enters fine-tracking mode down to 0.06°
    ptr.update_from_imu(10.5, -2.0, 1.0 / 60.0, &hits);
    assert!(ptr.is_imu_moving());
    let after_breakout_raw = ptr.raw_position().0;
    assert!(after_breakout_raw < VIEWPORT_CX - 5.0);

    // Fine +0.10° left delta while moving tracks smoothly further left
    ptr.update_from_imu(10.6, -2.0, 1.0 / 60.0, &hits);
    assert!(ptr.raw_position().0 < after_breakout_raw - 1.0);
    let after_fine_raw = ptr.raw_position().0;

    // Sub-0.06° noise for 300 ms does NOT move raw_pos and re-enters stationary deadzone
    let settle_steps = ((IMU_DEADZONE_SETTLE_S / 0.016).ceil() as usize) + 2;
    for i in 0..settle_steps {
        let tiny = if i % 2 == 0 { 0.02 } else { -0.02 };
        ptr.update_from_imu(10.6 + tiny, -2.0, 0.016, &hits);
    }
    assert!(!ptr.is_imu_moving());
    assert!(approx(ptr.raw_position().0, after_fine_raw, 1e-4));

    // Once stationary again, 0.20° noise is rejected again!
    ptr.update_from_imu(10.8, -2.0, 0.016, &hits);
    assert!(!ptr.is_imu_moving());
    assert!(approx(ptr.raw_position().0, after_fine_raw, 1e-4));

    // 3. set_anchor_pos re-maps current head pose across ±180° without snap-back
    ptr.set_anchor_pos(179.0, -5.0, 120.0, 76.5);
    assert!(approx(ptr.raw_position().0, 120.0, 1e-4));
    assert!(approx(ptr.raw_position().1, 76.5, 1e-4));
    // Noise around anchor does not snap back
    ptr.update_from_imu(179.15, -5.05, 0.016, &hits);
    assert!(approx(ptr.raw_position().0, 120.0, 1e-4));
    assert!(approx(ptr.raw_position().1, 76.5, 1e-4));
    // Deliberate +2° left turn across ±180° glides smoothly left from (120.0, 76.5)
    ptr.update_from_imu(-179.0, -5.0, 0.016, &hits);
    assert!(approx(
        ptr.raw_position().0,
        120.0 - 2.0 * ImuPointer::DEFAULT_YAW_PX_PER_DEG,
        0.1
    ));
    assert!(approx(ptr.raw_position().1, 76.5, 0.1));

    // 4. SpatialCamera deadzone works identically (including HubApp's dt=0 + step(dt) pattern)
    let mut cam = SpatialCamera::new();
    cam.recenter_imu(5.0, 1.0);
    for i in 0..15 {
        let jitter = if i % 2 == 0 { 0.15 } else { -0.15 };
        cam.update_from_imu(5.0 + jitter, 1.0 - jitter * 0.5, 0.0);
        cam.step(0.016);
    }
    assert!(!cam.is_imu_moving());
    assert!(!cam.is_active());
    assert!(approx(cam.pan().0, 0.0, 1e-4));

    // +1.0° yaw (head left) pans camera left (-DEFAULT_YAW_PX_PER_DEG)
    cam.update_from_imu(6.0, 1.0, 0.0);
    cam.step(0.016);
    assert!(cam.is_imu_moving());
    assert!(approx(
        cam.target().0,
        -SpatialCamera::DEFAULT_YAW_PX_PER_DEG,
        0.1
    ));

    // Settle back to stationary over 300ms using dt=0 + step(0.016)
    for _ in 0..settle_steps {
        cam.update_from_imu(6.02, 1.0, 0.0);
        cam.step(0.016);
    }
    assert!(!cam.is_imu_moving());
}

#[test]
fn edge_clamped_dynamic_reanchoring_pointer_and_spatial_camera() {
    const MARGIN: f32 = 12.0;
    let hits: HitTable<4> = HitTable::new();

    // 1. ImuPointer: slam hard LEFT (+60° yaw, far past left margin), then reverse -2° RIGHT to +58°.
    // Expected: pointer immediately moves right off the left edge with zero backlash!
    let mut ptr = ImuPointer::new();
    ptr.set_enabled(true);
    ptr.recenter(0.0, 0.0);
    for deg in (1..=60).map(|d| d as f32) {
        ptr.update_from_imu(deg, 0.0, 1.0 / 60.0, &hits);
    }
    assert!(
        approx(ptr.raw_position().0, MARGIN, 0.05),
        "expected pointer pinned at left margin {}, got {}",
        MARGIN,
        ptr.raw_position().0
    );
    ptr.update_from_imu(58.0, 0.0, 1.0 / 60.0, &hits);
    let expected_right_x = MARGIN + 2.0 * ImuPointer::DEFAULT_YAW_PX_PER_DEG;
    assert!(
        approx(ptr.raw_position().0, expected_right_x, 0.5),
        "reversing -2° right off left edge must immediately move right to ~{expected_right_x}, got {}",
        ptr.raw_position().0
    );

    // Slam hard RIGHT across the ±180° yaw seam (-160° -> -179° -> +179° -> +160°), then reverse +2° LEFT.
    ptr.recenter(-160.0, 0.0);
    for step in 1..=40 {
        let yaw = wrap_deg_180(-160.0 - step as f32);
        ptr.update_from_imu(yaw, 0.0, 1.0 / 60.0, &hits);
    }
    let right_edge = VIEWPORT_W - MARGIN;
    assert!(approx(ptr.raw_position().0, right_edge, 0.05));
    // Reverse +2° left from +160° -> +162°: must move left immediately!
    ptr.update_from_imu(162.0, 0.0, 1.0 / 60.0, &hits);
    let expected_left_x = right_edge - 2.0 * ImuPointer::DEFAULT_YAW_PX_PER_DEG;
    assert!(
        approx(ptr.raw_position().0, expected_left_x, 0.5),
        "reversing +2° left off right edge across ±180° must move left to ~{expected_left_x}, got {}",
        ptr.raw_position().0
    );

    // Slam pitch past top edge (+40° up -> MARGIN), reversing -2° down immediately detaches!
    ptr.recenter(0.0, 0.0);
    for deg in (1..=40).map(|d| d as f32) {
        ptr.update_from_imu(0.0, deg, 1.0 / 60.0, &hits);
    }
    assert!(approx(ptr.raw_position().1, MARGIN, 0.05));
    ptr.update_from_imu(0.0, 38.0, 1.0 / 60.0, &hits);
    assert!(
        approx(
            ptr.raw_position().1,
            MARGIN + 2.0 * ImuPointer::DEFAULT_PITCH_PX_PER_DEG,
            0.5
        ),
        "reversing -2° pitch down off top edge must move down immediately, got {}",
        ptr.raw_position().1
    );

    // Slam pitch past bottom edge (-40° down -> VIEWPORT_H - MARGIN), reversing +2° up immediately detaches!
    ptr.recenter(0.0, 0.0);
    for deg in (1..=40).map(|d| -(d as f32)) {
        ptr.update_from_imu(0.0, deg, 1.0 / 60.0, &hits);
    }
    let bottom_edge = VIEWPORT_H - MARGIN;
    assert!(approx(ptr.raw_position().1, bottom_edge, 0.05));
    ptr.update_from_imu(0.0, -38.0, 1.0 / 60.0, &hits);
    assert!(
        approx(
            ptr.raw_position().1,
            bottom_edge - 2.0 * ImuPointer::DEFAULT_PITCH_PX_PER_DEG,
            0.5
        ),
        "reversing +2° pitch up off bottom edge must move up immediately, got {}",
        ptr.raw_position().1
    );

    // 2. SpatialCamera: bounded virtual screen [-164..164, -66..66], slam hard LEFT (+60°)
    // and UP (+36°), then reverse -2° right / -2° down -> target immediately detaches from both walls!
    let mut cam = SpatialCamera::new();
    cam.set_bounds(Some(RectF::new(-164.0, -66.0, 328.0, 132.0)));
    cam.recenter_imu(0.0, 0.0);
    for step in 1..=60 {
        let yaw = step as f32;
        let pitch = (step as f32) * 0.6;
        cam.update_from_imu(yaw, pitch, 0.0);
        cam.step(1.0 / 60.0);
    }
    assert!(approx(cam.target().0, -164.0, 0.05));
    assert!(approx(cam.target().1, -66.0, 0.05));

    // Immediate -2° yaw (right) / -2° pitch (down) reversal detaches off both boundaries with zero dead-zone!
    cam.update_from_imu(58.0, 34.0, 0.0);
    let expected_cam_x = -164.0 + 2.0 * SpatialCamera::DEFAULT_YAW_PX_PER_DEG;
    let expected_cam_y = -66.0 + 2.0 * SpatialCamera::DEFAULT_PITCH_PX_PER_DEG;
    assert!(
        approx(cam.target().0, expected_cam_x, 0.5),
        "SpatialCamera X must move off left wall immediately to ~{expected_cam_x}, got {}",
        cam.target().0
    );
    assert!(
        approx(cam.target().1, expected_cam_y, 0.5),
        "SpatialCamera Y must move off top wall immediately to ~{expected_cam_y}, got {}",
        cam.target().1
    );

    // Slam hard RIGHT (-60°) and DOWN (-36°) to (+164, +66), then reverse +2° left / +2° up!
    cam.recenter_imu(0.0, 0.0);
    for step in 1..=60 {
        let yaw = -(step as f32);
        let pitch = -((step as f32) * 0.6);
        cam.update_from_imu(yaw, pitch, 0.0);
        cam.step(1.0 / 60.0);
    }
    assert!(approx(cam.target().0, 164.0, 0.05));
    assert!(approx(cam.target().1, 66.0, 0.05));

    cam.update_from_imu(-58.0, -34.0, 0.0);
    let expected_cam_rx = 164.0 - 2.0 * SpatialCamera::DEFAULT_YAW_PX_PER_DEG;
    let expected_cam_by = 66.0 - 2.0 * SpatialCamera::DEFAULT_PITCH_PX_PER_DEG;
    assert!(
        approx(cam.target().0, expected_cam_rx, 0.5),
        "SpatialCamera X must move off right wall immediately to ~{expected_cam_rx}, got {}",
        cam.target().0
    );
    assert!(
        approx(cam.target().1, expected_cam_by, 0.5),
        "SpatialCamera Y must move off bottom wall immediately to ~{expected_cam_by}, got {}",
        cam.target().1
    );
}
