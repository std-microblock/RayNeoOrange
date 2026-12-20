//! Media playback & audio control HUD icons (`-12.0..=12.0` centered grid).

use crate::{Icon, IconSink};

pub(crate) fn emit_media(icon: Icon, sink: &mut impl IconSink) {
    match icon {
        Icon::Play => emit_play(sink),
        Icon::Pause => emit_pause(sink),
        Icon::SkipPrev => emit_skip_prev(sink),
        Icon::SkipNext => emit_skip_next(sink),
        Icon::MusicNote => emit_music_note(sink),
        Icon::Volume => emit_volume(sink),
        _ => {}
    }
}

/// Optically centered solid play triangle.
fn emit_play(sink: &mut impl IconSink) {
    // Shifted slightly right so visual centroid sits cleanly at (0, 0); CW in Y-down
    sink.fill_poly(&[(-5.0, -7.6), (8.4, 0.0), (-5.0, 7.6)]);
}

/// Twin balanced rounded pause bars with generous center spacing.
fn emit_pause(sink: &mut impl IconSink) {
    sink.fill_rounded_rect(-6.2, -7.5, 4.0, 15.0, 1.2);
    sink.fill_rounded_rect(2.2, -7.5, 4.0, 15.0, 1.2);
}

/// Previous-track vertical stop bar + left-pointing triangle.
fn emit_skip_prev(sink: &mut impl IconSink) {
    sink.fill_rounded_rect(-8.4, -7.0, 2.2, 14.0, 1.0);
    // CW in Y-down
    sink.fill_poly(&[(-4.0, 0.0), (7.8, -7.0), (7.8, 7.0)]);
}

/// Next-track right-pointing triangle + vertical stop bar.
fn emit_skip_next(sink: &mut impl IconSink) {
    // CW in Y-down
    sink.fill_poly(&[(-7.8, -7.0), (4.0, 0.0), (-7.8, 7.0)]);
    sink.fill_rounded_rect(6.2, -7.0, 2.2, 14.0, 1.0);
}

/// Beamed double eighth musical note with solid noteheads.
fn emit_music_note(sink: &mut impl IconSink) {
    sink.fill_circle(-5.2, 6.2, 2.5);
    sink.fill_circle(5.6, 4.4, 2.5);
    sink.stroke_line(-3.2, 6.0, -3.2, -6.2, 1.7);
    sink.stroke_line(7.6, 4.2, 7.6, -8.4, 1.7);
    sink.stroke_line(-3.2, -6.2, 7.6, -8.4, 2.0);
}

/// Minimalist hollow speaker silhouette with dual acoustic wave arcs.
fn emit_volume(sink: &mut impl IconSink) {
    sink.stroke_polyline(
        &[
            (-9.2, -3.0),
            (-5.4, -3.0),
            (-0.8, -7.2),
            (-0.8, 7.2),
            (-5.4, 3.0),
            (-9.2, 3.0),
        ],
        1.7,
        true,
    );
    // Inner and outer acoustic wave arcs (positive CW sweep from upper-right to lower-right)
    sink.stroke_arc(-0.2, 0.0, 4.2, -0.72, 1.44, 1.7);
    sink.stroke_arc(-0.2, 0.0, 7.8, -0.82, 1.64, 1.7);
}
