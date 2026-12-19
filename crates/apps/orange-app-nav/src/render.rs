//! Dual-mode optical rendering pipelines for `orange-app-nav`:
//! - [`render_immersive_3d`]: 3D extruded wireframe city, glowing multi-pass route ribbon,
//!   POI diamond reticles + Chinese labels, ego arrow, soft edge fade, focal turn header,
//!   and bottom ETA bar.
//! - [`render_lite`]: ultra-transparent Light-Disturbance (轻打扰) HUD leaving >90% FOV open
//!   with a single bottom line and snappy slide-down junction turn banner.
//! - [`render_idle`]: calm zero-motion end-of-navigation indicator.

use core::f32::consts::PI;

use orange_anim::{clamp, clamp01, lerp, smoothstep};
use orange_app_sdk::SystemSnapshot;
use orange_icons::Icon;
use orange_protocol::nav::{
    MAX_BUILDINGS, MAX_POIS, NavSummary, NavVectorFrame,
};
use orange_ui::{
    RectF, RenderBackend, StereoPainter, TextAlign, VIEWPORT_CX, VIEWPORT_W, VisualProps, depth,
    luma,
};

use crate::format::{
    format_dist_zh, format_eta_line, format_instruction, format_lite_line, maneuver_icon,
};
use crate::proj::{
    Camera3D, ProjectedBox, sort_boxes_back_to_front, transform_ego_xz,
};

/// Maximum subdivided route vertices drawn on the stack (zero heap allocation).
const MAX_SUBDIV_ROUTE: usize = 56;

/// Target maximum world length (meters) per subdivided route segment for smooth perspective
/// width tapering and continuous binocular depth progression.
const ROUTE_SUBDIV_STEP_M: f32 = 6.5;

/// Floating height (meters) of POI diamond markers above the ground plane.
const POI_FLOAT_Y_M: f32 = 4.2;

/// Bottom screen-Y cutoff for the glowing route ribbon so it emanates cleanly from the
/// ego arrow (`cy = 178`) without extending downward behind the bottom ETA bar (`y = 207`).
const ROUTE_MAX_SCREEN_Y: f32 = 184.0;

/// Clip a projected screen-space segment to `sy <= max_y` so route geometry never bleeds
/// into the bottom ETA typography band.
#[inline]
fn clip_segment_bottom_y(
    x0: f32,
    y0: f32,
    x1: f32,
    y1: f32,
    max_y: f32,
) -> Option<(f32, f32, f32, f32)> {
    if y0 > max_y && y1 > max_y {
        return None;
    }
    if y0 <= max_y && y1 <= max_y {
        return Some((x0, y0, x1, y1));
    }
    let dy = y1 - y0;
    if libm::fabsf(dy) <= 1e-5 {
        return None;
    }
    let t = clamp01((max_y - y0) / dy);
    let cx = lerp(x0, x1, t);
    if y0 > max_y {
        Some((cx, max_y, x1, y1))
    } else {
        Some((x0, y0, cx, max_y))
    }
}

/// Snapshots of animated visual parameters passed into render functions.
#[derive(Debug, Clone, Copy)]
pub struct NavRenderParams {
    /// Nonlinear mode morph factor (`0.0` = pure `Immersive3D`, `1.0` = pure `Lite`).
    pub mode_morph: f32,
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
    /// Whether ego is currently moving (for subtle route flow pulses).
    pub is_moving: bool,
}

