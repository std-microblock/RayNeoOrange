use std::collections::HashSet;
use std::f32::consts::TAU;

use libm::{cosf, sinf};

use crate::{ALL_ICONS, ICON_GRID_SIZE, Icon, IconSink, TransformSink, emit_icon, icon_name};

const MAX_COORD: f32 = 13.0;

/// Strict validation sink that exercises the minimal core `IconSink` trait methods
/// (all default methods like `stroke_polyline`, `stroke_quad`, `stroke_rounded_rect`,
/// `fill_circle`, `fill_poly`, `fill_rounded_rect` expand through these core hooks).
struct CoreValidatorSink {
    icon: Icon,
    ops: usize,
    points: usize,
    in_fill: bool,
    subpath_open: bool,
    fill_depth_errors: usize,
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
    limit: f32,
    origin_x: f32,
    origin_y: f32,
    check_stroke_range: bool,
}

impl CoreValidatorSink {
    fn new(icon: Icon) -> Self {
        Self {
            icon,
            ops: 0,
            points: 0,
            in_fill: false,
            subpath_open: false,
            fill_depth_errors: 0,
            min_x: f32::INFINITY,
            max_x: f32::NEG_INFINITY,
            min_y: f32::INFINITY,
            max_y: f32::NEG_INFINITY,
            limit: MAX_COORD,
            origin_x: 0.0,
            origin_y: 0.0,
            check_stroke_range: true,
        }
    }

    fn with_bounds(mut self, origin_x: f32, origin_y: f32, limit: f32) -> Self {
        self.origin_x = origin_x;
        self.origin_y = origin_y;
        self.limit = limit;
        self.check_stroke_range = false;
        self
    }

    fn check_pt(&mut self, x: f32, y: f32, label: &str) {
        let name = icon_name(self.icon);
        assert!(
            x.is_finite() && y.is_finite(),
            "icon `{name}` emitted non-finite {label}: ({x}, {y})"
        );
        let dx = x - self.origin_x;
        let dy = y - self.origin_y;
        assert!(
            dx >= -self.limit && dx <= self.limit && dy >= -self.limit && dy <= self.limit,
            "icon `{name}` {label} ({x}, {y}) exceeded +/-{} around ({}, {})",
            self.limit,
            self.origin_x,
            self.origin_y
        );
        self.min_x = self.min_x.min(x);
        self.max_x = self.max_x.max(x);
        self.min_y = self.min_y.min(y);
        self.max_y = self.max_y.max(y);
        self.points += 1;
    }

    fn check_stroke_w(&self, w: f32, label: &str) {
        let name = icon_name(self.icon);
        assert!(
            w.is_finite() && w > 0.0,
            "icon `{name}` emitted invalid stroke width {w} in {label}"
        );
        if self.check_stroke_range {
            assert!(
                (0.5..=3.0).contains(&w),
                "icon `{name}` stroke width {w} outside HUD range 0.5..=3.0 in {label}"
            );
        }
    }

    fn assert_finished(&self) {
        let name = icon_name(self.icon);
        assert!(self.ops > 0, "icon `{name}` emitted zero draw operations");
        assert!(self.points > 0, "icon `{name}` emitted zero coordinates");
        assert!(
            !self.in_fill,
            "icon `{name}` left begin_fill open without matching end_fill"
        );
        assert!(
            !self.subpath_open,
            "icon `{name}` left fill subpath open without close()"
        );
        assert_eq!(
            self.fill_depth_errors, 0,
            "icon `{name}` had mismatched begin_fill/end_fill calls"
        );
    }
}

impl IconSink for CoreValidatorSink {
    fn begin_fill(&mut self) {
        if self.in_fill {
            self.fill_depth_errors += 1;
        }
        self.in_fill = true;
    }

    fn move_to(&mut self, x: f32, y: f32) {
        assert!(
            self.in_fill,
            "icon `{}` called move_to outside begin_fill",
            icon_name(self.icon)
        );
        self.subpath_open = true;
        self.ops += 1;
        self.check_pt(x, y, "move_to");
    }

    fn line_to(&mut self, x: f32, y: f32) {
        assert!(
            self.in_fill && self.subpath_open,
            "icon `{}` called line_to outside open fill subpath",
            icon_name(self.icon)
        );
        self.ops += 1;
        self.check_pt(x, y, "line_to");
    }

    fn quad_to(&mut self, cx: f32, cy: f32, x: f32, y: f32) {
        assert!(
            self.in_fill && self.subpath_open,
            "icon `{}` called quad_to outside open fill subpath",
            icon_name(self.icon)
        );
        self.ops += 1;
        self.check_pt(cx, cy, "quad_to ctrl");
        self.check_pt(x, y, "quad_to end");
    }

