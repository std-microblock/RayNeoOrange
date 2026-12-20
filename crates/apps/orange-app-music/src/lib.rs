#![cfg_attr(not(test), no_std)]
#![forbid(unsafe_code)]
//! **QQ Music App** (`AppId::Music`) for RayNeoOrange OS.
//!
//! Pure, de-cardified monochrome green waveguide media experience:
//! - **Zero IMU pointer**: effortless physical controls (`TempleTap` / `CrownPress` toggle
//!   Play/Pause with a central vector icon pulse and tactile bottom icon bounce;
//!   `CrownRotate(+/-)` skips Next/Prev track with a directional `±70 px` spring slide & fade).
//! - **Spring-scrolled lyrics**: per-line `AnimBank` springs (`lyric_y`, `lyric_scale`,
//!   `lyric_alpha`, `lyric_depth`) glide lines smoothly upward without hard jumps while
//!   elevating the active line in binocular stereo depth (`depth::SURFACE -> depth::ELEVATED`).
//! - **Syllable-accurate gradient sweep**: [`compute_line_sweep_progress`] drives
//!   [`StereoPainter::draw_text_sweep`] across each sung character with silky feathering.
//! - **Power-gated**: returns `continuous_render = false` while paused so GPU and display
//!   clocks sleep with zero redraws once springs settle.

use core::f32::consts::TAU;
use core::fmt::Write;

use heapless::{String, Vec};
use orange_anim::{
    AnimId, DefaultAnimBank, EaseKind, SpringPreset, anim_id, clamp, clamp01, inv_lerp, lerp,
    smoothstep,
};
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot,
};
use orange_icons::Icon;
use orange_protocol::AppPayload;
use orange_protocol::music::{MusicControl, MusicLyricLine, MusicMessage, MusicMeta};
use orange_ui::{
    HitTable, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign, VIEWPORT_CX, VIEWPORT_W,
    VisualProps, depth, draw_progress_line, luma,
};

mod demo;
#[cfg(test)]
mod tests;

pub use demo::DEMO_TRACK_COUNT;

/// Maximum synchronized lyric lines retained in the sliding ring buffer.
pub const MAX_LYRIC_LINES: usize = 16;

/// Optical vertical center of the lyric display stage in the `540 × 220` waveguide viewport.
pub const LYRIC_CENTER_Y: f32 = 110.0;

/// Soft horizontal brightness transition width (px) for active char-by-char karaoke sweep.
pub const SWEEP_FEATHER_PX: f32 = 24.0;

/// Fixed canonical rasterization bucket (px) shared by all lyric lines so GC265 / bilinear
/// hardware scaling animates smoothly at 60 FPS with zero `GlyphAtlas` thrashing or cold SPI NAND
/// font rasterization.
pub const LYRIC_BASE_SIZE_PX: u8 = 20;

/// Active lyric line target font height (px).
pub const ACTIVE_LINE_SIZE_PX: f32 = 18.0;

/// Immediate adjacent (`±1`) lyric line target font height (px).
pub const ADJACENT_LINE_SIZE_PX: f32 = 14.0;

/// Outer (`±2`) lyric line target font height (px).
pub const OUTER_LINE_SIZE_PX: f32 = 13.0;

/// Clipped waveguide lyric stage bounds (`y = 42..182`).
const LYRIC_CLIP_RECT: RectF = RectF::new(16.0, 42.0, VIEWPORT_W - 32.0, 140.0);

/// Top header optical vertical center.
const HEADER_Y: f32 = 28.0;

/// Bottom progress hairline geometry.
const PROGRESS_X: f32 = 64.0;
const PROGRESS_Y: f32 = 188.0;
const PROGRESS_W: f32 = VIEWPORT_W - PROGRESS_X * 2.0;

/// Bottom timestamps & playback indicator row vertical center.
const FOOTER_Y: f32 = 204.0;

/// Waveguide border edge-fade margins `(left, right, top, bottom)`.
const EDGE_FADE_LEFT: f32 = 24.0;
const EDGE_FADE_RIGHT: f32 = 24.0;
const EDGE_FADE_TOP: f32 = 36.0;
const EDGE_FADE_BOTTOM: f32 = 28.0;

/// Maximum dt accepted in a single [`MusicApp::tick`] step (guards against sleep-wake spikes).
const MAX_TICK_DT_S: f32 = 0.25;

/// Maximum BLE timestamp delta (ms) smoothly slewed instead of hard-jumping (`< 600 ms`).
const BLE_POS_SLEW_THRESHOLD_MS: f32 = 600.0;

/// Exponential slew time constant (`160 ms`) for absorbing BLE position jitter without stutter.
const BLE_POS_SLEW_TAU_S: f32 = 0.16;

/// Residual slew tolerance (`0.5 ms`) snapped directly to target to avoid asymptotic drift.
const BLE_POS_SLEW_SNAP_EPS_MS: f32 = 0.5;

/// Retained animation identifiers for non-lyric micro-motion.
const ID_PULSE: AnimId = anim_id!("music_pulse");
const ID_NOTE_TILT: AnimId = anim_id!("music_note_tilt");
const ID_TRACK_SLIDE_X: AnimId = anim_id!("music_track_slide_x");
const ID_TRACK_FADE: AnimId = anim_id!("music_track_fade");
const ID_PLAY_ICON_SCALE: AnimId = anim_id!("music_play_icon_scale");

/// Directional horizontal slide offset (px) for track-switch transitions (`+70` Next, `-70` Prev).
pub const TRACK_SLIDE_OFFSET_PX: f32 = 70.0;

/// Initial normalized opacity for smooth `EaseOutCubic` track-switch fade-in (`0.25 -> 1.0`).
pub const TRACK_FADE_START: f32 = 0.25;

