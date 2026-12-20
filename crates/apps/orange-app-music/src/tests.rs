use std::string::String as StdString;
use std::vec::Vec as StdVec;

use heapless::{String as HString, Vec as HVec};
use orange_anim::{DefaultAnimBank, anim_id};
use orange_app_sdk::{AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot};
use orange_icons::Icon;
use orange_protocol::AppPayload;
use orange_protocol::music::{
    LyricSyllable, MusicControl, MusicLayoutMode, MusicLyricLine, MusicMessage, MusicMeta,
    MusicStyleConfig,
};
use orange_protocol::nav::NavMessage;
use orange_ui::{
    DirtyTracker, HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, Tilt25D,
    depth, luma,
};

use crate::{
    ACTIVE_LINE_SIZE_PX, ADJACENT_LINE_SIZE_PX, DEMO_TRACK_COUNT, FAUX_BOLD_ALPHA_SCALE,
    FAUX_BOLD_OFFSET_PX, ID_PLAY_ICON_SCALE, ID_TRACK_FADE, ID_TRACK_SLIDE_X, LEFT_ALIGN_X,
    LYRIC_BASE_SIZE_PX, LYRIC_CENTER_Y, LYRIC_CENTER_Y_NO_CONTROLS, LYRIC_CENTER_Y_NO_HEADER,
    MAX_LYRIC_LINES, MINIMAL_LYRIC_Y, MusicApp, SWEEP_FEATHER_PX, TRACK_FADE_START,
    TRACK_SLIDE_OFFSET_PX, compute_line_sweep_progress, format_live_music_hint, format_mm_ss,
};

#[derive(Debug, Clone, PartialEq)]
enum MockCmd {
    Clear(u8),
    SetDepth(f32),
    SetClip(Option<RectF>),
    FillRect {
        r: RectF,
        luma: u8,
        alpha: u8,
    },
    StrokeRect {
        r: RectF,
        luma: u8,
        alpha: u8,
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
        base_size_px: u8,
        scale: f32,
        luma: u8,
        alpha: u8,
        align: TextAlign,
        depth: f32,
    },
    DrawTextSweep {
        text: StdString,
        x: f32,
        y: f32,
        size_px: u8,
        base_size_px: u8,
        scale: f32,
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
    cmds: StdVec<MockCmd>,
    current_depth: f32,
}

impl MockBackend {
    fn new() -> Self {
        Self::default()
    }
}

impl RenderBackend for MockBackend {
    fn clear(&mut self, luma_v: u8) {
        self.cmds.push(MockCmd::Clear(luma_v));
    }

    fn set_eye(&mut self, _eye_sign: f32, _parallax_scale: f32) {}

    fn set_depth(&mut self, depth_px: f32) {
        self.current_depth = depth_px;
        self.cmds.push(MockCmd::SetDepth(depth_px));
    }

    fn set_clip(&mut self, clip: Option<RectF>) {
        self.cmds.push(MockCmd::SetClip(clip));
    }

    fn set_tilt(&mut self, _tilt: Tilt25D) {}

    fn fill_rect(&mut self, r: RectF, _radius: f32, luma_v: u8, alpha: u8) {
        self.cmds.push(MockCmd::FillRect {
            r,
            luma: luma_v,
            alpha,
        });
    }

    fn stroke_rect(&mut self, r: RectF, _radius: f32, _stroke_w: f32, luma_v: u8, alpha: u8) {
        self.cmds.push(MockCmd::StrokeRect {
            r,
            luma: luma_v,
            alpha,
        });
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
    }

    fn fill_circle(&mut self, cx: f32, cy: f32, r: f32, luma_v: u8, alpha: u8) {
        self.cmds.push(MockCmd::FillCircle {
            cx,
            cy,
            r,
            luma: luma_v,
            alpha,
            depth: self.current_depth,
        });
    }

    fn stroke_circle(&mut self, cx: f32, cy: f32, r: f32, stroke_w: f32, luma_v: u8, alpha: u8) {
        self.cmds.push(MockCmd::StrokeCircle {
            cx,
            cy,
            r,
            stroke_w,
            luma: luma_v,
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
            depth: self.current_depth,
        });
    }

    fn fill_poly(&mut self, _pts: &[(f32, f32)], _luma: u8, _alpha: u8) {}

    fn stroke_polyline(
        &mut self,
        _pts: &[(f32, f32)],
        _stroke_w: f32,
        _closed: bool,
        _luma: u8,
        _alpha: u8,
    ) {
    }

    fn draw_icon(
        &mut self,
        icon: Icon,
        cx: f32,
        cy: f32,
        size: f32,
        rot_rad: f32,
        luma_v: u8,
        alpha: u8,
    ) {
        self.cmds.push(MockCmd::DrawIcon {
            icon,
            cx,
            cy,
            size,
            rot_rad,
            luma: luma_v,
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
        luma_v: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        self.cmds.push(MockCmd::DrawText {
            text: StdString::from(text),
            x,
            y,
            size_px,
            base_size_px: size_px,
            scale: 1.0,
            luma: luma_v,
            alpha,
            align,
            depth: self.current_depth,
        });
    }

    fn draw_text_scaled(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        base_size_px: u8,
        scale: f32,
        luma_v: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        let size_px = ((base_size_px as f32) * scale).round().clamp(1.0, 255.0) as u8;
        self.cmds.push(MockCmd::DrawText {
            text: StdString::from(text),
            x,
            y,
            size_px,
            base_size_px,
            scale,
            luma: luma_v,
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
        self.cmds.push(MockCmd::DrawTextSweep {
            text: StdString::from(text),
            x,
            y,
            size_px,
            base_size_px: size_px,
            scale: 1.0,
            progress_01,
            feather_px,
            bright_luma,
            dim_luma,
            alpha,
            align,
            depth: self.current_depth,
        });
    }

    fn draw_text_sweep_scaled(
        &mut self,
        text: &str,
        x: f32,
        y: f32,
        base_size_px: u8,
        scale: f32,
        progress_01: f32,
        feather_px: f32,
        bright_luma: u8,
        dim_luma: u8,
        alpha: u8,
        align: TextAlign,
    ) {
        let size_px = ((base_size_px as f32) * scale).round().clamp(1.0, 255.0) as u8;
        self.cmds.push(MockCmd::DrawTextSweep {
            text: StdString::from(text),
            x,
            y,
            size_px,
            base_size_px,
            scale,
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
        let count = text.chars().count() as f32;
        (count * f32::from(size_px) * 0.75, f32::from(size_px))
    }

    fn apply_radial_dim(&mut self, cx: f32, cy: f32, outer_r: f32, inner_factor: f32, alpha: u8) {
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
        self.cmds.push(MockCmd::EdgeFade(left, right, top, bottom));
    }
}

fn hs<const N: usize>(s: &str) -> HString<N> {
    let mut out = HString::new();
    out.push_str(s).expect("string fits capacity");
    out
}

fn approx(a: f32, b: f32, eps: f32) -> bool {
    (a - b).abs() <= eps
}

fn make_line(index: u16, start_ms: u32, dur_ms: u16, text: &str) -> MusicLyricLine {
    MusicLyricLine {
        line_index: index,
        start_ms,
        dur_ms,
        text: hs(text),
        syllables: HVec::new(),
    }
}

fn render_once(
    app: &mut MusicApp,
    sys: &SystemSnapshot,
    anim: &mut DefaultAnimBank,
    dt_s: f32,
) -> (MockBackend, HitTable<32>) {
    anim.begin_frame(dt_s);
    let mut mock = MockBackend::new();
    let mut hits = HitTable::<32>::new();
    {
        let mut painter = StereoPainter::new(&mut mock);
        app.render(&mut painter, sys, anim, &mut hits);
    }
    anim.end_frame();
    (mock, hits)
}

#[test]
fn compute_line_sweep_progress_syllable_accurate_and_linear_fallback() {
    // 6-character Chinese line with inter-syllable gaps and varying durations.
    let mut syllables = HVec::new();
    syllables
        .push(LyricSyllable {
            char_start: 0,
            char_len: 1,
            offset_ms: 0,
            dur_ms: 300,
        })
        .unwrap();
    syllables
        .push(LyricSyllable {
            char_start: 1,
            char_len: 1,
            offset_ms: 320,
            dur_ms: 300,
        })
        .unwrap();
    syllables
        .push(LyricSyllable {
            char_start: 2,
            char_len: 2, // multi-char syllable ("的小")
            offset_ms: 650,
            dur_ms: 400,
        })
        .unwrap();
    syllables
        .push(LyricSyllable {
            char_start: 4,
            char_len: 2, // multi-char syllable ("黄花")
            offset_ms: 1100,
            dur_ms: 600,
        })
        .unwrap();

    let line = MusicLyricLine {
        line_index: 0,
        start_ms: 10_000,
        dur_ms: 2_000,
        text: hs("故事的小黄花"),
        syllables,
    };

    // Before line starts
    assert!(approx(compute_line_sweep_progress(&line, 9_500), 0.0, 1e-5));
    assert!(approx(
        compute_line_sweep_progress(&line, 10_000),
        0.0,
        1e-5
    ));

    // Halfway through char 0 [0..300ms] => 0.5 / 6
    assert!(approx(
        compute_line_sweep_progress(&line, 10_150),
        0.5 / 6.0,
        1e-5
    ));

    // Inter-syllable rest [300..320ms] => holds cleanly at 1.0 / 6
    assert!(approx(
        compute_line_sweep_progress(&line, 10_310),
        1.0 / 6.0,
        1e-5
    ));

    // Halfway through char 1 [320..620ms] => 1.5 / 6 = 0.25
    assert!(approx(
        compute_line_sweep_progress(&line, 10_470),
        1.5 / 6.0,
        1e-5
    ));

    // Halfway through 2-char syllable [2..4] at 650 + 200 = 850ms => 3.0 / 6 = 0.5
    assert!(approx(
        compute_line_sweep_progress(&line, 10_850),
        0.5,
        1e-5
    ));

    // Three-quarters through final 2-char syllable [4..6] at 1100 + 450 = 1550ms => 5.5 / 6
    assert!(approx(
        compute_line_sweep_progress(&line, 11_550),
        5.5 / 6.0,
        1e-5
    ));

    // Completed at end of final syllable & beyond
    assert!(approx(
        compute_line_sweep_progress(&line, 11_700),
        1.0,
        1e-5
    ));
    assert!(approx(
        compute_line_sweep_progress(&line, 13_000),
        1.0,
        1e-5
    ));

    // Empty syllables => linear fallback over dur_ms
    let linear_line = make_line(1, 20_000, 4_000, "线性歌词测试");
    assert!(approx(
        compute_line_sweep_progress(&linear_line, 19_999),
        0.0,
        1e-5
    ));
    assert!(approx(
        compute_line_sweep_progress(&linear_line, 21_000),
        0.25,
        1e-5
    ));
    assert!(approx(
        compute_line_sweep_progress(&linear_line, 22_000),
        0.50,
        1e-5
    ));
    assert!(approx(
        compute_line_sweep_progress(&linear_line, 24_000),
        1.0,
        1e-5
    ));
    assert!(approx(
        compute_line_sweep_progress(&linear_line, 29_000),
        1.0,
        1e-5
    ));

    // Edge cases: empty text and zero dur_ms
    let empty_line = make_line(2, 5_000, 1_000, "");
    assert!(approx(
        compute_line_sweep_progress(&empty_line, 5_500),
        0.0,
        1e-5
    ));
    let zero_dur = make_line(3, 5_000, 0, "瞬时");
    assert!(approx(
        compute_line_sweep_progress(&zero_dur, 5_001),
        1.0,
        1e-5
    ));
}

#[test]
fn spring_scroll_glides_smoothly_without_hard_jump_on_line_transition() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();

    // Pause so we control exact timestamps deterministically.
    let mut cmds = ShellCmdQueue::new();
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.playing());

    // First render snaps initial line positions cleanly at line 0 ("故事的小黄花").
    app.set_position_ms(29_000);
    assert_eq!(app.active_line_index(), Some(0));
    let (frame0, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);

    let line0_initial = frame0
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep {
                text,
                y,
                size_px,
                depth: d,
                ..
            } if text == "故事的小黄花" => Some((*y, *size_px, *d)),
            _ => None,
        })
        .expect("active line 0 rendered via draw_text_sweep");
    assert!(approx(line0_initial.0, LYRIC_CENTER_Y, 0.1));
    assert_eq!(line0_initial.1, ACTIVE_LINE_SIZE_PX as u8);
    assert!(approx(line0_initial.2, depth::ELEVATED, 1e-4));

    let line1_initial = frame0
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawText {
                text,
                y,
                size_px,
                depth: d,
                ..
            } if text == "从出生那年就飘着" => Some((*y, *size_px, *d)),
            _ => None,
        })
        .expect("adjacent line 1 rendered below center");
    assert!(approx(line1_initial.0, LYRIC_CENTER_Y + 29.0, 0.1));
    assert_eq!(line1_initial.1, ADJACENT_LINE_SIZE_PX as u8);
    assert!(approx(line1_initial.2, depth::SURFACE, 1e-4));

