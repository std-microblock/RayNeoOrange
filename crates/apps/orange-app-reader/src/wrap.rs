//! Zero-allocation UTF-8 CJK-aware line wrapper producing fixed-capacity byte-offset spans.
//!
//! Supports both fast estimated metrics (available immediately on `no_std` state updates
//! before a [`RenderBackend`] is present) and exact backend-driven measurement via
//! [`RenderBackend::measure_text`].

use heapless::Vec;
use orange_ui::RenderBackend;

/// Maximum pre-wrapped lines indexed in [`crate::ReaderApp`].
pub const MAX_LINES: usize = 160;

/// Byte range `[start, end)` within the reader's UTF-8 text buffer representing one wrapped line.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct LineSpan {
    pub start: u16,
    pub end: u16,
}

impl LineSpan {
    #[inline]
    pub const fn new(start: usize, end: usize) -> Self {
        Self {
            start: start as u16,
            end: end as u16,
        }
    }

    #[inline]
    pub fn slice(self, text: &str) -> &str {
        let s = (self.start as usize).min(text.len());
        let e = (self.end as usize).min(text.len());
        if s <= e && text.is_char_boundary(s) && text.is_char_boundary(e) {
            &text[s..e]
        } else {
            ""
        }
    }
}

/// Returns `true` if `ch` is a CJK ideograph, Kana, Hangul, or fullwidth CJK symbol
/// that permits line breaking at character boundaries without intervening spaces.
#[inline]
pub const fn is_cjk_breakable(ch: char) -> bool {
    let cp = ch as u32;
    matches!(
        cp,
        0x3000..=0x303F     // CJK Symbols and Punctuation (includes ideographic space '　')
        | 0x3040..=0x30FF   // Hiragana & Katakana
        | 0x31F0..=0x31FF   // Katakana Phonetic Extensions
        | 0x3400..=0x4DBF   // CJK Unified Ideographs Extension A
        | 0x4E00..=0x9FFF   // CJK Unified Ideographs
        | 0xAC00..=0xD7AF   // Hangul Syllables
        | 0xF900..=0xFAFF   // CJK Compatibility Ideographs
        | 0xFE30..=0xFE4F   // CJK Compatibility Forms
        | 0xFF00..=0xFFEF   // Halfwidth and Fullwidth Forms
        | 0x20000..=0x2FA1F // CJK Extensions B..F
    )
}

/// Opening punctuation that should stay attached to the following character (avoid line-end orphan).
#[inline]
const fn is_opening_punct(ch: char) -> bool {
    matches!(
        ch,
        '（' | '【' | '《' | '「' | '『' | '〈' | '〔' | '“' | '‘' | '(' | '[' | '{'
    )
}

/// Closing/pause punctuation that should not begin a new line if avoidable (CJK kinsoku).
#[inline]
const fn is_closing_punct(ch: char) -> bool {
    matches!(
        ch,
        '，' | '。'
            | '！'
            | '？'
            | '、'
            | '；'
            | '：'
            | '）'
            | '】'
            | '》'
            | '」'
            | '』'
            | '〉'
            | '〕'
            | '”'
            | '’'
            | '…'
            | '—'
            | ','
            | '.'
            | '!'
            | '?'
            | ';'
            | ':'
            | ')'
            | ']'
    )
}

/// Fast fallback advance width estimate for `ch` at `size_px` when no backend font metrics exist.
#[inline]
pub fn estimated_char_width(ch: char, size_px: u8) -> f32 {
    if ch == '\r' || ch == '\n' {
        return 0.0;
    }
    let sz = (size_px.max(1)) as f32;
    if is_cjk_breakable(ch) || matches!(ch, '“' | '”' | '‘' | '’' | '—' | '…') {
        sz
    } else if ch == ' ' {
        sz * 0.35
    } else if ch == '\t' {
        sz * 1.4
    } else if ch.is_ascii_punctuation() || matches!(ch, 'i' | 'l' | 'I' | '1') {
        sz * 0.42
    } else if ch.is_ascii() {
        sz * 0.56
    } else {
        sz * 0.9
    }
}

/// Wrap `text` into `out` using built-in CJK-aware width estimates.
pub fn wrap_lines_estimated(
    text: &str,
    max_width: f32,
    size_px: u8,
    out: &mut Vec<LineSpan, MAX_LINES>,
) {
    wrap_lines_with(text, max_width, |ch| estimated_char_width(ch, size_px), out);
}