/// Render the `Immersive3D` 3D wireframe city, glowing route, POIs, ego arrow, edge fade,
/// elevated turn header, and bottom ETA bar.
pub fn render_immersive_3d<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    summary: &NavSummary,
    frame: &NavVectorFrame,
    sys: &SystemSnapshot,
    params: &NavRenderParams,
) {
    let m = clamp01(params.mode_morph);
    let imm_alpha = 1.0 - smoothstep(0.0, 0.72, m);
    if imm_alpha <= 0.01 {
        return;
    }

    let use_backend_depth = libm::fabsf(params.eye_sign) <= 1e-4;
    let cam = Camera3D::chase_cam(params.head_yaw_deg, params.eye_sign, sys.parallax_scale());

    // Gentle pull-back zoom & depth recession during 3D -> Lite morph.
    let world_scale = lerp(1.0, 0.94, m);
    let world_layer = VisualProps::scaled_around(VIEWPORT_CX, 126.0, world_scale)
        .with_opacity(imm_alpha);

    painter.with_layer(world_layer, |p| {
        // 1. Whisper-faint perspective road corridor curb rails grounding the street plane.
        draw_road_corridor_guides(
            p,
            &cam,
            params.ego_dz_m,
            params.ego_yaw_rad,
            use_backend_depth,
            imm_alpha,
        );

        // 2. True 3D Extruded Perspective Wireframe City (back-to-front painter's order).
        draw_3d_buildings(
            p,
            &cam,
            frame,
            params.ego_dz_m,
            params.ego_yaw_rad,
            use_backend_depth,
            imm_alpha,
        );

        // 3. Glowing Route Ribbon rendered crisply above ground & translucent city footprints.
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

        // 4. Floating POI Diamond Markers + Chinese Labels.
        draw_pois(
            p,
            &cam,
            frame,
            params.ego_dz_m,
            params.ego_yaw_rad,
            use_backend_depth,
            imm_alpha,
        );

        // 5. Crisp Bottom Ego Delta Arrow.
        draw_ego_arrow(p, frame, params.ego_yaw_rad, use_backend_depth, imm_alpha);
    });

    // 6. Soft horizon & border waveguide fade BEFORE crisp foreground HUD typography!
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

    // 7. Top Focal Turn Guidance on `depth::ELEVATED` (glides subtly up during 3D -> Lite morph).
    let header_dy = -14.0 * smoothstep(0.0, 0.75, m);
    let header_props = VisualProps::IDENTITY
        .with_depth(depth::ELEVATED)
        .with_offset(0.0, header_dy)
        .with_opacity(imm_alpha);
    painter.with_layer(header_props, |p| {
        draw_top_focal_turn_header(p, summary);
    });

    // 8. Bottom ETA line on `depth::SURFACE` (`"18:50 到达 · 1.4公里 · 3分钟"`).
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

/// Render subtle receding sidewalk curb ticks/lines along the central street corridor.
fn draw_road_corridor_guides<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    cam: &Camera3D,
    ego_dz_m: f32,
    ego_yaw_rad: f32,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    let curb_x = 5.4f32;
    let z_steps = [0.0f32, 12.0, 26.0, 44.0, 68.0];
    for &side in &[-curb_x, curb_x] {
        for w in z_steps.windows(2) {
            let p0_xz = transform_ego_xz(side, w[0], ego_dz_m, ego_yaw_rad);
            let p1_xz = transform_ego_xz(side, w[1], ego_dz_m, ego_yaw_rad);
            if let Some((s0, s1)) =
                cam.project_segment_world((p0_xz.0, 0.0, p0_xz.1), (p1_xz.0, 0.0, p1_xz.1))
            {
                let z_mid = 0.5 * (s0.z_cam + s1.z_cam);
                let fog = cam.fog_attenuation(z_mid);
                if fog <= 0.02 {
                    continue;
                }
                let alpha = luma::scale_alpha(58, fog);
                let d_px = if use_backend_depth {
                    cam.stereo_depth_px(z_mid) * depth_scale
                } else {
                    0.0
                };
                painter.with_abs_depth(d_px, |p| {
                    p.stroke_line(s0.sx, s0.sy, s1.sx, s1.sy, 1.0, false, luma::SUBTLE, alpha);
                });
            }
        }
    }
}