    // Settle initial pause pulse so only line transition triggers animation.
    for _ in 0..120 {
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());

    // Cross into line 1's timestamp (31_600 ms): active_line transitions 0 -> 1.
    app.set_position_ms(31_650);
    assert_eq!(app.active_line_index(), Some(1));

    // Frame immediately after transition: MUST NOT hard-jump!
    let (frame_t0, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(
        anim.has_active(),
        "line transition must activate AnimBank springs"
    );

    let line1_y_t0 = frame_t0
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep { text, y, .. } if text == "从出生那年就飘着" => {
                Some(*y)
            }
            _ => None,
        })
        .expect("line 1 now active");
    assert!(
        line1_y_t0 > LYRIC_CENTER_Y + 20.0,
        "line 1 must start smoothly near +29px rather than hard-jumping to center, got {line1_y_t0}"
    );

    // Step 10 frames (~166 ms): verify line 1 glides smoothly upward, scales up, and rises in depth.
    let mut prev_y = line1_y_t0;
    let mut mid_scale = 0.0f32;
    let mut mid_depth = 0.0f32;
    for _ in 0..10 {
        let (frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        let (cur_y, cur_d) = frame
            .cmds
            .iter()
            .find_map(|c| match c {
                MockCmd::DrawTextSweep {
                    text, y, depth: d, ..
                } if text == "从出生那年就飘着" => Some((*y, *d)),
                _ => None,
            })
            .unwrap();
        assert!(cur_y <= prev_y, "line 1 should glide monotonically upward");
        prev_y = cur_y;
        mid_depth = cur_d;
        mid_scale = anim.get(anim_id!("lyric_scale", 1u16)).unwrap();
    }
    assert!(
        prev_y < line1_y_t0 && prev_y > LYRIC_CENTER_Y + 2.0,
        "mid-transition line 1 should be partway between 139 and 110, got {prev_y}"
    );
    assert!(
        mid_scale > ADJACENT_LINE_SIZE_PX && mid_scale < ACTIVE_LINE_SIZE_PX,
        "mid-transition scale should smoothly expand 14 -> 18, got {mid_scale}"
    );
    assert!(
        mid_depth > depth::SURFACE && mid_depth < depth::ELEVATED,
        "mid-transition depth should float smoothly SURFACE -> ELEVATED, got {mid_depth}"
    );

    // Let springs settle completely (~1.5s of frames).
    let mut final_frame = MockBackend::new();
    for _ in 0..90 {
        let (frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        final_frame = frame;
    }
    assert!(!anim.has_active(), "lyric springs must settle cleanly");

    let settled_line1 = final_frame
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep {
                text,
                y,
                size_px,
                depth: d,
                ..
            } if text == "从出生那年就飘着" => Some((*y, *size_px, *d)),
            _ => None,
        })
        .unwrap();
    assert!(approx(settled_line1.0, LYRIC_CENTER_Y, 0.1));
    assert_eq!(settled_line1.1, ACTIVE_LINE_SIZE_PX as u8);
    assert!(approx(settled_line1.2, depth::ELEVATED, 1e-3));

    let settled_line0 = final_frame
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawText {
                text,
                y,
                size_px,
                depth: d,
                ..
            } if text == "故事的小黄花" => Some((*y, *size_px, *d)),
            _ => None,
        })
        .unwrap();
    assert!(approx(settled_line0.0, LYRIC_CENTER_Y - 29.0, 0.1));
    assert_eq!(settled_line0.1, ADJACENT_LINE_SIZE_PX as u8);
    assert!(approx(settled_line0.2, depth::SURFACE, 1e-3));
}

