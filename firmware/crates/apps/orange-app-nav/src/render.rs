//! Dual-mode optical rendering pipelines for `orange-app-nav`:
//! - [`render_immersive_3d`]: GC265 word-budgeted 3D perspective city (4-tier architectural LOD),
//!   seamless depth-sorted glowing route ribbon with forward-gliding directional chevrons,
//!   vanishing-point road corridor curbs, intersection turn beacon, floating POI diamond markers
//!   + Chinese labels, glowing ego delta, soft edge fade, focal turn header, and bottom ETA bar.
//! - [`render_lite`]: ultra-transparent Light-Disturbance (轻打扰) HUD leaving >90% FOV open
//!   with a single bottom line and snappy slide-down junction turn banner.
//! - [`render_idle`]: calm zero-motion end-of-navigation indicator.

use core::f32::consts::PI;

use orange_anim::{clamp, clamp01, lerp, smoothstep};
use orange_app_sdk::SystemSnapshot;
use orange_icons::Icon;
use orange_protocol::nav::{
    MAX_BUILDINGS, MAX_POIS, MAX_ROUTE_POINTS, Maneuver, NavSummary, NavVectorFrame,
};
use orange_ui::{
    RectF, RenderBackend, StereoPainter, TextAlign, VIEWPORT_CX, VIEWPORT_W, VisualProps, depth,
    luma,
};

use crate::format::{
    format_battery_pct, format_corner_clock, format_dist_zh, format_eta_line, format_instruction,
    format_lite_line, glasses_battery_pct, maneuver_icon,
};
use crate::proj::{
    Camera3D, FOG_END_M, ProjectedBox, sort_boxes_back_to_front, transform_ego_xz,
};

/// Maximum raw subdivided route points collected on the stack before screen-space decimation.
const MAX_RAW_ROUTE_PTS: usize = 40;

/// Maximum projected route centerline vertices kept after screen-space decimation (`<= 10` segments).
const MAX_DECIMATED_ROUTE_VERTS: usize = 11;

/// Maximum depth-sorted outer ribbon strips emitted (`far -> mid -> near`).
const MAX_ROUTE_OUTER_STRIPS: usize = 3;

/// Maximum depth-sorted core spine strips emitted (`far -> near`).
const MAX_ROUTE_CORE_STRIPS: usize = 2;

/// Target maximum world span (meters) before adding an intermediate route depth breakpoint.
const ROUTE_SUBDIV_SPAN_M: f32 = 15.0;

/// Maximum extruded 3D buildings rendered per eye (nearest in frustum, painter-sorted back-to-front).
const MAX_RENDERED_BUILDINGS: usize = 12;

/// Maximum non-overlapping POI callouts rendered simultaneously on the `540 × 220` waveguide.
const MAX_RENDERED_POIS: usize = 3;

/// Floating height (meters) of POI diamond markers above the ground plane.
const POI_FLOAT_Y_M: f32 = 4.2;

/// Bottom screen-Y cutoff for the glowing route ribbon and road curbs so ground geometry emanates
/// cleanly from the ego arrow (`cy = 178`) without bleeding behind the bottom ETA bar (`y = 207`).
const ROUTE_MAX_SCREEN_Y: f32 = 184.0;

/// Screen-space `(sx, sy, z_cam)` endpoint of a bottom-clipped 3D line segment.
type ClippedSeg = ((f32, f32, f32), (f32, f32, f32));

/// Clip a projected screen-space segment to `sy <= max_y` so route & curb geometry never bleeds
/// into the bottom ETA typography band.
#[inline]
fn clip_segment_bottom_y(
    x0: f32,
    y0: f32,
    z0: f32,
    x1: f32,
    y1: f32,
    z1: f32,
    max_y: f32,
) -> Option<ClippedSeg> {
    if y0 > max_y && y1 > max_y {
        return None;
    }
    if y0 <= max_y && y1 <= max_y {
        return Some(((x0, y0, z0), (x1, y1, z1)));
    }
    let dy = y1 - y0;
    if libm::fabsf(dy) <= 1e-5 {
        return None;
    }
    let t = clamp01((max_y - y0) / dy);
    let cx = lerp(x0, x1, t);
    let cz = lerp(z0, z1, t);
    if y0 > max_y {
        Some(((cx, max_y, cz), (x1, y1, z1)))
    } else {
        Some(((x0, y0, z0), (cx, max_y, cz)))
    }
}

/// Perpendicular distance from point `p` to chord `(a, b)` in screen pixels.
#[inline]
fn point_to_chord_dist(p: (f32, f32), a: (f32, f32), b: (f32, f32)) -> f32 {
    let dx = b.0 - a.0;
    let dy = b.1 - a.1;
    let len = libm::hypotf(dx, dy);
    if len <= 1e-4 {
        return libm::hypotf(p.0 - a.0, p.1 - a.1);
    }
    libm::fabsf(dy * p.0 - dx * p.1 + b.0 * a.1 - b.1 * a.0) / len
}

/// Emit a continuous miter-joined polygon ribbon (`fill_poly`) along `pts[0..n]` (`2 <= n <= 16`)
/// with uniform half-width `half_w`. Uses clamped miter joins (`<= 1.65×`) so corners are crisp
/// with zero round-cap command bloat and zero joint overlap dots.
fn fill_mitered_strip_const_w<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    pts: &[(f32, f32)],
    half_w: f32,
    luma: u8,
    alpha: u8,
) {
    let n = pts.len().min(16);
    if n < 2 || alpha == 0 || !half_w.is_finite() || half_w <= 0.05 {
        return;
    }
    let mut seg_n = [(0.0f32, -1.0f32); 15];
    let mut any_valid = false;
    let mut last_valid = (0.0f32, -1.0f32);
    for k in 0..(n - 1) {
        let dx = pts[k + 1].0 - pts[k].0;
        let dy = pts[k + 1].1 - pts[k].1;
        let len = libm::hypotf(dx, dy);
        if len > 1e-3 {
            let nrm = (-dy / len, dx / len);
            seg_n[k] = nrm;
            last_valid = nrm;
            any_valid = true;
        } else {
            seg_n[k] = last_valid;
        }
    }
    if !any_valid {
        return;
    }

    let mut poly = [(0.0f32, 0.0f32); 32];
    for i in 0..n {
        let (mx, my, scale) = if i == 0 {
            (seg_n[0].0, seg_n[0].1, 1.0)
        } else if i == n - 1 {
            (seg_n[n - 2].0, seg_n[n - 2].1, 1.0)
        } else {
            let ax = seg_n[i - 1].0 + seg_n[i].0;
            let ay = seg_n[i - 1].1 + seg_n[i].1;
            let alen = libm::hypotf(ax, ay);
            if alen < 0.25 {
                (seg_n[i].0, seg_n[i].1, 1.0)
            } else {
                let ux = ax / alen;
                let uy = ay / alen;
                let cos_half = (ux * seg_n[i].0 + uy * seg_n[i].1).max(0.45);
                (ux, uy, clamp(1.0 / cos_half, 1.0, 1.65))
            }
        };
        let hw = half_w * scale;
        poly[i] = (pts[i].0 + mx * hw, pts[i].1 + my * hw);
        poly[2 * n - 1 - i] = (pts[i].0 - mx * hw, pts[i].1 - my * hw);
    }

    painter.fill_poly(&poly[..(2 * n)], luma, alpha);
}

/// Snapshots of animated visual parameters passed into render functions.
#[derive(Debug, Clone, Copy)]
pub struct NavRenderParams {
    /// Nonlinear mode morph factor (`0.0` = map view, `1.0` = pure `Lite`).
    pub mode_morph: f32,
    /// Nonlinear 3D <-> 2D map morph factor (`0.0` = `Immersive3D`, `1.0` = `Map2D`).
    pub map_2d_morph: f32,
    /// Lite near-junction banner spring value (`0.0` hidden at `y = -44`, `1.0` visible at `y = 18`).
    pub banner_t: f32,
    /// Smoothed ego forward interpolation offset (meters) between BLE vector updates.
    pub ego_dz_m: f32,
    /// Smoothed residual heading interpolation (radians) between BLE vector updates.
    pub ego_yaw_rad: f32,
    /// Smoothed head IMU yaw parallax angle (degrees).
    pub head_yaw_deg: f32,
    /// Subtle continuous forward energy pulse phase `[0.0, 1.0)` along the glowing route.
    pub route_pulse_phase: f32,
    /// Explicit stereoscopic eye sign (`+1.0` Left, `-1.0` Right, `0.0` use backend `set_depth`).
    pub eye_sign: f32,
    /// Whether ego is currently moving (for animated route flow chevrons).
    pub is_moving: bool,
}