/// Duration (seconds) of the smooth `EaseOutCubic` track-switch fade-in (`0.24 s`).
pub const TRACK_FADE_DURATION_S: f32 = 0.24;

/// Velocity impulse applied to `ID_PLAY_ICON_SCALE` (`SpringPreset::Bouncy`, `k=240, c=16`)
/// on `TogglePlay` so the bottom Play/Pause icon pops `1.0 -> ~1.24 -> 1.0`.
const PLAY_ICON_BOUNCE_IMPULSE: f32 = 6.95;

/// Compute exact normalized horizontal sweep progress (`0.0..=1.0`) for `line` at `pos_ms`.
///
/// - When `line.syllables` is non-empty, interpolates accurately within the active
///   syllable's `[char_start .. char_start + char_len]` span relative to total Unicode
///   character count, holding cleanly across inter-syllable rests.
/// - When `line.syllables` is empty, falls back to smooth linear progression over `line.dur_ms`.
pub fn compute_line_sweep_progress(line: &MusicLyricLine, pos_ms: u32) -> f32 {
    let total_chars = line.text.chars().count();
    if total_chars == 0 || pos_ms <= line.start_ms {
        return 0.0;
    }

    let elapsed_ms = pos_ms - line.start_ms;

    if line.syllables.is_empty() {
        return if line.dur_ms == 0 {
            1.0
        } else {
            clamp01((elapsed_ms as f32) / f32::from(line.dur_ms))
        };
    }

    let total = total_chars as f32;
    let mut best_char_pos: f32 = 0.0;
    let mut any_started = false;
    let mut all_finished = true;

    for syl in &line.syllables {
        let start = u32::from(syl.offset_ms);
        let dur = u32::from(syl.dur_ms);
        let end = start.saturating_add(dur);
        let c_start = f32::from(syl.char_start);
        let c_len = f32::from(syl.char_len);
        let c_end = c_start + c_len;

        if elapsed_ms < start {
            all_finished = false;
            continue;
        }

        any_started = true;
        let char_pos = if dur == 0 || elapsed_ms >= end {
            c_end
        } else {
            all_finished = false;
            let local_t = ((elapsed_ms - start) as f32) / (dur as f32);
            c_start + c_len * local_t
        };

        if char_pos > best_char_pos {
            best_char_pos = char_pos;
        }
    }

    if !any_started {
        return 0.0;
    }

    if all_finished && (line.dur_ms == 0 || elapsed_ms >= u32::from(line.dur_ms)) {
        return 1.0;
    }

    clamp01(best_char_pos / total)
}

/// Format milliseconds as `MM:SS` into a fixed-capacity `no_std` string.
pub fn format_mm_ss(ms: u32) -> String<12> {
    let total_sec = ms / 1000;
    let mins = total_sec / 60;
    let secs = total_sec % 60;
    let mut out = String::new();
    let _ = write!(&mut out, "{mins:02}:{secs:02}");
    out
}

/// Append as many complete UTF-8 characters from `src` into `dst` as fit within `N` bytes.
fn push_str_trunc<const N: usize>(dst: &mut String<N>, src: &str) {
    for ch in src.chars() {
        if dst.push(ch).is_err() {
            break;
        }
    }
}

/// Format the concise Glance / Spatial Hub live music hint (`♪ 晴天 - 周杰伦`).
pub fn format_live_music_hint(title: &str, artist: &str) -> String<64> {
    let mut out: String<64> = String::new();
    if title.is_empty() {
        return out;
    }
    push_str_trunc(&mut out, "♪ ");
    push_str_trunc(&mut out, title);
    if !artist.is_empty() {
        push_str_trunc(&mut out, " - ");
        push_str_trunc(&mut out, artist);
    }
    out
}

/// Target vertical screen coordinate for a lyric line at relative offset `rel` from active line.
#[inline]
fn lyric_target_y(rel: isize) -> f32 {
    match rel {
        0 => LYRIC_CENTER_Y,
        -1 => LYRIC_CENTER_Y - 29.0,
        1 => LYRIC_CENTER_Y + 29.0,
        -2 => LYRIC_CENTER_Y - 54.0,
        2 => LYRIC_CENTER_Y + 54.0,
        r if r < -2 => LYRIC_CENTER_Y - 78.0,
        _ => LYRIC_CENTER_Y + 78.0,
    }
}

/// Target font height (px) for a lyric line at relative offset `rel` from active line.
#[inline]
fn lyric_target_scale(rel: isize) -> f32 {
    match rel {
        0 => ACTIVE_LINE_SIZE_PX,
        -1 | 1 => ADJACENT_LINE_SIZE_PX,
        -2 | 2 => OUTER_LINE_SIZE_PX,
        _ => 12.0,
    }
}

/// Target normalized opacity (`0.0..=1.0`) for a lyric line at relative offset `rel`.
#[inline]
fn lyric_target_alpha(rel: isize) -> f32 {
    match rel {
        0 => 1.0,
        -1 => 0.56,
        1 => 0.60,
        -2 => 0.24,
        2 => 0.26,
        _ => 0.0,
    }
}

/// Target binocular stereo depth plane for a lyric line at relative offset `rel`.
#[inline]
fn lyric_target_depth(rel: isize) -> f32 {
    match rel {
        0 => depth::ELEVATED,
        -1 | 1 => depth::SURFACE,
        _ => depth::CHROME,
    }
}

/// QQ Music standalone application implementing [`OrangeApp`].
#[derive(Debug, Clone)]
pub struct MusicApp {
    playing: bool,
    live_mode: bool,
    demo_track_idx: usize,
    volume_pct: u8,
    duration_ms: u32,
    position_ms_f: f32,
    /// Remaining BLE timing jitter offset (ms) smoothly slewed into `position_ms_f`.
    pos_slew_error_ms: f32,
    title: String<64>,
    artist: String<48>,
    lines: Vec<MusicLyricLine, MAX_LYRIC_LINES>,
    active_slot: Option<usize>,