/// Render extruded 3D buildings in strict back-to-front painter's order with shaded translucent
/// faces, crisp wireframe edges, binocular depth stratification, and smooth distance fog.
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

    sort_boxes_back_to_front(&mut boxes[..count]);

    for pb in &boxes[..count] {
        let fog = pb.fog_01;
        let d_px = if use_backend_depth {
            pb.stereo_depth_px * depth_scale
        } else {
            0.0
        };
        let c = &pb.corners;

        painter.with_abs_depth(d_px, |p| {
            // --- Pass A: Soft low-luma shaded front/side walls ---
            for i in 0..4 {
                if !pb.wall_visible[i] {
                    continue;
                }
                let j = (i + 1) & 3;
                let quad = [c[i], c[j], c[j + 4], c[i + 4]];
                let shade = pb.wall_shade[i];
                let fill_luma = luma::lerp_luma(24, 46, shade);
                let fill_alpha = luma::scale_alpha(96, fog * lerp(0.75, 1.0, shade));
                p.fill_poly(&quad, fill_luma, fill_alpha);
            }

            // --- Pass B: Soft luminous roof face ---
            if pb.roof_visible {
                let roof = [c[4], c[5], c[6], c[7]];
                let roof_alpha = luma::scale_alpha(112, fog);
                p.fill_poly(&roof, 54, roof_alpha);
            }

            // --- Pass C: Crisp wireframe edges (fading smoothly into distance fog) ---
            let edge_w_scale = clamp(32.0 / pb.center_z_cam.max(12.0), 0.72, 1.25);

            // Track which vertical pillars belong to at least one visible wall.
            let mut pillar_visible = [false; 4];
            let mut pillar_shade = [0.0f32; 4];

            for i in 0..4 {
                if !pb.wall_visible[i] {
                    continue;
                }
                let j = (i + 1) & 3;
                pillar_visible[i] = true;
                pillar_visible[j] = true;
                if pb.wall_shade[i] > pillar_shade[i] {
                    pillar_shade[i] = pb.wall_shade[i];
                }
                if pb.wall_shade[i] > pillar_shade[j] {
                    pillar_shade[j] = pb.wall_shade[i];
                }

                // Visible ground base edge (softer grounding wireframe)
                let base_alpha = luma::scale_alpha(150, fog);
                p.stroke_line(
                    c[i].0,
                    c[i].1,
                    c[j].0,
                    c[j].1,
                    0.95 * edge_w_scale,
                    false,
                    luma::DIM,
                    base_alpha,
                );
            }

            // Visible vertical corner pillars
            for i in 0..4 {
                if !pillar_visible[i] {
                    continue;
                }
                let v_luma = luma::lerp_luma(luma::DIM, luma::TEXT, pillar_shade[i]);
                let v_alpha = luma::scale_alpha(200, fog);
                p.stroke_line(
                    c[i].0,
                    c[i].1,
                    c[i + 4].0,
                    c[i + 4].1,
                    1.05 * edge_w_scale,
                    false,
                    v_luma,
                    v_alpha,
                );
            }

            // Crisp roof perimeter (highest contrast architectural outline)
            if pb.roof_visible {
                let roof_pts = [c[4], c[5], c[6], c[7]];
                let roof_edge_alpha = luma::scale_alpha(232, fog);
                p.stroke_polyline(
                    &roof_pts,
                    1.20 * edge_w_scale,
                    true,
                    luma::TEXT,
                    roof_edge_alpha,
                );
            } else {
                // Draw top edges of visible walls if camera is below roof height
                for i in 0..4 {
                    if !pb.wall_visible[i] {
                        continue;
                    }
                    let j = (i + 1) & 3;
                    let top_alpha = luma::scale_alpha(220, fog);
                    p.stroke_line(
                        c[i + 4].0,
                        c[i + 4].1,
                        c[j + 4].0,
                        c[j + 4].1,
                        1.15 * edge_w_scale,
                        false,
                        luma::TEXT,
                        top_alpha,
                    );
                }
            }
        });
    }
}