/// Render the `Immersive3D` 3D architectural city, seamless glowing route ribbon, turn beacon,
/// POIs, ego arrow, edge fade, elevated turn header, and bottom ETA bar.
pub fn render_immersive_3d<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    summary: &NavSummary,
    frame: &NavVectorFrame,
    sys: &SystemSnapshot,
    params: &NavRenderParams,
) {
    let m = clamp01(params.mode_morph);
    let m2d = clamp01(params.map_2d_morph);
    let imm_alpha = (1.0 - smoothstep(0.0, 0.72, m)) * (1.0 - smoothstep(0.0, 0.72, m2d));
    if imm_alpha <= 0.01 {
        return;
    }

    let use_backend_depth = libm::fabsf(params.eye_sign) <= 1e-4;
    let cam = Camera3D::chase_cam(params.head_yaw_deg, params.eye_sign, sys.parallax_scale());

    // Gentle pull-back zoom & depth recession during 3D -> Lite morph.
    let world_scale = lerp(1.0, 0.94, m);
    let world_layer =
        VisualProps::scaled_around(VIEWPORT_CX, 126.0, world_scale).with_opacity(imm_alpha);

    painter.with_layer(world_layer, |p| {
        // 1. True 3D Extruded Perspective City with 4-tier GC265 architectural LOD (back-to-front).
        draw_3d_buildings(
            p,
            &cam,
            frame,
            params.ego_dz_m,
            params.ego_yaw_rad,
            use_backend_depth,
            imm_alpha,
        );

        // 3. Seamless Depth-Sorted Glowing Route Ribbon + 3 Forward-Gliding Chevron Arrowheads.
        draw_glowing_route(
            p,
            &cam,
            frame,
            params.ego_dz_m,
            params.ego_yaw_rad,
            params.route_pulse_phase,
            params.is_moving,
            use_backend_depth,
            imm_alpha,
        );

        // 4. Upcoming Intersection Turn Beacon (subtle vertical light pillar + hovering chevron).
        draw_turn_beacon(
            p,
            &cam,
            summary,
            frame,
            params.ego_dz_m,
            params.ego_yaw_rad,
            use_backend_depth,
            imm_alpha,
        );

        // 5. Floating POI Diamond Markers + Chinese Labels (collision-culled, nearest-first).
        draw_pois(
            p,
            &cam,
            frame,
            params.ego_dz_m,
            params.ego_yaw_rad,
            use_backend_depth,
            imm_alpha,
        );

        // 6. Crisp Bottom Ego Delta Arrow rotated by -head_yaw so forward route direction stays clear.
        draw_ego_arrow(
            p,
            frame,
            params.ego_yaw_rad,
            params.head_yaw_deg,
            use_backend_depth,
            imm_alpha,
        );
    });

    // 7. Soft horizon & border waveguide fade BEFORE crisp foreground HUD typography!
    // Exact (30.0, 30.0, 64.0, 24.0) in settled Immersive3D (`imm_alpha == 1.0`) so distant
    // 3D building silhouettes melt smoothly into open sky well below the top turn header.
    if imm_alpha > 0.04 {
        painter.apply_edge_fade(
            30.0 * imm_alpha,
            30.0 * imm_alpha,
            64.0 * imm_alpha,
            24.0 * imm_alpha,
        );
    }

    // 8. Quiet top-corner clock & battery whispers on `depth::CHROME` (drawn AFTER edge fade,
    // fading out smoothly when morphing to Lite or if the centered turn header is wide).
    let header_w = measure_top_focal_turn_header_width(painter, summary);
    draw_corner_status_whispers(painter, sys, header_w, m);

    // 9. Top Focal Turn Guidance on `depth::ELEVATED` (glides subtly up during 3D -> Lite morph).
    let header_dy = -14.0 * smoothstep(0.0, 0.75, m);
    let header_props = VisualProps::IDENTITY
        .with_depth(depth::ELEVATED)
        .with_offset(0.0, header_dy)
        .with_opacity(imm_alpha);
    painter.with_layer(header_props, |p| {
        draw_top_focal_turn_header(p, summary);
        draw_drone_compass_hud(p, frame.heading_cdeg, params.head_yaw_deg);
    });

    // 10. Bottom ETA line on `depth::SURFACE` (`"18:50 到达 · 1.4公里 · 3分钟"`).
    let eta_props = VisualProps::IDENTITY
        .with_depth(depth::SURFACE)
        .with_opacity(imm_alpha);
    painter.with_layer(eta_props, |p| {
        let eta_line = format_eta_line(summary, sys);
        p.draw_text(
            eta_line.as_str(),
            VIEWPORT_CX,
            207.0,
            13,
            luma::TEXT,
            225,
            TextAlign::Center,
        );
    });
}

/// Exhaustive visible vertical wall topology of a convex 3D box viewed from outside.
#[derive(Clone, Copy)]
enum VisibleWalls {
    None,
    /// Single visible wall `a` spanning corners `(a, (a+1)&3)`.
    One(usize),
    /// Two adjacent visible walls `a` and `b = (a+1)&3`, sharing front corner `b`
    /// along cyclic corner chain `(a, b, (b+1)&3)`.
    Two(usize, usize),
}

#[inline]
fn classify_visible_walls(wall_visible: &[bool; 4]) -> VisibleWalls {
    for a in 0..4 {
        let b = (a + 1) & 3;
        if wall_visible[a] && wall_visible[b] {
            return VisibleWalls::Two(a, b);
        }
    }
    for (a, &vis) in wall_visible.iter().enumerate() {
        if vis {
            return VisibleWalls::One(a);
        }
    }
    VisibleWalls::None
}

/// Render extruded 3D buildings in strict back-to-front painter's order, capped to the nearest
/// `MAX_RENDERED_BUILDINGS` in frustum with 4-tier architectural LOD (zero `round_caps=true`).
fn draw_3d_buildings<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cam: &Camera3D,
    frame: &NavVectorFrame,
    ego_dz_m: f32,
    ego_yaw_rad: f32,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    let mut boxes = [ProjectedBox {
        corners: [(0.0, 0.0); 8],
        center_z_cam: 0.0,
        near_z_cam: 0.0,
        wall_visible: [false; 4],
        wall_shade: [0.0; 4],
        roof_visible: false,
        fog_01: 0.0,
        stereo_depth_px: 0.0,
    }; MAX_BUILDINGS];
    let mut count = 0usize;

    for b in frame.buildings.iter() {
        if count >= MAX_BUILDINGS {
            break;
        }
        if let Some(pb) = cam.project_building(b, ego_dz_m, ego_yaw_rad) {
            boxes[count] = pb;
            count += 1;
        }
    }

    if count == 0 {
        return;
    }

    // Sort strictly back-to-front (largest `center_z_cam` first), then keep the nearest
    // `MAX_RENDERED_BUILDINGS` slice — preserving exact back-to-front painter order!
    sort_boxes_back_to_front(&mut boxes[..count]);
    let start = count.saturating_sub(MAX_RENDERED_BUILDINGS);
    let visible = &boxes[start..count];
    let vis_len = visible.len();

    for (idx, pb) in visible.iter().enumerate() {
        let rank_from_front = (vis_len - 1) - idx;
        let fog = pb.fog_01;
        let d_px = if use_backend_depth {
            pb.stereo_depth_px * depth_scale
        } else {
            0.0
        };
        let c = &pb.corners;
        let walls = classify_visible_walls(&pb.wall_visible);
        let edge_w_scale = clamp(32.0 / pb.center_z_cam.max(12.0), 0.72, 1.25);
        let prox = clamp01(1.0 - (pb.center_z_cam - 22.0) / 52.0);

        painter.with_abs_depth(d_px, |p| {
            // --- Tier 2: Distant atmospheric skyline (`rank >= 6` or `z > 82m`) ---
            // Single 6-vertex extruded prism silhouette (60w, atmospheric perspective!).
            if pb.center_z_cam > 82.0 || rank_from_front >= 6 {
                let sil_alpha = luma::scale_alpha(96, fog);
                let sil_luma = luma::lerp_luma(22, 34, prox);
                match walls {
                    VisibleWalls::Two(a, b) => {
                        let d = (b + 1) & 3;
                        if pb.roof_visible {
                            let back = (d + 1) & 3;
                            let hull = [c[a], c[b], c[d], c[d + 4], c[back + 4], c[a + 4]];
                            p.fill_poly(&hull, sil_luma, sil_alpha);
                        } else {
                            let body = [c[a], c[b], c[d], c[d + 4], c[b + 4], c[a + 4]];
                            p.fill_poly(&body, sil_luma.saturating_sub(4), sil_alpha);
                        }
                    }
                    VisibleWalls::One(a) => {
                        let b = (a + 1) & 3;
                        if pb.roof_visible {
                            let c2 = (b + 1) & 3;
                            let c3 = (c2 + 1) & 3;
                            let hull = [c[a], c[b], c[b + 4], c[c2 + 4], c[c3 + 4], c[a + 4]];
                            p.fill_poly(&hull, sil_luma, sil_alpha);
                        } else {
                            let quad = [c[a], c[b], c[b + 4], c[a + 4]];
                            p.fill_poly(&quad, sil_luma.saturating_sub(4), sil_alpha);
                        }
                    }
                    VisibleWalls::None => {
                        if pb.roof_visible {
                            let roof = [c[4], c[5], c[6], c[7]];
                            p.fill_poly(&roof, 24, sil_alpha);
                        }
                    }
                }
                return;
            }

            // --- Tier 0 (`rank < 2`) & Tier 1 (`2 <= rank < 6`): Crisp 3D Architectural Volumes ---
            // Restrained dark-emerald architectural volumes so the bright route ribbon and
            // knockout POI shop plates stand out effortlessly without visual clutter.
            let is_hero = rank_from_front < 2 && pb.center_z_cam <= 64.0;
            let split_walls = rank_from_front < 4 && pb.center_z_cam <= 74.0;
            let wall_prox_gain = lerp(0.82, 1.0, prox);

            if split_walls {
                match walls {
                    VisibleWalls::Two(a, b) => {
                        let a_is_front = pb.wall_shade[a] >= pb.wall_shade[b];
                        for (wall_idx, is_front) in [(a, a_is_front), (b, !a_is_front)] {
                            let j = (wall_idx + 1) & 3;
                            let quad = [c[wall_idx], c[j], c[j + 4], c[wall_idx + 4]];
                            let shade = pb.wall_shade[wall_idx];
                            let (fill_luma, base_alpha) = if is_front {
                                (
                                    luma::lerp_luma(40, 60, prox * 0.65 + shade * 0.35),
                                    185u8,
                                )
                            } else {
                                (
                                    luma::lerp_luma(24, 38, prox * 0.55 + shade * 0.45),
                                    165u8,
                                )
                            };
                            let fill_alpha = luma::scale_alpha(base_alpha, fog * wall_prox_gain);
                            p.fill_poly(&quad, fill_luma, fill_alpha);
                        }
                    }
                    VisibleWalls::One(a) => {
                        let b = (a + 1) & 3;
                        let quad = [c[a], c[b], c[b + 4], c[a + 4]];
                        let shade = pb.wall_shade[a];
                        let (fill_luma, base_alpha) = if shade >= 0.50 {
                            (
                                luma::lerp_luma(40, 60, prox * 0.65 + shade * 0.35),
                                182u8,
                            )
                        } else {
                            (
                                luma::lerp_luma(24, 38, prox * 0.55 + shade * 0.45),
                                162u8,
                            )
                        };
                        let fill_alpha = luma::scale_alpha(base_alpha, fog * wall_prox_gain);
                        p.fill_poly(&quad, fill_luma, fill_alpha);
                    }
                    VisibleWalls::None => {}
                }
            } else {
                // Mid-far (`rank 4..6`): unified depth-graded wall prism (`60w`, zero round caps).
                match walls {
                    VisibleWalls::Two(a, b) => {
                        let d = (b + 1) & 3;
                        let body = [c[a], c[b], c[d], c[d + 4], c[b + 4], c[a + 4]];
                        let avg_shade = 0.5 * (pb.wall_shade[a] + pb.wall_shade[b]);
                        let fill_luma = luma::lerp_luma(28, 46, prox * 0.55 + avg_shade * 0.45);
                        let fill_alpha = luma::scale_alpha(155, fog * wall_prox_gain);
                        p.fill_poly(&body, fill_luma, fill_alpha);
                    }
                    VisibleWalls::One(a) => {
                        let b = (a + 1) & 3;
                        let quad = [c[a], c[b], c[b + 4], c[a + 4]];
                        let shade = pb.wall_shade[a];
                        let fill_luma = luma::lerp_luma(30, 48, prox * 0.55 + shade * 0.45);
                        let fill_alpha = luma::scale_alpha(158, fog * wall_prox_gain);
                        p.fill_poly(&quad, fill_luma, fill_alpha);
                    }
                    VisibleWalls::None => {}
                }
            }

            // Darker recessed roof cap (`18..=30`) so clean front roof rim pops without glare.
            if pb.roof_visible {
                let roof = [c[4], c[5], c[6], c[7]];
                let roof_luma = luma::lerp_luma(18, 30, prox);
                let roof_alpha = luma::scale_alpha(170, fog * wall_prox_gain);
                p.fill_poly(&roof, roof_luma, roof_alpha);
            }

            // Crisp architectural front-rim roof highlight (hero buildings brightest, mid subtle).
            let rank_fade = 1.0 - (rank_from_front as f32) * 0.10;
            let rim_base_alpha = clamp(
                libm::roundf(lerp(96.0, 208.0, prox * 0.60 + rank_fade * 0.40)),
                84.0,
                210.0,
            ) as u8;
            let rim_alpha = luma::scale_alpha(rim_base_alpha, fog);
            let rim_half_w = clamp(0.62 * edge_w_scale, 0.44, 0.80);

            match walls {
                VisibleWalls::Two(a, b) => {
                    let d = (b + 1) & 3;
                    let rim_pts = [c[a + 4], c[b + 4], c[d + 4]];
                    fill_mitered_strip_const_w(p, &rim_pts, rim_half_w, luma::BRIGHT, rim_alpha);

                    // Hero foreground buildings get 1 crisp vertical front-corner crease (`round_caps=false`).
                    if is_hero {
                        let corner_alpha = luma::scale_alpha(165, fog);
                        p.stroke_line(
                            c[b].0,
                            c[b].1,
                            c[b + 4].0,
                            c[b + 4].1,
                            1.0 * edge_w_scale,
                            false,
                            luma::TEXT,
                            corner_alpha,
                        );
                    }
                }
                VisibleWalls::One(a) => {
                    let b = (a + 1) & 3;
                    p.stroke_line(
                        c[a + 4].0,
                        c[a + 4].1,
                        c[b + 4].0,
                        c[b + 4].1,
                        1.15 * edge_w_scale,
                        false,
                        luma::BRIGHT,
                        rim_alpha,
                    );
                }
                VisibleWalls::None => {}
            }
        });
    }
}

