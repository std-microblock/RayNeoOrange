//! Zero-allocation UTF-8 text measurement and CJK-aware line wrapping.
//!
//! Breaks cleanly on CJK character boundaries, ASCII spaces, and explicit `\n`
//! newlines, returning `&str` subslices of the original input inside a
//! fixed-capacity [`heapless::Vec`].

use heapless::Vec;

use crate::fallback::{fallback_advance_x, fallback_line_height};
use crate::source::FontData;
use crate::ttf::TtfFont;

/// Compute the horizontal advance width of a single Unicode scalar `ch` in pixels.
#[inline]
pub fn char_advance<D: FontData + ?Sized>(
    font: Option<&TtfFont>,
    data: Option<&D>,
    ch: char,
    size_px: u8,
) -> f32 {
    if ch == '\r' || ch == '\n' {
        return 0.0;
    }
    let size_px = size_px.max(1);
    if let (Some(f), Some(d)) = (font, data)
        && let Some(gid) = f.glyph_id(d, ch)
    {
        let (adv_units, _) = f.hmetrics(d, gid);
        return adv_units as f32 * f.scale_for_px(size_px as f32);
    }
    fallback_advance_x(ch, size_px)
}

/// Compute the recommended line height in pixels for `font` at `size_px`.
#[inline]
pub fn line_height(font: Option<&TtfFont>, size_px: u8) -> f32 {
    let size_px = size_px.max(1);
    match font {
        Some(f) => f.line_height_px(size_px as f32),
        None => fallback_line_height(size_px),
    }
}

/// Measure a single line of UTF-8 text, returning `(width_px, line_height_px)`.
///
/// Ignores `\r` and `\n` control characters.
pub fn measure_line<D: FontData + ?Sized>(
    font: Option<&TtfFont>,
    data: Option<&D>,
    text: &str,
    size_px: u8,
) -> (f32, f32) {
    let mut width = 0.0f32;
    for ch in text.chars() {
        width += char_advance(font, data, ch, size_px);
    }
    (width, line_height(font, size_px))
}

/// Returns `true` if `ch` is a CJK ideograph, Kana, Hangul, or fullwidth CJK symbol
/// that permits line breaking at character boundaries without intervening spaces.
#[inline]
pub const fn is_cjk_breakable(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3000..=0x303F     // CJK Symbols and Punctuation
        | 0x3040..=0x30FF   // Hiragana & Katakana
        | 0x31F0..=0x31FF   // Katakana Phonetic Extensions
        | 0x3400..=0x4DBF   // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF   // CJK Unified Ideographs
        | 0xAC00..=0xD7AF   // Hangul Syllables
        | 0xF900..=0xFAFF   // CJK Compatibility Ideographs
        | 0xFE30..=0xFE4F   // CJK Compatibility Forms
        | 0xFF00..=0xFFEF   // Halfwidth and Fullwidth Forms
        | 0x20000..=0x2FA1F // CJK Extensions B..F & Compatibility Supplement
    )
}

/// Returns `true` for opening CJK brackets/quotes that should stay attached to the following char.
#[inline]
const fn is_cjk_opening_punct(ch: char) -> bool {
    matches!(
        ch,
        '（' | '【' | '《' | '「' | '『' | '〈' | '〔' | '“' | '‘'
    )
}

/// Wrap `text` into at most `MAX_LINES` slices, each fitting within `max_width_px`.
///
/// - Respects explicit `\n` (and `\r\n`) hard line breaks.
/// - Breaks cleanly on ASCII spaces (keeping Latin words intact unless a single word
///   exceeds `max_width_px`) and on CJK character boundaries.
/// - Zero heap allocation: returns `&'a str` subslices referencing `text`.
pub fn wrap_text<'a, const MAX_LINES: usize, D: FontData + ?Sized>(
    font: Option<&TtfFont>,
    data: Option<&D>,
    text: &'a str,
    size_px: u8,
    max_width_px: f32,
) -> Vec<&'a str, MAX_LINES> {
    let mut lines: Vec<&'a str, MAX_LINES> = Vec::new();
    if text.is_empty() || MAX_LINES == 0 {
        return lines;
    }

    let max_w = if max_width_px.is_finite() && max_width_px > 0.0 {
        max_width_px
    } else {
        0.0
    };

    for raw_para in text.split('\n') {
        if lines.len() >= MAX_LINES {
            break;
        }
        let para = raw_para.strip_suffix('\r').unwrap_or(raw_para);
        if para.is_empty() {
            let _ = lines.push("");
            continue;
        }

        let mut line_start = 0usize;
        while line_start < para.len() && lines.len() < MAX_LINES {
            let mut cur_width = 0.0f32;
            let mut last_break: Option<(usize, usize)> = None;
            let mut split_at: Option<(usize, usize)> = None;

            let sub = &para[line_start..];
            for (rel_idx, ch) in sub.char_indices() {
                let abs_idx = line_start + rel_idx;
                let ch_end = abs_idx + ch.len_utf8();
                let adv = char_advance(font, data, ch, size_px);

                let is_space = ch == ' ' || ch == '\t';
                let is_cjk = is_cjk_breakable(ch);

                if is_cjk && abs_idx > line_start {
                    let trimmed_end =
                        line_start + para[line_start..abs_idx].trim_end_matches([' ', '\t']).len();
                    if trimmed_end > line_start {
                        last_break = Some((trimmed_end, abs_idx));
                    }
                }

                if !is_space && abs_idx > line_start && cur_width + adv > max_w {
                    if let Some(brk) = last_break {
                        split_at = Some(brk);
                    } else {
                        split_at = Some((abs_idx, abs_idx));
                    }
                    break;
                }

                cur_width += adv;

                if is_space {
                    let trimmed_end =
                        line_start + para[line_start..abs_idx].trim_end_matches([' ', '\t']).len();
                    let mut next_start = ch_end;
                    while next_start < para.len() {
                        let b = para.as_bytes()[next_start];
                        if b == b' ' || b == b'\t' {
                            next_start += 1;
                        } else {
                            break;
                        }
                    }
                    if trimmed_end > line_start {
                        last_break = Some((trimmed_end, next_start));
                    }
                } else if is_cjk && !is_cjk_opening_punct(ch) {
                    last_break = Some((ch_end, ch_end));
                }
            }

            if let Some((end, next)) = split_at {
                let _ = lines.push(&para[line_start..end]);
                // Guaranteed forward progress: `next > line_start`.
                line_start = next;
                while line_start < para.len() {
                    let b = para.as_bytes()[line_start];
                    if b == b' ' || b == b'\t' {
                        line_start += 1;
                    } else {
                        break;
                    }
                }
            } else {
                let tail = para[line_start..].trim_end_matches([' ', '\t']);
                let _ = lines.push(tail);
                break;
            }
        }
    }

    lines
}