#[test]
fn protocol_meta_lyric_line_ring_eviction_and_clear_lyrics() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    assert_eq!(app.id(), AppId::Music);
    assert!(!app.live_mode());
    assert_eq!(app.title(), "晴天");

    // Non-music payloads must be ignored cleanly.
    app.on_protocol(&AppPayload::Nav(NavMessage::Stop), &sys, &mut cmds);
    assert!(!app.live_mode());
    assert!(cmds.is_empty());

    // Live MusicMeta switches out of demo mode, clears demo lyrics, and emits live hint.
    let meta = MusicMeta {
        playing: true,
        volume_pct: 64,
        duration_ms: 223_000,
        position_ms: 15_000,
        title: hs("稻香"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(meta)),
        &sys,
        &mut cmds,
    );
    assert!(app.live_mode());
    assert_eq!(app.title(), "稻香");
    assert_eq!(app.artist(), "周杰伦");
    assert_eq!(app.volume_pct(), 64);
    assert_eq!(app.duration_ms(), 223_000);
    assert_eq!(app.position_ms(), 15_000);
    assert!(
        app.lines().is_empty(),
        "demo lyrics cleared on live takeover"
    );
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveMusicHint(h) if h.as_str() == "♪ 稻香 - 周杰伦"
    )));

    // Insert lines out of order and update duplicate line_index in place.
    cmds.clear();
    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            2,
            18_000,
            2_500,
            "笑一个吧功成名就不是目的",
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            0,
            12_000,
            2_500,
            "对这个世界如果你有太多的抱怨",
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            1,
            15_000,
            2_500,
            "跌倒了就不敢继续往前走",
        ))),
        &sys,
        &mut cmds,
    );
    // Replace line 1 in place with updated text.
    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            1,
            14_800,
            2_800,
            "跌倒了就不敢继续往前走（更新）",
        ))),
        &sys,
        &mut cmds,
    );
    assert_eq!(app.lines().len(), 3);
    assert_eq!(app.lines()[0].line_index, 0);
    assert_eq!(app.lines()[1].line_index, 1);
    assert_eq!(
        app.lines()[1].text.as_str(),
        "跌倒了就不敢继续往前走（更新）"
    );
    assert_eq!(app.lines()[2].line_index, 2);
    assert_eq!(app.active_line_index(), Some(1));

    // Stream 20 total lines (indices 0..20) => capped cleanly at MAX_LYRIC_LINES (16), retaining 4..20.
    for idx in 3u16..20 {
        app.on_protocol(
            &AppPayload::Music(MusicMessage::LyricLine(make_line(
                idx,
                12_000 + u32::from(idx) * 3_000,
                2_500,
                "滑动窗口测试行",
            ))),
            &sys,
            &mut cmds,
        );
    }
    assert_eq!(app.lines().len(), MAX_LYRIC_LINES);
    assert_eq!(app.lines().first().unwrap().line_index, 4);
    assert_eq!(app.lines().last().unwrap().line_index, 19);

    // ClearLyrics wipes the ring and renders a clean empty placeholder without panicking.
    app.on_protocol(
        &AppPayload::Music(MusicMessage::ClearLyrics),
        &sys,
        &mut cmds,
    );
    assert!(app.lines().is_empty());
    assert!(app.active_line().is_none());

    let (empty_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(empty_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "等待歌词同步…"
    )));
}

#[test]
fn inputs_temple_tap_crown_press_and_crown_rotate() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Capabilities strictly disable IMU pointer & nod confirm.
    let caps = app.capabilities();
    assert!(!caps.imu_pointer);
    assert!(!caps.uses_imu_spatial);
    assert!(!caps.allow_nod_confirm);
    assert!(caps.continuous_render);

    // TempleTap => Pause + SendMusicControl(TogglePlay) + central Pause pulse.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.playing());
    assert!(!app.capabilities().continuous_render);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ShellCmd::SendMusicControl(MusicControl::TogglePlay)))
    );
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveMusicHint(h) if h.as_str() == "♪ 晴天 - 周杰伦"
    )));

    let (pulse_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(pulse_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::RadialDim { depth: d, .. } if approx(*d, depth::HOVER, 1e-4)
    )));
    assert!(pulse_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::Pause,
            depth: d,
            ..
        } if approx(*d, depth::HOVER, 1e-4)
    )));

    // CrownPress => Play + SendMusicControl(TogglePlay) + central Play pulse.
    cmds.clear();
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds);
    assert!(app.playing());
    assert!(app.capabilities().continuous_render);
    assert_eq!(cmds.len(), 1);
    assert!(matches!(
        cmds[0],
        ShellCmd::SendMusicControl(MusicControl::TogglePlay)
    ));

    // CrownRotate(+1) => Next + demo switches 晴天 -> 富士山下 + updated live hint.
    cmds.clear();
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ShellCmd::SendMusicControl(MusicControl::Next)))
    );
    assert_eq!(app.title(), "富士山下");
    assert_eq!(app.artist(), "陈奕迅");
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveMusicHint(h) if h.as_str() == "♪ 富士山下 - 陈奕迅"
    )));

    // CrownRotate(-1) => Prev + demo switches 富士山下 -> 晴天.
    cmds.clear();
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ShellCmd::SendMusicControl(MusicControl::Prev)))
    );
    assert_eq!(app.title(), "晴天");
    assert_eq!(app.artist(), "周杰伦");

    // CrownRotate(0) => no-op.
    cmds.clear();
    app.on_input(AppInput::CrownRotate(0), &sys, &mut anim, &mut cmds);
    assert!(cmds.is_empty());

    // In live mode, CrownRotate(+1) sends Next without clobbering the live track title.
    let meta = MusicMeta {
        playing: true,
        volume_pct: 80,
        duration_ms: 210_000,
        position_ms: 10_000,
        title: hs("七里香"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(meta)),
        &sys,
        &mut cmds,
    );
    cmds.clear();
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert!(
        cmds.iter()
            .any(|c| matches!(c, ShellCmd::SendMusicControl(MusicControl::Next)))
    );
    assert_eq!(app.title(), "七里香");
}

#[test]
fn paused_state_disables_continuous_render_and_sleeps_dirty_tracker() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    // Pause playback.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.capabilities().continuous_render);

    // Run until pause pulse & note tilt settle completely.
    for _ in 0..120 {
        cmds.clear();
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());

    let mut h1 = StateHasher::new();
    app.state_hash(&mut h1);
    let hash1 = h1.finish();

    dirty.update(
        hash1,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();

    // Advance additional idle ticks while paused -> hash stays identical and DirtyTracker sleeps!
    for _ in 0..10 {
        cmds.clear();
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let mut h = StateHasher::new();
        app.state_hash(&mut h);
        let hash = h.finish();
        assert_eq!(hash, hash1);
        dirty.update(
            hash,
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        assert!(
            !dirty.needs_render(),
            "paused & settled QQ Music must perform ZERO redraws"
        );
    }
}

#[test]
fn mock_backend_renders_decardified_layout_sweep_and_edge_fade() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();

    // Position halfway into syllable 1 of "故事的小黄花" (start_ms=28_500, syl1=[320..660]).
    app.set_position_ms(28_500 + 490);
    let expected_sweep = compute_line_sweep_progress(app.active_line().unwrap(), app.position_ms());
    assert!(expected_sweep > 0.2 && expected_sweep < 0.3);

    let (mock, hits) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);

    // Zero pointer hit targets (no IMU pointer!).
    assert!(hits.is_empty());

    // Strictly de-cardified: zero boxed card rectangles!
    assert!(
        !mock
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeRect { .. }))
    );
    assert!(
        !mock
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::FillRect { .. }))
    );

    // Active line drawn via draw_text_sweep with expected progress, feather=24, BRIGHT/DIM, ELEVATED.
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep {
            text,
            size_px: 18,
            progress_01,
            feather_px,
            bright_luma: luma::BRIGHT,
            dim_luma: luma::DIM,
            align: TextAlign::Center,
            depth: d,
            ..
        } if text == "故事的小黄花"
            && approx(*progress_01, expected_sweep, 1e-4)
            && approx(*feather_px, SWEEP_FEATHER_PX, 1e-4)
            && approx(*d, depth::ELEVATED, 1e-4)
    )));

    // Waveguide edge fade applied with exact margins (24, 24, 36, 28).
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::EdgeFade(l, r, t, b)
            if approx(*l, 24.0, 1e-4)
            && approx(*r, 24.0, 1e-4)
            && approx(*t, 36.0, 1e-4)
            && approx(*b, 28.0, 1e-4)
    )));

    // Header: Icon::MusicNote + "晴天 · 周杰伦".
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::MusicNote,
            ..
        }
    )));
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "晴天 · 周杰伦"
    )));

    // Bottom: progress hairline + playhead dot + timestamps + Play/SkipPrev/SkipNext icons.
    assert!(
        mock.cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeLine { .. }))
    );
    assert!(
        mock.cmds
            .iter()
            .any(|c| matches!(c, MockCmd::FillCircle { .. }))
    );
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, align: TextAlign::Left, .. } if text == "00:28"
    )));
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, align: TextAlign::Right, .. } if text == "04:29"
    )));
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::Play,
            ..
        }
    )));
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::SkipPrev,
            ..
        }
    )));
    assert!(mock.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::SkipNext,
            ..
        }
    )));
}

#[test]
fn demo_tracks_integrity_and_auto_cycle() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    for idx in 0..DEMO_TRACK_COUNT {
        assert_eq!(app.demo_track_idx(), idx);
        assert!(!app.title().is_empty());
        assert!(!app.artist().is_empty());
        assert!(app.lines().len() >= 6);

        let mut prev_start = 0u32;
        for (i, line) in app.lines().iter().enumerate() {
            assert_eq!(line.line_index as usize, i);
            assert!(line.start_ms >= prev_start);
            prev_start = line.start_ms;
            let char_count = line.text.chars().count();
            assert!(!line.syllables.is_empty());
            for s in &line.syllables {
                assert!(usize::from(s.char_start) + usize::from(s.char_len) <= char_count);
            }
        }

        // Advance to just before demo track end and tick past it -> cycles cleanly to next demo track!
        let last = app.lines().last().unwrap();
        let end_ms = last.start_ms + u32::from(last.dur_ms) + 1_900;
        app.set_position_ms(end_ms);
        cmds.clear();
        app.tick(0.2, &sys, &mut anim, &mut cmds);
        assert_eq!(app.demo_track_idx(), (idx + 1) % DEMO_TRACK_COUNT);
        assert!(
            cmds.iter()
                .any(|c| matches!(c, ShellCmd::SetLiveMusicHint(_)))
        );
    }
}

