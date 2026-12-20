//! Built-in Shanghai `"复兴中路"` 3D city preview scene for offline / simulator / cold-start use.
//!
//! Automatically active until the first live `NavMessage` arrives from the Android Companion App
//! (`ArtSeek` Amap collector), smoothly advancing buildings, route turn distance, and POIs
//! (`全家便利店`, `星巴克`) at 60 fps.

use core::f32::consts::FRAC_PI_2;

use heapless::{String, Vec};
use libm::{cosf, roundf, sinf};
use orange_anim::clamp;
use orange_protocol::nav::{
    BuildingFootprint, Maneuver, NavDisplayMode, NavSummary, NavVectorFrame, PoiLabel, RoutePoint,
};

use crate::format::push_str_trunc;

/// Smooth demo forward speed in meters per second (`2.8 m/s` ≈ brisk urban glide).
pub const DEMO_SPEED_MS: f32 = 2.8;

/// Demo cycle duration in seconds before looping cleanly back to `200 m`.
const DEMO_CYCLE_S: f32 = 60.0;

/// Distance spacing between repeating avenue blocks in decimeters (`15.0 m`).
const BLOCK_SPACING_DM: f32 = 150.0;

/// Build a fixed-capacity `heapless::String` safely in `no_std`.
fn make_str<const N: usize>(s: &str) -> String<N> {
    let mut out = String::new();
    push_str_trunc(&mut out, s);
    out
}

/// Construct the initial Shanghai `"复兴中路"` navigation summary (`200米`, `1.4公里`, `3分钟`).
pub fn build_demo_summary(elapsed_s: f32, mode: NavDisplayMode) -> NavSummary {
    let t = if elapsed_s.is_finite() && elapsed_s >= 0.0 {
        elapsed_s % DEMO_CYCLE_S
    } else {
        0.0
    };

    // Advance from 200 m smoothly down to 25 m (crossing the 80 m near-junction threshold).
    let traveled_m = t * DEMO_SPEED_MS;
    let dist_to_turn_m = roundf(clamp(200.0 - traveled_m, 25.0, 200.0)) as u32;
    let remaining_m = roundf(clamp(1400.0 - traveled_m, 1225.0, 1400.0)) as u32;
    let remaining_min = ((remaining_m + 399) / 450).max(1) as u16;
    let near_junction = dist_to_turn_m <= 80;

    NavSummary {
        maneuver: Maneuver::TurnRight,
        dist_to_turn_m,
        remaining_m,
        remaining_min,
        near_junction,
        mode,
        road_name: make_str("复兴中路"),
        eta_text: make_str("18:50 到达"),
    }
}

