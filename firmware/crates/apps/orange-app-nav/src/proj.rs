//! True 3D perspective & stereoscopic projection math for `orange-app-nav`.
//!
//! World coordinate system (right-handed, ego-centered, in meters):
//! - `+X`: right of ego
//! - `+Y`: up from road surface (`y = 0.0` is road level)
//! - `+Z`: forward ahead of ego
//!
//! Waveguide screen coordinate system (`540.0 × 220.0`):
//! - `+X`: right (`0.0..=540.0`)
//! - `+Y`: down (`0.0..=220.0`)
//!
//! All math is `no_std`, zero-allocation, and strictly guarded against near-plane
//! division by zero, behind-camera inversion, and non-finite inputs.

use core::f32::consts::PI;

use libm::{cosf, hypotf, sinf};
use orange_anim::{clamp, clamp01, smoothstep};
use orange_protocol::nav::BuildingFootprint;
use orange_ui::{VIEWPORT_CX, depth};

/// Near clipping plane in camera space (meters). Vertices closer than this are clipped/rejected
/// to prevent behind-camera projection or division by zero.
pub const NEAR_CLIP_Z: f32 = 2.0;

/// Far clipping plane in camera space (meters) beyond which city geometry is culled.
pub const FAR_CLIP_Z: f32 = 140.0;

/// Distance fog start in camera space (meters).
pub const FOG_START_M: f32 = 46.0;

/// Distance fog full fadeout in camera space (meters).
pub const FOG_END_M: f32 = 128.0;

/// Aesthetic vertical scale applied to real-world building heights so roofs & street canyons
/// read cleanly inside the wide `540 × 220` waveguide aspect ratio without intruding into the
/// top turn header band.
pub const BUILDING_HEIGHT_SCALE: f32 = 0.28;

/// Maximum binocular depth plane (`px`) assigned to 3D city geometry so the world always
/// remains comfortably behind the `depth::ELEVATED` (`4.0`) focal turn header.
pub const MAX_WORLD_DEPTH_PX: f32 = 3.5;

/// 3D point `(x, y, z)` in camera or world meters.
pub type Vec3 = (f32, f32, f32);

/// Screen-space projected 3D point with positive camera-space depth `z_cam`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ProjectedPoint {
    pub sx: f32,
    pub sy: f32,
    pub z_cam: f32,
}

impl ProjectedPoint {
    #[inline]
    pub const fn xy(self) -> (f32, f32) {
        (self.sx, self.sy)
    }
}

/// Projected 3D extruded building box prepared for painter's-algorithm wireframe + shaded fill.
#[derive(Debug, Clone, Copy)]
pub struct ProjectedBox {
    /// 8 screen-space corners: `0..4` ground base footprint, `4..8` extruded roof.
    pub corners: [(f32, f32); 8],
    /// Camera-space Z distance of the building centroid (used for back-to-front sorting).
    pub center_z_cam: f32,
    /// Minimum camera-space Z among the 8 corners.
    pub near_z_cam: f32,
    /// Whether each of the 4 vertical side walls (`(i, (i+1)%4)`) faces the camera.
    pub wall_visible: [bool; 4],
    /// Normalized directional shading `[0.0..=1.0]` for each vertical side wall.
    pub wall_shade: [f32; 4],
    /// Whether the flat roof (`4, 5, 6, 7`) is visible from the elevated camera.
    pub roof_visible: bool,
    /// Distance fog visibility factor in `[0.0..=1.0]` (`1.0` = crisp near, `0.0` = fogged out).
    pub fog_01: f32,
    /// Binocular stereo depth disparity (`px`) corresponding to this building's depth.
    pub stereo_depth_px: f32,
}