/// Projected screen-space route centerline vertex.
#[derive(Clone, Copy)]
struct RouteVert {
    sx: f32,
    sy: f32,
    z_cam: f32,
    cum_len_px: f32,
}

/// Render the **Seamless Glowing Route Ribbon** using 3 depth-sorted mitered `fill_poly` strips
/// (outer soft translucent green highway ribbon + crisp narrow glowing core spine) plus 3
/// forward-gliding chevron arrowheads (`fill_poly` triangles, animated ONLY when `is_moving`).
///
/// Zero `stroke_line(..., round_caps=true)` calls, zero beaded joint dots, `< 700` GC265 words!
#[allow(clippy::too_many_arguments)]
fn draw_glowing_route<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cam: &Camera3D,
    frame: &NavVectorFrame,
    ego_dz_m: f32,
    ego_yaw_rad: f32,
    pulse_phase: f32,
    is_moving: bool,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    if frame.route.len() < 2 {
        return;
    }

    // 1. Transform raw route vertices into ego world space, subdividing only very long straight
    // spans (`> ROUTE_SUBDIV_SPAN_M`) so depth bucketing has smooth breakpoints.
    let mut world_pts = [(0.0f32, 0.0f32); MAX_RAW_ROUTE_PTS];
    let first = frame.route[0];
    world_pts[0] = transform_ego_xz(
        (first.x_dm as f32) * 0.1,
        (first.z_dm as f32) * 0.1,
        ego_dz_m,
        ego_yaw_rad,
    );
    let mut w_count = 1usize;

    for w in frame.route.windows(2) {
        let a = transform_ego_xz(
            (w[0].x_dm as f32) * 0.1,
            (w[0].z_dm as f32) * 0.1,
            ego_dz_m,
            ego_yaw_rad,
        );
        let b = transform_ego_xz(
            (w[1].x_dm as f32) * 0.1,
            (w[1].z_dm as f32) * 0.1,
            ego_dz_m,
            ego_yaw_rad,
        );
        let seg_len = libm::hypotf(b.0 - a.0, b.1 - a.1);
        let divs = if seg_len > ROUTE_SUBDIV_SPAN_M {
            clamp(libm::ceilf(seg_len / ROUTE_SUBDIV_SPAN_M), 2.0, 3.0) as usize
        } else {
            1
        };
        for step in 1..=divs {
            if w_count >= MAX_RAW_ROUTE_PTS {
                break;
            }
            let t = (step as f32) / (divs as f32);
            world_pts[w_count] = (lerp(a.0, b.0, t), lerp(a.1, b.1, t));
            w_count += 1;
        }
        if w_count >= MAX_RAW_ROUTE_PTS {
            break;
        }
    }

    if w_count < 2 {
        return;
    }

    // 2. Project route centerline once, clipping against near plane & bottom ETA cutoff.
    let mut proj = [RouteVert {
        sx: 0.0,
        sy: 0.0,
        z_cam: 0.0,
        cum_len_px: 0.0,
    }; MAX_RAW_ROUTE_PTS];
    let mut p_count = 0usize;

    for idx in 0..(w_count - 1) {
        let p0 = world_pts[idx];
        let p1 = world_pts[idx + 1];
        let Some((s0, s1)) =
            cam.project_segment_world((p0.0, 0.06, p0.1), (p1.0, 0.06, p1.1))
        else {
            continue;
        };
        let Some(((ax, ay, az), (bx, by, bz))) = clip_segment_bottom_y(
            s0.sx,
            s0.sy,
            s0.z_cam,
            s1.sx,
            s1.sy,
            s1.z_cam,
            ROUTE_MAX_SCREEN_Y,
        ) else {
            continue;
        };
        if cam.fog_attenuation(az) <= 0.01 && cam.fog_attenuation(bz) <= 0.01 {
            continue;
        }
        if p_count == 0 {
            proj[0] = RouteVert {
                sx: ax,
                sy: ay,
                z_cam: az,
                cum_len_px: 0.0,
            };
            p_count = 1;
        } else {
            let prev = proj[p_count - 1];
            if libm::hypotf(ax - prev.sx, ay - prev.sy) > 2.5 && p_count < MAX_RAW_ROUTE_PTS {
                proj[p_count] = RouteVert {
                    sx: ax,
                    sy: ay,
                    z_cam: az,
                    cum_len_px: 0.0,
                };
                p_count += 1;
            }
        }
        if p_count < MAX_RAW_ROUTE_PTS {
            let prev = proj[p_count - 1];
            let is_last_raw = idx + 2 == w_count;
            if is_last_raw || libm::hypotf(bx - prev.sx, by - prev.sy) >= 3.0 {
                proj[p_count] = RouteVert {
                    sx: bx,
                    sy: by,
                    z_cam: bz,
                    cum_len_px: 0.0,
                };
                p_count += 1;
            }
        }
    }

    if p_count < 2 {
        return;
    }

    // 3. Screen-space decimate to `<= MAX_DECIMATED_ROUTE_VERTS` (`<= 12` segments),
    // preserving turn corners and depth breakpoints while collapsing redundant collinear points.
    while p_count > MAX_DECIMATED_ROUTE_VERTS {
        let mut drop_idx = 1usize;
        let mut min_imp = f32::MAX;
        for i in 1..(p_count - 1) {
            let perp = point_to_chord_dist(
                (proj[i].sx, proj[i].sy),
                (proj[i - 1].sx, proj[i - 1].sy),
                (proj[i + 1].sx, proj[i + 1].sy),
            );
            let z_span = libm::fabsf(proj[i + 1].z_cam - proj[i - 1].z_cam);
            let imp = perp + 0.06 * z_span;
            if imp < min_imp {
                min_imp = imp;
                drop_idx = i;
            }
        }
        for k in drop_idx..(p_count - 1) {
            proj[k] = proj[k + 1];
        }
        p_count -= 1;
    }

    // Compute cumulative projected screen arc length for uniform chevron placement.
    proj[0].cum_len_px = 0.0;
    for i in 1..p_count {
        let seg_px = libm::hypotf(proj[i].sx - proj[i - 1].sx, proj[i].sy - proj[i - 1].sy);
        proj[i].cum_len_px = proj[i - 1].cum_len_px + seg_px;
    }
    let total_px = proj[p_count - 1].cum_len_px;
    if total_px < 1.5 {
        return;
    }

    // 4. Precompute continuous mitered outer & core ribbon edges across the full centerline
    // so adjacent depth strips share exact boundary vertices with zero gaps or corner seams!
    let segs = p_count - 1;
    let mut seg_n = [(0.0f32, -1.0f32); MAX_DECIMATED_ROUTE_VERTS];
    let mut last_n = (0.0f32, -1.0f32);
    for k in 0..segs {
        let dx = proj[k + 1].sx - proj[k].sx;
        let dy = proj[k + 1].sy - proj[k].sy;
        let len = libm::hypotf(dx, dy);
        if len > 1e-3 {
            let nrm = (-dy / len, dx / len);
            seg_n[k] = nrm;
            last_n = nrm;
        } else {
            seg_n[k] = last_n;
        }
    }

    let mut outer_l = [(0.0f32, 0.0f32); MAX_DECIMATED_ROUTE_VERTS];
    let mut outer_r = [(0.0f32, 0.0f32); MAX_DECIMATED_ROUTE_VERTS];
    let mut core_l = [(0.0f32, 0.0f32); MAX_DECIMATED_ROUTE_VERTS];
    let mut core_r = [(0.0f32, 0.0f32); MAX_DECIMATED_ROUTE_VERTS];

    for i in 0..p_count {
        let (mx, my, m_scale) = if i == 0 {
            (seg_n[0].0, seg_n[0].1, 1.0)
        } else if i == p_count - 1 {
            (seg_n[segs - 1].0, seg_n[segs - 1].1, 1.0)
        } else {
            let ax = seg_n[i - 1].0 + seg_n[i].0;
            let ay = seg_n[i - 1].1 + seg_n[i].1;
            let alen = libm::hypotf(ax, ay);
            if alen < 0.25 {
                (seg_n[i].0, seg_n[i].1, 1.0)
            } else {
                let ux = ax / alen;
                let uy = ay / alen;
                let cos_half = (ux * seg_n[i].0 + uy * seg_n[i].1).max(0.45);
                (ux, uy, clamp(1.0 / cos_half, 1.0, 1.65))
            }
        };

        let persp = clamp(30.0 / proj[i].z_cam.max(10.0), 0.46, 1.38);
        // Widened 1.35× soft ground aura underneath a bold luminous core AR highway ribbon.
        let hw_outer = (6.2 * 1.35) * persp * m_scale;
        let hw_core = 3.15 * persp * m_scale;

        let cx = proj[i].sx;
        let cy = proj[i].sy;
        outer_l[i] = (cx + mx * hw_outer, cy + my * hw_outer);
        outer_r[i] = (cx - mx * hw_outer, cy - my * hw_outer);
        core_l[i] = (cx + mx * hw_core, cy + my * hw_core);
        core_r[i] = (cx - mx * hw_core, cy - my * hw_core);
    }

    let outer_strips = segs.clamp(1, MAX_ROUTE_OUTER_STRIPS);
    let core_strips = segs.clamp(1, MAX_ROUTE_CORE_STRIPS);
    let mut strip_poly = [(0.0f32, 0.0f32); MAX_DECIMATED_ROUTE_VERTS * 2];

    // 5. Pass 1: Wide soft translucent outer ground aura (far-to-near, alpha 56 -> 18 with distance).
    for s in (0..outer_strips).rev() {
        let v0 = (s * segs) / outer_strips;
        let v1 = ((s + 1) * segs) / outer_strips;
        let k_pts = v1 - v0 + 1;
        if k_pts < 2 {
            continue;
        }
        let z_mid = 0.5 * (proj[v0].z_cam + proj[v1].z_cam);
        let fog = cam.fog_attenuation(z_mid);
        if fog <= 0.02 {
            continue;
        }
        let dist_t = clamp01((z_mid - 20.0) / (FOG_END_M - 20.0));
        let base_alpha = clamp(libm::roundf(lerp(56.0, 18.0, dist_t)), 14.0, 60.0) as u8;
        let outer_alpha = luma::scale_alpha(base_alpha, fog);
        let d_px = if use_backend_depth {
            cam.stereo_depth_px(z_mid) * depth_scale
        } else {
            0.0
        };

        for j in 0..k_pts {
            strip_poly[j] = outer_l[v0 + j];
            strip_poly[2 * k_pts - 1 - j] = outer_r[v0 + j];
        }
        painter.with_abs_depth(d_px, |p| {
            p.fill_poly(&strip_poly[..(2 * k_pts)], luma::DIM, outer_alpha);
        });
    }

    // 6. Pass 2: Bright luminous core highway strip (far-to-near, alpha 235 -> 95 with distance).
    for s in (0..core_strips).rev() {
        let v0 = (s * segs) / core_strips;
        let v1 = ((s + 1) * segs) / core_strips;
        let k_pts = v1 - v0 + 1;
        if k_pts < 2 {
            continue;
        }
        let z_mid = 0.5 * (proj[v0].z_cam + proj[v1].z_cam);
        let fog = cam.fog_attenuation(z_mid);
        if fog <= 0.02 {
            continue;
        }
        let dist_t = clamp01((z_mid - 20.0) / (FOG_END_M - 20.0));
        let base_alpha = clamp(libm::roundf(lerp(235.0, 95.0, dist_t)), 85.0, 240.0) as u8;
        let core_alpha = luma::scale_alpha(base_alpha, fog);
        let d_px = if use_backend_depth {
            cam.stereo_depth_px(z_mid) * depth_scale
        } else {
            0.0
        };

        for j in 0..k_pts {
            strip_poly[j] = core_l[v0 + j];
            strip_poly[2 * k_pts - 1 - j] = core_r[v0 + j];
        }
        painter.with_abs_depth(d_px, |p| {
            p.fill_poly(&strip_poly[..(2 * k_pts)], luma::BRIGHT, core_alpha);
        });
    }

    // 7. Pass 3: 3 forward-gliding chevron arrowheads (`fill_poly` 3-vertex triangles, ~156w total).
    // Animated smoothly along the highway ribbon ONLY when `is_moving`; static anchors when parked.
    if total_px >= 18.0 {
        for k in 0..3 {
            let u = if is_moving {
                let raw = (pulse_phase + (k as f32) / 3.0) % 1.0;
                let wrapped = if raw < 0.0 { raw + 1.0 } else { raw };
                lerp(0.10, 0.88, wrapped)
            } else {
                0.22 + (k as f32) * 0.28
            };
            let target_dist = u * total_px;

            // Locate segment containing `target_dist`.
            let mut seg_i = 0usize;
            while seg_i + 1 < segs && proj[seg_i + 1].cum_len_px < target_dist {
                seg_i += 1;
            }
            let d0 = proj[seg_i].cum_len_px;
            let d1 = proj[seg_i + 1].cum_len_px;
            let span = (d1 - d0).max(1e-3);
            let frac = clamp01((target_dist - d0) / span);

            let px = lerp(proj[seg_i].sx, proj[seg_i + 1].sx, frac);
            let py = lerp(proj[seg_i].sy, proj[seg_i + 1].sy, frac);
            let z_cam = lerp(proj[seg_i].z_cam, proj[seg_i + 1].z_cam, frac);

            let dx = proj[seg_i + 1].sx - proj[seg_i].sx;
            let dy = proj[seg_i + 1].sy - proj[seg_i].sy;
            let seg_len = libm::hypotf(dx, dy);
            if seg_len <= 1e-3 {
                continue;
            }
            let tx = dx / seg_len;
            let ty = dy / seg_len;
            let rx = -ty;
            let ry = tx;

            let fog = cam.fog_attenuation(z_cam);
            let end_fade = if is_moving {
                smoothstep(0.08, 0.20, u) * (1.0 - smoothstep(0.76, 0.90, u))
            } else {
                1.0
            };
            let chev_alpha = luma::scale_alpha(252, fog * end_fade);
            if chev_alpha <= 8 {
                continue;
            }

            let sz = clamp(6.4 * (30.0 / z_cam.max(10.0)), 3.0, 7.8);
            let tip = (px + tx * sz * 1.05, py + ty * sz * 1.05);
            let wing_l = (
                px - tx * sz * 0.60 - rx * sz * 0.85,
                py - ty * sz * 0.60 - ry * sz * 0.85,
            );
            let wing_r = (
                px - tx * sz * 0.60 + rx * sz * 0.85,
                py - ty * sz * 0.60 + ry * sz * 0.85,
            );

            let d_px = if use_backend_depth {
                clamp(cam.stereo_depth_px(z_cam) + 0.15, 0.0, 3.6) * depth_scale
            } else {
                0.0
            };
            painter.with_abs_depth(d_px, |p| {
                p.fill_poly(&[tip, wing_r, wing_l], luma::BRIGHT, chev_alpha);
            });
        }
    }
}