/// Wrap `text` into `out` using exact font advances measured via `backend.measure_text`.
///
/// Falls back cleanly to [`estimated_char_width`] if a mock/stub backend reports zero width.
pub fn wrap_lines_with_backend<B: RenderBackend>(
    backend: &B,
    text: &str,
    max_width: f32,
    size_px: u8,
    out: &mut Vec<LineSpan, MAX_LINES>,
) {
    let mut utf8 = [0u8; 4];
    wrap_lines_with(
        text,
        max_width,
        |ch| {
            if ch == '\r' || ch == '\n' {
                return 0.0;
            }
            let s = ch.encode_utf8(&mut utf8);
            let (w, _) = backend.measure_text(s, size_px);
            if w.is_finite() && w > 0.25 {
                w
            } else {
                estimated_char_width(ch, size_px)
            }
        },
        out,
    );
}

/// Core zero-allocation CJK-aware line wrapper parameterized by a per-character width callback.
fn wrap_lines_with<F>(
    text: &str,
    max_width: f32,
    mut char_width: F,
    out: &mut Vec<LineSpan, MAX_LINES>,
) where
    F: FnMut(char) -> f32,
{
    out.clear();
    if text.is_empty() {
        return;
    }

    let max_w = if max_width.is_finite() && max_width > 1.0 {
        max_width
    } else {
        1.0
    };

    let mut para_offset = 0usize;
    let total_len = text.len();

    while para_offset <= total_len && out.len() < MAX_LINES {
        let rest = &text[para_offset..];
        let (raw_para, next_para_offset) = match rest.find('\n') {
            Some(nl) => (&rest[..nl], para_offset + nl + 1),
            None => (rest, total_len + 1),
        };

        let para_len = raw_para
            .strip_suffix('\r')
            .map_or(raw_para.len(), str::len);
        let para = &raw_para[..para_len];

        if para.is_empty() {
            // Preserve intentional blank paragraph line unless it is a trailing EOF newline.
            if next_para_offset <= total_len {
                let _ = out.push(LineSpan::new(para_offset, para_offset));
            }
            para_offset = next_para_offset;
            continue;
        }

        let mut line_start = 0usize;
        while line_start < para.len() && out.len() < MAX_LINES {
            let mut cur_w = 0.0f32;
            let mut last_break: Option<(usize, usize)> = None;
            let mut split_at: Option<(usize, usize)> = None;

            let sub = &para[line_start..];
            for (rel_idx, ch) in sub.char_indices() {
                let abs_idx = line_start + rel_idx;
                let ch_end = abs_idx + ch.len_utf8();
                let adv = char_width(ch);

                let is_space = ch == ' ' || ch == '\t';
                let is_cjk = is_cjk_breakable(ch);

                // Permit breaking right before a CJK character (unless it's closing punctuation
                // that should hang onto the previous character).
                if is_cjk && !is_closing_punct(ch) && abs_idx > line_start {
                    let trimmed_end =
                        line_start + para[line_start..abs_idx].trim_end_matches([' ', '\t']).len();
                    if trimmed_end > line_start {
                        last_break = Some((trimmed_end, abs_idx));
                    }
                }

                // Allow tiny hanging allowance (0.45 * adv) for closing punctuation so periods
                // and commas stay cleanly on the current line instead of starting the next line.
                let limit = if is_closing_punct(ch) {
                    max_w + adv * 0.45
                } else {
                    max_w
                };

                if !is_space && abs_idx > line_start && cur_w + adv > limit {
                    if let Some(brk) = last_break {
                        split_at = Some(brk);
                    } else {
                        split_at = Some((abs_idx, abs_idx));
                    }
                    break;
                }

                cur_w += adv;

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
                } else if (is_cjk || is_closing_punct(ch)) && !is_opening_punct(ch) {
                    last_break = Some((ch_end, ch_end));
                }
            }

            if let Some((end, next)) = split_at {
                let _ = out.push(LineSpan::new(para_offset + line_start, para_offset + end));
                // Guaranteed strict forward progress (`next > line_start`).
                line_start = if next > line_start {
                    next
                } else {
                    line_start
                        + para[line_start..]
                            .chars()
                            .next()
                            .map_or(1, char::len_utf8)
                };
                while line_start < para.len() {
                    let b = para.as_bytes()[line_start];
                    if b == b' ' || b == b'\t' {
                        line_start += 1;
                    } else {
                        break;
                    }
                }
            } else {
                let trimmed_len = para[line_start..].trim_end_matches([' ', '\t']).len();
                let _ = out.push(LineSpan::new(
                    para_offset + line_start,
                    para_offset + line_start + trimmed_len,
                ));
                break;
            }
        }

        para_offset = next_para_offset;
    }
}
