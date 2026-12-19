//! Reusable crisp AR waveguide HUD widgets and allocation-free formatters.

use core::fmt::Write;
use embedded_graphics::mono_font::ascii::{FONT_6X10, FONT_9X15_BOLD};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::pixelcolor::Gray4;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{
    Circle, CornerRadii, Line, PrimitiveStyle, Rectangle, RoundedRectangle,
};
use embedded_graphics::text::{Alignment, Baseline, Text, TextStyleBuilder};
use heapless::String;
use orange_display::StereoCanvas;

use crate::{C_BG, C_BORDER, C_BRIGHT, C_DIM, C_FAINT, C_TEXT, HudState};

/// Draw a rounded HUD card outline with an optional subtle interior accent bar.
pub fn draw_card(
    target: &mut StereoCanvas<'_>,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    radius: u32,
    border: Gray4,
) {
    let rect = RoundedRectangle::new(
        Rectangle::new(Point::new(x, y), Size::new(w, h)),
        CornerRadii::new(Size::new(radius, radius)),
    );
    let _ = rect
        .into_styled(PrimitiveStyle::with_stroke(border, 1))
        .draw(target);
}

/// Draw crisp L-shaped AR HUD corner brackets around a focal region.
pub fn draw_corner_brackets(
    target: &mut StereoCanvas<'_>,
    x: i32,
    y: i32,
    w: i32,
    h: i32,
    arm: i32,
    color: Gray4,
) {
    let st = PrimitiveStyle::with_stroke(color, 1);
    let x1 = x + w - 1;
    let y1 = y + h - 1;

    // Top-left
    let _ = Line::new(Point::new(x, y), Point::new(x + arm, y))
        .into_styled(st)
        .draw(target);
    let _ = Line::new(Point::new(x, y), Point::new(x, y + arm))
        .into_styled(st)
        .draw(target);
    // Top-right
    let _ = Line::new(Point::new(x1 - arm, y), Point::new(x1, y))
        .into_styled(st)
        .draw(target);
    let _ = Line::new(Point::new(x1, y), Point::new(x1, y + arm))
        .into_styled(st)
        .draw(target);
    // Bottom-left
    let _ = Line::new(Point::new(x, y1), Point::new(x + arm, y1))
        .into_styled(st)
        .draw(target);
    let _ = Line::new(Point::new(x, y1 - arm), Point::new(x, y1))
        .into_styled(st)
        .draw(target);
    // Bottom-right
    let _ = Line::new(Point::new(x1 - arm, y1), Point::new(x1, y1))
        .into_styled(st)
        .draw(target);
    let _ = Line::new(Point::new(x1, y1 - arm), Point::new(x1, y1))
        .into_styled(st)
        .draw(target);
}

/// Draw a horizontal rounded progress bar (`pct` clamped to `0..=100`).
pub fn draw_progress_bar(
    target: &mut StereoCanvas<'_>,
    x: i32,
    y: i32,
    w: u32,
    h: u32,
    pct: u8,
    fill_color: Gray4,
) {
    let pct = pct.min(100) as u32;
    let frame = RoundedRectangle::new(
        Rectangle::new(Point::new(x, y), Size::new(w, h)),
        CornerRadii::new(Size::new(2, 2)),
    );
    let _ = frame
        .into_styled(PrimitiveStyle::with_stroke(C_BORDER, 1))
        .draw(target);

    if w > 4 && h > 4 && pct > 0 {
        let inner_w = w - 4;
        let fill_w = ((inner_w * pct) / 100).max(1);
        let _ = Rectangle::new(Point::new(x + 2, y + 2), Size::new(fill_w, h - 4))
            .into_styled(PrimitiveStyle::with_fill(fill_color))
            .draw(target);
    }
}

/// Draw a compact horizontal battery icon (`16 x 9` + `2 x 5` cap) filled proportionally to `pct`.
pub fn draw_battery_icon(target: &mut StereoCanvas<'_>, x: i32, y: i32, pct: u8) {
    let pct = pct.min(100);
    let body_color = if pct <= 15 { C_BRIGHT } else { C_TEXT };
    let _ = Rectangle::new(Point::new(x, y), Size::new(16, 9))
        .into_styled(PrimitiveStyle::with_stroke(C_DIM, 1))
        .draw(target);
    // Positive terminal nub
    let _ = Rectangle::new(Point::new(x + 16, y + 2), Size::new(2, 5))
        .into_styled(PrimitiveStyle::with_fill(C_DIM))
        .draw(target);
    let fill_w = ((12u32 * pct as u32) / 100).max(if pct > 0 { 1 } else { 0 });
    if fill_w > 0 {
        let _ = Rectangle::new(Point::new(x + 2, y + 2), Size::new(fill_w, 5))
            .into_styled(PrimitiveStyle::with_fill(body_color))
            .draw(target);
    }
}