/// 3D perspective & off-axis stereoscopic camera overlooking the urban street corridor.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Camera3D {
    /// Camera X position in world meters (`+X` right).
    pub pos_x_m: f32,
    /// Camera height above road plane in meters (`+Y` up).
    pub pos_y_m: f32,
    /// Camera Z position relative to ego in meters (`< 0` behind ego).
    pub pos_z_m: f32,
    /// Downward pitch angle in radians (`> 0` looks downward toward road).
    pub pitch_rad: f32,
    /// Camera yaw angle in radians (`> 0` turns right, coupled subtly to head IMU yaw).
    pub yaw_rad: f32,
    /// Isotropic focal length in logical waveguide pixels.
    pub focal_px: f32,
    /// Optical horizontal principal point (`270.0`).
    pub cx: f32,
    /// Optical vertical principal point (`148.0`), lowering the 3D skyline cleanly below the top HUD.
    pub cy: f32,
    /// Half inter-pupillary world baseline in meters for authentic binocular 3D shift.
    pub stereo_half_base_m: f32,
    /// Zero-disparity convergence horizon distance in meters.
    pub focus_z_m: f32,
    /// Active eye sign (`+1.0` Left, `-1.0` Right, `0.0` Mono / backend-depth mode).
    pub eye_sign: f32,
    /// Global user parallax multiplier (`sys.parallax_scale()`).
    pub parallax_scale: f32,
}

impl Default for Camera3D {
    fn default() -> Self {
        Self::chase_cam(0.0, 0.0, 1.0)
    }
}

impl Camera3D {
    /// Elevated 3D drone orbital chase camera tuned for `540 × 220` AR waveguides.
    ///
    /// Orbits freely 360° around the ego anchor as the wearer turns their head (`yaw_parallax_deg`
    /// in `[-180°, +180°]`), allowing full natural look-around inspection of surrounding 3D buildings,
    /// streets, and shops on the left, right, and behind.
    ///
    /// - `yaw_parallax_deg`: head-yaw look-around angle in degrees (`-180.0..=180.0`).
    /// - `eye_sign`: `+1.0` Left eye, `-1.0` Right eye, `0.0` when stereo disparity is
    ///   delegated to `StereoPainter::with_abs_depth`.
    /// - `parallax_scale`: global user stereo intensity (`0.0..=1.6`).
    pub fn chase_cam(yaw_parallax_deg: f32, eye_sign: f32, parallax_scale: f32) -> Self {
        let wrapped_yaw = wrap_deg_180(yaw_parallax_deg);
        let yaw_rad = wrapped_yaw * (PI / 180.0);
        // Elevated 3D drone orbital chase camera around ego (0, 0, 0) at radius 26m, altitude 25m,
        // pitched down 32° so the route corridor, building footprints/roofs, and surrounding shops
        // read cleanly without cluttering the narrow 540 × 220 waveguide.
        let orbit_r = 26.0f32;
        let pos_x_m = -orbit_r * sinf(yaw_rad);
        let pos_z_m = -orbit_r * cosf(yaw_rad);
        Self {
            pos_x_m,
            pos_y_m: 25.0,
            pos_z_m,
            pitch_rad: 32.0 * (PI / 180.0),
            yaw_rad,
            focal_px: 235.0,
            cx: VIEWPORT_CX,
            cy: 150.0,
            stereo_half_base_m: 0.42,
            focus_z_m: 115.0,
            eye_sign: clamp(eye_sign, -1.0, 1.0),
            parallax_scale: clamp(parallax_scale, 0.0, 2.0),
        }
    }

    /// Transform a world point `(wx, wy, wz)` (meters) into camera space `(x_cam, y_cam, z_cam)`.
    ///
    /// Applies camera translation, subtle yaw parallax rotation, true stereoscopic camera-X
    /// shift (`eye_sign * stereo_half_base_m * parallax_scale`), and downward camera pitch.
    #[inline]
    pub fn world_to_cam(&self, wx: f32, wy: f32, wz: f32) -> (f32, f32, f32) {
        if !wx.is_finite() || !wy.is_finite() || !wz.is_finite() {
            return (0.0, 0.0, -1.0);
        }
        let dx = wx - self.pos_x_m;
        let dy = wy - self.pos_y_m;
        let dz = wz - self.pos_z_m;

        // Rotate world by -yaw_rad around +Y.
        let cos_y = cosf(self.yaw_rad);
        let sin_y = sinf(self.yaw_rad);
        let rx = dx * cos_y - dz * sin_y;
        let rz1 = dx * sin_y + dz * cos_y;

        // True binocular camera shift: Left eye (+1) sits at -half_base in world X,
        // shifting near objects rightward (+X) in the left eye (nasal convergence).
        let x_cam = rx + self.eye_sign * self.stereo_half_base_m * self.parallax_scale;

        // Pitch camera downward by +pitch_rad (rotates world points upward in camera frame).
        let cos_p = cosf(self.pitch_rad);
        let sin_p = sinf(self.pitch_rad);
        let z_cam = rz1 * cos_p - dy * sin_p;
        let y_cam = dy * cos_p + rz1 * sin_p;

        (x_cam, y_cam, z_cam)
    }