/// Render a subtle glowing intersection turn beacon hovering above the upcoming turn vertex
/// (1 vertical light pillar `stroke_line` + 1 directional chevron `fill_poly` = 106w total)
/// with continuous binocular stereo depth (`FAR -> MID`).
#[allow(clippy::too_many_arguments)]
fn draw_turn_beacon<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cam: &Camera3D,
    summary: &NavSummary,
    frame: &NavVectorFrame,
    ego_dz_m: f32,
    ego_yaw_rad: f32,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    if summary.maneuver == Maneuver::Straight || frame.route.len() < 3 {
        return;
    }

    let n = frame.route.len().min(MAX_ROUTE_POINTS);
    let mut pts = [(0.0f32, 0.0f32); MAX_ROUTE_POINTS];
    for (i, rp) in frame.route.iter().take(n).enumerate() {
        pts[i] = transform_ego_xz(
            (rp.x_dm as f32) * 0.1,
            (rp.z_dm as f32) * 0.1,
            ego_dz_m,
            ego_yaw_rad,
        );
    }

    let span = if n >= 5 { 2 } else { 1 };
    let mut best_cos = 0.92f32;
    let mut best_turn: Option<(f32, f32, f32, f32)> = None;

    for i in span..(n - span) {
        let vin = (pts[i].0 - pts[i - span].0, pts[i].1 - pts[i - span].1);
        let vout = (pts[i + span].0 - pts[i].0, pts[i + span].1 - pts[i].1);
        let lin = libm::hypotf(vin.0, vin.1);
        let lout = libm::hypotf(vout.0, vout.1);
        if lin < 1.0 || lout < 1.0 {
            continue;
        }
        let cos_ang = (vin.0 * vout.0 + vin.1 * vout.1) / (lin * lout);
        if cos_ang < best_cos
            && let Some(ground) = cam.project_world(pts[i].0, 0.0, pts[i].1)
            && (10.0..=96.0).contains(&ground.z_cam)
            && (28.0..=(VIEWPORT_W - 28.0)).contains(&ground.sx)
            && (56.0..=180.0).contains(&ground.sy)
        {
            best_cos = cos_ang;
            best_turn = Some((pts[i].0, pts[i].1, vout.0 / lout, vout.1 / lout));
        }
    }

    let Some((tx, tz, ox, oz)) = best_turn else {
        return;
    };
    let Some(base) = cam.project_world(tx, 0.25, tz) else {
        return;
    };
    let Some(top) = cam.project_world(tx, 4.2, tz) else {
        return;
    };
    let Some(chev_c) = cam.project_world(tx, 5.2, tz) else {
        return;
    };
    let fog = cam.fog_attenuation(top.z_cam);
    if fog <= 0.08 || chev_c.sy < 46.0 || chev_c.sy > 176.0 {
        return;
    }

    // Screen-space outgoing turn direction for the hovering arrowhead.
    let (dx, dy) = if let Some(ahead) = cam.project_world(tx + ox * 2.5, 5.2, tz + oz * 2.5) {
        let vx = ahead.sx - chev_c.sx;
        let vy = ahead.sy - chev_c.sy;
        let vlen = libm::hypotf(vx, vy);
        if vlen > 0.5 {
            (vx / vlen, vy / vlen)
        } else {
            (1.0, 0.0)
        }
    } else {
        match summary.maneuver {
            Maneuver::TurnLeft | Maneuver::SlightLeft | Maneuver::Uturn => (-1.0, 0.0),
            _ => (1.0, 0.0),
        }
    };
    let rx = -dy;
    let ry = dx;

    let sz = clamp(7.2 * (34.0 / chev_c.z_cam.max(16.0)), 4.0, 8.4);
    let tip = (chev_c.sx + dx * sz * 1.15, chev_c.sy + dy * sz * 1.15);
    let back_l = (
        chev_c.sx - dx * sz * 0.65 - rx * sz * 0.80,
        chev_c.sy - dy * sz * 0.65 - ry * sz * 0.80,
    );
    let back_r = (
        chev_c.sx - dx * sz * 0.65 + rx * sz * 0.80,
        chev_c.sy - dy * sz * 0.65 + ry * sz * 0.80,
    );

    let pillar_alpha = luma::scale_alpha(132, fog);
    let chev_alpha = luma::scale_alpha(232, fog);
    let d_px = if use_backend_depth {
        clamp(cam.stereo_depth_px(top.z_cam) + 0.20, 0.0, 3.6) * depth_scale
    } else {
        0.0
    };

    painter.with_abs_depth(d_px, |p| {
        p.stroke_line(
            base.sx,
            base.sy,
            top.sx,
            top.sy,
            1.2,
            false,
            luma::DIM,
            pillar_alpha,
        );
        p.fill_poly(&[tip, back_r, back_l], luma::BRIGHT, chev_alpha);
    });
}