/// Draw text with top-left baseline positioning.
#[inline]
pub fn draw_text_top(
    target: &mut StereoCanvas<'_>,
    text: &str,
    x: i32,
    y: i32,
    style: MonoTextStyle<'_, Gray4>,
) {
    let _ = Text::with_baseline(text, Point::new(x, y), style, Baseline::Top).draw(target);
}

/// Draw right-aligned text anchored at `(right_x, top_y)`.
#[inline]
pub fn draw_text_right(
    target: &mut StereoCanvas<'_>,
    text: &str,
    right_x: i32,
    top_y: i32,
    style: MonoTextStyle<'_, Gray4>,
) {
    let ts = TextStyleBuilder::new()
        .alignment(Alignment::Right)
        .baseline(Baseline::Top)
        .build();
    let _ = Text::with_text_style(text, Point::new(right_x, top_y), style, ts).draw(target);
}

/// Draw centered text anchored at `(center_x, top_y)`.
#[inline]
pub fn draw_text_center(
    target: &mut StereoCanvas<'_>,
    text: &str,
    center_x: i32,
    top_y: i32,
    style: MonoTextStyle<'_, Gray4>,
) {
    let ts = TextStyleBuilder::new()
        .alignment(Alignment::Center)
        .baseline(Baseline::Top)
        .build();
    let _ = Text::with_text_style(text, Point::new(center_x, top_y), style, ts).draw(target);
}

/// Draw a small badge pill (`filled` = bright inverted pill, else stroked outline pill).
pub fn draw_pill(
    target: &mut StereoCanvas<'_>,
    bounds: Rectangle,
    label: &str,
    filled: bool,
    accent: Gray4,
) {
    let pill = RoundedRectangle::new(bounds, CornerRadii::new(Size::new(4, 4)));
    let cx = bounds.top_left.x + (bounds.size.width as i32) / 2;
    let ty = bounds.top_left.y + ((bounds.size.height as i32) - 10) / 2;
    if filled {
        let _ = pill
            .into_styled(PrimitiveStyle::with_fill(accent))
            .draw(target);
        draw_text_center(
            target,
            label,
            cx,
            ty,
            MonoTextStyle::new(&FONT_6X10, C_BG),
        );
    } else {
        let _ = pill
            .into_styled(PrimitiveStyle::with_stroke(accent, 1))
            .draw(target);
        draw_text_center(
            target,
            label,
            cx,
            ty,
            MonoTextStyle::new(&FONT_6X10, accent),
        );
    }
}

