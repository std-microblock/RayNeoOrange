//! Zero-allocation Chinese navigation text & maneuver formatters for `orange-app-nav`.

use core::fmt::Write;

use heapless::String;
use orange_app_sdk::SystemSnapshot;
use orange_icons::Icon;
use orange_protocol::nav::{Maneuver, NavSummary};

/// Map a protocol [`Maneuver`] to its crisp normalized vector [`Icon`].
#[inline]
pub const fn maneuver_icon(maneuver: Maneuver) -> Icon {
    match maneuver {
        Maneuver::Straight => Icon::NavStraight,
        Maneuver::TurnRight => Icon::NavTurnRight,
        Maneuver::TurnLeft => Icon::NavTurnLeft,
        Maneuver::SlightRight => Icon::NavSlightRight,
        Maneuver::SlightLeft => Icon::NavSlightLeft,
        Maneuver::Uturn => Icon::NavUturn,
        Maneuver::Roundabout => Icon::NavCompass,
        Maneuver::Arrive => Icon::NavArrive,
    }
}

/// Concise Chinese maneuver action label (e.g. `"右转"`).
#[inline]
pub const fn maneuver_action_zh(maneuver: Maneuver) -> &'static str {
    match maneuver {
        Maneuver::Straight => "直行",
        Maneuver::TurnRight => "右转",
        Maneuver::TurnLeft => "左转",
        Maneuver::SlightRight => "右前方",
        Maneuver::SlightLeft => "左前方",
        Maneuver::Uturn => "掉头",
        Maneuver::Roundabout => "进环岛",
        Maneuver::Arrive => "到达",
    }
}

/// Verb phrase paired with a road name in the focal turn header (e.g. `"右转进入"`).
#[inline]
pub const fn maneuver_enter_zh(maneuver: Maneuver) -> &'static str {
    match maneuver {
        Maneuver::Straight => "沿道路直行",
        Maneuver::TurnRight => "右转进入",
        Maneuver::TurnLeft => "左转进入",
        Maneuver::SlightRight => "向右前方进入",
        Maneuver::SlightLeft => "向左前方进入",
        Maneuver::Uturn => "掉头进入",
        Maneuver::Roundabout => "进入环岛",
        Maneuver::Arrive => "即将到达",
    }
}

/// Safely append `src` into fixed-capacity `dst`, truncating cleanly at UTF-8 char boundaries.
pub fn push_str_trunc<const N: usize>(dst: &mut String<N>, src: &str) {
    let cap = dst.capacity();
    for ch in src.chars() {
        if dst.len() + ch.len_utf8() > cap {
            break;
        }
        let _ = dst.push(ch);
    }
}

/// Format a distance in meters using full Chinese units (`"200米"`, `"1.4公里"`, `"2公里"`).
pub fn format_dist_zh(dist_m: u32) -> String<24> {
    let mut out = String::new();
    if dist_m < 1000 {
        let _ = write!(out, "{dist_m}米");
    } else {
        let km_x10 = dist_m.saturating_add(50) / 100;
        let whole = km_x10 / 10;
        let frac = km_x10 % 10;
        if frac == 0 {
            let _ = write!(out, "{whole}公里");
        } else {
            let _ = write!(out, "{whole}.{frac}公里");
        }
    }
    out
}

/// Format a compact distance for Lite single-line HUD (`"320m"`, `"1.4km"`).
pub fn format_dist_short(dist_m: u32) -> String<16> {
    let mut out = String::new();
    if dist_m < 1000 {
        let _ = write!(out, "{dist_m}m");
    } else {
        let km_x10 = dist_m.saturating_add(50) / 100;
        let whole = km_x10 / 10;
        let frac = km_x10 % 10;
        if frac == 0 {
            let _ = write!(out, "{whole}km");
        } else {
            let _ = write!(out, "{whole}.{frac}km");
        }
    }
    out
}

/// Format the focal turn road instruction (e.g. `"右转进入 复兴中路"`).
pub fn format_instruction(summary: &NavSummary) -> String<64> {
    let mut out = String::new();
    let road = summary.road_name.as_str().trim();
    match summary.maneuver {
        Maneuver::Straight => {
            if road.is_empty() {
                push_str_trunc(&mut out, "沿当前道路直行");
            } else {
                push_str_trunc(&mut out, "沿 ");
                push_str_trunc(&mut out, road);
                push_str_trunc(&mut out, " 直行");
            }
        }
        Maneuver::Arrive => {
            push_str_trunc(&mut out, "即将到达");
            if !road.is_empty() {
                push_str_trunc(&mut out, " ");
                push_str_trunc(&mut out, road);
            }
        }
        other => {
            push_str_trunc(&mut out, maneuver_enter_zh(other));
            if !road.is_empty() {
                push_str_trunc(&mut out, " ");
                push_str_trunc(&mut out, road);
            }
        }
    }
    out
}

/// Compute a short arrival text from `summary.eta_text` or fallback clock arithmetic (`"18:50 到达"`).
pub fn format_eta_clock(summary: &NavSummary, sys: &SystemSnapshot) -> String<32> {
    let mut out = String::new();
    let raw = summary.eta_text.as_str().trim();
    if !raw.is_empty() {
        push_str_trunc(&mut out, raw);
        return out;
    }
    let total_min = (sys.hour as u32) * 60 + (sys.minute as u32) + (summary.remaining_min as u32);
    let arr_h = (total_min / 60) % 24;
    let arr_m = total_min % 60;
    let _ = write!(out, "{arr_h:02}:{arr_m:02} 到达");
    out
}

