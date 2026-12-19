//! Navigation & spatial guidance HUD icons (`-12.0..=12.0` centered grid).

use core::f32::consts::{FRAC_1_SQRT_2, FRAC_PI_2, FRAC_PI_4, PI};

use libm::{asinf, cosf, sinf};

use crate::{Icon, IconSink};

pub(crate) fn emit_nav(icon: Icon, sink: &mut impl IconSink) {
    match icon {
        Icon::NavCompass => emit_nav_compass(sink),
        Icon::NavStraight => emit_nav_straight(sink),
        Icon::NavTurnRight => emit_nav_turn_right(sink),
        Icon::NavTurnLeft => emit_nav_turn_left(sink),
        Icon::NavSlightRight => emit_nav_slight_right(sink),
        Icon::NavSlightLeft => emit_nav_slight_left(sink),
        Icon::NavUturn => emit_nav_uturn(sink),
        Icon::NavArrive => emit_nav_arrive(sink),
        Icon::PoiDiamond => emit_poi_diamond(sink),
        Icon::EgoArrow => emit_ego_arrow(sink),
        _ => {}
    }
}

/// Outer compass ring + filled North needle + hollow South needle tilted NE-SW.
fn emit_nav_compass(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, 0.0, 9.2, 1.7);
    // Filled North triangle pointing NE (CW in Y-down)
    sink.fill_poly(&[(5.2, -5.2), (1.7, 1.7), (-1.7, -1.7)]);
    // Hollow South needle outline pointing SW
    sink.stroke_polyline(&[(1.7, 1.7), (-5.2, 5.2), (-1.7, -1.7)], 1.4, false);
}

/// Crisp upward straight-ahead navigation arrow.
fn emit_nav_straight(sink: &mut impl IconSink) {
    sink.stroke_line(0.0, 9.0, 0.0, -7.2, 2.0);
    sink.stroke_polyline(&[(-5.0, -2.5), (0.0, -7.8), (5.0, -2.5)], 2.0, false);
}

/// Smooth 90-degree right turn arrow with circular elbow.
fn emit_nav_turn_right(sink: &mut impl IconSink) {
    sink.stroke_line(-5.5, 9.0, -5.5, 0.5, 2.0);
    sink.stroke_arc(-2.0, 0.5, 3.5, PI, FRAC_PI_2, 2.0);
    sink.stroke_line(-2.0, -3.0, 6.2, -3.0, 2.0);
    sink.stroke_polyline(&[(2.0, -7.5), (6.6, -3.0), (2.0, 1.5)], 2.0, false);
}

/// Smooth 90-degree left turn arrow (exact horizontal mirror of `NavTurnRight`).
fn emit_nav_turn_left(sink: &mut impl IconSink) {
    sink.stroke_line(5.5, 9.0, 5.5, 0.5, 2.0);
    sink.stroke_arc(2.0, 0.5, 3.5, -FRAC_PI_2, FRAC_PI_2, 2.0);
    sink.stroke_line(2.0, -3.0, -6.2, -3.0, 2.0);
    sink.stroke_polyline(&[(-2.0, -7.5), (-6.6, -3.0), (-2.0, 1.5)], 2.0, false);
}

/// Smooth 45-degree bear-right navigation arrow.
fn emit_nav_slight_right(sink: &mut impl IconSink) {
    let r = 4.0;
    let cx = 0.4;
    let cy = 1.2;
    sink.stroke_line(cx - r, 9.0, cx - r, cy, 2.0);
    sink.stroke_arc(cx, cy, r, PI, FRAC_PI_4, 2.0);
    let sx = cx - r * FRAC_1_SQRT_2;
    let sy = cy - r * FRAC_1_SQRT_2;
    let arm = 8.5;
    let ex = sx + arm * FRAC_1_SQRT_2;
    let ey = sy - arm * FRAC_1_SQRT_2;
    sink.stroke_line(sx, sy, ex, ey, 2.0);
    let wing = 5.0;
    sink.stroke_polyline(&[(ex - wing, ey), (ex, ey), (ex, ey + wing)], 2.0, false);
}

/// Smooth 45-degree bear-left navigation arrow (exact horizontal mirror of `NavSlightRight`).
fn emit_nav_slight_left(sink: &mut impl IconSink) {
    let r = 4.0;
    let cx = -0.4;
    let cy = 1.2;
    sink.stroke_line(cx + r, 9.0, cx + r, cy, 2.0);
    sink.stroke_arc(cx, cy, r, -FRAC_PI_4, FRAC_PI_4, 2.0);
    let sx = cx + r * FRAC_1_SQRT_2;
    let sy = cy - r * FRAC_1_SQRT_2;
    let arm = 8.5;
    let ex = sx - arm * FRAC_1_SQRT_2;
    let ey = sy - arm * FRAC_1_SQRT_2;
    sink.stroke_line(sx, sy, ex, ey, 2.0);
    let wing = 5.0;
    sink.stroke_polyline(&[(ex + wing, ey), (ex, ey), (ex, ey + wing)], 2.0, false);
}

/// 180-degree hairpin U-turn arrow (ascending right leg, top arch, descending left arrow).
fn emit_nav_uturn(sink: &mut impl IconSink) {
    sink.stroke_line(5.8, 9.0, 5.8, -3.5, 2.0);
    sink.stroke_arc(1.5, -3.5, 4.3, PI, PI, 2.0);
    sink.stroke_line(-2.8, -3.5, -2.8, 5.2, 2.0);
    sink.stroke_polyline(&[(-6.6, 1.5), (-2.8, 5.6), (1.0, 1.5)], 2.0, false);
}

/// Exact tangent teardrop map pin with luminous center destination dot.
fn emit_nav_arrive(sink: &mut impl IconSink) {
    let cy = -2.5f32;
    let r = 6.2f32;
    let tip_y = 9.5f32;
    let d = tip_y - cy;
    let theta = asinf(r / d);
    let tx = r * cosf(theta);
    let ty = cy + r * sinf(theta);

    // Top circular dome sweeping CW from left tangent (PI - theta) to right tangent (2*PI + theta)
    sink.stroke_arc(0.0, cy, r, PI - theta, PI + 2.0 * theta, 1.8);
    // Exact tangent taper lines meeting at bottom tip
    sink.stroke_polyline(&[(-tx, ty), (0.0, tip_y), (tx, ty)], 1.8, false);
    // Destination center dot
    sink.fill_circle(0.0, cy, 2.2);
}

/// AR point-of-interest diamond reticle with solid focal core.
fn emit_poi_diamond(sink: &mut impl IconSink) {
    sink.stroke_polyline(
        &[(0.0, -8.8), (8.8, 0.0), (0.0, 8.8), (-8.8, 0.0)],
        1.8,
        true,
    );
    sink.fill_circle(0.0, 0.0, 2.2);
}

/// Sleek solid delta heading arrow representing user/ego position.
fn emit_ego_arrow(sink: &mut impl IconSink) {
    // CW in Y-down coordinates
    sink.fill_poly(&[(0.0, -8.8), (6.8, 7.6), (0.0, 3.8), (-6.8, 7.6)]);
}