    /// Project a camera-space point `(x_cam, y_cam, z_cam)` to waveguide screen coordinates.
    ///
    /// Returns `None` if behind the near plane (`z_cam < NEAR_CLIP_Z`) or non-finite.
    #[inline]
    pub fn cam_to_screen(&self, x_cam: f32, y_cam: f32, z_cam: f32) -> Option<ProjectedPoint> {
        if !x_cam.is_finite()
            || !y_cam.is_finite()
            || !z_cam.is_finite()
            || z_cam < NEAR_CLIP_Z
        {
            return None;
        }
        let inv_z = 1.0 / z_cam;
        // Off-axis frustum shift aligns zero stereo disparity at `focus_z_m` with zero keystoning.
        let frustum_shift = if self.focus_z_m > NEAR_CLIP_Z {
            self.eye_sign * self.focal_px * self.stereo_half_base_m * self.parallax_scale
                / self.focus_z_m
        } else {
            0.0
        };
        let sx = self.cx + self.focal_px * x_cam * inv_z - frustum_shift;
        let sy = self.cy - self.focal_px * y_cam * inv_z;
        if !sx.is_finite() || !sy.is_finite() {
            return None;
        }
        Some(ProjectedPoint { sx, sy, z_cam })
    }

    /// Project a 3D world point `(wx, wy, wz)` (meters) directly to screen coordinates.
    #[inline]
    pub fn project_world(&self, wx: f32, wy: f32, wz: f32) -> Option<ProjectedPoint> {
        let (xc, yc, zc) = self.world_to_cam(wx, wy, wz);
        self.cam_to_screen(xc, yc, zc)
    }

    /// Clip a 3D camera-space segment `(a, b)` cleanly against `z_cam >= NEAR_CLIP_Z`.
    ///
    /// Guarantees neither endpoint can ever divide by zero or flip behind the camera.
    pub fn clip_segment_cam(&self, a: Vec3, b: Vec3) -> Option<(Vec3, Vec3)> {
        if !a.0.is_finite()
            || !a.1.is_finite()
            || !a.2.is_finite()
            || !b.0.is_finite()
            || !b.1.is_finite()
            || !b.2.is_finite()
        {
            return None;
        }
        let a_in = a.2 >= NEAR_CLIP_Z;
        let b_in = b.2 >= NEAR_CLIP_Z;
        if !a_in && !b_in {
            return None;
        }
        if a_in && b_in {
            return Some((a, b));
        }
        let dz = b.2 - a.2;
        if libm::fabsf(dz) <= 1e-6 {
            return None;
        }
        let t = clamp01((NEAR_CLIP_Z - a.2) / dz);
        let clip_pt = (
            a.0 + (b.0 - a.0) * t,
            a.1 + (b.1 - a.1) * t,
            NEAR_CLIP_Z,
        );
        if !a_in {
            Some((clip_pt, b))
        } else {
            Some((a, clip_pt))
        }
    }

    /// Transform, near-plane-clip, and project a 3D world line segment.
    pub fn project_segment_world(
        &self,
        p0: (f32, f32, f32),
        p1: (f32, f32, f32),
    ) -> Option<(ProjectedPoint, ProjectedPoint)> {
        let c0 = self.world_to_cam(p0.0, p0.1, p0.2);
        let c1 = self.world_to_cam(p1.0, p1.1, p1.2);
        let (ca, cb) = self.clip_segment_cam(c0, c1)?;
        let sa = self.cam_to_screen(ca.0, ca.1, ca.2)?;
        let sb = self.cam_to_screen(cb.0, cb.1, cb.2)?;
        Some((sa, sb))
    }