/// Render the multi-pass **Glowing Route Ribbon** (wide dim atmospheric glow + bright crisp core)
/// subdivided smoothly for accurate perspective tapering and depth progression.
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

    // Subdivide route polyline into <= ROUTE_SUBDIV_STEP_M spans in ego-interpolated world space.
    let mut world_pts = [(0.0f32, 0.0f32); MAX_SUBDIV_ROUTE];

    let first = frame.route[0];
    world_pts[0] = transform_ego_xz(
        (first.x_dm as f32) * 0.1,
        (first.z_dm as f32) * 0.1,
        ego_dz_m,
        ego_yaw_rad,
    );
    let mut pt_count = 1usize;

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
        let divs = clamp(libm::ceilf(seg_len / ROUTE_SUBDIV_STEP_M), 1.0, 6.0) as usize;
        for step in 1..=divs {
            if pt_count >= MAX_SUBDIV_ROUTE {
                break;
            }
            let t = (step as f32) / (divs as f32);
            world_pts[pt_count] = (lerp(a.0, b.0, t), lerp(a.1, b.1, t));
            pt_count += 1;
        }
        if pt_count >= MAX_SUBDIV_ROUTE {
            break;
        }
    }

    if pt_count < 2 {
        return;
    }

    // Draw far-to-near so near segments naturally layer atop distant turn segments.
    // Pass 1: Wide dim outer glow ribbon.
    for idx in (0..(pt_count - 1)).rev() {
        let p0 = world_pts[idx];
        let p1 = world_pts[idx + 1];
        if let Some((s0, s1)) = cam.project_segment_world((p0.0, 0.05, p0.1), (p1.0, 0.05, p1.1)) {
            let Some((ax, ay, bx, by)) =
                clip_segment_bottom_y(s0.sx, s0.sy, s1.sx, s1.sy, ROUTE_MAX_SCREEN_Y)
            else {
                continue;
            };
            let z_mid = 0.5 * (s0.z_cam + s1.z_cam);
            let fog = cam.fog_attenuation(z_mid);
            if fog <= 0.02 {
                continue;
            }
            let persp = clamp(30.0 / z_mid.max(10.0), 0.38, 1.35);
            let glow_w = 10.5 * persp;
            let glow_alpha = luma::scale_alpha(92, fog);
            let d_px = if use_backend_depth {
                cam.stereo_depth_px(z_mid) * depth_scale
            } else {
                0.0
            };
            painter.with_abs_depth(d_px, |p| {
                p.stroke_line(ax, ay, bx, by, glow_w, true, luma::SUBTLE, glow_alpha);
            });
        }
    }

    // Pass 2: Bright razor-sharp route core + gentle directional flow shimmer.
    let seg_total = (pt_count - 1) as f32;
    for idx in (0..(pt_count - 1)).rev() {
        let p0 = world_pts[idx];
        let p1 = world_pts[idx + 1];
        if let Some((s0, s1)) = cam.project_segment_world((p0.0, 0.08, p0.1), (p1.0, 0.08, p1.1)) {
            let Some((ax, ay, bx, by)) =
                clip_segment_bottom_y(s0.sx, s0.sy, s1.sx, s1.sy, ROUTE_MAX_SCREEN_Y)
            else {
                continue;
            };
            let z_mid = 0.5 * (s0.z_cam + s1.z_cam);
            let fog = cam.fog_attenuation(z_mid);
            if fog <= 0.02 {
                continue;
            }
            let persp = clamp(30.0 / z_mid.max(10.0), 0.38, 1.35);
            let core_w = 3.8 * persp;
            let mid_w = 6.2 * persp;

            // Optional subtle traveling energy highlight gliding forward along the route
            let pulse_boost = if is_moving {
                let frac = (idx as f32) / seg_total.max(1.0);
                let wave = 0.5 + 0.5 * libm::cosf((frac * 2.5 - pulse_phase) * 2.0 * PI);
                wave * 0.14
            } else {
                0.0
            };
            let core_luma = luma::lerp_luma(220, luma::BRIGHT, 0.65 + pulse_boost * 2.5);
            let mid_alpha = luma::scale_alpha(132, fog);
            let core_alpha = luma::scale_alpha(248, fog);

            let d_px = if use_backend_depth {
                cam.stereo_depth_px(z_mid) * depth_scale
            } else {
                0.0
            };
            painter.with_abs_depth(d_px, |p| {
                p.stroke_line(ax, ay, bx, by, mid_w, true, luma::DIM, mid_alpha);
                p.stroke_line(ax, ay, bx, by, core_w, true, core_luma, core_alpha);
            });
        }
    }
}

