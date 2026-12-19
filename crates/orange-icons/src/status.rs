//! Status bar & Quick Panel HUD icons (`-12.0..=12.0` centered grid).

use core::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI, TAU};

use libm::{acosf, atan2f, cosf, hypotf, sinf};

use crate::{Icon, IconSink, cw_sweep};

pub(crate) fn emit_status(icon: Icon, sink: &mut impl IconSink) {
    match icon {
        Icon::Bluetooth => emit_bluetooth(sink),
        Icon::BluetoothOff => emit_bluetooth_off(sink),
        Icon::Phone => emit_phone(sink),
        Icon::Glasses => emit_glasses(sink),
        Icon::Battery => emit_battery(sink),
        Icon::BatteryCharging => emit_battery_charging(sink),
        Icon::Brightness => emit_brightness(sink),
        Icon::FocusDepth => emit_focus_depth(sink),
        Icon::HeadUp => emit_head_up(sink),
        Icon::HeadDown => emit_head_down(sink),
        Icon::DoNotDisturb => emit_do_not_disturb(sink),
        Icon::SleepMoon => emit_sleep_moon(sink),
        Icon::PowerOff => emit_power_off(sink),
        Icon::Handoff => emit_handoff(sink),
        Icon::Notification => emit_notification(sink),
        Icon::WeChat => emit_wechat(sink),
        Icon::Message => emit_message(sink),
        Icon::Calendar => emit_calendar(sink),
        Icon::Check => emit_check(sink),
        Icon::Close => emit_close(sink),
        Icon::ChevronRight => emit_chevron_right(sink),
        Icon::BackArrow => emit_back_arrow(sink),
        Icon::Warning => emit_warning(sink),
        Icon::Rollback => emit_rollback(sink),
        _ => {}
    }
}

/// Iconic Nordic Bluetooth rune in a single continuous polyline.
fn emit_bluetooth(sink: &mut impl IconSink) {
    sink.stroke_polyline(
        &[
            (-5.0, -4.6),
            (5.0, 4.6),
            (0.0, 9.2),
            (0.0, -9.2),
            (5.0, -4.6),
            (-5.0, 4.6),
        ],
        1.7,
        false,
    );
}

/// Bluetooth rune cleanly broken around a bold monochrome diagonal slash.
fn emit_bluetooth_off(sink: &mut impl IconSink) {
    // Upper rune portion above slash
    sink.stroke_polyline(
        &[(0.0, -2.6), (0.0, -9.2), (5.0, -4.6), (1.8, -1.7)],
        1.6,
        false,
    );
    // Lower rune portion below slash
    sink.stroke_polyline(&[(0.0, 2.6), (0.0, 9.2), (4.6, 5.0)], 1.6, false);
    // Lower-left rune tail
    sink.stroke_line(-1.8, 1.7, -5.0, 4.6, 1.6);
    // Clean unbroken diagonal off-slash
    sink.stroke_line(-8.6, -8.6, 8.6, 8.6, 1.9);
}

/// Minimalist modern smartphone silhouette with top earpiece & bottom home dot.
fn emit_phone(sink: &mut impl IconSink) {
    sink.stroke_rounded_rect(-5.6, -9.4, 11.2, 18.8, 2.2, 1.7);
    sink.stroke_line(-1.6, -6.6, 1.6, -6.6, 1.4);
    sink.fill_circle(0.0, 6.6, 1.0);
}

/// Signature smart-AR glasses front silhouette (twin rounded lenses + upper arched bridge).
fn emit_glasses(sink: &mut impl IconSink) {
    sink.stroke_rounded_rect(-10.2, -3.8, 8.4, 7.6, 2.4, 1.8);
    sink.stroke_rounded_rect(1.8, -3.8, 8.4, 7.6, 2.4, 1.8);
    // Upper-third arched nose bridge tangent to both inner rims
    sink.stroke_arc(0.0, -0.8, 1.8, PI, PI, 1.7);
}

/// Minimalist horizontal battery with terminal nub and interior charge bar.
fn emit_battery(sink: &mut impl IconSink) {
    sink.stroke_rounded_rect(-9.6, -5.2, 16.6, 10.4, 2.0, 1.7);
    // Positive terminal nub
    sink.fill_rounded_rect(7.8, -2.4, 2.2, 4.8, 0.8);
    // Interior charge bar (~70%)
    sink.fill_rounded_rect(-6.8, -2.4, 9.2, 4.8, 0.8);
}