    /// When `true`, the next non-empty render snaps lyric springs to their resting targets
    /// (used on initial boot, track change, and `ClearLyrics`).
    scroll_needs_snap: bool,
    /// Tracks whether `ShellCmd::SetLiveMusicHint` should be emitted to sync Glance / Hub.
    hint_dirty: bool,
    /// Brief central vector action icon pulse (`Icon::Play`, `Icon::Pause`, `SkipNext`, `SkipPrev`).
    pulse_icon: Icon,
    pulse_active: bool,
    pulse_revision: u32,
    /// Pending directional horizontal slide start (`+70.0` Next, `-70.0` Prev) queued by
    /// `on_protocol` (`apply_meta`) until an `AnimBank` is available in `tick` / `render`.
    pending_track_slide: Option<f32>,
    /// Last manual skip direction (`+1` Next, `-1` Prev, `0` default Next) in live mode.
    pending_skip_dir: i8,
    /// Whether `ID_TRACK_SLIDE_X` & `ID_TRACK_FADE` have been initialized in `AnimBank`.
    track_transition_active: bool,
    /// Monotonic revision bumped on every track-switch transition for `StateHasher`.
    track_transition_revision: u32,
    /// Whether `ID_PLAY_ICON_SCALE` has been initialized by a `TogglePlay` bounce impulse.
    play_icon_bounce_active: bool,
    /// Monotonic revision bumped on lyric buffer or track mutations for `StateHasher`.
    lyrics_revision: u32,
    /// Subtle continuous rhythmic sway phase for the header `Icon::MusicNote` while playing.
    note_phase_rad: f32,
}

impl Default for MusicApp {
    fn default() -> Self {
        Self::new()
    }
}

impl MusicApp {
    /// Create a new [`MusicApp`] preloaded with built-in demo Chinese tracks
    /// (`晴天 - 周杰伦` & `富士山下 - 陈奕迅`) so PC sim and glasses render vividly at once.
    pub fn new() -> Self {
        let mut app = Self {
            playing: true,
            live_mode: false,
            demo_track_idx: 0,
            volume_pct: 72,
            duration_ms: 0,
            position_ms_f: 0.0,
            pos_slew_error_ms: 0.0,
            title: String::new(),
            artist: String::new(),
            lines: Vec::new(),
            active_slot: None,
            scroll_needs_snap: true,
            hint_dirty: true,
            pulse_icon: Icon::Play,
            pulse_active: false,
            pulse_revision: 0,
            pending_track_slide: None,
            pending_skip_dir: 0,
            track_transition_active: false,
            track_transition_revision: 0,
            play_icon_bounce_active: false,
            lyrics_revision: 0,
            note_phase_rad: 0.0,
        };
        app.load_demo_track(0);
        app
    }

    /// Create a new [`MusicApp`] in honest disconnected standby mode without fake demo tracks
    /// or sample lyrics (`title` / `artist` / `lines` empty, `playing = false`, `hint_dirty = false`).
    ///
    /// Intended for real glasses firmware so no fake song is advertised until the phone Companion
    /// streams live [`MusicMessage::Meta`] and [`MusicMessage::LyricLine`] packets.
    pub fn new_standby() -> Self {
        Self {
            playing: false,
            live_mode: true,
            demo_track_idx: 0,
            volume_pct: 0,
            duration_ms: 0,
            position_ms_f: 0.0,
            pos_slew_error_ms: 0.0,
            title: String::new(),
            artist: String::new(),
            lines: Vec::new(),
            active_slot: None,
            scroll_needs_snap: true,
            hint_dirty: false,
            pulse_icon: Icon::Play,
            pulse_active: false,
            pulse_revision: 0,
            pending_track_slide: None,
            pending_skip_dir: 0,
            track_transition_active: false,
            track_transition_revision: 0,
            play_icon_bounce_active: false,
            lyrics_revision: 0,
            note_phase_rad: 0.0,
        }
    }

    /// Whether playback is currently active.
    #[inline]
    pub const fn playing(&self) -> bool {
        self.playing
    }

    /// Whether the app has switched from built-in demo tracks to live phone Companion data.
    #[inline]
    pub const fn live_mode(&self) -> bool {
        self.live_mode
    }

    /// Current track title.
    #[inline]
    pub fn title(&self) -> &str {
        self.title.as_str()
    }

    /// Current artist name.
    #[inline]
    pub fn artist(&self) -> &str {
        self.artist.as_str()
    }

    /// Current playback position in milliseconds.
    #[inline]
    pub fn position_ms(&self) -> u32 {
        if !self.position_ms_f.is_finite() || self.position_ms_f <= 0.0 {
            0
        } else {
            self.position_ms_f as u32
        }
    }

    /// Total track duration in milliseconds.
    #[inline]
    pub const fn duration_ms(&self) -> u32 {
        self.duration_ms
    }

    /// Last known phone volume percentage (`0..=100`).
    #[inline]
    pub const fn volume_pct(&self) -> u8 {
        self.volume_pct
    }

    /// Active demo track index (`0` = 晴天, `1` = 富士山下).
    #[inline]
    pub const fn demo_track_idx(&self) -> usize {
        self.demo_track_idx
    }

    /// Current sorted sliding ring of synchronized lyric lines (`<= 16`).
    #[inline]
    pub fn lines(&self) -> &[MusicLyricLine] {
        self.lines.as_slice()
    }

    /// Currently active [`MusicLyricLine`], if any lyrics are loaded.
    #[inline]
    pub fn active_line(&self) -> Option<&MusicLyricLine> {
        self.active_slot.and_then(|slot| self.lines.get(slot))
    }

    /// Logical `line_index` of the currently active lyric line, if any.
    #[inline]
    pub fn active_line_index(&self) -> Option<u16> {
        self.active_line().map(|l| l.line_index)
    }

