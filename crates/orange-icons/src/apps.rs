//! Spatial Hub 4-in-1 application icons (`-12.0..=12.0` centered grid).

use core::f32::consts::{FRAC_PI_2, PI, TAU};

use libm::{cosf, sinf};

use crate::{Icon, IconSink};

pub(crate) fn emit_app(icon: Icon, sink: &mut impl IconSink) {
    match icon {
        Icon::AppNav => emit_app_nav(sink),
        Icon::AppReader => emit_app_reader(sink),
        Icon::AppMusic => emit_app_music(sink),
        Icon::AppSettings => emit_app_settings(sink),
        Icon::AppClock => emit_app_clock(sink),
        Icon::AppTimer => emit_app_timer(sink),
        Icon::AppTeleprompter => emit_app_teleprompter(sink),
        Icon::AppHome => emit_app_home(sink),
        _ => {}
    }
}

/// Minimalist 45-degree NE directional navigation pointer.
fn emit_app_nav(sink: &mut impl IconSink) {
    sink.stroke_polyline(
        &[(8.5, -8.5), (1.2, 8.5), (-0.8, 0.8), (-8.5, -1.2)],
        1.8,
        true,
    );
}

/// Open minimalist book with twin gently arched pages and central spine.
fn emit_app_reader(sink: &mut impl IconSink) {
    // Central spine
    sink.stroke_line(0.0, -5.0, 0.0, 7.5, 1.7);
    // Left page
    sink.stroke_quad(0.0, -5.0, -4.5, -7.8, -9.2, -6.2, 1.7);
    sink.stroke_line(-9.2, -6.2, -9.2, 6.2, 1.7);
    sink.stroke_quad(-9.2, 6.2, -4.5, 4.6, 0.0, 7.5, 1.7);
    // Right page
    sink.stroke_quad(0.0, -5.0, 4.5, -7.8, 9.2, -6.2, 1.7);
    sink.stroke_line(9.2, -6.2, 9.2, 6.2, 1.7);
    sink.stroke_quad(9.2, 6.2, 4.5, 4.6, 0.0, 7.5, 1.7);
}

/// Minimalist over-ear headphones (distinct from `MusicNote` media transport glyph).
fn emit_app_music(sink: &mut impl IconSink) {
    // Headband arch spanning (-8.0, 1.0) over top to (8.0, 1.0)
    sink.stroke_arc(0.0, 1.0, 8.0, PI, PI, 1.8);
    // Left & right rounded earcups
    sink.stroke_rounded_rect(-9.6, 1.0, 3.6, 6.6, 1.6, 1.8);
    sink.stroke_rounded_rect(6.0, 1.0, 3.6, 6.6, 1.6, 1.8);
}

/// Crisp 6-tooth precision mechanical gear with generous interior air gap.
fn emit_app_settings(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, 0.0, 2.9, 1.7);
    sink.stroke_circle(0.0, 0.0, 6.5, 1.8);
    for i in 0..6 {
        let angle = -FRAC_PI_2 + (i as f32) * (TAU / 6.0);
        let c = cosf(angle);
        let s = sinf(angle);
        sink.stroke_line(6.5 * c, 6.5 * s, 8.8 * c, 8.8 * s, 2.6);
    }
}

/// Minimalist analog clock face with clean 12-to-4 hands.
fn emit_app_clock(sink: &mut impl IconSink) {
    sink.stroke_circle(0.0, 0.0, 9.2, 1.8);
    sink.stroke_polyline(&[(0.0, -5.2), (0.0, 0.0), (4.0, 2.5)], 1.8, false);
    sink.fill_circle(0.0, 0.0, 1.0);
}

/// Minimalist stopwatch timer with crown bar, side pusher, and angled sweep hand.
fn emit_app_timer(sink: &mut impl IconSink) {
    // Top crown bar & stem
    sink.stroke_line(-2.6, -9.4, 2.6, -9.4, 1.8);
    sink.stroke_line(0.0, -9.4, 0.0, -6.4, 1.7);
    // Upper-right side pusher button
    sink.stroke_line(5.4, -4.4, 7.2, -6.2, 1.7);
    // Main dial circle
    sink.stroke_circle(0.0, 1.4, 7.8, 1.8);
    // Sweep hand & center pivot
    sink.stroke_line(0.0, 1.4, 3.6, -2.2, 1.8);
    sink.fill_circle(0.0, 1.4, 1.1);
}

/// De-cardified floating teleprompter script lines with active reading-line caret.
fn emit_app_teleprompter(sink: &mut impl IconSink) {
    // Active-line reading cue triangle on the left (CW in Y-down)
    sink.fill_poly(&[(-9.2, -4.2), (-5.4, -1.5), (-9.2, 1.2)]);
    // Context line above, bold active line, and two upcoming script lines
    sink.stroke_line(-3.5, -6.5, 7.5, -6.5, 1.6);
    sink.stroke_line(-3.5, -1.5, 9.2, -1.5, 2.0);
    sink.stroke_line(-3.5, 3.5, 8.2, 3.5, 1.6);
    sink.stroke_line(-3.5, 8.0, 4.5, 8.0, 1.6);
}

/// Minimalist architectural home roofline with clean doorway cutout.
fn emit_app_home(sink: &mut impl IconSink) {
    // Pitched roof
    sink.stroke_polyline(&[(-9.4, -0.4), (0.0, -8.8), (9.4, -0.4)], 1.8, false);
    // Outer walls & base
    sink.stroke_polyline(
        &[(-6.6, 1.6), (-6.6, 8.5), (6.6, 8.5), (6.6, 1.6)],
        1.8,
        false,
    );
    // Centered doorway
    sink.stroke_polyline(
        &[(-2.2, 8.5), (-2.2, 3.6), (2.2, 3.6), (2.2, 8.5)],
        1.6,
        false,
    );
}