/// Horizontal battery with open top/bottom airway and crisp tall lightning bolt.
fn emit_battery_charging(sink: &mut impl IconSink) {
    let w = 1.65;
    let r = 2.0;
    // Left half-shell
    sink.stroke_line(-7.6, -5.2, -4.4, -5.2, w);
    sink.stroke_arc(-7.6, -3.2, r, PI, FRAC_PI_2, w);
    sink.stroke_line(-9.6, -3.2, -9.6, 3.2, w);
    sink.stroke_arc(-7.6, 3.2, r, FRAC_PI_2, FRAC_PI_2, w);
    sink.stroke_line(-7.6, 5.2, -5.2, 5.2, w);

    // Right half-shell
    sink.stroke_line(2.6, -5.2, 5.0, -5.2, w);
    sink.stroke_arc(5.0, -3.2, r, -FRAC_PI_2, FRAC_PI_2, w);
    sink.stroke_line(7.0, -3.2, 7.0, 3.2, w);
    sink.stroke_arc(5.0, 3.2, r, 0.0, FRAC_PI_2, w);
    sink.stroke_line(2.0, 5.2, 5.0, 5.2, w);

    // Positive terminal nub
    sink.fill_rounded_rect(7.8, -2.4, 2.2, 4.8, 0.8);

    // Bold lightning bolt cleanly cutting across center gap
    sink.stroke_polyline(
        &[(0.2, -7.8), (-3.8, -0.4), (1.0, -0.4), (-2.8, 7.8)],
        1.8,
        false,
    );
}

/// Minimalist sun ring with 8 radial brightness rays.
fn emit_brightness(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, 0.0, 3.8, 1.8);
    for i in 0..8 {
        let angle = (i as f32) * FRAC_PI_4;
        let c = cosf(angle);
        let s = sinf(angle);
        sink.stroke_line(7.0 * c, 7.0 * s, 9.5 * c, 9.5 * s, 1.7);
    }
}

/// Optical focus / stereoscopic depth reticle (corner viewfinder brackets + focal ring + core).
fn emit_focus_depth(sink: &mut impl IconSink) {
    let w = 1.7;
    // Four open viewfinder corner brackets
    sink.stroke_polyline(&[(-8.8, -5.2), (-8.8, -8.8), (-5.2, -8.8)], w, false);
    sink.stroke_polyline(&[(5.2, -8.8), (8.8, -8.8), (8.8, -5.2)], w, false);
    sink.stroke_polyline(&[(8.8, 5.2), (8.8, 8.8), (5.2, 8.8)], w, false);
    sink.stroke_polyline(&[(-5.2, 8.8), (-8.8, 8.8), (-8.8, 5.2)], w, false);
    // Central optical focal ring & core dot
    sink.stroke_circle(0.0, 0.0, 3.8, 1.7);
    sink.fill_circle(0.0, 0.0, 1.3);
}

/// Head-tilt-up gesture icon: minimalist head circle + crisp upward chevron above.
fn emit_head_up(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, 4.4, 4.2, 1.8);
    sink.stroke_polyline(&[(-5.4, -4.4), (0.0, -9.2), (5.4, -4.4)], 1.9, false);
}

/// Head-tilt-down gesture icon: minimalist head circle + crisp downward chevron below.
fn emit_head_down(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, -4.4, 4.2, 1.8);
    sink.stroke_polyline(&[(-5.4, 4.4), (0.0, 9.2), (5.4, 4.4)], 1.9, false);
}

/// Do-Not-Disturb circle with crisp horizontal minus bar.
fn emit_do_not_disturb(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, 0.0, 8.8, 1.8);
    sink.stroke_line(-4.6, 0.0, 4.6, 0.0, 1.9);
}

/// Graceful crescent moon constructed from two exact intersecting circular arcs.
fn emit_sleep_moon(sink: &mut impl IconSink) {
    let (x1, y1, r1) = (0.4f32, -0.3f32, 8.4f32);
    let (x2, y2, r2) = (4.2f32, -2.9f32, 6.9f32);
    let dx = x2 - x1;
    let dy = y2 - y1;
    let d = hypotf(dx, dy);
    let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let phi = atan2f(dy, dx);
    let alpha1 = acosf((a / r1).clamp(-1.0, 1.0));

    let t1_plus = phi + alpha1;
    let t1_minus = phi - alpha1;

    let px_plus = x1 + r1 * cosf(t1_plus);
    let py_plus = y1 + r1 * sinf(t1_plus);
    let px_minus = x1 + r1 * cosf(t1_minus);
    let py_minus = y1 + r1 * sinf(t1_minus);

    let t2_plus = atan2f(py_plus - y2, px_plus - x2);
    let t2_minus = atan2f(py_minus - y2, px_minus - x2);

    // Outer convex crescent arc (CW from lower-right cusp around belly to top cusp)
    sink.stroke_arc(x1, y1, r1, t1_plus, cw_sweep(t1_plus, t1_minus), 1.8);
    // Inner concave cutout arc (CW from lower-right cusp around inner hollow to top cusp)
    sink.stroke_arc(x2, y2, r2, t2_plus, cw_sweep(t2_plus, t2_minus), 1.8);
}