/// Render floating POI diamond markers (`Icon::PoiDiamond`), delicate near ground tethers,
/// and crisp Chinese labels (`全家便利店`, `星巴克`) with nearest-first collision culling,
/// drawn strictly back-to-front.
fn draw_pois<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cam: &Camera3D,
    frame: &NavVectorFrame,
    ego_dz_m: f32,
    ego_yaw_rad: f32,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    #[derive(Clone, Copy)]
    struct PoiItem {
        idx: usize,
        sx: f32,
        sy: f32,
        base_sx: f32,
        base_sy: f32,
        z_cam: f32,
        fog: f32,
        near_rank: usize,
    }

    let mut items = [PoiItem {
        idx: 0,
        sx: 0.0,
        sy: 0.0,
        base_sx: 0.0,
        base_sy: 0.0,
        z_cam: 0.0,
        fog: 0.0,
        near_rank: 0,
    }; MAX_POIS];
    let mut count = 0usize;

    for (idx, poi) in frame.pois.iter().enumerate() {
        if count >= MAX_POIS || poi.name.is_empty() {
            continue;
        }
        let (wx, wz) = transform_ego_xz(
            (poi.x_dm as f32) * 0.1,
            (poi.z_dm as f32) * 0.1,
            ego_dz_m,
            ego_yaw_rad,
        );
        let Some(top) = cam.project_world(wx, POI_FLOAT_Y_M, wz) else {
            continue;
        };
        let Some(base) = cam.project_world(wx, 0.0, wz) else {
            continue;
        };
        let fog = cam.fog_attenuation(top.z_cam);
        if fog <= 0.05
            || top.sx < 22.0
            || top.sx > VIEWPORT_W - 22.0
            || top.sy < 46.0
            || top.sy > 192.0
        {
            continue;
        }
        items[count] = PoiItem {
            idx,
            sx: top.sx,
            sy: top.sy,
            base_sx: base.sx,
            base_sy: base.sy,
            z_cam: top.z_cam,
            fog,
            near_rank: 0,
        };
        count += 1;
    }

    if count == 0 {
        return;
    }

    // Sort nearest-first to prioritize closest POIs and cull colliding farther labels.
    for i in 1..count {
        let key = items[i];
        let mut j = i;
        while j > 0 && items[j - 1].z_cam > key.z_cam {
            items[j] = items[j - 1];
            j -= 1;
        }
        items[j] = key;
    }

    let mut selected = [items[0]; MAX_RENDERED_POIS];
    let mut sel_count = 0usize;
    for item in &items[..count] {
        if sel_count >= MAX_RENDERED_POIS {
            break;
        }
        let item_right = item.sx >= VIEWPORT_CX;
        let overlaps = selected[..sel_count].iter().any(|prev| {
            let same_side = (prev.sx >= VIEWPORT_CX) == item_right;
            let min_dx = if same_side { 64.0 } else { 22.0 };
            libm::fabsf(prev.sx - item.sx) < min_dx && libm::fabsf(prev.sy - item.sy) < 16.0
        });
        if overlaps {
            continue;
        }
        let mut accepted = *item;
        accepted.near_rank = sel_count;
        selected[sel_count] = accepted;
        sel_count += 1;
    }

    // Draw selected POIs back-to-front (reverse of nearest-first order).
    for item in selected[..sel_count].iter().rev() {
        let poi = &frame.pois[item.idx];
        let diamond_sz = clamp(14.5 * (34.0 / item.z_cam.max(16.0)), 9.5, 15.0);
        let d_px = if use_backend_depth {
            clamp(cam.stereo_depth_px(item.z_cam) + 0.35, 0.0, 3.75) * depth_scale
        } else {
            0.0
        };
        let tether_alpha = luma::scale_alpha(120, item.fog);
        let icon_alpha = luma::scale_alpha(245, item.fog);
        let text_alpha = luma::scale_alpha(235, item.fog);

        painter.with_abs_depth(d_px, |p| {
            if item.near_rank < 2 {
                // Near/primary POIs get ground tether (when close) + full `Icon::PoiDiamond`.
                if item.z_cam <= 45.0 {
                    p.stroke_line(
                        item.sx,
                        item.sy + diamond_sz * 0.48,
                        item.base_sx,
                        item.base_sy,
                        1.0,
                        false,
                        luma::DIM,
                        tether_alpha,
                    );
                }
                p.draw_icon(
                    Icon::PoiDiamond,
                    item.sx,
                    item.sy,
                    diamond_sz,
                    0.0,
                    luma::BRIGHT,
                    icon_alpha,
                );
            } else {
                // Distant 3rd POI uses a crisp compact 4-vertex diamond (`54w` vs `268w` reticle).
                let r = diamond_sz * 0.36;
                let diamond = [
                    (item.sx, item.sy - r),
                    (item.sx + r, item.sy),
                    (item.sx, item.sy + r),
                    (item.sx - r, item.sy),
                ];
                p.fill_poly(&diamond, luma::BRIGHT, icon_alpha);
            }

            // Position shop/POI label inside a clean black knockout plate (blank margin around text)
            // so shop names stay razor-sharp and never blend into 3D building wireframes behind them!
            let label = poi.name.as_str();
            let (tw, _) = p.measure_text(label, 13);
            let gap = diamond_sz * 0.58 + 4.0;
            let pad_x = 5.5f32;
            let box_w = tw + pad_x * 2.0;
            let box_h = 19.0f32;
            let (box_x, tx, align) = if item.sx >= VIEWPORT_CX {
                let x = item.sx + gap;
                if x + box_w <= VIEWPORT_W - 18.0 {
                    (x, x + pad_x, TextAlign::Left)
                } else {
                    let rx = (item.sx - gap).max(18.0 + box_w);
                    (rx - box_w, rx - pad_x, TextAlign::Right)
                }
            } else {
                let rx = item.sx - gap;
                if rx - box_w >= 18.0 {
                    (rx - box_w, rx - pad_x, TextAlign::Right)
                } else {
                    let x = (item.sx + gap).min(VIEWPORT_W - 18.0 - box_w);
                    (x, x + pad_x, TextAlign::Left)
                }
            };
            let plate = RectF::new(box_x, item.sy - box_h * 0.5, box_w, box_h);
            let plate_alpha = luma::scale_alpha(244, item.fog);
            // Crisp zero-radius knockout blank plate: clears 3D building lines behind shop text
            // while keeping GC265 command word usage minimal!
            p.fill_rect(plate, 0.0, luma::BG, plate_alpha);
            p.draw_text(
                label,
                tx,
                item.sy,
                13,
                luma::BRIGHT,
                text_alpha,
                align,
            );
        });
    }
}