#[test]
fn formatting_helpers_mm_ss_and_hint_utf8_safe() {
    assert_eq!(format_mm_ss(0).as_str(), "00:00");
    assert_eq!(format_mm_ss(48_320).as_str(), "00:48");
    assert_eq!(format_mm_ss(269_000).as_str(), "04:29");
    assert_eq!(format_mm_ss(3_661_000).as_str(), "61:01");

    assert_eq!(
        format_live_music_hint("晴天", "周杰伦").as_str(),
        "♪ 晴天 - 周杰伦"
    );
    assert_eq!(format_live_music_hint("晴天", "").as_str(), "♪ 晴天");
    assert_eq!(format_live_music_hint("", "周杰伦").as_str(), "");

    // Long CJK metadata must truncate safely on UTF-8 char boundaries without panicking.
    let long_title = "这是一首名字非常非常非常长用来验证截断边界的中文测试歌曲";
    let long_artist = "一位名字也很长的华语流行歌手";
    let hint = format_live_music_hint(long_title, long_artist);
    assert!(hint.len() <= 64);
    assert!(hint.starts_with("♪ "));
}

#[test]
fn live_end_of_track_disables_continuous_render_note_tilt_and_sleeps_dirty_tracker() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    // Switch to live Companion track near its end (`179_800 / 180_000 ms`).
    let meta = MusicMeta {
        playing: true,
        volume_pct: 75,
        duration_ms: 180_000,
        position_ms: 179_800,
        title: hs("夜曲"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(meta)),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            0,
            175_000,
            5_000,
            "为你弹奏肖邦的夜曲",
        ))),
        &sys,
        &mut cmds,
    );

    let caps_mid = app.capabilities();
    assert!(!caps_mid.imu_pointer);
    assert!(!caps_mid.uses_imu_spatial);
    assert!(caps_mid.continuous_render);

    // Render one active frame so note tilt begins oscillating and verify unused `music_scroll_line` is absent.
    app.tick(0.10, &sys, &mut anim, &mut cmds);
    let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(
        anim.get(anim_id!("music_scroll_line")).is_none(),
        "unused ID_SCROLL_LINE must not be inserted into AnimBank"
    );

    // Advance past end-of-track (`duration_ms = 180_000`).
    app.tick(0.20, &sys, &mut anim, &mut cmds);
    assert_eq!(app.position_ms(), 180_000);
    assert!(app.playing());
    assert!(
        !app.capabilities().continuous_render,
        "live end-of-track must set continuous_render == false even while playing flag is true"
    );

    // Let note-tilt spring settle cleanly to 0.0.
    let mut final_frame = MockBackend::new();
    for _ in 0..120 {
        cmds.clear();
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let (frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        final_frame = frame;
    }
    assert!(!anim.has_active(), "note-tilt spring must settle at live EOF");
    let note_rot = final_frame
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawIcon {
                icon: Icon::MusicNote,
                rot_rad,
                ..
            } => Some(*rot_rad),
            _ => None,
        })
        .expect("header MusicNote icon missing");
    assert!(
        note_rot.abs() < 1e-4,
        "note-tilt oscillation must stop at live EOF, got {note_rot}"
    );

    // DirtyTracker sleeps with zero redraws at live EOF.
    let mut h0 = StateHasher::new();
    app.state_hash(&mut h0);
    let hash0 = h0.finish();
    dirty.update(
        hash0,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();

    for _ in 0..10 {
        cmds.clear();
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let mut h = StateHasher::new();
        app.state_hash(&mut h);
        dirty.update(
            h.finish(),
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        assert!(
            !dirty.needs_render(),
            "settled live end-of-track must perform zero redraws"
        );
    }
}

#[test]
fn apply_meta_slews_ble_jitter_smoothly_and_snaps_large_seeks() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Enter live track at 30_000 ms (snaps immediately on track change).
    let base_meta = MusicMeta {
        playing: true,
        volume_pct: 70,
        duration_ms: 240_000,
        position_ms: 30_000,
        title: hs("青花瓷"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(base_meta.clone())),
        &sys,
        &mut cmds,
    );
    assert_eq!(app.position_ms(), 30_000);

    // Minor forward BLE jitter (+240 ms < 600 ms): must NOT hard-jump immediately!
    let mut jitter_fwd = base_meta.clone();
    jitter_fwd.position_ms = 30_240;
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(jitter_fwd)),
        &sys,
        &mut cmds,
    );
    assert_eq!(
        app.position_ms(),
        30_000,
        "BLE delta < 600ms must slew smoothly instead of jumping immediately"
    );

    // Tick 100 ms: position advances 100 ms + partial slew (~111 ms), strictly between 30_100 and 30_340.
    app.tick(0.10, &sys, &mut anim, &mut cmds);
    let pos_mid = app.position_ms();
    assert!(
        pos_mid > 30_150 && pos_mid < 30_320,
        "expected partial smooth slew at 100ms, got {pos_mid}"
    );

    // Tick remaining 900 ms (total 1.0s elapsed -> true timeline is 30_240 + 1_000 = 31_240 ms).
    for _ in 0..9 {
        app.tick(0.10, &sys, &mut anim, &mut cmds);
    }
    assert!(
        app.position_ms().abs_diff(31_240) <= 2,
        "slewed position must converge accurately to 31_240 ms, got {}",
        app.position_ms()
    );

    // Minor backward BLE jitter (-180 ms): also slews smoothly without jumping backward!
    let mut jitter_back = base_meta.clone();
    jitter_back.position_ms = 31_060;
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(jitter_back)),
        &sys,
        &mut cmds,
    );
    assert!(
        app.position_ms().abs_diff(31_240) <= 2,
        "backward BLE jitter must not hard-jump immediately"
    );
    for _ in 0..10 {
        app.tick(0.10, &sys, &mut anim, &mut cmds);
    }
    assert!(
        app.position_ms().abs_diff(32_060) <= 2,
        "backward jitter slew must converge to 32_060 ms, got {}",
        app.position_ms()
    );

    // Large seek (>= 600 ms): snaps immediately!
    let mut seek_meta = base_meta;
    seek_meta.position_ms = 90_000;
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(seek_meta)),
        &sys,
        &mut cmds,
    );
    assert_eq!(app.position_ms(), 90_000);
}