/// IEC 5009 power/standby symbol: open ring with vertical stem in top gap.
fn emit_power_off(sink: &mut impl IconSink) {
    let gap_half = 0.66f32;
    let start = -FRAC_PI_2 + gap_half;
    let sweep = TAU - 2.0 * gap_half;
    sink.stroke_arc(0.0, 0.8, 7.8, start, sweep, 1.8);
    sink.stroke_line(0.0, -9.2, 0.0, -0.4, 1.9);
}

/// Cross-device Handoff: open device portal on left with transfer arrow leaping right.
fn emit_handoff(sink: &mut impl IconSink) {
    let w = 1.8;
    let r = 2.0;
    // Open-right rounded C-portal
    sink.stroke_line(-6.2, -7.5, -0.8, -7.5, w);
    sink.stroke_arc(-6.2, -5.5, r, PI, FRAC_PI_2, w);
    sink.stroke_line(-8.2, -5.5, -8.2, 5.5, w);
    sink.stroke_arc(-6.2, 5.5, r, FRAC_PI_2, FRAC_PI_2, w);
    sink.stroke_line(-6.2, 7.5, -0.8, 7.5, w);
    // Rightward transfer arrow
    sink.stroke_line(-3.2, 0.0, 8.2, 0.0, w);
    sink.stroke_polyline(&[(4.0, -4.2), (8.4, 0.0), (4.0, 4.2)], w, false);
}

/// Minimalist notification bell with flared skirt, rim, finial, and clapper arc.
fn emit_notification(sink: &mut impl IconSink) {
    // Top crown finial
    sink.stroke_line(0.0, -9.4, 0.0, -7.8, 1.7);
    // Bell dome arch
    sink.stroke_arc(0.0, -2.0, 5.8, PI, PI, 1.8);
    // Smooth flared sides down to rim
    sink.stroke_quad(-5.8, -2.0, -5.8, 3.2, -8.2, 5.2, 1.8);
    sink.stroke_quad(5.8, -2.0, 5.8, 3.2, 8.2, 5.2, 1.8);
    // Bottom rim
    sink.stroke_line(-8.2, 5.2, 8.2, 5.2, 1.8);
    // Lower clapper arc
    sink.stroke_arc(0.0, 5.8, 2.6, 0.25, PI - 0.5, 1.7);
}

/// Iconic WeChat overlapping dual speech bubbles with clean exact-intersection occlusion.
fn emit_wechat(sink: &mut impl IconSink) {
    let w = 1.6;
    let (x1, y1, r1) = (-2.6f32, -2.2f32, 6.2f32);
    let (x2, y2, r2) = (3.6f32, 2.4f32, 4.8f32);
    let dx = x2 - x1;
    let dy = y2 - y1;
    let d = hypotf(dx, dy);
    let a = (r1 * r1 - r2 * r2 + d * d) / (2.0 * d);
    let phi = atan2f(dy, dx);
    let alpha1 = acosf((a / r1).clamp(-1.0, 1.0));

    // Exact circle-circle intersection angles on the back bubble C1
    let t1_bot = phi + alpha1; // lower intersection (~1.31 rad)
    let t1_top = phi - alpha1; // right-upper intersection (~-0.03 rad)

    // Back bubble C1 split cleanly around its lower-left speech tail [2.05..2.55]
    let tail1_a = 2.05f32;
    let tail1_b = 2.55f32;
    sink.stroke_arc(x1, y1, r1, t1_bot, cw_sweep(t1_bot, tail1_a), w);
    sink.stroke_polyline(
        &[
            (x1 + r1 * cosf(tail1_a), y1 + r1 * sinf(tail1_a)),
            (-8.4, 4.8),
            (x1 + r1 * cosf(tail1_b), y1 + r1 * sinf(tail1_b)),
        ],
        w,
        false,
    );
    sink.stroke_arc(x1, y1, r1, tail1_b, cw_sweep(tail1_b, t1_top), w);

    // Front bubble C2 complete outline with lower-right speech tail [0.55..1.05]
    let tail2_a = 0.55f32;
    let tail2_b = 1.05f32;
    sink.stroke_arc(x2, y2, r2, tail2_b, cw_sweep(tail2_b, tail2_a), w);
    sink.stroke_polyline(
        &[
            (x2 + r2 * cosf(tail2_a), y2 + r2 * sinf(tail2_a)),
            (8.6, 7.6),
            (x2 + r2 * cosf(tail2_b), y2 + r2 * sinf(tail2_b)),
        ],
        w,
        false,
    );

    // Signature twin dots in both bubbles
    sink.fill_circle(-4.6, -2.8, 0.9);
    sink.fill_circle(-0.6, -2.8, 0.9);
    sink.fill_circle(2.1, 2.4, 0.8);
    sink.fill_circle(5.1, 2.4, 0.8);
}