/// Draw the crisp bottom ego heading chevron (`Icon::EgoArrow`) with a sleek translucent glow halo.
/// Rotates by `-head_yaw_deg` in 3D drone look-around mode so the wearer always sees where
/// forward travel is relative to their current head gaze!
fn draw_ego_arrow<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    frame: &NavVectorFrame,
    ego_yaw_rad: f32,
    head_yaw_deg: f32,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    let cx = VIEWPORT_CX;
    let cy = 178.0;
    // Rotate ego chevron to show travel direction relative to current head gaze (`-head_yaw`).
    let _ = frame;
    let sway_rad = -(head_yaw_deg * (PI / 180.0)) + clamp(ego_yaw_rad * 0.45, -0.25, 0.25);
    let d_px = if use_backend_depth {
        3.2 * depth_scale
    } else {
        0.0
    };

    // Soft expanded delta base halo (1.52×) + crisp dark separation outline (1.16×) so the
    // bright ego chevron pops cleanly over the luminous highway ribbon.
    let cos_r = libm::cosf(sway_rad);
    let sin_r = libm::sinf(sway_rad);
    let ego_sz = 19.5f32;
    let raw_delta = [(0.0f32, -8.8f32), (6.8, 7.6), (0.0, 3.8), (-6.8, 7.6)];

    let halo_scale = (ego_sz * 1.52) / 24.0;
    let cutout_scale = (ego_sz * 1.16) / 24.0;
    let mut halo_pts = [(0.0f32, 0.0f32); 4];
    let mut cutout_pts = [(0.0f32, 0.0f32); 4];
    for (i, &(lx, ly)) in raw_delta.iter().enumerate() {
        let hx = lx * halo_scale;
        let hy = ly * halo_scale;
        halo_pts[i] = (cx + hx * cos_r - hy * sin_r, cy + hx * sin_r + hy * cos_r);
        let ox = lx * cutout_scale;
        let oy = ly * cutout_scale;
        cutout_pts[i] = (cx + ox * cos_r - oy * sin_r, cy + ox * sin_r + oy * cos_r);
    }

    painter.with_abs_depth(d_px, |p| {
        p.fill_poly(&halo_pts, luma::DIM, 68);
        p.fill_poly(&cutout_pts, luma::BG, 220);
        p.draw_icon(Icon::EgoArrow, cx, cy, ego_sz, sway_rad, luma::BRIGHT, 255);
    });
}

/// Draw a compact drone-HUD compass readout directly below the top turn header showing the
/// wearer's true magnetic/GPS facing direction (`北/东北/东/东南/南/西南/西/西北` + degrees)
/// and a relative route-heading pointer when looking off-axis in 360° drone view.
fn draw_drone_compass_hud<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    heading_cdeg: i16,
    head_yaw_deg: f32,
) {
    use core::fmt::Write as _;
    use heapless::String;

    let raw_deg = (heading_cdeg as f32) * 0.01 + head_yaw_deg;
    let mut norm_deg = raw_deg % 360.0;
    if norm_deg < 0.0 {
        norm_deg += 360.0;
    }
    let deg_int = ((libm::roundf(norm_deg) as i32) % 360 + 360) % 360;
    let cardinal = match ((deg_int + 22) / 45) % 8 {
        0 => "北",
        1 => "东北",
        2 => "东",
        3 => "东南",
        4 => "南",
        5 => "西南",
        6 => "西",
        _ => "西北",
    };

    let mut label: String<24> = String::new();
    let rel_look = crate::proj::wrap_deg_180(head_yaw_deg);
    if libm::fabsf(rel_look) >= 12.0 {
        let dir_hint = if rel_look > 0.0 { "←路线" } else { "路线→" };
        let _ = write!(label, "{cardinal} {deg_int}° · {dir_hint}");
    } else {
        let _ = write!(label, "{cardinal} {deg_int}°");
    }

    let cy = 50.0;
    painter.draw_text(
        label.as_str(),
        VIEWPORT_CX,
        cy,
        11,
        luma::TEXT,
        225,
        TextAlign::Center,
    );
}

/// Measure total horizontal width occupied by the centered top focal turn header so corner
/// status whispers can maintain strict collision-free clearance.
fn measure_top_focal_turn_header_width<B: RenderBackend>(
    painter: &StereoPainter<'_, B>,
    summary: &NavSummary,
) -> f32 {
    let dist_str = format_dist_zh(summary.dist_to_turn_m);
    let instr_str = format_instruction(summary);
    let icon_sz = 24.0f32;
    let gap_icon = 10.0f32;
    let gap_mid = 12.0f32;
    let (dist_w, _) = painter.measure_text(dist_str.as_str(), 22);
    let (instr_w, _) = painter.measure_text(instr_str.as_str(), 14);
    (icon_sz + gap_icon + dist_w + gap_mid + instr_w).min(VIEWPORT_W - 44.0)
}

/// Draw quiet, restrained top-corner clock (`HH:MM 周X XX日`) and battery (`XX%` + `Icon::Battery`)
/// whispers on `depth::CHROME` so the wearer never has to leave 3D Navigation to check time or
/// power. Fades out smoothly during `3D -> Lite` transitions or whenever the centered turn header
/// grows wide enough to approach either corner.
fn draw_corner_status_whispers<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    sys: &SystemSnapshot,
    header_w: f32,
    mode_morph: f32,
) {
    let morph_fade = 1.0 - smoothstep(0.0, 0.55, mode_morph);
    if morph_fade <= 0.02 {
        return;
    }

    let clock_str = format_corner_clock(sys);
    let bat_pct = glasses_battery_pct(sys);
    let bat_str = format_battery_pct(bat_pct);

    const CORNER_Y: f32 = 14.0;
    const CORNER_SIZE_PX: u8 = 11;
    const CORNER_ALPHA: u8 = 185;
    const LEFT_X: f32 = 14.0;
    const RIGHT_EDGE_X: f32 = 526.0;
    const BAT_ICON_SIZE: f32 = 13.0;
    // `Icon::Battery` spans `[-9.6, +10.0]` on its 24-unit grid -> half-width ≈ 5.5 px at 13 px.
    let bat_cx = RIGHT_EDGE_X - 5.5;
    let bat_text_x = bat_cx - 5.5 - 4.0;

    let (left_w, _) = painter.measure_text(clock_str.as_str(), CORNER_SIZE_PX);
    let (right_w, _) = painter.measure_text(bat_str.as_str(), CORNER_SIZE_PX);
    let left_end = LEFT_X + left_w;
    let right_start = bat_text_x - right_w;

    let header_left = VIEWPORT_CX - header_w * 0.5;
    let header_right = VIEWPORT_CX + header_w * 0.5;
    let min_gap = (header_left - left_end).min(right_start - header_right);
    let clearance = smoothstep(6.0, 22.0, min_gap);

    let corner_op = morph_fade * clearance;
    if corner_op <= 0.02 {
        return;
    }

    let props = VisualProps::IDENTITY
        .with_depth(depth::CHROME)
        .with_opacity(corner_op);
    painter.with_layer(props, |p| {
        p.draw_text(
            clock_str.as_str(),
            LEFT_X,
            CORNER_Y,
            CORNER_SIZE_PX,
            luma::DIM,
            CORNER_ALPHA,
            TextAlign::Left,
        );
        p.draw_text(
            bat_str.as_str(),
            bat_text_x,
            CORNER_Y,
            CORNER_SIZE_PX,
            luma::DIM,
            CORNER_ALPHA,
            TextAlign::Right,
        );
        p.draw_icon(
            Icon::Battery,
            bat_cx,
            CORNER_Y,
            BAT_ICON_SIZE,
            0.0,
            luma::DIM,
            CORNER_ALPHA,
        );
    });
}

/// Draw the sleek single-row top focal turn header:
/// `[Turn Arrow Icon]  200米  右转进入 复兴中路` centered cleanly at `y = 30..33`
/// with distance (`22px` bright) and instruction (`14px`) aligned cleanly along the baseline.
fn draw_top_focal_turn_header<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    summary: &NavSummary,
) {
    let icon = maneuver_icon(summary.maneuver);
    let dist_str = format_dist_zh(summary.dist_to_turn_m);
    let instr_str = format_instruction(summary);

    let icon_sz = 24.0f32;
    let gap_icon = 10.0f32;
    let gap_mid = 12.0f32;
    let (dist_w, _) = painter.measure_text(dist_str.as_str(), 22);
    let (instr_w, _) = painter.measure_text(instr_str.as_str(), 14);
    let total_w = (icon_sz + gap_icon + dist_w + gap_mid + instr_w).min(VIEWPORT_W - 44.0);
    let start_x = VIEWPORT_CX - total_w * 0.5;

    let icon_cx = start_x + icon_sz * 0.5;
    let icon_cy = 30.0;
    let dist_x = start_x + icon_sz + gap_icon;
    let instr_x = dist_x + dist_w + gap_mid;

    painter.draw_icon(icon, icon_cx, icon_cy, icon_sz, 0.0, luma::BRIGHT, 255);
    painter.draw_text(
        dist_str.as_str(),
        dist_x,
        30.0,
        22,
        luma::BRIGHT,
        255,
        TextAlign::Left,
    );
    // Offset +3.0 px vertically so `14px` instruction aligns cleanly along the `22px` baseline.
    painter.draw_text(
        instr_str.as_str(),
        instr_x,
        33.0,
        14,
        luma::TEXT,
        240,
        TextAlign::Left,
    );
}

/// Liang-Barsky 2D line segment clipping against an axis-aligned rectangle.
/// Prevents off-screen route segments from smearing along the viewport border.
fn clip_segment_rect_2d(
    p0: (f32, f32),
    p1: (f32, f32),
    min_x: f32,
    max_x: f32,
    min_y: f32,
    max_y: f32,
) -> Option<((f32, f32), (f32, f32))> {
    let dx = p1.0 - p0.0;
    let dy = p1.1 - p0.1;
    let mut t0 = 0.0f32;
    let mut t1 = 1.0f32;
    let edges = [
        (-dx, p0.0 - min_x),
        (dx, max_x - p0.0),
        (-dy, p0.1 - min_y),
        (dy, max_y - p0.1),
    ];
    for &(p, q) in &edges {
        if libm::fabsf(p) <= 1e-6 {
            if q < 0.0 {
                return None;
            }
        } else {
            let r = q / p;
            if p < 0.0 {
                if r > t1 {
                    return None;
                }
                if r > t0 {
                    t0 = r;
                }
            } else {
                if r < t0 {
                    return None;
                }
                if r < t1 {
                    t1 = r;
                }
            }
        }
    }
    if t0 > t1 {
        return None;
    }
    Some((
        (p0.0 + t0 * dx, p0.1 + t0 * dy),
        (p0.0 + t1 * dx, p0.1 + t1 * dy),
    ))
}