#[test]
fn track_switch_slide_and_fade_converge_across_crown_autocycle_and_meta_with_paused_zero_redraw() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    // Capabilities remain strictly non-IMU.
    assert!(!app.capabilities().imu_pointer);
    assert!(!app.capabilities().uses_imu_spatial);

    // Pause first so we can verify directional slide + fade AND paused zero-redraw convergence!
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.playing());
    for _ in 0..120 {
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());

    // 1. CrownRotate(+1) -> Next track slides from +70px -> 0px and fades 0.25 -> 1.0!
    cmds.clear();
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.title(), "富士山下");
    assert!(approx(
        anim.get(ID_TRACK_SLIDE_X).unwrap(),
        TRACK_SLIDE_OFFSET_PX,
        1e-4
    ));
    assert!(approx(
        anim.get(ID_TRACK_FADE).unwrap(),
        TRACK_FADE_START,
        1e-4
    ));
    assert!(anim.has_active());

    // First frame after Next skip: header & active lyric line are shifted right (> VIEWPORT_CX + 40)
    // and dimmed by EaseOutCubic fade, while LYRIC_CLIP_RECT remains fixed at x = 16.0.
    let (frame_next, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    let active_x_next = frame_next
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep { x, alpha, .. } => Some((*x, *alpha)),
            _ => None,
        })
        .expect("active lyric rendered during Next slide");
    assert!(
        active_x_next.0 > orange_ui::VIEWPORT_CX + 40.0,
        "Next skip must slide lyrics in from +X, got x={}",
        active_x_next.0
    );
    assert!(
        active_x_next.1 < 140,
        "Next skip must apply subtle fade-in opacity, got alpha={}",
        active_x_next.1
    );
    assert!(frame_next.cmds.iter().any(|c| matches!(
        c,
        MockCmd::SetClip(Some(r)) if approx(r.x, 16.0, 1e-3)
    )));
    let header_next = frame_next
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawText { text, alpha, .. } if text == "富士山下 · 陈奕迅" => Some(*alpha),
            _ => None,
        })
        .expect("header rendered during Next slide");
    assert!(header_next < 100);

    // After 0.24s (15 frames at 60 Hz), EaseOutCubic opacity fade reaches full 1.0.
    for _ in 0..15 {
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(approx(anim.get(ID_TRACK_FADE).unwrap(), 1.0, 1e-4));

    // Settle completely -> slide_x == 0.0, anim.has_active() == false, paused DirtyTracker sleeps!
    for _ in 0..90 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(approx(anim.get(ID_TRACK_SLIDE_X).unwrap(), 0.0, 1e-4));
    assert!(!anim.has_active(), "track slide & fade must settle cleanly");

    let mut h0 = StateHasher::new();
    app.state_hash(&mut h0);
    dirty.update(
        h0.finish(),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();
    for _ in 0..10 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let mut h = StateHasher::new();
        app.state_hash(&mut h);
        dirty.update(
            h.finish(),
            anim.has_active(),
            app.capabilities().continuous_render,
        );
        assert!(
            !dirty.needs_render(),
            "paused track after slide transition must sleep with ZERO redraws"
        );
    }

    // 2. CrownRotate(-1) -> Prev track slides from -70px -> 0px!
    cmds.clear();
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    assert_eq!(app.title(), "晴天");
    assert!(approx(
        anim.get(ID_TRACK_SLIDE_X).unwrap(),
        -TRACK_SLIDE_OFFSET_PX,
        1e-4
    ));
    let (frame_prev, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    let active_x_prev = frame_prev
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep { x, .. } => Some(*x),
            _ => None,
        })
        .expect("active lyric rendered during Prev slide");
    assert!(
        active_x_prev < orange_ui::VIEWPORT_CX - 40.0,
        "Prev skip must slide lyrics in from -X, got x={active_x_prev}"
    );
    for _ in 0..100 {
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());

    // 3. Demo auto-cycle in tick() triggers +70px slide & fade!
    app.on_input(AppInput::CrownPress, &sys, &mut anim, &mut cmds); // resume
    for _ in 0..100 {
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    let last = app.lines().last().unwrap();
    let near_end = last.start_ms + u32::from(last.dur_ms) + 1_950;
    app.set_position_ms(near_end);
    app.tick(0.15, &sys, &mut anim, &mut cmds);
    assert_eq!(app.title(), "富士山下");
    assert!(approx(
        anim.get(ID_TRACK_SLIDE_X).unwrap(),
        TRACK_SLIDE_OFFSET_PX,
        1e-4
    ));
    assert!(approx(
        anim.get(ID_TRACK_FADE).unwrap(),
        TRACK_FADE_START,
        1e-4
    ));

    // 4. Inbound apply_meta with a different song title queues +70px (or -70px after Prev) slide,
    //    and same-title apply_meta updates do NOT retrigger a spurious slide!
    for _ in 0..100 {
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    let live_meta = MusicMeta {
        playing: false,
        volume_pct: 70,
        duration_ms: 210_000,
        position_ms: 12_000,
        title: hs("七里香"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(live_meta.clone())),
        &sys,
        &mut cmds,
    );
    let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(
        anim.get(ID_TRACK_SLIDE_X).unwrap() > 40.0,
        "new live song title must trigger directional +X slide"
    );
    for _ in 0..100 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());

    // Same-title position heartbeat must NOT trigger a slide!
    let mut same_title_meta = live_meta;
    same_title_meta.position_ms = 12_200;
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(same_title_meta)),
        &sys,
        &mut cmds,
    );
    let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(approx(anim.get(ID_TRACK_SLIDE_X).unwrap(), 0.0, 1e-4));
    assert!(!anim.has_active());

    // Live-mode CrownRotate(-1) followed by inbound new title slides in from -70px!
    app.on_input(AppInput::CrownRotate(-1), &sys, &mut anim, &mut cmds);
    let prev_live_meta = MusicMeta {
        playing: false,
        volume_pct: 70,
        duration_ms: 230_000,
        position_ms: 0,
        title: hs("夜曲"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(prev_live_meta)),
        &sys,
        &mut cmds,
    );
    let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(
        anim.get(ID_TRACK_SLIDE_X).unwrap() < -40.0,
        "live Prev + new title must slide in from -X"
    );
    for _ in 0..100 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());
    assert!(!app.capabilities().continuous_render);
}

#[test]
fn toggle_play_icon_bouncy_scale_impulse_and_paused_zero_redraw() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    // TogglePlay via TempleTap -> pauses and launches Bouncy scale impulse on bottom icon.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    assert!(!app.playing());
    assert!(anim.has_active());

    // Sample first 0.35s (21 frames at 60 Hz): verify peak hits ~1.24x (~14.9px) and settles near 1.0x.
    let mut max_scale = 1.0f32;
    let mut max_footer_icon_sz = 12.0f32;
    for _ in 0..21 {
        let (frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        let s = anim.get(ID_PLAY_ICON_SCALE).unwrap();
        if s > max_scale {
            max_scale = s;
        }
        if let Some(sz) = frame.cmds.iter().find_map(|c| match c {
            MockCmd::DrawIcon {
                icon: Icon::Pause,
                size,
                depth: d,
                ..
            } if approx(*d, depth::CHROME, 1e-4) => Some(*size),
            _ => None,
        }) && sz > max_footer_icon_sz
        {
            max_footer_icon_sz = sz;
        }
    }
    assert!(
        (1.20..=1.28).contains(&max_scale),
        "expected Bouncy peak around 1.24x, got {max_scale}"
    );
    assert!(
        max_footer_icon_sz > 14.3 && max_footer_icon_sz < 15.5,
        "expected bottom pause icon to pop near 14.9px, got {max_footer_icon_sz}"
    );
    let scale_at_350ms = anim.get(ID_PLAY_ICON_SCALE).unwrap();
    assert!(
        (scale_at_350ms - 1.0).abs() < 0.04,
        "expected bounce to visually settle near 1.0 within 0.35s, got {scale_at_350ms}"
    );

    // Let AnimBank settle completely -> paused zero-redraw sleep holds!
    for _ in 0..90 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(approx(anim.get(ID_PLAY_ICON_SCALE).unwrap(), 1.0, 1e-4));
    assert!(!anim.has_active());
    assert!(!app.capabilities().continuous_render);

    let mut h0 = StateHasher::new();
    app.state_hash(&mut h0);
    dirty.update(
        h0.finish(),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();
    app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    let mut h1 = StateHasher::new();
    app.state_hash(&mut h1);
    dirty.update(
        h1.finish(),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    assert!(!dirty.needs_render());
}

#[test]
fn hardware_scaled_lyrics_keep_fixed_20px_base_bucket_with_smooth_scale() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Pause so we drive an exact line transition deterministically.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    app.set_position_ms(29_000);
    let (frame0, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);

    // Settled line 0 (active) and line 1 (adjacent) MUST both use fixed base_size_px == 20
    // with hardware scales 18/20 = 0.90 and 14/20 = 0.70 respectively.
    let (base0, scale0, feather0) = frame0
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep {
                text,
                base_size_px,
                scale,
                feather_px,
                ..
            } if text == "故事的小黄花" => Some((*base_size_px, *scale, *feather_px)),
            _ => None,
        })
        .expect("active line 0 rendered");
    assert_eq!(base0, LYRIC_BASE_SIZE_PX);
    assert!(approx(scale0, ACTIVE_LINE_SIZE_PX / 20.0, 1e-4));
    assert!(approx(feather0, SWEEP_FEATHER_PX, 1e-4));

    let (base1, scale1) = frame0
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawText {
                text,
                base_size_px,
                scale,
                ..
            } if text == "从出生那年就飘着" => Some((*base_size_px, *scale)),
            _ => None,
        })
        .expect("adjacent line 1 rendered");
    assert_eq!(base1, LYRIC_BASE_SIZE_PX);
    assert!(approx(scale1, ADJACENT_LINE_SIZE_PX / 20.0, 1e-4));

    // Advance into line 1 and verify mid-transition frames keep base_size_px == 20 on EVERY
    // lyric draw while `scale` smoothly interpolates between 0.70 and 0.90!
    app.set_position_ms(31_650);
    let mut saw_intermediate_scale = false;
    for _ in 0..20 {
        let (frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        for cmd in &frame.cmds {
            match cmd {
                MockCmd::DrawTextSweep {
                    base_size_px,
                    scale,
                    feather_px,
                    ..
                } => {
                    assert_eq!(
                        *base_size_px, LYRIC_BASE_SIZE_PX,
                        "active lyric sweep must always stay on canonical 20px atlas bucket"
                    );
                    assert!(
                        (0.55..=1.10).contains(scale),
                        "hardware scale factor {scale} out of [0.55, 1.10]"
                    );
                    assert!(approx(*feather_px, SWEEP_FEATHER_PX, 1e-3));
                    if *scale > 0.72 && *scale < 0.88 {
                        saw_intermediate_scale = true;
                    }
                }
                MockCmd::DrawText {
                    text,
                    base_size_px,
                    scale,
                    align: TextAlign::Center,
                    ..
                } if text == "故事的小黄花"
                    || text == "从出生那年就飘着"
                    || text == "童年的荡秋千" =>
                {
                    assert_eq!(
                        *base_size_px, LYRIC_BASE_SIZE_PX,
                        "inactive lyric '{text}' must always stay on canonical 20px atlas bucket"
                    );
                    assert!((0.55..=1.10).contains(scale));
                }
                _ => {}
            }
        }
    }
    assert!(
        saw_intermediate_scale,
        "expected smooth intermediate hardware scale between 0.70 and 0.90 during line transition"
    );
}

