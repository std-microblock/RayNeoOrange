//! Built-in demo Chinese tracks with realistic per-character syllable timings.
//!
//! Ensures the QQ Music waveguide experience looks expressive immediately on the
//! PC desktop simulator and on standalone glasses before live phone Companion data arrives.

use heapless::{String, Vec};
use orange_protocol::music::{LyricSyllable, MusicLyricLine};

use crate::MAX_LYRIC_LINES;

/// Number of built-in demo Chinese tracks shipped with `orange-app-music`.
pub const DEMO_TRACK_COUNT: usize = 2;

/// Static specification of a single demo syllable `(offset_ms, dur_ms)` for 1 character.
type SylSpec = (u16, u16);

struct DemoLineSpec {
    start_ms: u32,
    dur_ms: u16,
    text: &'static str,
    syllables: &'static [SylSpec],
}

/// Lightweight scalar metadata returned when populating a built-in demo track in-place.
#[derive(Debug, Clone, Copy)]
pub(crate) struct DemoTrackTiming {
    pub duration_ms: u32,
    pub initial_pos_ms: u32,
}

const TRACK_QINGTIAN_LINES: &[DemoLineSpec] = &[
    DemoLineSpec {
        start_ms: 28_500,
        dur_ms: 2_600,
        text: "故事的小黄花",
        syllables: &[
            (0, 320),
            (320, 340),
            (660, 260),
            (920, 340),
            (1260, 420),
            (1680, 760),
        ],
    },
    DemoLineSpec {
        start_ms: 31_600,
        dur_ms: 3_100,
        text: "从出生那年就飘着",
        syllables: &[
            (0, 280),
            (280, 300),
            (580, 320),
            (900, 320),
            (1220, 360),
            (1580, 300),
            (1880, 460),
            (2340, 660),
        ],
    },
    DemoLineSpec {
        start_ms: 35_200,
        dur_ms: 2_600,
        text: "童年的荡秋千",
        syllables: &[
            (0, 340),
            (340, 340),
            (680, 260),
            (940, 360),
            (1300, 420),
            (1720, 760),
        ],
    },
    DemoLineSpec {
        start_ms: 38_300,
        dur_ms: 3_200,
        text: "随记忆一直晃到现在",
        syllables: &[
            (0, 280),
            (280, 300),
            (580, 300),
            (880, 260),
            (1140, 300),
            (1440, 380),
            (1820, 300),
            (2120, 420),
            (2540, 620),
        ],
    },
    DemoLineSpec {
        start_ms: 42_100,
        dur_ms: 3_600,
        text: "为你翘课的那一天",
        syllables: &[
            (0, 320),
            (320, 320),
            (640, 380),
            (1020, 360),
            (1380, 280),
            (1660, 360),
            (2020, 440),
            (2460, 920),
        ],
    },
    DemoLineSpec {
        start_ms: 46_200,
        dur_ms: 3_200,
        text: "花落的那一天",
        syllables: &[
            (0, 380),
            (380, 380),
            (760, 300),
            (1060, 400),
            (1460, 480),
            (1940, 980),
        ],
    },
    DemoLineSpec {
        start_ms: 50_100,
        dur_ms: 3_300,
        text: "教室的那一间",
        syllables: &[
            (0, 400),
            (400, 380),
            (780, 300),
            (1080, 420),
            (1500, 500),
            (2000, 980),
        ],
    },
    DemoLineSpec {
        start_ms: 54_300,
        dur_ms: 4_200,
        text: "刮风这天我试过握着你手",
        syllables: &[
            (0, 320),
            (320, 340),
            (660, 300),
            (960, 380),
            (1340, 280),
            (1620, 320),
            (1940, 320),
            (2260, 360),
            (2620, 320),
            (2940, 420),
            (3360, 780),
        ],
    },
];