    /// Update playback position directly (useful for testing or deterministic simulation).
    pub fn set_position_ms(&mut self, pos_ms: u32) {
        self.position_ms_f = pos_ms as f32;
        self.pos_slew_error_ms = 0.0;
        self.update_active_slot();
    }

    /// Returns `true` when playback is actively advancing (not paused, and in live Companion
    /// mode has not reached the end of the track).
    #[inline]
    fn is_actively_advancing(&self) -> bool {
        self.playing && (!self.live_mode || self.position_ms_f < self.duration_ms as f32)
    }

    /// Load a built-in demo track by modulo index in-place and reset lyric scroll cleanly.
    fn load_demo_track(&mut self, index: usize) {
        let idx = index % DEMO_TRACK_COUNT;
        let timing = demo::populate_demo_track(
            idx,
            &mut self.title,
            &mut self.artist,
            &mut self.lines,
        );
        self.demo_track_idx = idx;
        self.duration_ms = timing.duration_ms;
        self.position_ms_f = timing.initial_pos_ms as f32;
        self.pos_slew_error_ms = 0.0;
        self.scroll_needs_snap = true;
        self.hint_dirty = true;
        self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
        self.update_active_slot();
    }

    /// Transition cleanly from built-in demo tracks to live Companion mode on first live packet.
    fn enter_live_mode_if_needed(&mut self) {
        if !self.live_mode {
            self.live_mode = true;
            self.lines.clear();
            self.active_slot = None;
            self.pos_slew_error_ms = 0.0;
            self.scroll_needs_snap = true;
            self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
        }
    }

    /// Apply an inbound [`MusicMeta`] packet from the Companion App.
    fn apply_meta(&mut self, meta: &MusicMeta, cmds: &mut ShellCmdQueue) {
        let first_live = !self.live_mode;
        let title_changed = self.title != meta.title;
        let track_changed = first_live || title_changed || self.artist != meta.artist;
        self.enter_live_mode_if_needed();

        if track_changed {
            self.hint_dirty = true;
        }
        if title_changed {
            let start_x = if self.pending_skip_dir < 0 {
                -TRACK_SLIDE_OFFSET_PX
            } else {
                TRACK_SLIDE_OFFSET_PX
            };
            self.pending_skip_dir = 0;
            self.queue_track_transition(start_x);
        }

        self.playing = meta.playing;
        self.volume_pct = meta.volume_pct.min(100);
        self.duration_ms = meta.duration_ms;

        let new_pos = meta.position_ms as f32;
        let pos_delta = new_pos - self.position_ms_f;
        if track_changed
            || libm::fabsf(pos_delta) >= BLE_POS_SLEW_THRESHOLD_MS
            || libm::fabsf(pos_delta) <= BLE_POS_SLEW_SNAP_EPS_MS
        {
            self.position_ms_f = new_pos;
            self.pos_slew_error_ms = 0.0;
        } else {
            // Smoothly slew minor BLE jitter (< 600 ms) so karaoke sweep never stutters.
            self.pos_slew_error_ms = pos_delta;
        }

        self.title = meta.title.clone();
        self.artist = meta.artist.clone();
        self.update_active_slot();
        self.emit_live_hint_if_dirty(cmds);
    }

    /// Insert or update a lyric line in the sorted 16-line sliding window.
    fn upsert_lyric_line(&mut self, line: MusicLyricLine) {
        if let Some(existing) = self
            .lines
            .iter_mut()
            .find(|l| l.line_index == line.line_index)
        {
            *existing = line;
            self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
            return;
        }

        if self.lines.len() >= MAX_LYRIC_LINES {
            if line.line_index < self.lines[0].line_index {
                let _ = self.lines.pop();
            } else {
                self.lines.remove(0);
            }
        }

        let insert_pos = self
            .lines
            .iter()
            .position(|l| l.line_index > line.line_index)
            .unwrap_or(self.lines.len());
        let _ = self.lines.insert(insert_pos, line);
        self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
    }

    /// Recompute `active_slot` from `self.position_ms()` against the sorted lyric lines.
    fn update_active_slot(&mut self) {
        if self.lines.is_empty() {
            self.active_slot = None;
            return;
        }
        let pos_ms = self.position_ms();
        let mut slot = 0usize;
        for (i, line) in self.lines.iter().enumerate() {
            if line.start_ms <= pos_ms {
                slot = i;
            }
        }
        self.active_slot = Some(slot);
    }

    /// Trigger a brief, de-cardified central Play/Pause/Skip vector icon pulse via `AnimBank`.
    fn trigger_pulse(&mut self, icon: Icon, anim: &mut DefaultAnimBank) {
        self.pulse_icon = icon;
        self.pulse_active = true;
        self.pulse_revision = self.pulse_revision.wrapping_add(1);
        anim.snap(ID_PULSE, 1.0);
        let _ = anim.spring(ID_PULSE, 0.0, SpringPreset::Slow);
    }

    /// Trigger a brief tactile spring bounce (`1.0 -> ~1.24 -> 1.0`) on the bottom Play/Pause icon.
    fn trigger_play_icon_bounce(&mut self, anim: &mut DefaultAnimBank) {
        self.play_icon_bounce_active = true;
        anim.snap(ID_PLAY_ICON_SCALE, 1.0);
        let _ = anim.spring(ID_PLAY_ICON_SCALE, 1.0, SpringPreset::Bouncy);
        anim.impulse(ID_PLAY_ICON_SCALE, PLAY_ICON_BOUNCE_IMPULSE);
    }

    /// Queue a directional track-switch slide & fade when `AnimBank` is unavailable (e.g. `on_protocol`).
    fn queue_track_transition(&mut self, start_x: f32) {
        self.pending_track_slide = Some(start_x);
        self.track_transition_revision = self.track_transition_revision.wrapping_add(1);
    }