    /// Compute the exact binocular disparity depth (`px`) for a 3D object at camera depth `z_cam`.
    ///
    /// Matches the exact off-axis stereo shift in [`Self::cam_to_screen`] so rendering through
    /// `StereoPainter::with_abs_depth` yields identical depth stratification when `eye_sign == 0.0`.
    #[inline]
    pub fn stereo_depth_px(&self, z_cam: f32) -> f32 {
        if !z_cam.is_finite() || z_cam <= NEAR_CLIP_Z {
            return depth::CHROME;
        }
        let inv_focus = if self.focus_z_m > NEAR_CLIP_Z {
            1.0 / self.focus_z_m
        } else {
            0.0
        };
        let raw = self.focal_px * self.stereo_half_base_m * (1.0 / z_cam - inv_focus);
        clamp(raw, 0.0, MAX_WORLD_DEPTH_PX)
    }

    /// Smooth distance-fog visibility factor (`1.0` near camera -> `0.0` at far horizon).
    #[inline]
    pub fn fog_attenuation(&self, z_cam: f32) -> f32 {
        if !z_cam.is_finite() || z_cam >= FOG_END_M {
            return 0.0;
        }
        1.0 - smoothstep(FOG_START_M, FOG_END_M, z_cam)
    }

    /// Project an ego-relative [`BuildingFootprint`] (decimeters) into a [`ProjectedBox`]
    /// with backface visibility, directional shading, distance fog, and stereo depth.
    pub fn project_building(
        &self,
        b: &BuildingFootprint,
        ego_dz_m: f32,
        ego_yaw_rad: f32,
    ) -> Option<ProjectedBox> {
        let cx_raw = (b.cx_dm as f32) * 0.1;
        let cz_raw = (b.cz_dm as f32) * 0.1;
        let hw = clamp((b.w_dm as f32) * 0.05, 0.6, 40.0);
        let hd = clamp((b.d_dm as f32) * 0.05, 0.6, 40.0);
        let h_eff = clamp((b.h_dm as f32) * 0.1 * BUILDING_HEIGHT_SCALE, 1.5, 22.0);
        let yaw_rad = (b.yaw_cdeg as f32) * 0.01 * (PI / 180.0);

        let cos_b = cosf(yaw_rad);
        let sin_b = sinf(yaw_rad);

        // 4 ground footprint offsets ordered counter-clockwise in (X right, Z forward):
        // 0: front-left (-hw, -hd), 1: front-right (+hw, -hd),
        // 2: back-right (+hw, +hd), 3: back-left (-hw, +hd).
        let local_xz = [(-hw, -hd), (hw, -hd), (hw, hd), (-hw, hd)];
        let mut world_xz = [(0.0f32, 0.0f32); 4];
        for i in 0..4 {
            let (lx, lz) = local_xz[i];
            let rx = cx_raw + lx * cos_b + lz * sin_b;
            let rz = cz_raw - lx * sin_b + lz * cos_b;
            world_xz[i] = transform_ego_xz(rx, rz, ego_dz_m, ego_yaw_rad);
        }

        // Centroid check for fast culling & painter's sort depth.
        let (center_wx, center_wz) = transform_ego_xz(cx_raw, cz_raw, ego_dz_m, ego_yaw_rad);
        let (_, _, center_z_cam) = self.world_to_cam(center_wx, h_eff * 0.5, center_wz);
        if !(NEAR_CLIP_Z..=FAR_CLIP_Z).contains(&center_z_cam) {
            return None;
        }
        let fog_01 = self.fog_attenuation(center_z_cam);
        if fog_01 <= 0.015 {
            return None;
        }

        // Project all 8 corners (0..4 base, 4..8 roof).
        let mut corners = [(0.0f32, 0.0f32); 8];
        let mut near_z_cam = f32::MAX;
        let mut min_sx = f32::MAX;
        let mut max_sx = f32::MIN;
        let mut min_sy = f32::MAX;
        let mut max_sy = f32::MIN;

        for i in 0..4 {
            let (wx, wz) = world_xz[i];
            let pb = self.project_world(wx, 0.0, wz)?;
            let pt = self.project_world(wx, h_eff, wz)?;

            corners[i] = pb.xy();
            corners[i + 4] = pt.xy();

            if pb.z_cam < near_z_cam {
                near_z_cam = pb.z_cam;
            }
            if pt.z_cam < near_z_cam {
                near_z_cam = pt.z_cam;
            }

            for &(sx, sy) in &[pb.xy(), pt.xy()] {
                if sx < min_sx {
                    min_sx = sx;
                }
                if sx > max_sx {
                    max_sx = sx;
                }
                if sy < min_sy {
                    min_sy = sy;
                }
                if sy > max_sy {
                    max_sy = sy;
                }
            }
        }

        // Frustum reject boxes completely outside extended screen bounds.
        if max_sx < -60.0 || min_sx > 600.0 || max_sy < -80.0 || min_sy > 280.0 {
            return None;
        }

        // Cull tiny distant sub-4px boxes that add visual speckle and burn GPU command words.
        if (max_sx - min_sx) < 4.0 || (max_sy - min_sy) < 4.0 {
            return None;
        }

        // Backface culling & directional shading for each of the 4 vertical walls.
        let mut wall_visible = [false; 4];
        let mut wall_shade = [0.0f32; 4];
        for i in 0..4 {
            let j = (i + 1) & 3;
            let (x0, z0) = world_xz[i];
            let (x1, z1) = world_xz[j];
            let ex = x1 - x0;
            let ez = z1 - z0;
            // Outward horizontal normal for our corner ordering is (ez, -ex).
            let n_len = hypotf(ez, ex);
            if n_len <= 1e-5 {
                continue;
            }
            let nx = ez / n_len;
            let nz = -ex / n_len;
            let mx = 0.5 * (x0 + x1);
            let mz = 0.5 * (z0 + z1);
            let vx = self.pos_x_m - mx;
            let vz = self.pos_z_m - mz;
            let dot = nx * vx + nz * vz;
            if dot > 0.0 {
                let v_len = hypotf(vx, vz).max(1e-4);
                wall_visible[i] = true;
                // Directional cue: front-facing surfaces brightest, grazing side walls darker.
                wall_shade[i] = clamp01(dot / v_len);
            }
        }

        let roof_visible = self.pos_y_m > h_eff + 0.1;
        let stereo_depth_px = self.stereo_depth_px(center_z_cam);

        Some(ProjectedBox {
            corners,
            center_z_cam,
            near_z_cam,
            wall_visible,
            wall_shade,
            roof_visible,
            fog_01,
            stereo_depth_px,
        })
    }
}