#[test]
fn new_standby_starts_honestly_empty_and_transitions_cleanly_on_live_music() {
    let mut app = MusicApp::new_standby();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();

    // Standby starts empty, paused, live_mode=true, zero fake demo lyrics, zero continuous render.
    assert!(!app.playing());
    assert!(app.live_mode());
    assert!(app.title().is_empty());
    assert!(app.artist().is_empty());
    assert!(app.lines().is_empty());
    assert!(app.active_line().is_none());
    assert!(!app.capabilities().continuous_render);

    // Entering and ticking standby must NOT advertise fake demo tracks on Hub/Glance.
    app.on_enter(&sys);
    app.tick(0.1, &sys, &mut anim, &mut cmds);
    assert!(
        cmds.is_empty(),
        "standby MusicApp must not emit fake SetLiveMusicHint, got {cmds:?}"
    );

    // Standby renders honest waiting copy and never fake "晴天".
    let (standby_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(standby_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "等待手机音乐同步"
    )));
    assert!(standby_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "手机播放音乐后自动同步歌词"
    )));
    assert!(!standby_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text.contains("晴天") || text.contains("周杰伦")
    )));

    // Crown rotation in standby sends Next to phone without injecting fake demo songs.
    app.on_input(AppInput::CrownRotate(1), &sys, &mut anim, &mut cmds);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SendMusicControl(MusicControl::Next)
    )));
    assert!(app.title().is_empty());
    assert!(app.lines().is_empty());
    cmds.clear();

    // Live phone MusicMeta + LyricLine arrive -> transitions cleanly into active synced playback!
    let meta = MusicMeta {
        playing: true,
        volume_pct: 68,
        duration_ms: 245_000,
        position_ms: 12_500,
        title: hs("夜曲"),
        artist: hs("周杰伦"),
    };
    app.on_protocol(
        &AppPayload::Music(MusicMessage::Meta(meta)),
        &sys,
        &mut cmds,
    );
    assert!(app.playing());
    assert_eq!(app.title(), "夜曲");
    assert_eq!(app.artist(), "周杰伦");
    assert!(app.capabilities().continuous_render);
    assert!(cmds.iter().any(|c| matches!(
        c,
        ShellCmd::SetLiveMusicHint(h) if h.as_str() == "♪ 夜曲 - 周杰伦"
    )));

    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            0,
            12_000,
            3_200,
            "为你弹奏肖邦的夜曲",
        ))),
        &sys,
        &mut cmds,
    );
    app.on_protocol(
        &AppPayload::Music(MusicMessage::LyricLine(make_line(
            1,
            15_200,
            3_000,
            "纪念我死去的爱情",
        ))),
        &sys,
        &mut cmds,
    );
    assert_eq!(app.lines().len(), 2);
    assert_eq!(app.active_line_index(), Some(0));

    let (live_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(live_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep {
            text,
            base_size_px,
            ..
        } if text == "为你弹奏肖邦的夜曲" && *base_size_px == LYRIC_BASE_SIZE_PX
    )));
    assert!(live_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "夜曲 · 周杰伦"
    )));
}

/// Count visual draw primitives (excluding state/clip/clear/edge-fade bookkeeping commands).
fn count_draw_primitives(mock: &MockBackend) -> usize {
    mock.cmds
        .iter()
        .filter(|c| {
            matches!(
                c,
                MockCmd::FillRect { .. }
                    | MockCmd::StrokeRect { .. }
                    | MockCmd::FillCircle { .. }
                    | MockCmd::StrokeCircle { .. }
                    | MockCmd::StrokeLine { .. }
                    | MockCmd::DrawIcon { .. }
                    | MockCmd::DrawText { .. }
                    | MockCmd::DrawTextSweep { .. }
                    | MockCmd::RadialDim { .. }
            )
        })
        .count()
}

fn current_state_hash(app: &MusicApp) -> u64 {
    let mut h = StateHasher::new();
    app.state_hash(&mut h);
    h.finish()
}