    /// Immediately launch the directional track-switch slide (`±70 px -> 0`) and `EaseOutCubic`
    /// opacity fade (`0.25 -> 1.0`, `0.24 s`), bumping `track_transition_revision` for `StateHasher`.
    fn trigger_track_transition(&mut self, start_x: f32, anim: &mut DefaultAnimBank) {
        self.track_transition_revision = self.track_transition_revision.wrapping_add(1);
        self.start_track_transition(start_x, anim);
    }

    /// Prime `ID_TRACK_SLIDE_X` and `ID_TRACK_FADE` in `AnimBank` without mutating `state_hash` fields.
    fn start_track_transition(&mut self, start_x: f32, anim: &mut DefaultAnimBank) {
        self.pending_track_slide = None;
        self.track_transition_active = true;
        anim.snap(ID_TRACK_SLIDE_X, start_x);
        let _ = anim.spring(ID_TRACK_SLIDE_X, 0.0, SpringPreset::Snappy);
        anim.remove(ID_TRACK_FADE);
        let _ = anim.tween(
            ID_TRACK_FADE,
            TRACK_FADE_START,
            1.0,
            TRACK_FADE_DURATION_S,
            EaseKind::EaseOutCubic,
        );
    }

    /// Sample the current track-switch horizontal slide offset (px) and opacity multiplier (`0..=1`).
    fn sample_track_transition(&self, anim: &mut DefaultAnimBank) -> (f32, f32) {
        if !self.track_transition_active {
            return (0.0, 1.0);
        }
        let slide_x = anim.spring(ID_TRACK_SLIDE_X, 0.0, SpringPreset::Snappy);
        let fade = anim.tween(ID_TRACK_FADE, 1.0, 1.0, 0.0, EaseKind::EaseOutCubic);
        (slide_x, clamp01(fade))
    }

    /// Emit `ShellCmd::SetLiveMusicHint` whenever the active track metadata changed.
    fn emit_live_hint_if_dirty(&mut self, cmds: &mut ShellCmdQueue) {
        if !self.hint_dirty {
            return;
        }
        let hint = format_live_music_hint(self.title.as_str(), self.artist.as_str());
        if cmds.push(ShellCmd::SetLiveMusicHint(hint)).is_ok() {
            self.hint_dirty = false;
        }
    }