/// Render floating POI diamond markers (`Icon::PoiDiamond`), delicate ground tethers,
/// and crisp Chinese labels (`全家便利店`, `星巴克`) sorted back-to-front.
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
    }

    let mut items = [PoiItem {
        idx: 0,
        sx: 0.0,
        sy: 0.0,
        base_sx: 0.0,
        base_sy: 0.0,
        z_cam: 0.0,
        fog: 0.0,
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
        if fog <= 0.05 || top.sx < 22.0 || top.sx > VIEWPORT_W - 22.0 || top.sy < 46.0 || top.sy > 192.0 {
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
        };
        count += 1;
    }

    // Insertion sort back-to-front (largest z_cam first)
    for i in 1..count {
        let key = items[i];
        let mut j = i;
        while j > 0 && items[j - 1].z_cam < key.z_cam {
            items[j] = items[j - 1];
            j -= 1;
        }
        items[j] = key;
    }

    for item in &items[..count] {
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
            // Subtle optical ground tether from diamond down to street footprint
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
            p.draw_icon(
                Icon::PoiDiamond,
                item.sx,
                item.sy,
                diamond_sz,
                0.0,
                luma::BRIGHT,
                icon_alpha,
            );

            // Position label cleanly outward from road center so it never overlaps the glowing route!
            let label = poi.name.as_str();
            let (tw, _) = p.measure_text(label, 13);
            let gap = diamond_sz * 0.65 + 4.0;
            let (tx, align) = if item.sx >= VIEWPORT_CX {
                let x = item.sx + gap;
                if x + tw <= VIEWPORT_W - 24.0 {
                    (x, TextAlign::Left)
                } else {
                    ((item.sx - gap).max(24.0 + tw), TextAlign::Right)
                }
            } else {
                let x = item.sx - gap;
                if x - tw >= 24.0 {
                    (x, TextAlign::Right)
                } else {
                    ((item.sx + gap).min(VIEWPORT_W - 24.0 - tw), TextAlign::Left)
                }
            };
            p.draw_text(
                label,
                tx,
                item.sy,
                13,
                luma::TEXT,
                text_alpha,
                align,
            );
        });
    }
}

/// Draw the crisp bottom ego heading chevron (`Icon::EgoArrow`) with a soft optical anchor ring.
fn draw_ego_arrow<B: RenderBackend>(
    painter: &mut StereoPainter<'_, B>,
    frame: &NavVectorFrame,
    ego_yaw_rad: f32,
    use_backend_depth: bool,
    depth_scale: f32,
) {
    let cx = VIEWPORT_CX;
    let cy = 178.0;
    // Gentle micro-tilt coupled to heading interpolation / heading sway (clamped to ±10°).
    let sway_rad = clamp(
        ego_yaw_rad * 0.45 + ((frame.heading_cdeg as f32) * 0.01 * (PI / 180.0)) * 0.12,
        -0.18,
        0.18,
    );
    let d_px = if use_backend_depth {
        3.2 * depth_scale
    } else {
        0.0
    };
    painter.with_abs_depth(d_px, |p| {
        p.stroke_circle(cx, cy + 1.5, 13.5, 1.1, luma::SUBTLE, 95);
        p.draw_icon(Icon::EgoArrow, cx, cy, 19.0, sway_rad, luma::BRIGHT, 255);
    });
}

/// Draw the sleek single-row top focal turn header:
/// `[Turn Arrow Icon]  197米  右转进入 复兴中路` centered cleanly at `y = 24..34`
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
    let icon_cy = 27.5;
    let dist_x = start_x + icon_sz + gap_icon;
    let instr_x = dist_x + dist_w + gap_mid;

    painter.draw_icon(icon, icon_cx, icon_cy, icon_sz, 0.0, luma::BRIGHT, 255);
    painter.draw_text(
        dist_str.as_str(),
        dist_x,
        27.5,
        22,
        luma::BRIGHT,
        255,
        TextAlign::Left,
    );
    // Offset +3.0 px vertically so `14px` instruction aligns cleanly along the `22px` baseline.
    painter.draw_text(
        instr_str.as_str(),
        instr_x,
        30.5,
        14,
        luma::TEXT,
        240,
        TextAlign::Left,
    );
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

    // Glowing optical accent hairline underlining the banner
    let line_half = band_w * 0.38;
    painter.stroke_line(
        VIEWPORT_CX - line_half,
        band_rect.bottom(),
        VIEWPORT_CX + line_half,
        band_rect.bottom(),
        1.4,
        true,
        luma::BRIGHT,
        165,
    );
}

/// Render calm, zero-power idle state after `NavMessage::Stop`.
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