#[test]
fn style_config_protocol_updates_style_marks_dirty_and_preserves_paused_sleep() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    assert_eq!(app.style(), MusicStyleConfig::default());

    // Pause and settle completely so DirtyTracker enters zero-redraw sleep.
    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    for _ in 0..120 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());

    let baseline_hash = current_state_hash(&app);
    dirty.update(
        baseline_hash,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();
    assert!(!dirty.needs_render());

    // Inbound MusicMessage::StyleConfig updates style, keeps demo lyrics intact, and marks dirty!
    let new_cfg = MusicStyleConfig {
        layout_mode: MusicLayoutMode::LeftAligned,
        bold_font: true,
        show_controls: false,
        show_header: true,
    };
    cmds.clear();
    app.on_protocol(
        &AppPayload::Music(MusicMessage::StyleConfig(new_cfg)),
        &sys,
        &mut cmds,
    );
    assert_eq!(app.style(), new_cfg);
    assert!(!app.live_mode(), "StyleConfig must not clobber demo lyrics");
    assert!(!app.lines().is_empty());

    let updated_hash = current_state_hash(&app);
    assert_ne!(updated_hash, baseline_hash);
    dirty.update(
        updated_hash,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    assert!(
        dirty.needs_render(),
        "StyleConfig update must immediately mark DirtyTracker dirty"
    );

    // Render until settled, then verify paused idle ticks produce ZERO redraws even if the
    // exact same StyleConfig is re-sent.
    for _ in 0..120 {
        app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
        let _ = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    }
    assert!(!anim.has_active());
    let settled_hash = current_state_hash(&app);
    dirty.update(
        settled_hash,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();

    app.on_protocol(
        &AppPayload::Music(MusicMessage::StyleConfig(new_cfg)),
        &sys,
        &mut cmds,
    );
    app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    dirty.update(
        current_state_hash(&app),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    assert!(
        !dirty.needs_render(),
        "idempotent StyleConfig while paused must NOT trigger spurious redraws"
    );

    // Verify every individual style toggle mutates state_hash distinctly via set_style.
    let mut cfg = MusicStyleConfig::default();
    app.set_style(cfg);
    let h_default = current_state_hash(&app);

    cfg.bold_font = true;
    app.set_style(cfg);
    let h_bold = current_state_hash(&app);
    assert_ne!(h_bold, h_default);

    cfg.show_controls = false;
    app.set_style(cfg);
    let h_no_ctrl = current_state_hash(&app);
    assert_ne!(h_no_ctrl, h_bold);

    cfg.show_header = false;
    app.set_style(cfg);
    let h_no_hdr = current_state_hash(&app);
    assert_ne!(h_no_hdr, h_no_ctrl);

    cfg.layout_mode = MusicLayoutMode::MinimalSingleLine;
    app.set_style(cfg);
    let h_minimal = current_state_hash(&app);
    assert_ne!(h_minimal, h_no_hdr);
}

#[test]
fn bold_font_emits_double_pass_offset_stroke_with_fixed_20px_atlas_bucket() {
    let sys = SystemSnapshot::default();

    for (mode, expected_x, expected_align) in [
        (
            MusicLayoutMode::Centered,
            orange_ui::VIEWPORT_CX,
            TextAlign::Center,
        ),
        (MusicLayoutMode::LeftAligned, LEFT_ALIGN_X, TextAlign::Left),
        (
            MusicLayoutMode::MinimalSingleLine,
            orange_ui::VIEWPORT_CX,
            TextAlign::Center,
        ),
    ] {
        let mut app = MusicApp::new();
        let mut anim = DefaultAnimBank::new();
        let mut cmds = ShellCmdQueue::new();
        app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
        app.set_position_ms(28_500 + 490);

        // Regular (bold_font = false): single pass per lyric line.
        app.set_style(MusicStyleConfig {
            layout_mode: mode,
            bold_font: false,
            show_controls: true,
            show_header: true,
        });
        let (regular_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        let regular_sweeps: StdVec<_> = regular_frame
            .cmds
            .iter()
            .filter(|c| matches!(c, MockCmd::DrawTextSweep { text, .. } if text == "故事的小黄花"))
            .collect();
        assert_eq!(
            regular_sweeps.len(),
            1,
            "regular mode {mode:?} draws 1 sweep pass"
        );

        // Bold (bold_font = true): exact 2-pass faux-bold stroke at (+0.85, 0.0) & ~0.82x alpha,
        // both staying strictly on canonical LYRIC_BASE_SIZE_PX (20px) with zero extra atlas bucket!
        app.set_style(MusicStyleConfig {
            layout_mode: mode,
            bold_font: true,
            show_controls: true,
            show_header: true,
        });
        let (bold_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        let bold_sweeps: StdVec<_> = bold_frame
            .cmds
            .iter()
            .filter_map(|c| match c {
                MockCmd::DrawTextSweep {
                    text,
                    x,
                    y,
                    base_size_px,
                    scale,
                    progress_01,
                    feather_px,
                    alpha,
                    align,
                    depth: d,
                    ..
                } if text == "故事的小黄花" => Some((
                    *x,
                    *y,
                    *base_size_px,
                    *scale,
                    *progress_01,
                    *feather_px,
                    *alpha,
                    *align,
                    *d,
                )),
                _ => None,
            })
            .collect();
        assert_eq!(
            bold_sweeps.len(),
            2,
            "bold mode {mode:?} must emit 2 sweep passes for active karaoke line"
        );
        let (p1, p2) = (bold_sweeps[0], bold_sweeps[1]);
        assert!(approx(p1.0, expected_x, 1e-3));
        assert!(approx(p2.0 - p1.0, FAUX_BOLD_OFFSET_PX, 1e-3));
        assert!(approx(p2.1, p1.1, 1e-4));
        assert_eq!(p1.2, LYRIC_BASE_SIZE_PX);
        assert_eq!(p2.2, LYRIC_BASE_SIZE_PX);
        assert!(approx(p1.3, p2.3, 1e-4));
        assert!(approx(p1.4, p2.4, 1e-4));
        assert!(approx(p1.5, SWEEP_FEATHER_PX, 1e-3));
        assert!(approx(p2.5, SWEEP_FEATHER_PX, 1e-3));
        assert_eq!(p2.6, luma::scale_alpha(p1.6, FAUX_BOLD_ALPHA_SCALE));
        assert_eq!(p1.7, expected_align);
        assert_eq!(p2.7, expected_align);
        assert!(approx(p1.8, depth::ELEVATED, 1e-4));
        assert!(approx(p2.8, depth::ELEVATED, 1e-4));

        // In multi-line modes, adjacent inactive lyric lines ALSO get the exact +0.85px bold pass!
        if mode != MusicLayoutMode::MinimalSingleLine {
            let adj_passes: StdVec<_> = bold_frame
                .cmds
                .iter()
                .filter_map(|c| match c {
                    MockCmd::DrawText {
                        text,
                        x,
                        y,
                        base_size_px,
                        scale,
                        alpha,
                        align,
                        ..
                    } if text == "从出生那年就飘着" => {
                        Some((*x, *y, *base_size_px, *scale, *alpha, *align))
                    }
                    _ => None,
                })
                .collect();
            assert_eq!(
                adj_passes.len(),
                2,
                "bold mode {mode:?} must emit 2 passes for adjacent lyric lines"
            );
            assert!(approx(adj_passes[0].0, expected_x, 1e-3));
            assert!(approx(
                adj_passes[1].0 - adj_passes[0].0,
                FAUX_BOLD_OFFSET_PX,
                1e-3
            ));
            assert!(approx(adj_passes[1].1, adj_passes[0].1, 1e-4));
            assert_eq!(adj_passes[0].2, LYRIC_BASE_SIZE_PX);
            assert_eq!(adj_passes[1].2, LYRIC_BASE_SIZE_PX);
            assert!(approx(adj_passes[0].3, ADJACENT_LINE_SIZE_PX / 20.0, 1e-4));
            assert!(approx(adj_passes[1].3, ADJACENT_LINE_SIZE_PX / 20.0, 1e-4));
            assert_eq!(
                adj_passes[1].4,
                luma::scale_alpha(adj_passes[0].4, FAUX_BOLD_ALPHA_SCALE)
            );
            assert_eq!(adj_passes[0].5, expected_align);
            assert_eq!(adj_passes[1].5, expected_align);
        }
    }
}

#[test]
fn left_aligned_layout_positions_lyrics_header_and_controls_at_left_margin() {
    let mut app = MusicApp::new();
    let sys = SystemSnapshot::default();
    let mut anim = DefaultAnimBank::new();

    app.set_position_ms(28_500 + 490);
    app.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::LeftAligned,
        bold_font: false,
        show_controls: true,
        show_header: true,
    });

    let (frame, hits) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(hits.is_empty());
    assert!(
        !frame
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::FillRect { .. } | MockCmd::StrokeRect { .. })),
        "LeftAligned must remain strictly de-cardified"
    );

    // Active karaoke lyric line anchored at LEFT_ALIGN_X (24.0) with TextAlign::Left & 20px base.
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep {
            text,
            x,
            y,
            base_size_px,
            align: TextAlign::Left,
            depth: d,
            ..
        } if text == "故事的小黄花"
            && approx(*x, LEFT_ALIGN_X, 1e-3)
            && approx(*y, LYRIC_CENTER_Y, 0.1)
            && *base_size_px == LYRIC_BASE_SIZE_PX
            && approx(*d, depth::ELEVATED, 1e-4)
    )));

    // Adjacent inactive lyric line also anchored at LEFT_ALIGN_X (24.0) with TextAlign::Left.
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText {
            text,
            x,
            y,
            base_size_px,
            align: TextAlign::Left,
            depth: d,
            ..
        } if text == "从出生那年就飘着"
            && approx(*x, LEFT_ALIGN_X, 1e-3)
            && approx(*y, LYRIC_CENTER_Y + 29.0, 0.1)
            && *base_size_px == LYRIC_BASE_SIZE_PX
            && approx(*d, depth::SURFACE, 1e-4)
    )));

    // Header icon & track text aligned to LEFT_ALIGN_X.
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::MusicNote,
            cx,
            ..
        } if approx(*cx, LEFT_ALIGN_X + 6.0, 1e-3)
    )));
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText {
            text,
            x,
            align: TextAlign::Left,
            ..
        } if text == "晴天 · 周杰伦" && approx(*x, LEFT_ALIGN_X + 18.0, 1e-3)
    )));

    // Footer progress hairline starts at LEFT_ALIGN_X and playback icons sit left-aligned.
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::StrokeLine { x0, x1, .. }
            if approx(*x0, LEFT_ALIGN_X, 1e-3)
            && approx(*x1, orange_ui::VIEWPORT_W - LEFT_ALIGN_X, 1e-3)
    )));
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::SkipPrev,
            cx,
            ..
        } if approx(*cx, LEFT_ALIGN_X + 6.0, 1e-3)
    )));
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::Play,
            cx,
            ..
        } if approx(*cx, LEFT_ALIGN_X + 28.0, 1e-3)
    )));
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::SkipNext,
            cx,
            ..
        } if approx(*cx, LEFT_ALIGN_X + 50.0, 1e-3)
    )));
    assert!(frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText {
            text,
            x,
            align: TextAlign::Left,
            ..
        } if text == "00:28" && approx(*x, LEFT_ALIGN_X + 68.0, 1e-3)
    )));

    // Standby empty state in LeftAligned also anchors text cleanly at LEFT_ALIGN_X.
    let mut standby = MusicApp::new_standby();
    standby.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::LeftAligned,
        bold_font: false,
        show_controls: true,
        show_header: true,
    });
    let mut standby_anim = DefaultAnimBank::new();
    let (standby_frame, _) = render_once(&mut standby, &sys, &mut standby_anim, 1.0 / 60.0);
    assert!(standby_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText {
            text,
            x,
            align: TextAlign::Left,
            ..
        } if text == "等待手机音乐同步" && approx(*x, LEFT_ALIGN_X, 1e-3)
    )));
}