/// Construct the deterministic 3D Shanghai `"复兴中路"` vector city frame at `elapsed_s`.
pub fn build_demo_vector_frame(elapsed_s: f32, seq: u16) -> NavVectorFrame {
    let t = if elapsed_s.is_finite() && elapsed_s >= 0.0 {
        elapsed_s % DEMO_CYCLE_S
    } else {
        0.0
    };

    let traveled_m = t * DEMO_SPEED_MS;
    let dist_to_turn_m = clamp(200.0 - traveled_m, 25.0, 200.0);

    // Map approaching turn distance into a dramatic visible intersection distance in [18 m, 44 m].
    let turn_z_m = clamp(18.0 + (dist_to_turn_m - 25.0) * (26.0 / 175.0), 18.0, 44.0);
    let turn_z_dm = turn_z_m * 10.0;

    // Subtle sinusoidal heading micro-sway for organic road presence.
    let heading_cdeg = roundf(sinf(t * 0.45) * 180.0) as i16;
    let speed_cms = roundf(DEMO_SPEED_MS * 100.0) as u16;

    // --- 1. Glowing right-turn route polyline (16 vertices, smooth corner arc) ---
    let mut route = Vec::new();
    let corner_r_dm = 58.0f32;
    let straight_end_dm = (turn_z_dm - corner_r_dm).max(60.0);

    // Straight stem from slightly behind ego up to corner entry (7 points)
    for i in 0..7 {
        let frac = (i as f32) / 6.0;
        let z_dm = -15.0 + frac * (straight_end_dm + 15.0);
        let _ = route.push(RoutePoint {
            x_dm: 0,
            z_dm: roundf(z_dm) as i16,
        });
    }

    // Smooth 90-degree circular right-turn fillet (5 points)
    for i in 1..=5 {
        let ang = ((i as f32) / 5.0) * FRAC_PI_2;
        let x_dm = corner_r_dm * (1.0 - cosf(ang));
        let z_dm = straight_end_dm + corner_r_dm * sinf(ang);
        let _ = route.push(RoutePoint {
            x_dm: roundf(x_dm) as i16,
            z_dm: roundf(z_dm) as i16,
        });
    }

    // Outgoing cross-street leg sweeping dramatically right (+X) along 复兴中路 (4 points)
    for i in 1..=4 {
        let x_dm = corner_r_dm + (i as f32) * 92.0;
        let _ = route.push(RoutePoint {
            x_dm: roundf(x_dm) as i16,
            z_dm: roundf(turn_z_dm) as i16,
        });
    }

    // --- 2. Extruded 3D Shanghai street canyon buildings (up to 18 buildings <= MAX_BUILDINGS) ---
    let mut buildings = Vec::new();
    let scroll_dm = (traveled_m * 10.0) % BLOCK_SPACING_DM;

    // Stepped urban height & footprint profiles (mix of sleek podiums and taller mid-ground towers)
    let left_profiles: [(i16, u16, u16, u16); 5] = [
        (-116, 74, 60, 145),
        (-122, 82, 68, 235),
        (-114, 70, 58, 130),
        (-128, 88, 70, 290),
        (-120, 78, 64, 195),
    ];
    let right_profiles: [(i16, u16, u16, u16); 5] = [
        (116, 72, 58, 145),
        (122, 80, 66, 190),
        (114, 68, 58, 135),
        (126, 84, 68, 225),
        (120, 76, 62, 180),
    ];

    for i in 0..5 {
        let base_z = 38.0 + (i as f32) * BLOCK_SPACING_DM - scroll_dm;
        if (12.0..=760.0).contains(&base_z) {
            let (cx, w, d, h) = left_profiles[i];
            let _ = buildings.push(BuildingFootprint {
                cx_dm: cx,
                cz_dm: roundf(base_z) as i16,
                w_dm: w,
                d_dm: d,
                h_dm: h,
                yaw_cdeg: 0,
            });
        }

        // Right-side buildings leave a clean opening around the right-turn intersection!
        let rz = base_z + 24.0;
        let in_turn_gap = libm::fabsf(rz - turn_z_dm) < 92.0;
        if !in_turn_gap && (16.0..=760.0).contains(&rz) {
            let (cx, w, d, h) = right_profiles[i];
            let _ = buildings.push(BuildingFootprint {
                cx_dm: cx,
                cz_dm: roundf(rz) as i16,
                w_dm: w,
                d_dm: d,
                h_dm: h,
                yaw_cdeg: 0,
            });
        }
    }

    // Far skyline blocks across the intersection & framing the right-turn avenue
    let far_z = turn_z_dm + 114.0;
    let skyline: [(i16, i16, u16, u16, u16, i16); 5] = [
        (-102, roundf(far_z + 14.0) as i16, 86, 66, 275, 0),
        (14, roundf(far_z + 22.0) as i16, 92, 68, 320, 500),
        (142, roundf(far_z + 12.0) as i16, 84, 64, 245, 0),
        (252, roundf(far_z + 10.0) as i16, 82, 64, 215, 0),
        // Corner landmark flanking the near-right side of the outgoing cross street
        (214, roundf((turn_z_dm - 112.0).max(95.0)) as i16, 78, 62, 205, -350),
    ];
    for &(cx_dm, cz_dm, w_dm, d_dm, h_dm, yaw_cdeg) in &skyline {
        if (40..=860).contains(&cz_dm) {
            let _ = buildings.push(BuildingFootprint {
                cx_dm,
                cz_dm,
                w_dm,
                d_dm,
                h_dm,
                yaw_cdeg,
            });
        }
    }

    // Outer left & right mid-ground towers for balanced wide-FOV urban canyon depth
    for i in 0..2 {
        let z = 165.0 + (i as f32) * 235.0 - scroll_dm * 0.7;
        let _ = buildings.push(BuildingFootprint {
            cx_dm: -222,
            cz_dm: roundf(z) as i16,
            w_dm: 80,
            d_dm: 68,
            h_dm: 255 + (i as u16) * 50,
            yaw_cdeg: 0,
        });
    }
    let outer_right_z = 148.0 - scroll_dm * 0.65;
    if outer_right_z >= 55.0 && libm::fabsf(outer_right_z - turn_z_dm) >= 98.0 {
        let _ = buildings.push(BuildingFootprint {
            cx_dm: 224,
            cz_dm: roundf(outer_right_z) as i16,
            w_dm: 78,
            d_dm: 66,
            h_dm: 185,
            yaw_cdeg: 300,
        });
    }

    // --- 3. Floating Chinese POI markers (`全家便利店`, `星巴克`) ---
    // Positioned cleanly in open street-canyon air below the outgoing right-turn horizon leg
    // and clear of foreground building roof rims.
    let mut pois = Vec::new();
    let poi_right_z = clamp(turn_z_dm - 270.0, 82.0, 175.0);
    let poi_left_z = clamp(turn_z_dm - 215.0, 96.0, 220.0);
    let _ = pois.push(PoiLabel {
        x_dm: 62,
        z_dm: roundf(poi_right_z) as i16,
        name: make_str("全家便利店"),
    });
    let _ = pois.push(PoiLabel {
        x_dm: -64,
        z_dm: roundf(poi_left_z) as i16,
        name: make_str("星巴克"),
    });

    NavVectorFrame {
        seq,
        heading_cdeg,
        speed_cms,
        route,
        buildings,
        pois,
    }
}