    fn cubic_to(&mut self, c1x: f32, c1y: f32, c2x: f32, c2y: f32, x: f32, y: f32) {
        assert!(
            self.in_fill && self.subpath_open,
            "icon `{}` called cubic_to outside open fill subpath",
            icon_name(self.icon)
        );
        self.ops += 1;
        self.check_pt(c1x, c1y, "cubic_to c1");
        self.check_pt(c2x, c2y, "cubic_to c2");
        self.check_pt(x, y, "cubic_to end");
    }

    fn close(&mut self) {
        assert!(
            self.in_fill && self.subpath_open,
            "icon `{}` called close without open subpath",
            icon_name(self.icon)
        );
        self.subpath_open = false;
        self.ops += 1;
    }

    fn end_fill(&mut self) {
        if !self.in_fill || self.subpath_open {
            self.fill_depth_errors += 1;
        }
        self.in_fill = false;
    }

    fn stroke_line(&mut self, x0: f32, y0: f32, x1: f32, y1: f32, w: f32) {
        self.check_stroke_w(w, "stroke_line");
        let half = 0.5 * w;
        self.ops += 1;
        self.check_pt(x0, y0, "stroke_line p0");
        self.check_pt(x1, y1, "stroke_line p1");
        // Verify full round-cap stroke envelope remains inside bounds
        self.check_pt(x0 - half, y0 - half, "stroke_line p0 env-");
        self.check_pt(x0 + half, y0 + half, "stroke_line p0 env+");
        self.check_pt(x1 - half, y1 - half, "stroke_line p1 env-");
        self.check_pt(x1 + half, y1 + half, "stroke_line p1 env+");
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, w: f32) {
        let name = icon_name(self.icon);
        assert!(
            r.is_finite() && r > 0.0,
            "icon `{name}` emitted invalid stroke_circle radius {r}"
        );
        self.check_stroke_w(w, "stroke_circle");
        let ext = r + 0.5 * w;
        self.ops += 1;
        self.check_pt(cx, cy, "stroke_circle center");
        self.check_pt(cx - ext, cy - ext, "stroke_circle min");
        self.check_pt(cx + ext, cy + ext, "stroke_circle max");
    }

    fn stroke_arc(
        &mut self,
        cx: f32,
        cy: f32,
        r: f32,
        start_rad: f32,
        sweep_rad: f32,
        w: f32,
    ) {
        let name = icon_name(self.icon);
        assert!(
            r.is_finite() && r > 0.0,
            "icon `{name}` emitted invalid stroke_arc radius {r}"
        );
        assert!(
            start_rad.is_finite() && sweep_rad.is_finite(),
            "icon `{name}` emitted non-finite arc angles ({start_rad}, {sweep_rad})"
        );
        assert!(
            sweep_rad > 0.0 && sweep_rad <= TAU + 1e-3,
            "icon `{name}` emitted non-positive or >TAU arc sweep {sweep_rad}"
        );
        self.check_stroke_w(w, "stroke_arc");
        let half = 0.5 * w;
        self.ops += 1;
        // Sample 32 points along the arc and check outer radius envelope
        const SAMPLES: usize = 32;
        for i in 0..=SAMPLES {
            let t = (i as f32) / (SAMPLES as f32);
            let a = start_rad + sweep_rad * t;
            let px = cx + (r + half) * cosf(a);
            let py = cy + (r + half) * sinf(a);
            self.check_pt(px, py, "stroke_arc outer sample");
            let qx = cx + (r - half).max(0.0) * cosf(a);
            let qy = cy + (r - half).max(0.0) * sinf(a);
            self.check_pt(qx, qy, "stroke_arc inner sample");
        }
    }
}

/// Captures high-level `fill_poly` winding & area checks to confirm every solid polygon
/// uses consistent CW winding in Y-down coordinates (safe under `FillRule::NonZero`).
struct PolyWindingSink {
    icon: Icon,
    poly_count: usize,
}

impl IconSink for PolyWindingSink {
    fn move_to(&mut self, _x: f32, _y: f32) {}
    fn line_to(&mut self, _x: f32, _y: f32) {}
    fn quad_to(&mut self, _cx: f32, _cy: f32, _x: f32, _y: f32) {}
    fn cubic_to(&mut self, _c1x: f32, _c1y: f32, _c2x: f32, _c2y: f32, _x: f32, _y: f32) {}
    fn close(&mut self) {}
    fn stroke_line(&mut self, _x0: f32, _y0: f32, _x1: f32, _y1: f32, _w: f32) {}
    fn stroke_circle(&mut self, _cx: f32, _cy: f32, _r: f32, _w: f32) {}
    fn stroke_arc(
        &mut self,
        _cx: f32,
        _cy: f32,
        _r: f32,
        _start_rad: f32,
        _sweep_rad: f32,
        _w: f32,
    ) {
    }

    fn fill_poly(&mut self, pts: &[(f32, f32)]) {
        let name = icon_name(self.icon);
        assert!(pts.len() >= 3, "icon `{name}` fill_poly has < 3 points");
        let mut twice_area = 0.0f32;
        for i in 0..pts.len() {
            let (x0, y0) = pts[i];
            let (x1, y1) = pts[(i + 1) % pts.len()];
            twice_area += x0 * y1 - x1 * y0;
        }
        assert!(
            twice_area > 0.5,
            "icon `{name}` fill_poly must have positive CW area in Y-down, got 2A={twice_area}"
        );
        self.poly_count += 1;
    }
}