    /// Render the clipped, spring-scrolled lyric column with char-by-char active gradient sweep.
    fn render_lyrics<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        anim: &mut DefaultAnimBank,
        track_slide_x: f32,
        track_fade: f32,
    ) {
        let track_props = VisualProps::IDENTITY
            .with_offset(track_slide_x, 0.0)
            .with_opacity(track_fade);

        if self.lines.is_empty() {
            let is_standby = self.title.is_empty() && self.artist.is_empty();
            painter.with_layer(track_props, |painter| {
                painter.with_abs_depth(depth::SURFACE, |painter| {
                    if is_standby {
                        painter.draw_icon(
                            Icon::MusicNote,
                            VIEWPORT_CX,
                            LYRIC_CENTER_Y - 24.0,
                            18.0,
                            0.0,
                            luma::DIM,
                            185,
                        );
                        painter.draw_text(
                            "等待手机音乐同步",
                            VIEWPORT_CX,
                            LYRIC_CENTER_Y + 2.0,
                            16,
                            luma::TEXT,
                            215,
                            TextAlign::Center,
                        );
                        painter.draw_text(
                            "手机播放音乐后自动同步歌词",
                            VIEWPORT_CX,
                            LYRIC_CENTER_Y + 24.0,
                            12,
                            luma::DIM,
                            165,
                            TextAlign::Center,
                        );
                    } else {
                        painter.draw_icon(
                            Icon::MusicNote,
                            VIEWPORT_CX,
                            LYRIC_CENTER_Y - 18.0,
                            16.0,
                            0.0,
                            luma::SUBTLE,
                            150,
                        );
                        let msg = if self.playing {
                            "等待歌词同步…"
                        } else {
                            "暂无歌词"
                        };
                        painter.draw_text(
                            msg,
                            VIEWPORT_CX,
                            LYRIC_CENTER_Y + 6.0,
                            14,
                            luma::DIM,
                            160,
                            TextAlign::Center,
                        );
                    }
                });
            });
            return;
        }

        let active_slot = self.active_slot.unwrap_or(0).min(self.lines.len() - 1);
        let pos_ms = self.position_ms();
        let snap_now = self.scroll_needs_snap;

        painter.with_clip(LYRIC_CLIP_RECT, |painter| {
            painter.with_layer(track_props, |painter| {
                for (i, line) in self.lines.iter().enumerate() {
                    let rel = (i as isize) - (active_slot as isize);
                    if !(-3..=3).contains(&rel) {
                        continue;
                    }

                    let target_y = lyric_target_y(rel);
                    let target_scale = lyric_target_scale(rel);
                    let target_alpha = lyric_target_alpha(rel);
                    let target_depth = lyric_target_depth(rel);

                    let key = line.line_index;
                    let id_y = anim_id!("lyric_y", key);
                    let id_scale = anim_id!("lyric_scale", key);
                    let id_alpha = anim_id!("lyric_alpha", key);
                    let id_depth = anim_id!("lyric_depth", key);

                    let (cur_y, cur_scale, cur_alpha, cur_depth) = if snap_now {
                        anim.snap(id_y, target_y);
                        anim.snap(id_scale, target_scale);
                        anim.snap(id_alpha, target_alpha);
                        anim.snap(id_depth, target_depth);
                        (target_y, target_scale, target_alpha, target_depth)
                    } else {
                        let enter_y = if rel > 0 {
                            target_y + 26.0
                        } else if rel < 0 {
                            target_y - 26.0
                        } else {
                            target_y + 29.0
                        };
                        (
                            anim.spring_from(id_y, enter_y, target_y, SpringPreset::Gentle),
                            anim.spring_from(
                                id_scale,
                                OUTER_LINE_SIZE_PX,
                                target_scale,
                                SpringPreset::Gentle,
                            ),
                            anim.spring_from(id_alpha, 0.0, target_alpha, SpringPreset::Gentle),
                            anim.spring_from(
                                id_depth,
                                depth::CHROME,
                                target_depth,
                                SpringPreset::Gentle,
                            ),
                        )
                    };

                    if line.text.is_empty() {
                        continue;
                    }

                    // Soft optical vertical envelope so gliding lines melt seamlessly into pure black.
                    let top_env = smoothstep(LYRIC_CLIP_RECT.y, LYRIC_CLIP_RECT.y + 24.0, cur_y);
                    let bot_env = smoothstep(
                        LYRIC_CLIP_RECT.bottom(),
                        LYRIC_CLIP_RECT.bottom() - 24.0,
                        cur_y,
                    );
                    let eff_alpha = clamp01(cur_alpha) * top_env * bot_env;
                    let alpha_u8 = luma::scale_alpha(255, eff_alpha);
                    if alpha_u8 == 0 {
                        continue;
                    }

                    let scale_factor =
                        clamp(cur_scale, 11.0, 22.0) / f32::from(LYRIC_BASE_SIZE_PX);
                    let parent = painter.current();
                    let line_props = VisualProps::IDENTITY
                        .with_depth(cur_depth - parent.depth)
                        .with_offset(VIEWPORT_CX * parent.scale, cur_y * parent.scale)
                        .with_scale(scale_factor);

                    painter.with_layer(line_props, |painter| {
                        if i == active_slot {
                            let sweep_01 = compute_line_sweep_progress(line, pos_ms);
                            painter.draw_text_sweep(
                                line.text.as_str(),
                                0.0,
                                0.0,
                                LYRIC_BASE_SIZE_PX,
                                sweep_01,
                                SWEEP_FEATHER_PX / scale_factor,
                                luma::BRIGHT,
                                luma::DIM,
                                alpha_u8,
                                TextAlign::Center,
                            );
                        } else {
                            let focus = inv_lerp(ADJACENT_LINE_SIZE_PX, ACTIVE_LINE_SIZE_PX, cur_scale);
                            let line_luma = if i < active_slot {
                                // Outgoing active line gently dims from BRIGHT -> DIM as it recedes.
                                luma::lerp_luma(luma::DIM, luma::BRIGHT, focus)
                            } else {
                                luma::lerp_luma(luma::DIM, luma::TEXT, focus)
                            };
                            painter.draw_text(
                                line.text.as_str(),
                                0.0,
                                0.0,
                                LYRIC_BASE_SIZE_PX,
                                line_luma,
                                alpha_u8,
                                TextAlign::Center,
                            );
                        }
                    });
                }
            });
        });

        self.scroll_needs_snap = false;
    }

    /// Render the minimal de-cardified top header (`Icon::MusicNote` + `歌曲名 · 歌手`).
    fn render_header<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        anim: &mut DefaultAnimBank,
        track_slide_x: f32,
        track_fade: f32,
    ) {
        let mut header: String<120> = String::new();
        if !self.title.is_empty() && !self.artist.is_empty() {
            push_str_trunc(&mut header, self.title.as_str());
            push_str_trunc(&mut header, " · ");
            push_str_trunc(&mut header, self.artist.as_str());
        } else if !self.title.is_empty() {
            push_str_trunc(&mut header, self.title.as_str());
        } else {
            push_str_trunc(&mut header, "QQ音乐");
        }

        let target_tilt = if self.is_actively_advancing() {
            libm::sinf(self.note_phase_rad) * 0.08
        } else {
            0.0
        };
        let note_tilt = anim.spring(ID_NOTE_TILT, target_tilt, SpringPreset::Gentle);

        let size_px: u8 = 13;
        let icon_sz: f32 = 12.0;
        let gap: f32 = 6.0;
        let (text_w, _) = painter.measure_text(header.as_str(), size_px);
        let total_w = icon_sz + gap + text_w;
        let start_x = VIEWPORT_CX - total_w * 0.5;

        let icon_alpha: u8 = if self.playing { 210 } else { 140 };
        let text_alpha: u8 = if self.playing { 225 } else { 165 };

        let track_props = VisualProps::IDENTITY
            .with_offset(track_slide_x, 0.0)
            .with_opacity(track_fade);

        painter.with_layer(track_props, |painter| {
            painter.with_abs_depth(depth::SURFACE, |painter| {
                painter.draw_icon(
                    Icon::MusicNote,
                    start_x + icon_sz * 0.5,
                    HEADER_Y,
                    icon_sz,
                    note_tilt,
                    luma::TEXT,
                    icon_alpha,
                );
                painter.draw_text(
                    header.as_str(),
                    start_x + icon_sz + gap,
                    HEADER_Y,
                    size_px,
                    luma::TEXT,
                    text_alpha,
                    TextAlign::Left,
                );
            });
        });
    }

    /// Render the ultra-thin glowing progress hairline, timestamps, and minimal playback state icons.
    fn render_footer<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        pulse_val: f32,
        play_icon_scale: f32,
    ) {
        let pos_ms = self.position_ms();
        let progress_01 = if self.duration_ms > 0 {
            clamp01(self.position_ms_f / (self.duration_ms as f32))
        } else {
            0.0
        };
        let elapsed_str = format_mm_ss(pos_ms);
        let total_str = format_mm_ss(self.duration_ms);

        let bar_alpha: u8 = if self.playing { 235 } else { 155 };
        let bar_fill_luma = if self.playing {
            luma::BRIGHT
        } else {
            luma::TEXT
        };

        painter.with_abs_depth(depth::CHROME, |painter| {
            draw_progress_line(
                painter,
                PROGRESS_X,
                PROGRESS_Y,
                PROGRESS_W,
                progress_01,
                2.0,
                luma::SUBTLE,
                bar_fill_luma,
                bar_alpha,
            );

            painter.draw_text(
                elapsed_str.as_str(),
                PROGRESS_X,
                FOOTER_Y,
                11,
                luma::DIM,
                210,
                TextAlign::Left,
            );
            painter.draw_text(
                total_str.as_str(),
                PROGRESS_X + PROGRESS_W,
                FOOTER_Y,
                11,
                luma::DIM,
                185,
                TextAlign::Right,
            );

            // Minimal playback state icon + subtle skip chevron hints (zero button boxes!).
            let prev_boost = if self.pulse_active && self.pulse_icon == Icon::SkipPrev {
                pulse_val
            } else {
                0.0
            };
            let next_boost = if self.pulse_active && self.pulse_icon == Icon::SkipNext {
                pulse_val
            } else {
                0.0
            };

            let prev_luma = luma::lerp_luma(luma::SUBTLE, luma::BRIGHT, prev_boost);
            let next_luma = luma::lerp_luma(luma::SUBTLE, luma::BRIGHT, next_boost);
            let prev_alpha = luma::scale_alpha(255, lerp(0.55, 1.0, prev_boost));
            let next_alpha = luma::scale_alpha(255, lerp(0.55, 1.0, next_boost));

            painter.draw_icon(
                Icon::SkipPrev,
                VIEWPORT_CX - 26.0,
                FOOTER_Y,
                10.0,
                0.0,
                prev_luma,
                prev_alpha,
            );

            let (state_icon, state_luma, state_alpha) = if self.playing {
                (Icon::Play, luma::TEXT, 225u8)
            } else {
                (Icon::Pause, luma::BRIGHT, 235u8)
            };
            painter.draw_icon(
                state_icon,
                VIEWPORT_CX,
                FOOTER_Y,
                12.0 * play_icon_scale,
                0.0,
                state_luma,
                state_alpha,
            );

            painter.draw_icon(
                Icon::SkipNext,
                VIEWPORT_CX + 26.0,
                FOOTER_Y,
                10.0,
                0.0,
                next_luma,
                next_alpha,
            );
        });
    }

    /// Render the brief central Play/Pause/Skip vector icon pulse floating over the lyric center.
    fn render_action_pulse<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        pulse: f32,
    ) {
        let p = clamp01(pulse);
        let dim_alpha = luma::scale_alpha(220, p);
        let ring_alpha = luma::scale_alpha(180, p);
        let icon_alpha = luma::scale_alpha(255, p);

        // Expand slightly as the pulse dissolves from 1.0 -> 0.0.
        let ring_r = lerp(28.0, 16.0, p);
        let icon_sz = lerp(25.0, 19.0, p);

        painter.with_abs_depth(depth::HOVER, |painter| {
            painter.apply_radial_dim(VIEWPORT_CX, LYRIC_CENTER_Y, 34.0, 0.24, dim_alpha);
            painter.stroke_circle(
                VIEWPORT_CX,
                LYRIC_CENTER_Y,
                ring_r,
                1.4,
                luma::TEXT,
                ring_alpha,
            );
            painter.draw_icon(
                self.pulse_icon,
                VIEWPORT_CX,
                LYRIC_CENTER_Y,
                icon_sz,
                0.0,
                luma::BRIGHT,
                icon_alpha,
            );
        });
    }
}