/// Render `NavDisplayMode::Map2D`: crisp head-tracked top-down orthographic 2D waveguide vector map
/// driven by real ego-relative route polyline (properly Liang-Barsky clipped), 2D building
/// footprints, nearby POIs with blank knockout plates, live gaze FOV cone, rotating north compass,
/// compass heading HUD, elevated turn header, and bottom ETA bar.
pub fn render_map_2d<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    summary: &NavSummary,
    frame: &NavVectorFrame,
    sys: &SystemSnapshot,
    params: &NavRenderParams,
) {
    let m = clamp01(params.mode_morph);
    let m2d = clamp01(params.map_2d_morph);
    let map_alpha = (1.0 - smoothstep(0.0, 0.72, m)) * smoothstep(0.22, 0.92, m2d);
    if map_alpha <= 0.01 {
        return;
    }

    const EGO_X: f32 = VIEWPORT_CX;
    const EGO_Y: f32 = 156.0;
    const SCALE_PX_PER_M: f32 = 1.45;
    const LEFT_CLIP_X: f32 = 18.0;
    const RIGHT_CLIP_X: f32 = VIEWPORT_W - 18.0;
    const TOP_CLIP_Y: f32 = 56.0;
    const BOT_CLIP_Y: f32 = 188.0;

    // Rotate 2D map 1:1 with head IMU yaw so turning your head smoothly spins the map beneath you.
    let head_rad = params.head_yaw_deg * (PI / 180.0);
    let cos_h = libm::cosf(head_rad);
    let sin_h = libm::sinf(head_rad);
    let world_to_2d = |wx: f32, wz: f32| -> (f32, f32) {
        let rx = wx * cos_h - wz * sin_h;
        let rz = wx * sin_h + wz * cos_h;
        (EGO_X + rx * SCALE_PX_PER_M, EGO_Y - rz * SCALE_PX_PER_M)
    };

    let map_layer = VisualProps::IDENTITY
        .with_depth(depth::SURFACE)
        .with_opacity(map_alpha);

    painter.with_layer(map_layer, |p| {
        // 1. Subtle ego forward gaze field-of-view cone (replaces noisy radar rings/crosshairs).
        let fov_cone = [
            (EGO_X, EGO_Y),
            (EGO_X - 42.0, EGO_Y - 56.0),
            (EGO_X + 42.0, EGO_Y - 56.0),
        ];
        p.fill_poly(&fov_cone, luma::FAINT, 38);

        // 2. Real 2D building footprints (clean filled + closed 4-edge outline, capped to 10 nearest).
        let mut drawn_bld = 0usize;
        for b in frame.buildings.iter() {
            if drawn_bld >= 10 {
                break;
            }
            let cx_raw = (b.cx_dm as f32) * 0.1;
            let cz_raw = (b.cz_dm as f32) * 0.1;
            let (cwx, cwz) = transform_ego_xz(cx_raw, cz_raw, params.ego_dz_m, params.ego_yaw_rad);
            let (csx, csy) = world_to_2d(cwx, cwz);
            if csx < LEFT_CLIP_X + 6.0
                || csx > RIGHT_CLIP_X - 6.0
                || csy < TOP_CLIP_Y + 4.0
                || csy > BOT_CLIP_Y - 4.0
            {
                continue;
            }
            let hw = clamp((b.w_dm as f32) * 0.05, 1.5, 22.0);
            let hd = clamp((b.d_dm as f32) * 0.05, 1.5, 20.0);
            let yaw = (b.yaw_cdeg as f32) * 0.01 * (PI / 180.0);
            let cos_b = libm::cosf(yaw);
            let sin_b = libm::sinf(yaw);
            let corners_local = [(-hw, -hd), (hw, -hd), (hw, hd), (-hw, hd)];
            let mut poly = [(0.0f32, 0.0f32); 4];
            for (i, &(lx, lz)) in corners_local.iter().enumerate() {
                let rx = cx_raw + lx * cos_b + lz * sin_b;
                let rz = cz_raw - lx * sin_b + lz * cos_b;
                let (wx, wz) = transform_ego_xz(rx, rz, params.ego_dz_m, params.ego_yaw_rad);
                poly[i] = world_to_2d(wx, wz);
            }
            p.fill_poly(&poly, luma::FAINT, 118);
            p.stroke_polyline(&poly, 1.0, true, luma::DIM, 96);
            drawn_bld += 1;
        }

        // 3. Real 2D glowing route polyline (Liang-Barsky clipped to map bounds, zero edge smearing!).
        if frame.route.len() >= 2 {
            let n_raw = frame.route.len().min(MAX_ROUTE_POINTS);
            let mut screen_raw = [(0.0f32, 0.0f32); MAX_ROUTE_POINTS];
            for (i, rp) in frame.route.iter().take(n_raw).enumerate() {
                let (wx, wz) = transform_ego_xz(
                    (rp.x_dm as f32) * 0.1,
                    (rp.z_dm as f32) * 0.1,
                    params.ego_dz_m,
                    params.ego_yaw_rad,
                );
                screen_raw[i] = world_to_2d(wx, wz);
            }

            let mut pts = [(0.0f32, 0.0f32); 16];
            let mut p_len = 0usize;
            let draw_route_run = |p: &mut StereoPainter<'_, B>, run: &[(f32, f32)]| {
                if run.len() < 2 {
                    return;
                }
                fill_mitered_strip_const_w(p, run, 5.4, luma::DIM, 68);
                fill_mitered_strip_const_w(p, run, 2.4, luma::BRIGHT, 240);

                let mut cum = [0.0f32; 16];
                for i in 1..run.len() {
                    cum[i] = cum[i - 1]
                        + libm::hypotf(run[i].0 - run[i - 1].0, run[i].1 - run[i - 1].1);
                }
                let total_len = cum[run.len() - 1];
                if total_len >= 26.0 {
                    for k in 0..3 {
                        let u = if params.is_moving {
                            let raw = (params.route_pulse_phase + (k as f32) / 3.0) % 1.0;
                            let wrapped = if raw < 0.0 { raw + 1.0 } else { raw };
                            lerp(0.14, 0.86, wrapped)
                        } else {
                            0.24 + (k as f32) * 0.26
                        };
                        let target = u * total_len;
                        let mut seg = 0usize;
                        while seg + 1 < run.len() - 1 && cum[seg + 1] < target {
                            seg += 1;
                        }
                        let span = (cum[seg + 1] - cum[seg]).max(1e-3);
                        let frac = clamp01((target - cum[seg]) / span);
                        let px = lerp(run[seg].0, run[seg + 1].0, frac);
                        let py = lerp(run[seg].1, run[seg + 1].1, frac);
                        let dx = run[seg + 1].0 - run[seg].0;
                        let dy = run[seg + 1].1 - run[seg].1;
                        let slen = libm::hypotf(dx, dy).max(1e-3);
                        let tx = dx / slen;
                        let ty = dy / slen;
                        let rx = -ty;
                        let ry = tx;
                        let sz = 4.8f32;
                        let tri = [
                            (px + tx * sz, py + ty * sz),
                            (
                                px - tx * sz * 0.55 + rx * sz * 0.78,
                                py - ty * sz * 0.55 + ry * sz * 0.78,
                            ),
                            (
                                px - tx * sz * 0.55 - rx * sz * 0.78,
                                py - ty * sz * 0.55 - ry * sz * 0.78,
                            ),
                        ];
                        p.fill_poly(&tri, luma::BRIGHT, 248);
                    }
                }
            };

            for i in 0..(n_raw - 1) {
                let Some((ca, cb)) = clip_segment_rect_2d(
                    screen_raw[i],
                    screen_raw[i + 1],
                    LEFT_CLIP_X,
                    RIGHT_CLIP_X,
                    TOP_CLIP_Y,
                    BOT_CLIP_Y,
                ) else {
                    if p_len >= 2 {
                        draw_route_run(p, &pts[..p_len]);
                    }
                    p_len = 0;
                    continue;
                };
                if p_len > 0
                    && libm::hypotf(ca.0 - pts[p_len - 1].0, ca.1 - pts[p_len - 1].1) > 4.0
                {
                    if p_len >= 2 {
                        draw_route_run(p, &pts[..p_len]);
                    }
                    p_len = 0;
                }
                if p_len == 0 {
                    pts[0] = ca;
                    p_len = 1;
                }
                if p_len < 16
                    && libm::hypotf(cb.0 - pts[p_len - 1].0, cb.1 - pts[p_len - 1].1) >= 2.5
                {
                    pts[p_len] = cb;
                    p_len += 1;
                }
            }
            if p_len >= 2 {
                draw_route_run(p, &pts[..p_len]);
            }
        }

        // 4. Real nearby POIs with collision culling and clean black knockout plates.
        let mut placed = [(0.0f32, 0.0f32); MAX_RENDERED_POIS];
        let mut placed_n = 0usize;
        for poi in frame.pois.iter().take(MAX_POIS) {
            if placed_n >= MAX_RENDERED_POIS || poi.name.is_empty() {
                continue;
            }
            let (wx, wz) = transform_ego_xz(
                (poi.x_dm as f32) * 0.1,
                (poi.z_dm as f32) * 0.1,
                params.ego_dz_m,
                params.ego_yaw_rad,
            );
            let (sx, sy) = world_to_2d(wx, wz);
            if sx < LEFT_CLIP_X + 8.0
                || sx > RIGHT_CLIP_X - 8.0
                || sy < TOP_CLIP_Y + 8.0
                || sy > BOT_CLIP_Y - 8.0
            {
                continue;
            }
            let overlaps = placed[..placed_n]
                .iter()
                .any(|&(px, py)| libm::fabsf(px - sx) < 68.0 && libm::fabsf(py - sy) < 16.0);
            if overlaps {
                continue;
            }
            placed[placed_n] = (sx, sy);
            placed_n += 1;

            let r = 3.8f32;
            let diamond = [(sx, sy - r), (sx + r, sy), (sx, sy + r), (sx - r, sy)];
            p.fill_poly(&diamond, luma::BRIGHT, 235);
            let label = poi.name.as_str();
            let (tw, _) = p.measure_text(label, 12);
            let pad_x = 5.0f32;
            let box_w = tw + pad_x * 2.0;
            let box_h = 17.0f32;
            let (box_x, tx, align) = if sx >= EGO_X {
                if sx + 7.0 + box_w <= VIEWPORT_W - 18.0 {
                    (sx + 7.0, sx + 7.0 + pad_x, TextAlign::Left)
                } else {
                    let rx = (sx - 7.0).max(18.0 + box_w);
                    (rx - box_w, rx - pad_x, TextAlign::Right)
                }
            } else if sx - 7.0 - box_w >= 18.0 {
                (sx - 7.0 - box_w, sx - 7.0 - pad_x, TextAlign::Right)
            } else {
                let x = (sx + 7.0).min(VIEWPORT_W - 18.0 - box_w);
                (x, x + pad_x, TextAlign::Left)
            };
            let plate = RectF::new(box_x, sy - box_h * 0.5, box_w, box_h);
            p.fill_rect(plate, 0.0, luma::BG, 244);
            p.draw_text(label, tx, sy, 12, luma::BRIGHT, 235, align);
        }

        // 5. Ego gaze-up chevron at (EGO_X, EGO_Y) with clean dark cutout separation.
        let halo = [
            (EGO_X, EGO_Y - 12.0),
            (EGO_X + 9.5, EGO_Y + 9.5),
            (EGO_X, EGO_Y + 5.0),
            (EGO_X - 9.5, EGO_Y + 9.5),
        ];
        p.fill_poly(&halo, luma::BG, 225);
        p.draw_icon(Icon::EgoArrow, EGO_X, EGO_Y, 18.0, 0.0, luma::BRIGHT, 255);

        // 6. Compact head-tracked rotating North compass indicator (top-right inside map band).
        let comp_cx = VIEWPORT_W - 34.0;
        let comp_cy = 68.0;
        let north_rad = -(((frame.heading_cdeg as f32) * 0.01 + params.head_yaw_deg) * (PI / 180.0));
        let nx = libm::sinf(north_rad);
        let ny = -libm::cosf(north_rad);
        p.stroke_circle(comp_cx, comp_cy, 11.0, 1.0, luma::DIM, 115);
        p.stroke_line(
            comp_cx,
            comp_cy,
            comp_cx + nx * 8.0,
            comp_cy + ny * 8.0,
            1.4,
            false,
            luma::BRIGHT,
            235,
        );
        p.draw_text(
            "N",
            comp_cx,
            comp_cy + 16.0,
            10,
            luma::DIM,
            185,
            TextAlign::Center,
        );
    });

    if map_alpha > 0.04 {
        painter.apply_edge_fade(
            26.0 * map_alpha,
            26.0 * map_alpha,
            60.0 * map_alpha,
            22.0 * map_alpha,
        );
    }

    let header_w = measure_top_focal_turn_header_width(painter, summary);
    draw_corner_status_whispers(painter, sys, header_w, m);

    let header_props = VisualProps::IDENTITY
        .with_depth(depth::ELEVATED)
        .with_opacity(map_alpha);
    painter.with_layer(header_props, |p| {
        draw_top_focal_turn_header(p, summary);
        draw_drone_compass_hud(p, frame.heading_cdeg, params.head_yaw_deg);
    });

    let eta_props = VisualProps::IDENTITY
        .with_depth(depth::SURFACE)
        .with_opacity(map_alpha);
    painter.with_layer(eta_props, |p| {
        let eta_line = format_eta_line(summary, sys);
        p.draw_text(
            eta_line.as_str(),
            VIEWPORT_CX,
            207.0,
            13,
            luma::TEXT,
            225,
            TextAlign::Center,
        );
    });
}