const TRACK_FUJI_LINES: &[DemoLineSpec] = &[
    DemoLineSpec {
        start_ms: 19_200,
        dur_ms: 3_500,
        text: "拦路雨偏似雪花",
        syllables: &[
            (0, 360),
            (360, 380),
            (740, 420),
            (1160, 360),
            (1520, 380),
            (1900, 520),
            (2420, 960),
        ],
    },
    DemoLineSpec {
        start_ms: 23_200,
        dur_ms: 3_300,
        text: "饮泣的你冻吗",
        syllables: &[
            (0, 400),
            (400, 420),
            (820, 320),
            (1140, 460),
            (1600, 540),
            (2140, 1040),
        ],
    },
    DemoLineSpec {
        start_ms: 27_200,
        dur_ms: 3_900,
        text: "这风褛我给你磨到有襟花",
        syllables: &[
            (0, 280),
            (280, 320),
            (600, 360),
            (960, 280),
            (1240, 300),
            (1540, 320),
            (1860, 340),
            (2200, 320),
            (2520, 340),
            (2860, 420),
            (3280, 580),
        ],
    },
    DemoLineSpec {
        start_ms: 31_600,
        dur_ms: 3_600,
        text: "连调了职也不怕",
        syllables: &[
            (0, 360),
            (360, 400),
            (760, 300),
            (1060, 460),
            (1520, 400),
            (1920, 480),
            (2400, 1080),
        ],
    },
    DemoLineSpec {
        start_ms: 35_900,
        dur_ms: 3_500,
        text: "怎么始终牵挂",
        syllables: &[
            (0, 420),
            (420, 380),
            (800, 460),
            (1260, 520),
            (1780, 560),
            (2340, 1080),
        ],
    },
    DemoLineSpec {
        start_ms: 40_200,
        dur_ms: 4_100,
        text: "苦心选中今天想车你回家",
        syllables: &[
            (0, 300),
            (300, 320),
            (620, 340),
            (960, 340),
            (1300, 320),
            (1620, 340),
            (1960, 320),
            (2280, 340),
            (2620, 320),
            (2940, 420),
            (3360, 680),
        ],
    },
    DemoLineSpec {
        start_ms: 44_800,
        dur_ms: 3_900,
        text: "谁都只得那双手",
        syllables: &[
            (0, 420),
            (420, 420),
            (840, 420),
            (1260, 460),
            (1720, 460),
            (2180, 560),
            (2740, 1120),
        ],
    },
    DemoLineSpec {
        start_ms: 49_500,
        dur_ms: 4_400,
        text: "靠拥抱亦难任你拥有",
        syllables: &[
            (0, 360),
            (360, 420),
            (780, 440),
            (1220, 360),
            (1580, 420),
            (2000, 380),
            (2380, 440),
            (2820, 520),
            (3340, 980),
        ],
    },
];

/// Populate `out` in-place with synchronized demo lyric lines, avoiding any multi-KiB
/// by-value `Vec<MusicLyricLine, MAX_LYRIC_LINES>` stack allocation on Cortex-M55.
fn populate_demo_lines(
    specs: &[DemoLineSpec],
    out: &mut Vec<MusicLyricLine, MAX_LYRIC_LINES>,
) {
    out.clear();
    for (idx, spec) in specs.iter().enumerate() {
        if out
            .push(MusicLyricLine {
                line_index: idx as u16,
                start_ms: spec.start_ms,
                dur_ms: spec.dur_ms,
                text: String::new(),
                syllables: Vec::new(),
            })
            .is_err()
        {
            break;
        }
        if let Some(slot) = out.last_mut() {
            let _ = slot.text.push_str(spec.text);
            for (char_idx, &(offset_ms, dur_ms)) in spec.syllables.iter().enumerate() {
                if slot
                    .syllables
                    .push(LyricSyllable {
                        char_start: char_idx as u8,
                        char_len: 1,
                        offset_ms,
                        dur_ms,
                    })
                    .is_err()
                {
                    break;
                }
            }
        }
    }
}

/// Populate one of the built-in Chinese demo tracks by modulo index (`0` = 晴天, `1` = 富士山下)
/// directly into the caller's title, artist, and lyric line buffers (zero multi-KiB stack copy).
pub(crate) fn populate_demo_track(
    index: usize,
    title: &mut String<64>,
    artist: &mut String<48>,
    lines: &mut Vec<MusicLyricLine, MAX_LYRIC_LINES>,
) -> DemoTrackTiming {
    title.clear();
    artist.clear();
    match index % DEMO_TRACK_COUNT {
        0 => {
            let _ = title.push_str("晴天");
            let _ = artist.push_str("周杰伦");
            populate_demo_lines(TRACK_QINGTIAN_LINES, lines);
            DemoTrackTiming {
                duration_ms: 269_000,
                initial_pos_ms: 28_500,
            }
        }
        _ => {
            let _ = title.push_str("富士山下");
            let _ = artist.push_str("陈奕迅");
            populate_demo_lines(TRACK_FUJI_LINES, lines);
            DemoTrackTiming {
                duration_ms: 259_000,
                initial_pos_ms: 19_200,
            }
        }
    }
}
