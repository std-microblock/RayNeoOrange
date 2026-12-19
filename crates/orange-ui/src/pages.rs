//! The four RayNeoOrange AR HUD pages:
//! - Page 0: Home / Clock + Telemetry
//! - Page 1: Spatial IMU Horizon & Anti-Shake Demo
//! - Page 2: Distance / Depth Stereo Lab
//! - Page 3: System & Sensors Diagnostics

use core::fmt::Write;
use embedded_graphics::mono_font::ascii::{FONT_6X10, FONT_9X15_BOLD, FONT_10X20};
use embedded_graphics::mono_font::MonoTextStyle;
use embedded_graphics::prelude::*;
use embedded_graphics::primitives::{Circle, Line, PrimitiveStyle, Rectangle};
use heapless::String;
use orange_display::{DistancePreset, StereoCanvas};

use crate::widgets::{
    draw_big_clock, draw_card, draw_corner_brackets, draw_pill, draw_progress_bar,
    draw_text_center, draw_text_right, draw_text_top, fmt_signed_1dp, fmt_unsigned_1dp,
};
use crate::{C_BORDER, C_BRIGHT, C_DIM, C_FAINT, C_TEXT, HudState};

// Relative stereoscopic depth planes (pixels per eye; >0 floats closer to wearer).
const DEPTH_BG: i32 = 0;
const DEPTH_MID: i32 = 2;
const DEPTH_FOCAL: i32 = 4;

// ============================================================================
// Page 0: Home / Clock + Telemetry
// ============================================================================