/// Render `NavDisplayMode::Lite` (轻打扰模式):
/// - Leaves >90% of the optical field of view completely transparent air (`luma::BG`).
/// - Minimal single bottom line (`"↑ 沿复兴中路 · 320m 后右转 · 18:50 到达"`).
/// - De-cardified sleek top turn banner sliding smoothly via `SpringPreset::Snappy`
///   (`y: -44.0 -> 18.0`, `opacity: 0.0 -> 1.0`, `depth::ELEVATED`) whenever near a junction
///   (`near_junction || dist_to_turn_m <= 80`) or toggled via CrownPress/TempleTap.
pub fn render_lite<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    summary: &NavSummary,
    sys: &SystemSnapshot,
    params: &NavRenderParams,
) {
    let m = clamp01(params.mode_morph);
    let lite_alpha = smoothstep(0.28, 1.0, m);
    if lite_alpha <= 0.01 {
        return;
    }

    // 1. Bottom ultra-minimal single-line status (`depth::SURFACE`, gentle slide-up on morph).
    let bottom_dy = (1.0 - lite_alpha) * 10.0;
    let bottom_props = VisualProps::IDENTITY
        .with_depth(depth::SURFACE)
        .with_offset(0.0, bottom_dy)
        .with_opacity(lite_alpha);
    painter.with_layer(bottom_props, |p| {
        let lite_line = format_lite_line(summary, sys);
        p.draw_text(
            lite_line.as_str(),
            VIEWPORT_CX,
            205.0,
            14,
            luma::TEXT,
            235,
            TextAlign::Center,
        );
    });

    // 2. De-cardified sleek near-junction turn banner (`y: -44 -> 18`, `opacity: 0 -> 1`, `ELEVATED`).
    let banner_op = clamp01(params.banner_t) * lite_alpha;
    if banner_op <= 0.01 {
        return;
    }
    let banner_y = lerp(-44.0, 18.0, params.banner_t);
    let banner_props = VisualProps::IDENTITY
        .with_depth(depth::ELEVATED)
        .with_offset(0.0, banner_y)
        .with_opacity(banner_op);

    painter.with_layer(banner_props, |p| {
        draw_lite_junction_banner(p, summary);
    });
}

/// De-cardified sleek junction turn banner anchored in local coordinates around `y = 0..38`.
/// Placed at `y = lerp(-44.0, 18.0, banner_t)` by [`render_lite`].
fn draw_lite_junction_banner<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    summary: &NavSummary,
) {
    let icon = maneuver_icon(summary.maneuver);
    let dist_str = format_dist_zh(summary.dist_to_turn_m);
    let instr_str = format_instruction(summary);

    let icon_sz = 26.0f32;
    let gap_icon = 10.0f32;
    let gap_mid = 10.0f32;
    let (dist_w, _) = painter.measure_text(dist_str.as_str(), 20);
    let (instr_w, _) = painter.measure_text(instr_str.as_str(), 15);
    let content_w = (icon_sz + gap_icon + dist_w + gap_mid + instr_w).min(VIEWPORT_W - 64.0);
    let band_w = (content_w + 40.0).clamp(220.0, VIEWPORT_W - 44.0);
    let band_rect = RectF::new(VIEWPORT_CX - band_w * 0.5, 0.0, band_w, 36.0);

    // Whisper-soft atmospheric top-to-bottom wash (zero boxed card border!).
    painter.fill_linear_grad_rect(
        band_rect,
        10.0,
        (band_rect.x, band_rect.y),
        (band_rect.x, band_rect.bottom()),
        luma::FAINT,
        luma::SUBTLE,
        18,
        56,
    );

    // Crisp single-row turn focal composition
    let cy = 17.5;
    let start_x = VIEWPORT_CX - content_w * 0.5;
    painter.draw_icon(
        icon,
        start_x + icon_sz * 0.5,
        cy,
        icon_sz,
        0.0,
        luma::BRIGHT,
        255,
    );

    let dist_x = start_x + icon_sz + gap_icon;
    painter.draw_text(
        dist_str.as_str(),
        dist_x,
        cy,
        20,
        luma::BRIGHT,
        255,
        TextAlign::Left,
    );

    let instr_x = dist_x + dist_w + gap_mid;
    painter.draw_text(
        instr_str.as_str(),
        instr_x,
        cy + 1.0,
        15,
        luma::TEXT,
        240,
        TextAlign::Left,
    );

    // Glowing optical accent hairline underlining the banner (flat caps: crisp & lean).
    let line_half = band_w * 0.38;
    painter.stroke_line(
        VIEWPORT_CX - line_half,
        band_rect.bottom(),
        VIEWPORT_CX + line_half,
        band_rect.bottom(),
        1.4,
        false,
        luma::BRIGHT,
        165,
    );
}

/// Render calm, zero-power idle state after `NavMessage::Stop` in demo-capable builds.
pub fn render_idle<B: RenderBackend>(painter: &mut StereoPainter<'_, B>) {
    painter.with_abs_depth(depth::SURFACE, |p| {
        p.draw_icon(Icon::NavCompass, VIEWPORT_CX, 92.0, 28.0, 0.0, luma::DIM, 200);
        p.draw_text(
            "导航已结束",
            VIEWPORT_CX,
            126.0,
            16,
            luma::TEXT,
            210,
            TextAlign::Center,
        );
        p.draw_text(
            "等待手机高德导航 · 按压表冠预览演示",
            VIEWPORT_CX,
            148.0,
            12,
            luma::DIM,
            170,
            TextAlign::Center,
        );
    });
}

/// Render calm, zero-power standby state when no phone navigation session is active.
pub fn render_standby<B: RenderBackend>(painter: &mut StereoPainter<'_, B>) {
    painter.with_abs_depth(depth::SURFACE, |p| {
        p.draw_icon(Icon::NavCompass, VIEWPORT_CX, 92.0, 28.0, 0.0, luma::DIM, 200);
        p.draw_text(
            "未在导航",
            VIEWPORT_CX,
            126.0,
            16,
            luma::TEXT,
            215,
            TextAlign::Center,
        );
        p.draw_text(
            "手机打开高德或百度导航后自动同步",
            VIEWPORT_CX,
            148.0,
            12,
            luma::DIM,
            170,
            TextAlign::Center,
        );
    });
}