/// Draw the global top HUD status bar (`y = 10..35`, depth layer 0).
pub fn draw_status_bar(target: &mut StereoCanvas<'_>, state: &HudState) {
    let mut bg = target.layer(0);

    // Brand mark on left
    draw_text_top(
        &mut bg,
        "ORANGE",
        26,
        12,
        MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
    );
    draw_text_top(
        &mut bg,
        "OS",
        84,
        15,
        MonoTextStyle::new(&FONT_6X10, C_DIM),
    );

    // BLE pill
    let (ble_tag, ble_filled, ble_col) = if state.ble_connected {
        ("BLE CONN", true, C_BRIGHT)
    } else if state.ble_ready {
        ("BLE RDY", false, C_TEXT)
    } else {
        ("BLE OFF", false, C_DIM)
    };
    draw_pill(
        &mut bg,
        Rectangle::new(Point::new(108, 12), Size::new(62, 16)),
        ble_tag,
        ble_filled,
        ble_col,
    );

    // Center telemetry: distance tag on Home page, compact clock on other pages
    let mut center: String<24> = String::new();
    if (state.active_page % crate::PAGE_COUNT) == crate::PAGE_HOME {
        let _ = write!(center, "PLANE {}", state.distance_mode.short_label());
    } else {
        let _ = write!(
            center,
            "{:02}:{:02}:{:02} {}",
            state.hour.min(23),
            state.minute.min(59),
            state.second.min(59),
            state.distance_mode.short_label()
        );
    }
    draw_text_center(
        &mut bg,
        center.as_str(),
        280,
        15,
        MonoTextStyle::new(&FONT_6X10, C_TEXT),
    );

    // Right dual-battery indicators (flush-aligned to x = 514)
    draw_battery_icon(&mut bg, 392, 15, state.battery_left_pct);
    let mut lb: String<10> = String::new();
    let _ = write!(lb, "L{:>3}%", state.battery_left_pct.min(100));
    draw_text_right(
        &mut bg,
        lb.as_str(),
        446,
        15,
        MonoTextStyle::new(&FONT_6X10, C_TEXT),
    );

    draw_battery_icon(&mut bg, 460, 15, state.battery_right_pct);
    let mut rb: String<10> = String::new();
    let _ = write!(rb, "R{:>3}%", state.battery_right_pct.min(100));
    draw_text_right(
        &mut bg,
        rb.as_str(),
        514,
        15,
        MonoTextStyle::new(&FONT_6X10, C_TEXT),
    );

    // Subtle full-width separator hairline with corner ticks
    let _ = Line::new(Point::new(22, 34), Point::new(518, 34))
        .into_styled(PrimitiveStyle::with_stroke(C_BORDER, 1))
        .draw(&mut bg);
    let _ = Line::new(Point::new(22, 34), Point::new(38, 34))
        .into_styled(PrimitiveStyle::with_stroke(C_TEXT, 1))
        .draw(&mut bg);
    let _ = Line::new(Point::new(502, 34), Point::new(518, 34))
        .into_styled(PrimitiveStyle::with_stroke(C_TEXT, 1))
        .draw(&mut bg);
}

/// Draw the bottom navigation bar with crown counter, page dots, and active page name.
pub fn draw_nav_bar(target: &mut StereoCanvas<'_>, state: &HudState) {
    let mut bg = target.layer(0);
    let page = state.active_page % crate::PAGE_COUNT;

    // Hairline above nav bar
    let _ = Line::new(Point::new(22, 189), Point::new(518, 189))
        .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
        .draw(&mut bg);

    // Left: Crown position
    let mut crown_s: String<20> = String::new();
    let _ = write!(crown_s, "CROWN {:+}", state.crown_pos);
    draw_text_top(
        &mut bg,
        crown_s.as_str(),
        26,
        195,
        MonoTextStyle::new(&FONT_6X10, C_DIM),
    );

    // Center: 4 page indicator dots / active rounded pill
    const DOT_CENTERS: [i32; 4] = [212, 240, 268, 296];
    for (idx, &cx) in DOT_CENTERS.iter().enumerate() {
        if idx as u8 == page {
            let pill = RoundedRectangle::new(
                Rectangle::new(Point::new(cx - 8, 197), Size::new(16, 6)),
                CornerRadii::new(Size::new(3, 3)),
            );
            let _ = pill
                .into_styled(PrimitiveStyle::with_fill(C_BRIGHT))
                .draw(&mut bg);
        } else {
            let _ = Circle::new(Point::new(cx - 3, 197), 6)
                .into_styled(PrimitiveStyle::with_stroke(C_DIM, 1))
                .draw(&mut bg);
        }
    }

    // Active page name beside dots
    let page_name = match page {
        0 => "HOME",
        1 => "IMU",
        2 => "STEREO",
        _ => "DIAG",
    };
    draw_text_top(
        &mut bg,
        page_name,
        320,
        195,
        MonoTextStyle::new(&FONT_6X10, C_TEXT),
    );

    // Right: Page fraction
    let mut idx_s: String<12> = String::new();
    let _ = write!(idx_s, "{}/{} [CLK]", page + 1, crate::PAGE_COUNT);
    draw_text_right(
        &mut bg,
        idx_s.as_str(),
        514,
        195,
        MonoTextStyle::new(&FONT_6X10, C_DIM),
    );
}