pub fn draw_page_home(target: &mut StereoCanvas<'_>, state: &HudState) {
    // Background corner reticle accents (depth = 0)
    {
        let mut bg = target.layer(DEPTH_BG);
        draw_corner_brackets(&mut bg, 22, 42, 496, 142, 8, C_BORDER);
    }

    // Left Hero Focal Card (depth = +4 -> subtly floats closer than secondary cards!)
    {
        let mut fg = target.layer(DEPTH_FOCAL);
        draw_card(&mut fg, 28, 46, 266, 134, 10, C_TEXT);
        draw_corner_brackets(&mut fg, 28, 46, 266, 134, 10, C_BRIGHT);

        draw_text_top(
            &mut fg,
            "LOCAL TIME",
            42,
            56,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );

        let mut stab_badge: String<16> = String::new();
        let _ = write!(
            stab_badge,
            "STAB {:+}/{:+}",
            state.stabilizer_dx, state.stabilizer_dy
        );
        draw_text_right(
            &mut fg,
            stab_badge.as_str(),
            280,
            56,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );

        // Large crisp geometric HUD clock HH:MM + :SS in FONT_10X20
        draw_big_clock(
            &mut fg,
            42,
            72,
            state.hour,
            state.minute,
            (state.second & 1) == 0,
            C_BRIGHT,
        );

        let mut sec_s: String<8> = String::new();
        let _ = write!(sec_s, ":{:02}", state.second.min(59));
        draw_text_top(
            &mut fg,
            sec_s.as_str(),
            194,
            92,
            MonoTextStyle::new(&FONT_10X20, C_TEXT),
        );

        // Seconds sweep bar under :SS
        let sec_pct = ((state.second.min(59) as u16) * 100 / 59) as u8;
        draw_progress_bar(&mut fg, 196, 116, 82, 6, sec_pct, C_TEXT);

        // Date line
        let mut date_s: String<20> = String::new();
        let _ = write!(
            date_s,
            "{:04}-{:02}-{:02}",
            state.year,
            state.month.clamp(1, 12),
            state.day.clamp(1, 31)
        );
        draw_text_top(
            &mut fg,
            date_s.as_str(),
            42,
            132,
            MonoTextStyle::new(&FONT_9X15_BOLD, C_TEXT),
        );

        draw_pill(
            &mut fg,
            Rectangle::new(Point::new(188, 132), Size::new(90, 16)),
            state.distance_mode.label(),
            false,
            C_TEXT,
        );

        // Bottom telemetry strip inside hero card
        let mut sub: String<40> = String::new();
        let temple = if state.temple_open { "OPEN" } else { "FOLD" };
        let _ = write!(sub, "TEMPLE:{}  LUX:{}", temple, state.light_lux);
        draw_text_top(
            &mut fg,
            sub.as_str(),
            42,
            158,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
    }

    // Right Column Secondary Cards (depth = +2)
    {
        let mut mid = target.layer(DEPTH_MID);

        // Right Top Card: Connectivity & Crown
        draw_card(&mut mid, 306, 46, 206, 62, 8, C_BORDER);
        draw_text_top(
            &mut mid,
            "BLUETOOTH",
            318,
            54,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
        let ble_dot_col = if state.ble_connected {
            C_BRIGHT
        } else if state.ble_ready {
            C_TEXT
        } else {
            C_DIM
        };
        let _ = Circle::new(Point::new(494, 55), 6)
            .into_styled(PrimitiveStyle::with_fill(ble_dot_col))
            .draw(&mut mid);

        let mut ble_line: String<20> = String::new();
        let raw_ble = if state.ble_status.is_empty() {
            if state.ble_connected {
                "CONNECTED"
            } else if state.ble_ready {
                "ADVERTISING"
            } else {
                "STANDBY"
            }
        } else {
            state.ble_status
        };
        for ch in raw_ble.chars().take(18) {
            let _ = ble_line.push(ch);
        }
        draw_text_top(
            &mut mid,
            ble_line.as_str(),
            318,
            69,
            MonoTextStyle::new(&FONT_9X15_BOLD, ble_dot_col),
        );

        let mut crown_line: String<28> = String::new();
        let _ = write!(
            crown_line,
            "CROWN {:+}  DISP d={:+}px",
            state.crown_pos,
            state.distance_mode.disparity_px()
        );
        draw_text_top(
            &mut mid,
            crown_line.as_str(),
            318,
            91,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );

        // Right Bottom Card: Dual Battery Pack
        draw_card(&mut mid, 306, 116, 206, 64, 8, C_BORDER);
        draw_text_top(
            &mut mid,
            "DUAL POWER",
            318,
            124,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
        let mut mv_s: String<12> = String::new();
        let _ = write!(mv_s, "{}mV", state.battery_mv);
        draw_text_right(
            &mut mid,
            mv_s.as_str(),
            500,
            124,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );

        // Left battery bar
        draw_text_top(
            &mut mid,
            "L",
            318,
            140,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
        draw_progress_bar(&mut mid, 330, 141, 132, 9, state.battery_left_pct, C_BRIGHT);
        let mut lp: String<8> = String::new();
        let _ = write!(lp, "{:>3}%", state.battery_left_pct.min(100));
        draw_text_right(
            &mut mid,
            lp.as_str(),
            500,
            140,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );

        // Right battery bar
        draw_text_top(
            &mut mid,
            "R",
            318,
            158,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
        draw_progress_bar(&mut mid, 330, 159, 132, 9, state.battery_right_pct, C_TEXT);
        let mut rp: String<8> = String::new();
        let _ = write!(rp, "{:>3}%", state.battery_right_pct.min(100));
        draw_text_right(
            &mut mid,
            rp.as_str(),
            500,
            158,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
    }
}

// ============================================================================
// Page 1: Spatial IMU Horizon & Anti-Shake Demo
// ============================================================================

pub fn draw_page_imu(target: &mut StereoCanvas<'_>, state: &HudState) {
    // Left Horizon Card
    let cx = 166i32;
    let cy = 124i32;

    // Card frame & yaw compass ribbon (depth = 0 / +2)
    {
        let mut mid = target.layer(DEPTH_MID);
        draw_card(&mut mid, 26, 46, 282, 136, 10, C_BORDER);

        // Yaw compass strip along top of horizon card (y = 50..66)
        let _ = Line::new(Point::new(40, 66), Point::new(292, 66))
            .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
            .draw(&mut mid);

        let yaw = ((state.imu_yaw_deg % 360.0) + 360.0) % 360.0;
        let base_deg = (libm::floorf(yaw / 15.0) as i32) * 15;
        for step in -4..=4 {
            let mark_deg = base_deg + step * 15;
            let delta = (mark_deg as f32) - yaw;
            let px = cx + libm::roundf(delta * 1.9) as i32;
            if (44..=288).contains(&px) {
                let norm = ((mark_deg % 360) + 360) % 360;
                let major = (norm % 45) == 0;
                let _ = Line::new(
                    Point::new(px, if major { 61 } else { 63 }),
                    Point::new(px, 66),
                )
                .into_styled(PrimitiveStyle::with_stroke(
                    if major { C_TEXT } else { C_DIM },
                    1,
                ))
                .draw(&mut mid);

                let cardinal = match norm {
                    0 => Some("N"),
                    90 => Some("E"),
                    180 => Some("S"),
                    270 => Some("W"),
                    _ => None,
                };
                if let Some(ch) = cardinal {
                    draw_text_center(
                        &mut mid,
                        ch,
                        px,
                        50,
                        MonoTextStyle::new(&FONT_6X10, C_BRIGHT),
                    );
                }
            }
        }
        // Center yaw pointer triangle-tick
        let _ = Line::new(Point::new(cx, 66), Point::new(cx, 70))
            .into_styled(PrimitiveStyle::with_stroke(C_BRIGHT, 1))
            .draw(&mut mid);

        // Outer attitude ring
        let _ = Circle::new(Point::new(cx - 48, cy - 48), 96)
            .into_styled(PrimitiveStyle::with_stroke(C_BORDER, 1))
            .draw(&mut mid);

        // Artificial horizon line & pitch ladder rotated by roll, shifted by pitch
        let roll_rad = -state.imu_roll_deg.to_radians();
        let cos_r = libm::cosf(roll_rad);
        let sin_r = libm::sinf(roll_rad);
        let pitch_px = (state.imu_pitch_deg * 1.5).clamp(-34.0, 34.0);

        for &(ladder_deg, half_len, col) in &[
            (-15.0f32, 20.0f32, C_DIM),
            (0.0f32, 42.0f32, C_TEXT),
            (15.0f32, 20.0f32, C_DIM),
        ] {
            let offset_y = pitch_px - ladder_deg * 1.5;
            if libm::fabsf(offset_y) > 40.0 {
                continue;
            }
            // Clip half_len inside radius 44
            let max_half = libm::sqrtf((44.0 * 44.0 - offset_y * offset_y).max(0.0));
            let hl = half_len.min(max_half);
            if hl < 4.0 {
                continue;
            }

            // Line center shifted along rotated local Y axis (-sin_r, cos_r)
            let lcx = (cx as f32) - sin_r * offset_y;
            let lcy = (cy as f32) + cos_r * offset_y;

            let x0 = libm::roundf(lcx - cos_r * hl) as i32;
            let y0 = libm::roundf(lcy - sin_r * hl) as i32;
            let x1 = libm::roundf(lcx + cos_r * hl) as i32;
            let y1 = libm::roundf(lcy + sin_r * hl) as i32;
            let _ = Line::new(Point::new(x0, y0), Point::new(x1, y1))
                .into_styled(PrimitiveStyle::with_stroke(col, 1))
                .draw(&mut mid);
        }

        // Left & right bank angle scale ticks on horizon frame
        draw_text_top(
            &mut mid,
            "HORIZON",
            36,
            166,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
        draw_text_right(
            &mut mid,
            "6-DOF",
            298,
            166,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
    }

    // Center boresight reticle floats at foreground depth (+5) over the horizon!
    {
        let mut fg = target.layer(DEPTH_FOCAL + 1);
        let bright = PrimitiveStyle::with_stroke(C_BRIGHT, 1);
        let _ = Line::new(Point::new(cx - 18, cy), Point::new(cx - 6, cy))
            .into_styled(bright)
            .draw(&mut fg);
        let _ = Line::new(Point::new(cx + 6, cy), Point::new(cx + 18, cy))
            .into_styled(bright)
            .draw(&mut fg);
        let _ = Line::new(Point::new(cx - 6, cy), Point::new(cx, cy + 5))
            .into_styled(bright)
            .draw(&mut fg);
        let _ = Line::new(Point::new(cx + 6, cy), Point::new(cx, cy + 5))
            .into_styled(bright)
            .draw(&mut fg);
        let _ = Rectangle::new(Point::new(cx - 1, cy - 1), Size::new(3, 3))
            .into_styled(PrimitiveStyle::with_fill(C_BRIGHT))
            .draw(&mut fg);
    }

    // Right Telemetry & Anti-Shake Stabilizer Card
    {
        let mut mid = target.layer(DEPTH_MID);
        draw_card(&mut mid, 318, 46, 196, 136, 8, C_BORDER);

        draw_text_top(
            &mut mid,
            "SPATIAL IMU",
            330,
            54,
            MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
        );

        let mut p_line: String<28> = String::new();
        let _ = p_line.push_str("PITCH: ");
        fmt_signed_1dp(&mut p_line, state.imu_pitch_deg);
        let _ = p_line.push_str(" deg");
        draw_text_top(
            &mut mid,
            p_line.as_str(),
            330,
            73,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );

        let mut r_line: String<28> = String::new();
        let _ = r_line.push_str("ROLL : ");
        fmt_signed_1dp(&mut r_line, state.imu_roll_deg);
        let _ = r_line.push_str(" deg");
        draw_text_top(
            &mut mid,
            r_line.as_str(),
            330,
            85,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );

        let mut y_line: String<28> = String::new();
        let _ = y_line.push_str("YAW  : ");
        fmt_unsigned_1dp(&mut y_line, state.imu_yaw_deg);
        let _ = y_line.push_str(" deg");
        draw_text_top(
            &mut mid,
            y_line.as_str(),
            330,
            97,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );

        let _ = Line::new(Point::new(328, 111), Point::new(504, 111))
            .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
            .draw(&mut mid);

        // Anti-shake target pad (56 x 56 at 330..386, 118..174)
        let bx = 330i32;
        let by = 118i32;
        let bcx = bx + 28;
        let bcy = by + 28;
        let _ = Rectangle::new(Point::new(bx, by), Size::new(56, 56))
            .into_styled(PrimitiveStyle::with_stroke(C_BORDER, 1))
            .draw(&mut mid);
        let _ = Line::new(Point::new(bcx, by + 4), Point::new(bcx, by + 52))
            .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
            .draw(&mut mid);
        let _ = Line::new(Point::new(bx + 4, bcy), Point::new(bx + 52, bcy))
            .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
            .draw(&mut mid);

        let dot_x = bcx + (state.stabilizer_dx as i32).clamp(-22, 22);
        let dot_y = bcy + (state.stabilizer_dy as i32).clamp(-22, 22);
        let _ = Line::new(Point::new(bcx, bcy), Point::new(dot_x, dot_y))
            .into_styled(PrimitiveStyle::with_stroke(C_TEXT, 1))
            .draw(&mut mid);

        // Stabilizer readouts right of target box
        draw_text_top(
            &mut mid,
            "ANTI-SHAKE",
            396,
            118,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
        let mut dxs: String<12> = String::new();
        let _ = write!(dxs, "DX:{:+3}", state.stabilizer_dx);
        draw_text_top(
            &mut mid,
            dxs.as_str(),
            396,
            134,
            MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
        );
        let mut dys: String<12> = String::new();
        let _ = write!(dys, "DY:{:+3}", state.stabilizer_dy);
        draw_text_top(
            &mut mid,
            dys.as_str(),
            396,
            154,
            MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
        );

        // Floating vector puck on foreground depth layer (+4)
        let mut fg = mid.layer(DEPTH_FOCAL);
        let _ = Circle::new(Point::new(dot_x - 3, dot_y - 3), 7)
            .into_styled(PrimitiveStyle::with_fill(C_BRIGHT))
            .draw(&mut fg);
    }
}

// ============================================================================
// Page 2: Distance / Depth Stereo Lab
// ============================================================================

pub fn draw_page_stereo(target: &mut StereoCanvas<'_>, state: &HudState) {
    // Banner (depth = +1)
    {
        let mut hdr = target.layer(1);
        draw_text_top(
            &mut hdr,
            "STEREO DEPTH LAB",
            28,
            44,
            MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
        );
        let mut mode_s: String<32> = String::new();
        let _ = write!(
            mode_s,
            "PLANE {} (d={:+}px)",
            state.distance_mode.label(),
            state.distance_mode.disparity_px()
        );
        draw_text_right(
            &mut hdr,
            mode_s.as_str(),
            512,
            47,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
    }

    // Layer 0: FAR background plane (relative depth = 0 px)
    {
        let mut l0 = target.layer(0);
        draw_card(&mut l0, 26, 66, 152, 92, 8, C_BORDER);
        draw_text_top(
            &mut l0,
            "L0 - FAR PLANE",
            38,
            76,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
        draw_text_top(
            &mut l0,
            "5.0 m",
            38,
            94,
            MonoTextStyle::new(&FONT_10X20, C_DIM),
        );
        draw_text_top(
            &mut l0,
            "REL SHIFT:  0 px",
            38,
            122,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
        draw_text_top(
            &mut l0,
            "BACKGROUND LAYER",
            38,
            138,
            MonoTextStyle::new(&FONT_6X10, C_BORDER),
        );
    }

    // Layer 1: MID HUD plane (relative depth = +3 px -> 6 px L-R separation)
    {
        let mut l1 = target.layer(3);
        draw_card(&mut l1, 194, 66, 152, 92, 8, C_TEXT);
        draw_text_top(
            &mut l1,
            "L1 - MID PLANE",
            206,
            76,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
        draw_text_top(
            &mut l1,
            "2.5 m",
            206,
            94,
            MonoTextStyle::new(&FONT_10X20, C_TEXT),
        );
        draw_text_top(
            &mut l1,
            "REL SHIFT: +3 px",
            206,
            122,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
        draw_text_top(
            &mut l1,
            "STANDARD HUD",
            206,
            138,
            MonoTextStyle::new(&FONT_6X10, C_DIM),
        );
    }

    // Layer 2: NEAR focal pop-out card (relative depth = +6 px -> 12 px L-R separation!)
    {
        let mut l2 = target.layer(6);
        draw_card(&mut l2, 362, 66, 152, 92, 8, C_BRIGHT);
        draw_corner_brackets(&mut l2, 362, 66, 152, 92, 10, C_BRIGHT);
        draw_text_top(
            &mut l2,
            "L2 - FOCAL POP",
            374,
            76,
            MonoTextStyle::new(&FONT_6X10, C_BRIGHT),
        );
        draw_text_top(
            &mut l2,
            "1.5 m",
            374,
            94,
            MonoTextStyle::new(&FONT_10X20, C_BRIGHT),
        );
        draw_text_top(
            &mut l2,
            "REL SHIFT: +6 px",
            374,
            122,
            MonoTextStyle::new(&FONT_6X10, C_BRIGHT),
        );
        draw_text_top(
            &mut l2,
            "FOREGROUND CARD",
            374,
            138,
            MonoTextStyle::new(&FONT_6X10, C_TEXT),
        );
    }

    // Preset selector bar highlighting the active DistancePreset (depth = +2)
    {
        let mut bar = target.layer(DEPTH_MID);
        let is_far = matches!(state.distance_mode, DistancePreset::Far);
        let is_med = matches!(state.distance_mode, DistancePreset::Medium);
        let is_near = matches!(state.distance_mode, DistancePreset::Near);
        let is_cust = matches!(state.distance_mode, DistancePreset::Custom(_));

        draw_pill(
            &mut bar,
            Rectangle::new(Point::new(26, 166), Size::new(114, 16)),
            "FAR 5.0m (0)",
            is_far,
            if is_far { C_BRIGHT } else { C_BORDER },
        );
        draw_pill(
            &mut bar,
            Rectangle::new(Point::new(152, 166), Size::new(114, 16)),
            "MED 2.5m (+4)",
            is_med,
            if is_med { C_BRIGHT } else { C_BORDER },
        );
        draw_pill(
            &mut bar,
            Rectangle::new(Point::new(278, 166), Size::new(114, 16)),
            "NEAR 1.5m (+10)",
            is_near,
            if is_near { C_BRIGHT } else { C_BORDER },
        );
        draw_pill(
            &mut bar,
            Rectangle::new(Point::new(404, 166), Size::new(110, 16)),
            "CUSTOM",
            is_cust,
            if is_cust { C_BRIGHT } else { C_BORDER },
        );
    }
}

// ============================================================================
// Page 3: System & Sensors Diagnostics
// ============================================================================

pub fn draw_page_diag(target: &mut StereoCanvas<'_>, state: &HudState) {
    let mut mid = target.layer(DEPTH_MID);

    // Left Card: System & Power
    draw_card(&mut mid, 26, 46, 236, 136, 8, C_BORDER);
    draw_text_top(
        &mut mid,
        "SYSTEM & POWER",
        38,
        54,
        MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
    );
    let _ = Line::new(Point::new(36, 72), Point::new(252, 72))
        .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
        .draw(&mut mid);

    let text_style = MonoTextStyle::new(&FONT_6X10, C_TEXT);
    let dim_style = MonoTextStyle::new(&FONT_6X10, C_DIM);

    draw_text_top(&mut mid, "SOC  : BEST1700 CM55", 38, 76, text_style);

    let mut gpu_s: String<36> = String::new();
    if state.gpu_hw {
        let _ = write!(gpu_s, "GPU  : GC265 {}MHz [HW]", state.gpu_freq_mhz);
        draw_text_top(&mut mid, gpu_s.as_str(), 38, 90, text_style);
    } else {
        draw_text_top(&mut mid, "GPU  : CPU FALLBACK", 38, 90, dim_style);
    }

    draw_text_top(&mut mid, "DISP : IV654DSF 540x220 G4", 38, 104, text_style);

    let mut batt_s: String<36> = String::new();
    let _ = write!(
        batt_s,
        "BATT : {}mV L:{}% R:{}%",
        state.battery_mv,
        state.battery_left_pct.min(100),
        state.battery_right_pct.min(100)
    );
    draw_text_top(&mut mid, batt_s.as_str(), 38, 118, text_style);

    let mut ble_s: String<36> = String::new();
    let _ = write!(
        ble_s,
        "BLE  : {}/{} ",
        if state.ble_ready { "RDY" } else { "OFF" },
        if state.ble_connected { "CONN" } else { "IDLE" }
    );
    for ch in state.ble_status.chars().take(12) {
        let _ = ble_s.push(ch);
    }
    draw_text_top(&mut mid, ble_s.as_str(), 38, 132, text_style);

    let mut rtc_s: String<36> = String::new();
    let _ = write!(
        rtc_s,
        "RTC  : {:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        state.year,
        state.month.clamp(1, 12),
        state.day.clamp(1, 31),
        state.hour.min(23),
        state.minute.min(59),
        state.second.min(59),
    );
    draw_text_top(&mut mid, rtc_s.as_str(), 38, 146, text_style);

    let mut dist_s: String<36> = String::new();
    let _ = write!(
        dist_s,
        "OPTIC: {} (d={:+}px)",
        state.distance_mode.label(),
        state.distance_mode.disparity_px()
    );
    draw_text_top(&mut mid, dist_s.as_str(), 38, 160, dim_style);

    // Right Card: Sensors & Input
    draw_card(&mut mid, 276, 46, 238, 136, 8, C_BORDER);
    draw_text_top(
        &mut mid,
        "SENSORS & INPUT",
        288,
        54,
        MonoTextStyle::new(&FONT_9X15_BOLD, C_BRIGHT),
    );
    let _ = Line::new(Point::new(286, 72), Point::new(504, 72))
        .into_styled(PrimitiveStyle::with_stroke(C_FAINT, 1))
        .draw(&mut mid);

    let temple_str = if state.temple_open {
        "TEMPLE: OPEN (ACTIVE)"
    } else {
        "TEMPLE: FOLDED (SLEEP)"
    };
    draw_text_top(
        &mut mid,
        temple_str,
        288,
        78,
        MonoTextStyle::new(
            &FONT_6X10,
            if state.temple_open { C_BRIGHT } else { C_DIM },
        ),
    );

    let mut lux_s: String<24> = String::new();
    let _ = write!(lux_s, "LIGHT : {:>4} lux", state.light_lux);
    draw_text_top(&mut mid, lux_s.as_str(), 288, 94, text_style);
    let lux_pct = ((state.light_lux.min(1000) as u32) * 100 / 1000) as u8;
    draw_progress_bar(&mut mid, 396, 95, 106, 8, lux_pct, C_TEXT);

    let mut crown_s: String<32> = String::new();
    let _ = write!(
        crown_s,
        "CROWN : pos={:+}  page={}/{}",
        state.crown_pos,
        (state.active_page % crate::PAGE_COUNT) + 1,
        crate::PAGE_COUNT
    );
    draw_text_top(&mut mid, crown_s.as_str(), 288, 110, text_style);

    let mut pr_s: String<36> = String::new();
    let _ = pr_s.push_str("IMU P : ");
    fmt_signed_1dp(&mut pr_s, state.imu_pitch_deg);
    let _ = pr_s.push_str("  R: ");
    fmt_signed_1dp(&mut pr_s, state.imu_roll_deg);
    draw_text_top(&mut mid, pr_s.as_str(), 288, 126, text_style);

    let mut yaw_s: String<32> = String::new();
    let _ = yaw_s.push_str("IMU Y : ");
    fmt_unsigned_1dp(&mut yaw_s, state.imu_yaw_deg);
    let _ = yaw_s.push_str(" deg");
    draw_text_top(&mut mid, yaw_s.as_str(), 288, 142, text_style);

    let mut stab_s: String<32> = String::new();
    let _ = write!(
        stab_s,
        "STAB  : dx={:+}  dy={:+} px",
        state.stabilizer_dx, state.stabilizer_dy
    );
    draw_text_top(&mut mid, stab_s.as_str(), 288, 158, dim_style);
}