/// Apply smooth ego forward advance (`ego_dz_m`) and relative heading interpolation
/// (`ego_yaw_rad`) to an ego-relative `(x_m, z_m)` ground coordinate.
#[inline]
pub fn transform_ego_xz(x_m: f32, z_m: f32, ego_dz_m: f32, ego_yaw_rad: f32) -> (f32, f32) {
    let z_shifted = z_m - ego_dz_m;
    if libm::fabsf(ego_yaw_rad) <= 1e-5 {
        return (x_m, z_shifted);
    }
    let c = cosf(ego_yaw_rad);
    let s = sinf(ego_yaw_rad);
    (x_m * c - z_shifted * s, x_m * s + z_shifted * c)
}

/// In-place back-to-front painter's sort (descending `center_z_cam`, zero allocation).
pub fn sort_boxes_back_to_front(boxes: &mut [ProjectedBox]) {
    let n = boxes.len();
    for i in 1..n {
        let key = boxes[i];
        let mut j = i;
        while j > 0 && boxes[j - 1].center_z_cam < key.center_z_cam {
            boxes[j] = boxes[j - 1];
            j -= 1;
        }
        boxes[j] = key;
    }
}

/// Wrap an angle difference in degrees into `[-180.0, 180.0]`.
#[inline]
pub fn wrap_deg_180(mut deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    while deg > 180.0 {
        deg -= 360.0;
    }
    while deg < -180.0 {
        deg += 360.0;
    }
    deg
}