#[test]
fn all_icons_catalog_complete_and_unique() {
    assert_eq!(ALL_ICONS.len(), 48, "expected all 48 HUD icon variants");

    let mut seen_icons = HashSet::new();
    let mut seen_names = HashSet::new();
    for &icon in ALL_ICONS {
        assert!(seen_icons.insert(icon), "duplicate Icon in ALL_ICONS: {icon:?}");
        let name = icon_name(icon);
        assert!(!name.is_empty(), "empty icon_name for {icon:?}");
        assert_eq!(name, icon.name());
        assert!(
            name.bytes().all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_'),
            "icon_name `{name}` should be ASCII snake_case"
        );
        assert!(
            seen_names.insert(name),
            "duplicate icon_name `{name}` in ALL_ICONS"
        );
    }

    // Compile-time exhaustiveness guard: fails to compile if a variant is added to `Icon`
    // without updating this test and `ALL_ICONS`.
    for &icon in ALL_ICONS {
        let _exhaustive = match icon {
            Icon::NavCompass
            | Icon::NavStraight
            | Icon::NavTurnRight
            | Icon::NavTurnLeft
            | Icon::NavSlightRight
            | Icon::NavSlightLeft
            | Icon::NavUturn
            | Icon::NavArrive
            | Icon::PoiDiamond
            | Icon::EgoArrow
            | Icon::AppNav
            | Icon::AppReader
            | Icon::AppMusic
            | Icon::AppSettings
            | Icon::AppClock
            | Icon::AppTimer
            | Icon::AppTeleprompter
            | Icon::AppHome
            | Icon::Play
            | Icon::Pause
            | Icon::SkipPrev
            | Icon::SkipNext
            | Icon::MusicNote
            | Icon::Volume
            | Icon::Bluetooth
            | Icon::BluetoothOff
            | Icon::Phone
            | Icon::Glasses
            | Icon::Battery
            | Icon::BatteryCharging
            | Icon::Brightness
            | Icon::FocusDepth
            | Icon::HeadUp
            | Icon::HeadDown
            | Icon::DoNotDisturb
            | Icon::SleepMoon
            | Icon::PowerOff
            | Icon::Handoff
            | Icon::Notification
            | Icon::WeChat
            | Icon::Message
            | Icon::Calendar
            | Icon::Check
            | Icon::Close
            | Icon::ChevronRight
            | Icon::BackArrow
            | Icon::Warning
            | Icon::Rollback => true,
        };
        assert!(_exhaustive);
    }
}

#[test]
fn every_icon_emits_valid_finite_geometry_within_bounds() {
    for &icon in ALL_ICONS {
        let mut sink = CoreValidatorSink::new(icon);
        emit_icon(icon, &mut sink);
        sink.assert_finished();

        // Also ensure every icon spans a reasonable optical footprint (not collapsed to a point)
        let span_x = sink.max_x - sink.min_x;
        let span_y = sink.max_y - sink.min_y;
        assert!(
            span_x >= 6.0 && span_y >= 6.0,
            "icon `{}` optical footprint too small: {:.2} x {:.2}",
            icon_name(icon),
            span_x,
            span_y
        );
    }
}

#[test]
fn all_filled_polygons_have_cw_winding() {
    let mut total_polys = 0usize;
    for &icon in ALL_ICONS {
        let mut sink = PolyWindingSink {
            icon,
            poly_count: 0,
        };
        icon.emit(&mut sink);
        total_polys += sink.poly_count;
    }
    assert!(total_polys >= 6, "expected filled polygon icons to be exercised");
}

#[test]
fn transform_sink_scales_translates_and_rotates_all_icons() {
    let cx = 120.0f32;
    let cy = 64.0f32;
    let size = 48.0f32; // 2x nominal 24x24 grid
    let scale = size / ICON_GRID_SIZE;

    for &icon in ALL_ICONS {
        // Uniform scale + translation
        let mut sink = CoreValidatorSink::new(icon).with_bounds(cx, cy, MAX_COORD * scale);
        {
            let mut xf = TransformSink::for_size(&mut sink, cx, cy, size);
            emit_icon(icon, &mut xf);
        }
        sink.assert_finished();

        // Uniform scale + translation + non-trivial rotation (diagonal bound = sqrt(2) * MAX_COORD)
        let rot_limit = MAX_COORD * scale * 1.42;
        let mut rot_sink = CoreValidatorSink::new(icon).with_bounds(cx, cy, rot_limit);
        {
            let mut xf = TransformSink::rotated(&mut rot_sink, cx, cy, size, 0.73);
            emit_icon(icon, &mut xf);
        }
        rot_sink.assert_finished();
    }
}