/// Minimalist single speech bubble with lower-left pointer and two crisp text lines.
fn emit_message(sink: &mut impl IconSink) {
    let w = 1.75;
    let r = 2.4;
    // Top edge + top-right + right + bottom-right + bottom into tail + left wall + top-left
    sink.stroke_line(-6.2, -7.6, 6.2, -7.6, w);
    sink.stroke_arc(6.2, -5.2, r, -FRAC_PI_2, FRAC_PI_2, w);
    sink.stroke_line(8.6, -5.2, 8.6, 2.0, w);
    sink.stroke_arc(6.2, 2.0, r, 0.0, FRAC_PI_2, w);
    sink.stroke_polyline(
        &[(6.2, 4.4), (-4.0, 4.4), (-8.6, 8.2), (-8.6, -5.2)],
        w,
        false,
    );
    sink.stroke_arc(-6.2, -5.2, r, PI, FRAC_PI_2, w);
    // Clean interior text cue lines
    sink.stroke_line(-4.4, -3.2, 4.4, -3.2, 1.5);
    sink.stroke_line(-4.4, 0.4, 1.8, 0.4, 1.5);
}

/// Minimalist calendar card with top binder pegs, header divider, and today marker.
fn emit_calendar(sink: &mut impl IconSink) {
    sink.stroke_rounded_rect(-8.4, -6.4, 16.8, 15.2, 2.2, 1.7);
    // Top binder pegs
    sink.stroke_line(-4.2, -9.2, -4.2, -4.4, 1.8);
    sink.stroke_line(4.2, -9.2, 4.2, -4.4, 1.8);
    // Header divider line
    sink.stroke_line(-8.4, -1.6, 8.4, -1.6, 1.6);
    // Highlighted "today" square
    sink.fill_rounded_rect(-2.0, 1.6, 4.0, 4.0, 1.0);
}

/// Crisp, optically balanced confirmation checkmark.
fn emit_check(sink: &mut impl IconSink) {
    sink.stroke_polyline(&[(-7.6, 0.4), (-2.2, 6.0), (8.2, -5.8)], 2.0, false);
}

/// Crisp symmetric geometric close X.
fn emit_close(sink: &mut impl IconSink) {
    sink.stroke_line(-6.8, -6.8, 6.8, 6.8, 1.9);
    sink.stroke_line(6.8, -6.8, -6.8, 6.8, 1.9);
}

/// Minimalist thin right-pointing disclosure chevron.
fn emit_chevron_right(sink: &mut impl IconSink) {
    sink.stroke_polyline(&[(-3.2, -7.2), (4.2, 0.0), (-3.2, 7.2)], 1.9, false);
}

/// Crisp left-pointing navigation back arrow.
fn emit_back_arrow(sink: &mut impl IconSink) {
    sink.stroke_line(8.0, 0.0, -7.4, 0.0, 1.9);
    sink.stroke_polyline(&[(-1.8, -5.8), (-7.8, 0.0), (-1.8, 5.8)], 1.9, false);
}

/// Minimalist hazard warning triangle with interior exclamation mark.
fn emit_warning(sink: &mut impl IconSink) {
    sink.stroke_polyline(&[(0.0, -8.4), (9.0, 7.6), (-9.0, 7.6)], 1.8, true);
    sink.stroke_line(0.0, -3.0, 0.0, 1.4, 1.8);
    sink.fill_circle(0.0, 4.6, 1.05);
}

/// Minimalist counter-clockwise circular rollback / undo arrow.
fn emit_rollback(sink: &mut impl IconSink) {
    let cx = 0.2f32;
    let cy = 0.5f32;
    let r = 7.4f32;
    // Sleek ~280-degree CW arc starting at upper-left (-148 deg) sweeping around top/right/bottom
    let start = -2.58f32;
    let sweep = 4.92f32;
    sink.stroke_arc(cx, cy, r, start, sweep, 1.85);
    // Crisp CCW-pointing arrowhead seated at the upper-left tip
    let tx = cx + r * cosf(start);
    let ty = cy + r * sinf(start);
    sink.stroke_polyline(
        &[(tx, ty - 4.4), (tx, ty), (tx + 4.4, ty)],
        1.85,
        false,
    );
}