impl OrangeApp for MusicApp {
    fn id(&self) -> AppId {
        AppId::Music
    }

    fn capabilities(&self) -> AppCapabilities {
        AppCapabilities {
            imu_pointer: false,
            uses_imu_spatial: false,
            continuous_render: self.is_actively_advancing(),
            allow_nod_confirm: false,
        }
    }

    fn on_enter(&mut self, _sys: &SystemSnapshot) {
        if !self.title.is_empty() {
            self.hint_dirty = true;
        }
    }

    fn on_input(
        &mut self,
        input: AppInput,
        _sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        match input {
            AppInput::TempleTap | AppInput::CrownPress => {
                self.playing = !self.playing;
                let icon = if self.playing {
                    Icon::Play
                } else {
                    Icon::Pause
                };
                self.trigger_pulse(icon, anim);
                self.trigger_play_icon_bounce(anim);
                let _ = cmds.push(ShellCmd::SendMusicControl(MusicControl::TogglePlay));
                self.emit_live_hint_if_dirty(cmds);
            }
            AppInput::CrownRotate(steps) if steps > 0 => {
                let _ = cmds.push(ShellCmd::SendMusicControl(MusicControl::Next));
                self.trigger_pulse(Icon::SkipNext, anim);
                if !self.live_mode {
                    self.load_demo_track(self.demo_track_idx + 1);
                    self.trigger_track_transition(TRACK_SLIDE_OFFSET_PX, anim);
                } else {
                    self.pending_skip_dir = 1;
                }
                self.emit_live_hint_if_dirty(cmds);
            }
            AppInput::CrownRotate(steps) if steps < 0 => {
                let _ = cmds.push(ShellCmd::SendMusicControl(MusicControl::Prev));
                self.trigger_pulse(Icon::SkipPrev, anim);
                if !self.live_mode {
                    let prev_idx = (self.demo_track_idx + DEMO_TRACK_COUNT - 1) % DEMO_TRACK_COUNT;
                    self.load_demo_track(prev_idx);
                    self.trigger_track_transition(-TRACK_SLIDE_OFFSET_PX, anim);
                } else {
                    self.pending_skip_dir = -1;
                }
                self.emit_live_hint_if_dirty(cmds);
            }
            AppInput::CrownRotate(_)
            | AppInput::NodConfirm
            | AppInput::PointerClick(_)
            | AppInput::ImuMotion { .. } => {}
        }
    }