/// Draw crisp, large `26 x 42` seven-segment-inspired geometric HUD digits (`HH:MM`).
///
/// Total width of `HH:MM` is `144` px, height `42` px.
pub fn draw_big_clock(
    target: &mut StereoCanvas<'_>,
    x: i32,
    y: i32,
    hour: u8,
    minute: u8,
    colon_on: bool,
    color: Gray4,
) {
    let h = hour.min(23);
    let m = minute.min(59);

    draw_big_digit(target, x, y, h / 10, color);
    draw_big_digit(target, x + 33, y, h % 10, color);

    // Colon dots
    let colon_col = if colon_on { color } else { C_BORDER };
    let _ = Rectangle::new(Point::new(x + 69, y + 11), Size::new(5, 5))
        .into_styled(PrimitiveStyle::with_fill(colon_col))
        .draw(target);
    let _ = Rectangle::new(Point::new(x + 69, y + 26), Size::new(5, 5))
        .into_styled(PrimitiveStyle::with_fill(colon_col))
        .draw(target);

    draw_big_digit(target, x + 84, y, m / 10, color);
    draw_big_digit(target, x + 117, y, m % 10, color);
}

/// Draw one crisp `26 x 42` geometric digit (`0..=9`).
///
/// Segment bitmask order: `bit 0 = top`, `1 = top-right`, `2 = bot-right`,
/// `3 = bottom`, `4 = bot-left`, `5 = top-left`, `6 = middle`.
fn draw_big_digit(target: &mut StereoCanvas<'_>, x: i32, y: i32, digit: u8, color: Gray4) {
    const SEG_MASK: [u8; 10] = [
        0b011_1111, // 0
        0b000_0110, // 1
        0b101_1011, // 2
        0b100_1111, // 3
        0b110_0110, // 4
        0b110_1101, // 5
        0b111_1101, // 6
        0b000_0111, // 7
        0b111_1111, // 8
        0b110_1111, // 9
    ];
    let mask = SEG_MASK[(digit % 10) as usize];
    let fill = PrimitiveStyle::with_fill(color);

    // Top (a)
    if (mask & (1 << 0)) != 0 {
        let _ = Rectangle::new(Point::new(x + 4, y), Size::new(18, 4))
            .into_styled(fill)
            .draw(target);
    }
    // Top-right (b)
    if (mask & (1 << 1)) != 0 {
        let _ = Rectangle::new(Point::new(x + 22, y + 3), Size::new(4, 16))
            .into_styled(fill)
            .draw(target);
    }
    // Bottom-right (c)
    if (mask & (1 << 2)) != 0 {
        let _ = Rectangle::new(Point::new(x + 22, y + 23), Size::new(4, 16))
            .into_styled(fill)
            .draw(target);
    }
    // Bottom (d)
    if (mask & (1 << 3)) != 0 {
        let _ = Rectangle::new(Point::new(x + 4, y + 38), Size::new(18, 4))
            .into_styled(fill)
            .draw(target);
    }
    // Bottom-left (e)
    if (mask & (1 << 4)) != 0 {
        let _ = Rectangle::new(Point::new(x, y + 23), Size::new(4, 16))
            .into_styled(fill)
            .draw(target);
    }
    // Top-left (f)
    if (mask & (1 << 5)) != 0 {
        let _ = Rectangle::new(Point::new(x, y + 3), Size::new(4, 16))
            .into_styled(fill)
            .draw(target);
    }
    // Middle (g)
    if (mask & (1 << 6)) != 0 {
        let _ = Rectangle::new(Point::new(x + 4, y + 19), Size::new(18, 4))
            .into_styled(fill)
            .draw(target);
    }
}

/// Lightweight signed 1-decimal-place formatter (avoids pulling heavy `core::fmt::float`).
pub fn fmt_signed_1dp<const N: usize>(out: &mut String<N>, val: f32) {
    let clamped = val.clamp(-999.9, 999.9);
    let neg = clamped < 0.0;
    let abs_tenths = libm::roundf(libm::fabsf(clamped) * 10.0) as u32;
    let whole = abs_tenths / 10;
    let frac = abs_tenths % 10;
    let sign = if neg { '-' } else { '+' };
    let _ = write!(out, "{}{:>2}.{}", sign, whole, frac);
}

/// Lightweight unsigned 1-decimal-place formatter for `0.0..=360.0` yaw angles.
pub fn fmt_unsigned_1dp<const N: usize>(out: &mut String<N>, val: f32) {
    let mut deg = val % 360.0;
    if deg < 0.0 {
        deg += 360.0;
    }
    let tenths = libm::roundf(deg * 10.0) as u32;
    let whole = (tenths / 10) % 360;
    let frac = tenths % 10;
    let _ = write!(out, "{:>3}.{}", whole, frac);
}