#[test]
fn header_and_controls_toggles_hide_chrome_and_recenter_lyric_stage() {
    let sys = SystemSnapshot::default();

    // 1. show_header = false, show_controls = true -> no header, controls visible, recentered up.
    let mut app_no_hdr = MusicApp::new();
    let mut anim_no_hdr = DefaultAnimBank::new();
    app_no_hdr.set_position_ms(29_000);
    app_no_hdr.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::Centered,
        bold_font: false,
        show_controls: true,
        show_header: false,
    });
    let (f_no_hdr, _) = render_once(&mut app_no_hdr, &sys, &mut anim_no_hdr, 1.0 / 60.0);
    assert!(!f_no_hdr.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::MusicNote,
            ..
        }
    )));
    assert!(!f_no_hdr.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "晴天 · 周杰伦"
    )));
    assert!(
        f_no_hdr
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeLine { .. }))
    );
    assert!(f_no_hdr.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::Play,
            ..
        }
    )));
    assert!(f_no_hdr.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep { text, y, .. }
            if text == "故事的小黄花" && approx(*y, LYRIC_CENTER_Y_NO_HEADER, 0.1)
    )));

    // 2. show_header = true, show_controls = false -> header visible, no controls, recentered down.
    let mut app_no_ctrl = MusicApp::new();
    let mut anim_no_ctrl = DefaultAnimBank::new();
    app_no_ctrl.set_position_ms(29_000);
    app_no_ctrl.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::Centered,
        bold_font: false,
        show_controls: false,
        show_header: true,
    });
    let (f_no_ctrl, _) = render_once(&mut app_no_ctrl, &sys, &mut anim_no_ctrl, 1.0 / 60.0);
    assert!(f_no_ctrl.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, .. } if text == "晴天 · 周杰伦"
    )));
    assert!(
        !f_no_ctrl
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::StrokeLine { .. } | MockCmd::FillCircle { .. }))
    );
    assert!(!f_no_ctrl.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawIcon {
            icon: Icon::Play | Icon::Pause | Icon::SkipPrev | Icon::SkipNext,
            ..
        }
    )));
    assert!(f_no_ctrl.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep { text, y, .. }
            if text == "故事的小黄花" && approx(*y, LYRIC_CENTER_Y_NO_CONTROLS, 0.1)
    )));

    // 3. Both header & controls hidden -> pure lyrics stage centered at LYRIC_CENTER_Y with tall clip.
    let mut app_clean = MusicApp::new();
    let mut anim_clean = DefaultAnimBank::new();
    app_clean.set_position_ms(29_000);
    app_clean.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::LeftAligned,
        bold_font: false,
        show_controls: false,
        show_header: false,
    });
    let (f_clean, _) = render_once(&mut app_clean, &sys, &mut anim_clean, 1.0 / 60.0);
    assert!(
        !f_clean
            .cmds
            .iter()
            .any(|c| matches!(c, MockCmd::DrawIcon { .. } | MockCmd::StrokeLine { .. }))
    );
    assert!(f_clean.cmds.iter().any(|c| matches!(
        c,
        MockCmd::SetClip(Some(r)) if approx(r.y, 18.0, 1e-3) && approx(r.h, 188.0, 1e-3)
    )));
    assert!(f_clean.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep { text, x, y, align: TextAlign::Left, .. }
            if text == "故事的小黄花"
            && approx(*x, LEFT_ALIGN_X, 1e-3)
            && approx(*y, LYRIC_CENTER_Y, 0.1)
    )));

    // 4. Toggling show_header live while paused smoothly spring-glides lyric_y 110 -> 100 and settles!
    let mut live_app = MusicApp::new();
    let mut live_anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    live_app.on_input(AppInput::TempleTap, &sys, &mut live_anim, &mut cmds);
    live_app.set_position_ms(29_000);
    for _ in 0..120 {
        let _ = render_once(&mut live_app, &sys, &mut live_anim, 1.0 / 60.0);
    }
    assert!(!live_anim.has_active());

    live_app.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::Centered,
        bold_font: false,
        show_controls: true,
        show_header: false,
    });
    let (mid_frame, _) = render_once(&mut live_app, &sys, &mut live_anim, 1.0 / 60.0);
    assert!(live_anim.has_active());
    let mid_y = mid_frame
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep { text, y, .. } if text == "故事的小黄花" => Some(*y),
            _ => None,
        })
        .unwrap();
    assert!(
        mid_y > LYRIC_CENTER_Y_NO_HEADER + 5.0,
        "header hide should spring-glide smoothly instead of snapping, got {mid_y}"
    );
    let mut settled_frame = MockBackend::new();
    for _ in 0..100 {
        let (f, _) = render_once(&mut live_app, &sys, &mut live_anim, 1.0 / 60.0);
        settled_frame = f;
    }
    assert!(!live_anim.has_active());
    let end_y = settled_frame
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep { text, y, .. } if text == "故事的小黄花" => Some(*y),
            _ => None,
        })
        .unwrap();
    assert!(approx(end_y, LYRIC_CENTER_Y_NO_HEADER, 0.1));
}

#[test]
fn minimal_single_line_renders_only_active_lyric_in_lower_third_with_smooth_transition() {
    let sys = SystemSnapshot::default();

    // Baseline full Centered render primitive count.
    let mut centered_app = MusicApp::new();
    let mut centered_anim = DefaultAnimBank::new();
    centered_app.set_position_ms(29_000);
    let (centered_frame, _) = render_once(&mut centered_app, &sys, &mut centered_anim, 1.0 / 60.0);
    let centered_primitives = count_draw_primitives(&centered_frame);
    assert!(centered_primitives >= 10);

    // MinimalSingleLine hides header & controls REGARDLESS of show_header/show_controls flags
    // and draws ONLY the single active lyric line in the lower-third!
    let mut app = MusicApp::new();
    let mut anim = DefaultAnimBank::new();
    let mut cmds = ShellCmdQueue::new();
    let mut dirty = DirtyTracker::new();

    app.on_input(AppInput::TempleTap, &sys, &mut anim, &mut cmds);
    app.set_position_ms(29_000);
    app.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::MinimalSingleLine,
        bold_font: false,
        show_controls: true, // intentionally true: MinimalSingleLine must still hide chrome!
        show_header: true,
    });
    // Settle initial pause pulse so only the persistent MinimalSingleLine HUD remains.
    let mut frame0 = MockBackend::new();
    for _ in 0..120 {
        let (f, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        frame0 = f;
    }
    assert!(!anim.has_active());

    let minimal_primitives = count_draw_primitives(&frame0);
    assert_eq!(
        minimal_primitives, 1,
        "MinimalSingleLine settled HUD must draw ONLY the single active lyric line"
    );
    assert!(
        minimal_primitives * 5 < centered_primitives,
        "MinimalSingleLine ({minimal_primitives}) must draw far fewer primitives than Centered ({centered_primitives})"
    );
    assert!(!frame0.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { .. }
            | MockCmd::DrawIcon { .. }
            | MockCmd::StrokeLine { .. }
            | MockCmd::FillCircle { .. }
    )));
    assert!(frame0.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep {
            text,
            x,
            y,
            base_size_px,
            scale,
            align: TextAlign::Center,
            depth: d,
            alpha: 255,
            ..
        } if text == "故事的小黄花"
            && approx(*x, orange_ui::VIEWPORT_CX, 1e-3)
            && approx(*y, MINIMAL_LYRIC_Y, 0.1)
            && *base_size_px == LYRIC_BASE_SIZE_PX
            && approx(*scale, ACTIVE_LINE_SIZE_PX / 20.0, 1e-4)
            && approx(*d, depth::ELEVATED, 1e-4)
    )));

    // Advance active line (0 -> 1) in MinimalSingleLine: smooth upward spring + fade-in with zero blank frame!
    app.set_position_ms(31_650);
    assert_eq!(app.active_line_index(), Some(1));

    let (t0_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(anim.has_active());
    let (y_t0, a_t0) = t0_frame
        .cmds
        .iter()
        .find_map(|c| match c {
            MockCmd::DrawTextSweep { text, y, alpha, .. } if text == "从出生那年就飘着" => {
                Some((*y, *alpha))
            }
            _ => None,
        })
        .expect("new active line must appear immediately on transition frame without blank flash");
    assert!(
        y_t0 > MINIMAL_LYRIC_Y + 6.0,
        "MinimalSingleLine entrance should slide up from below MINIMAL_LYRIC_Y, got {y_t0}"
    );
    assert!(
        a_t0 > 0 && a_t0 < 120,
        "MinimalSingleLine entrance should fade in softly from low alpha, got {a_t0}"
    );

    // Step frames until settled -> glides upward to MINIMAL_LYRIC_Y, reaches alpha 255, sleeps cleanly!
    let mut prev_y = y_t0;
    let mut prev_a = a_t0;
    let mut settled = MockBackend::new();
    for step in 0..100 {
        let (f, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
        if step < 12 {
            let (cur_y, cur_a) = f
                .cmds
                .iter()
                .find_map(|c| match c {
                    MockCmd::DrawTextSweep { text, y, alpha, .. } if text == "从出生那年就飘着" => {
                        Some((*y, *alpha))
                    }
                    _ => None,
                })
                .unwrap();
            assert!(cur_y <= prev_y + 1e-4, "line should rise monotonically");
            assert!(cur_a >= prev_a, "line opacity should rise monotonically");
            prev_y = cur_y;
            prev_a = cur_a;
        }
        settled = f;
    }
    assert!(!anim.has_active());
    assert!(settled.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep { text, y, alpha: 255, .. }
            if text == "从出生那年就飘着" && approx(*y, MINIMAL_LYRIC_Y, 0.1)
    )));

    // Paused DirtyTracker sleeps with ZERO redraws in MinimalSingleLine.
    let hash = current_state_hash(&app);
    dirty.update(
        hash,
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    dirty.mark_rendered();
    app.tick(1.0 / 60.0, &sys, &mut anim, &mut cmds);
    dirty.update(
        current_state_hash(&app),
        anim.has_active(),
        app.capabilities().continuous_render,
    );
    assert!(!dirty.needs_render());

    // Switching back from MinimalSingleLine -> Centered snaps cleanly on frame 1 (no off-clip blank!).
    app.set_style(MusicStyleConfig::default());
    let (back_frame, _) = render_once(&mut app, &sys, &mut anim, 1.0 / 60.0);
    assert!(back_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawTextSweep { text, y, alpha: 255, .. }
            if text == "从出生那年就飘着" && approx(*y, LYRIC_CENTER_Y, 0.1)
    )));

    // Standby empty state in MinimalSingleLine renders 1 quiet lower-third line only.
    let mut standby = MusicApp::new_standby();
    let mut standby_anim = DefaultAnimBank::new();
    standby.set_style(MusicStyleConfig {
        layout_mode: MusicLayoutMode::MinimalSingleLine,
        bold_font: false,
        show_controls: true,
        show_header: true,
    });
    let (standby_frame, _) = render_once(&mut standby, &sys, &mut standby_anim, 1.0 / 60.0);
    assert_eq!(count_draw_primitives(&standby_frame), 1);
    assert!(standby_frame.cmds.iter().any(|c| matches!(
        c,
        MockCmd::DrawText { text, y, align: TextAlign::Center, .. }
            if text == "等待手机音乐同步" && approx(*y, MINIMAL_LYRIC_Y, 0.1)
    )));
}