    fn on_protocol(
        &mut self,
        payload: &AppPayload,
        _sys: &SystemSnapshot,
        cmds: &mut ShellCmdQueue,
    ) {
        let AppPayload::Music(msg) = payload else {
            return;
        };

        match msg {
            MusicMessage::Meta(meta) => self.apply_meta(meta, cmds),
            MusicMessage::LyricLine(line) => {
                self.enter_live_mode_if_needed();
                self.upsert_lyric_line(line.clone());
                self.update_active_slot();
            }
            MusicMessage::ClearLyrics => {
                self.live_mode = true;
                self.lines.clear();
                self.active_slot = None;
                self.scroll_needs_snap = true;
                self.lyrics_revision = self.lyrics_revision.wrapping_add(1);
            }
            MusicMessage::Control(_) => {}
        }
    }

    fn tick(
        &mut self,
        dt_s: f32,
        _sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        self.emit_live_hint_if_dirty(cmds);
        if let Some(start_x) = self.pending_track_slide.take() {
            self.start_track_transition(start_x, anim);
        }

        if !dt_s.is_finite() || dt_s <= 0.0 {
            return;
        }

        let dt = clamp(dt_s, 0.0, MAX_TICK_DT_S);
        let advancing = self.is_actively_advancing();
        let had_slew = self.pos_slew_error_ms != 0.0;

        if !advancing && !had_slew {
            return;
        }

        if advancing {
            self.position_ms_f += dt * 1000.0;
            self.note_phase_rad = (self.note_phase_rad + dt * 2.4) % TAU;
        }

        if had_slew {
            let factor = 1.0 - libm::expf(-dt / BLE_POS_SLEW_TAU_S);
            let step = self.pos_slew_error_ms * factor;
            self.position_ms_f = (self.position_ms_f + step).max(0.0);
            self.pos_slew_error_ms -= step;
            if libm::fabsf(self.pos_slew_error_ms) <= BLE_POS_SLEW_SNAP_EPS_MS {
                self.position_ms_f = (self.position_ms_f + self.pos_slew_error_ms).max(0.0);
                self.pos_slew_error_ms = 0.0;
            }
        }

        if !self.live_mode {
            if advancing && let Some(last) = self.lines.last() {
                let demo_end_ms = last
                    .start_ms
                    .saturating_add(u32::from(last.dur_ms))
                    .saturating_add(2_000);
                if self.position_ms() >= demo_end_ms {
                    self.load_demo_track(self.demo_track_idx + 1);
                    self.trigger_track_transition(TRACK_SLIDE_OFFSET_PX, anim);
                    self.emit_live_hint_if_dirty(cmds);
                    return;
                }
            }
        } else if self.duration_ms > 0 && self.position_ms_f >= (self.duration_ms as f32) {
            self.position_ms_f = self.duration_ms as f32;
            if self.pos_slew_error_ms > 0.0 {
                self.pos_slew_error_ms = 0.0;
            }
        }

        self.update_active_slot();
    }

    fn state_hash(&self, hasher: &mut StateHasher) {
        hasher.write_bool(self.playing);
        hasher.write_bool(self.live_mode);
        hasher.write_u8(self.volume_pct);
        hasher.write_u32(self.duration_ms);
        // Quantize position to ~16 ms (~60 Hz) so paused playback produces a constant hash.
        hasher.write_u32(self.position_ms() / 16);
        hasher.write_str(self.title.as_str());
        hasher.write_str(self.artist.as_str());
        hasher.write_u32(self.lines.len() as u32);
        hasher.write_u32(self.active_slot.map_or(u32::MAX, |s| s as u32));
        hasher.write_u32(self.lyrics_revision);
        hasher.write_u32(self.pulse_revision);
        hasher.write_u32(self.track_transition_revision);
    }

    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        _sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        _hits: &mut HitTable<32>,
    ) {
        // Flush any track-switch transition queued via `on_protocol` (`apply_meta`).
        if let Some(start_x) = self.pending_track_slide.take() {
            self.start_track_transition(start_x, anim);
        }
        let (track_slide_x, track_fade) = self.sample_track_transition(anim);

        // 1. Clipped spring-scrolled lyric column with active char-by-char sweep.
        self.render_lyrics(painter, anim, track_slide_x, track_fade);

        // 2. Soft waveguide border fade so distant lyric lines dissolve seamlessly into black air.
        painter.apply_edge_fade(
            EDGE_FADE_LEFT,
            EDGE_FADE_RIGHT,
            EDGE_FADE_TOP,
            EDGE_FADE_BOTTOM,
        );

        // 3. Minimal de-cardified top track header (zero borders).
        self.render_header(painter, anim, track_slide_x, track_fade);

        // 4. Sample brief central action pulse spring (if active).
        let pulse_val = if self.pulse_active {
            let v = anim.spring(ID_PULSE, 0.0, SpringPreset::Slow);
            if v > 0.015 {
                v
            } else {
                self.pulse_active = false;
                0.0
            }
        } else {
            0.0
        };

        // 5. Sample tactile bottom Play/Pause scale bounce spring (1.0 -> ~1.24 -> 1.0).
        let play_icon_scale = if self.play_icon_bounce_active {
            let s = anim.spring(ID_PLAY_ICON_SCALE, 1.0, SpringPreset::Bouncy);
            clamp(s, 0.85, 1.35)
        } else {
            1.0
        };

        // 6. Ultra-thin progress hairline, timestamps, and minimal playback status icons.
        self.render_footer(painter, pulse_val, play_icon_scale);

        // 7. Central brief Play/Pause/Skip vector icon pulse overlay (no box).
        if pulse_val > 0.015 {
            self.render_action_pulse(painter, pulse_val);
        }
    }
}