/// Format the 3D mode bottom ETA bar (e.g. `"18:50 到达 · 1.4公里 · 3分钟"`).
pub fn format_eta_line(summary: &NavSummary, sys: &SystemSnapshot) -> String<64> {
    let mut out = String::new();
    let eta = format_eta_clock(summary, sys);
    let rem_dist = format_dist_zh(summary.remaining_m);

    push_str_trunc(&mut out, eta.as_str());
    push_str_trunc(&mut out, " · ");
    push_str_trunc(&mut out, rem_dist.as_str());

    // Avoid duplicating "分钟" when Companion eta_text already carries it (e.g. "约 14 分钟到达").
    if summary.remaining_min > 0 && !eta.as_str().contains("分钟") {
        let mut min_buf: String<16> = String::new();
        let _ = write!(min_buf, " · {}分钟", summary.remaining_min);
        push_str_trunc(&mut out, min_buf.as_str());
    }
    out
}

/// Format the Light-Disturbance (`Lite`) minimal single-line status:
/// e.g. `"↑ 沿复兴中路 · 320m 后右转 · 18:50 到达"`.
pub fn format_lite_line(summary: &NavSummary, sys: &SystemSnapshot) -> String<96> {
    let mut out = String::new();
    let road = summary.road_name.as_str().trim();
    let dist = format_dist_short(summary.dist_to_turn_m);
    let eta = format_eta_clock(summary, sys);

    match summary.maneuver {
        Maneuver::Arrive => {
            push_str_trunc(&mut out, "◎ 即将到达");
            if !road.is_empty() {
                push_str_trunc(&mut out, road);
            }
            push_str_trunc(&mut out, " · ");
            push_str_trunc(&mut out, dist.as_str());
        }
        Maneuver::Straight => {
            push_str_trunc(&mut out, "↑ ");
            if !road.is_empty() {
                push_str_trunc(&mut out, "沿");
                push_str_trunc(&mut out, road);
                push_str_trunc(&mut out, " · ");
            }
            push_str_trunc(&mut out, "直行 ");
            push_str_trunc(&mut out, dist.as_str());
        }
        other => {
            push_str_trunc(&mut out, "↑ ");
            if !road.is_empty() {
                push_str_trunc(&mut out, "沿");
                push_str_trunc(&mut out, road);
                push_str_trunc(&mut out, " · ");
            }
            push_str_trunc(&mut out, dist.as_str());
            push_str_trunc(&mut out, " 后");
            push_str_trunc(&mut out, maneuver_action_zh(other));
        }
    }

    if !eta.is_empty() {
        push_str_trunc(&mut out, " · ");
        push_str_trunc(&mut out, eta.as_str());
    }
    out
}

/// Compute the conservative worst-case glasses battery percentage (`0..=100`) from both temples.
#[inline]
pub fn glasses_battery_pct(sys: &SystemSnapshot) -> u8 {
    let raw = match (sys.battery_left_pct, sys.battery_right_pct) {
        (0, r) => r,
        (l, 0) => l,
        (l, r) => l.min(r),
    };
    raw.min(100)
}

/// Format the quiet top-left corner clock whisper (`"18:47 周日 20日"`).
pub fn format_corner_clock(sys: &SystemSnapshot) -> String<24> {
    let mut out = String::new();
    let wd = sys.weekday_zh();
    match (!wd.is_empty(), sys.day > 0) {
        (true, true) => {
            let _ = write!(out, "{:02}:{:02} {} {:02}日", sys.hour, sys.minute, wd, sys.day);
        }
        (false, true) => {
            let _ = write!(out, "{:02}:{:02} {:02}日", sys.hour, sys.minute, sys.day);
        }
        (true, false) => {
            let _ = write!(out, "{:02}:{:02} {}", sys.hour, sys.minute, wd);
        }
        (false, false) => {
            let _ = write!(out, "{:02}:{:02}", sys.hour, sys.minute);
        }
    }
    out
}

/// Format the quiet top-right corner battery percentage (`"80%"`).
pub fn format_battery_pct(pct: u8) -> String<8> {
    let mut out = String::new();
    let _ = write!(out, "{}%", pct.min(100));
    out
}

/// Format a compact background status hint for `ShellCmd::SetLiveNavHint` on Glance/Hub.
pub fn format_live_nav_hint(summary: &NavSummary) -> String<64> {
    let mut out = String::new();
    let action = maneuver_action_zh(summary.maneuver);
    let dist = format_dist_short(summary.dist_to_turn_m);
    let road = summary.road_name.as_str().trim();

    push_str_trunc(&mut out, action);
    if summary.maneuver != Maneuver::Arrive || summary.dist_to_turn_m > 0 {
        push_str_trunc(&mut out, " ");
        push_str_trunc(&mut out, dist.as_str());
    }
    if !road.is_empty() {
        push_str_trunc(&mut out, " · ");
        push_str_trunc(&mut out, road);
    }
    out
}
