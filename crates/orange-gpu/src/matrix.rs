//! 3×3 row-major `f32` projective transform matrix (`Matrix3`), 2.5D perspective
//! tilt & quad homography, and GC265 image-unit interpolation delta computation.

use core::f32::consts::PI;

use libm::{cosf, sinf, tanf};

use crate::regs::FilterMode;

/// 3×3 row-major `f32` homogeneous transformation matrix.
///
/// Transforms `(x, y, 1)` to `(x', y', w') = M * [x, y, 1]^T` with
/// Cartesian screen coordinates `(x' / w', y' / w')`.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct Matrix3 {
    pub m: [[f32; 3]; 3],
}

impl Default for Matrix3 {
    #[inline]
    fn default() -> Self {
        Self::identity()
    }
}

impl Matrix3 {
    /// Identity matrix.
    #[inline]
    pub const fn identity() -> Self {
        Self {
            m: [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// Construct from explicit 3×3 row-major elements.
    #[inline]
    pub const fn from_rows(m: [[f32; 3]; 3]) -> Self {
        Self { m }
    }

    /// 2D translation matrix.
    #[inline]
    pub const fn translate(tx: f32, ty: f32) -> Self {
        Self {
            m: [[1.0, 0.0, tx], [0.0, 1.0, ty], [0.0, 0.0, 1.0]],
        }
    }

    /// 2D scaling matrix.
    #[inline]
    pub const fn scale(sx: f32, sy: f32) -> Self {
        Self {
            m: [[sx, 0.0, 0.0], [0.0, sy, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// 2D rotation matrix around the origin by `rad` radians (clockwise in screen Y-down coordinates).
    #[inline]
    pub fn rotate_rad(rad: f32) -> Self {
        let c = cosf(rad);
        let s = sinf(rad);
        Self {
            m: [[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// 2D rotation matrix around the origin by `deg` degrees.
    #[inline]
    pub fn rotate_deg(deg: f32) -> Self {
        Self::rotate_rad(deg * (PI / 180.0))
    }

    /// 2D rotation matrix around pivot `(cx, cy)` by `deg` degrees.
    #[inline]
    pub fn rotate_around(cx: f32, cy: f32, deg: f32) -> Self {
        Self::translate(cx, cy)
            .mul(&Self::rotate_deg(deg))
            .mul(&Self::translate(-cx, -cy))
    }

    /// 2D shear/skew matrix (`kx`, `ky` tangent shear factors).
    #[inline]
    pub const fn skew(kx: f32, ky: f32) -> Self {
        Self {
            m: [[1.0, kx, 0.0], [ky, 1.0, 0.0], [0.0, 0.0, 1.0]],
        }
    }

    /// 2D shear/skew matrix specified in radians (`x' = x + tan(ax)*y`, `y' = tan(ay)*x + y`).
    #[inline]
    pub fn skew_rad(ax: f32, ay: f32) -> Self {
        Self::skew(tanf(ax), tanf(ay))
    }

    /// Build a 2.5D perspective tilt homography rotating the `z = 0` plane around pivot `(cx, cy)`
    /// by Euler angles `(pitch_rad, roll_rad, yaw_rad)` and projecting with camera focal length
    /// `focal_len` (positive distance in pixels, e.g. `400.0..=1200.0`).
    ///
    /// Rotation order is `Rz(roll) * Ry(yaw) * Rx(pitch)`:
    /// - `pitch_rad`: tilts top/bottom edges toward or away from the viewer (X-axis)
    /// - `yaw_rad`: turns left/right edges in depth (Y-axis)
    /// - `roll_rad`: rotates in the screen plane (Z-axis)
    pub fn perspective_tilt(
        cx: f32,
        cy: f32,
        pitch_rad: f32,
        roll_rad: f32,
        yaw_rad: f32,
        focal_len: f32,
    ) -> Self {
        let f = if focal_len.abs() < 1e-3 {
            if focal_len < 0.0 { -1e-3 } else { 1e-3 }
        } else {
            focal_len
        };
        let inv_f = 1.0 / f;

        let (sp, cp) = (sinf(pitch_rad), cosf(pitch_rad));
        let (sy, cy_a) = (sinf(yaw_rad), cosf(yaw_rad));
        let (sr, cr) = (sinf(roll_rad), cosf(roll_rad));

        // R = Rz(roll) * Ry(yaw) * Rx(pitch); we only need columns 0 and 1 since input z = 0.
        // Column 0 of Ry * Rx: (cy, 0, -sy)
        // Column 1 of Ry * Rx: (sy*sp, cp, cy*sp)
        let r00 = cr * cy_a;
        let r10 = sr * cy_a;
        let r20 = -sy;

        let r01 = cr * sy * sp - sr * cp;
        let r11 = sr * sy * sp + cr * cp;
        let r21 = cy_a * sp;

        let proj = Self {
            m: [
                [r00, r01, 0.0],
                [r10, r11, 0.0],
                [r20 * inv_f, r21 * inv_f, 1.0],
            ],
        };
        Self::translate(cx, cy)
            .mul(&proj)
            .mul(&Self::translate(-cx, -cy))
    }

    /// Compute the exact 2D projective homography mapping 4 source corners `src[0..4]`
    /// to 4 destination corners `dst[0..4]` (ordered consistently around the quad perimeter,
    /// e.g. top-left, top-right, bottom-right, bottom-left).
    ///
    /// Returns `None` if either quad is degenerate (collinear/zero area).
    pub fn quad_to_quad(src: [(f32, f32); 4], dst: [(f32, f32); 4]) -> Option<Self> {
        let h_src = Self::unit_square_to_quad(src)?;
        let h_dst = Self::unit_square_to_quad(dst)?;
        let h_src_inv = h_src.invert()?;
        Some(h_dst.mul(&h_src_inv))
    }

    /// Map unit square `[(0,0), (1,0), (1,1), (0,1)]` to quad `[p0, p1, p2, p3]`.
    fn unit_square_to_quad(q: [(f32, f32); 4]) -> Option<Self> {
        let (x0, y0) = q[0];
        let (x1, y1) = q[1];
        let (x2, y2) = q[2];
        let (x3, y3) = q[3];

        let dx1 = x1 - x2;
        let dy1 = y1 - y2;
        let dx2 = x3 - x2;
        let dy2 = y3 - y2;
        let sx = x0 - x1 + x2 - x3;
        let sy = y0 - y1 + y2 - y3;

        let det = dx1 * dy2 - dx2 * dy1;
        if det.abs() < 1e-9 {
            return None;
        }
        let inv_det = 1.0 / det;
        let g = (sx * dy2 - dx2 * sy) * inv_det;
        let h = (dx1 * sy - sx * dy1) * inv_det;

        let a = x1 - x0 + g * x1;
        let b = x3 - x0 + h * x3;
        let c = x0;
        let d = y1 - y0 + g * y1;
        let e = y3 - y0 + h * y3;
        let f = y0;

        let mat = Self {
            m: [[a, b, c], [d, e, f], [g, h, 1.0]],
        };
        // Reject singular/degenerate quads (e.g. collinear vertices)
        if mat.determinant().abs() < 1e-9 {
            return None;
        }
        Some(mat)
    }

    /// Matrix multiplication (`self * rhs`).
    #[inline]
    pub fn mul(&self, rhs: &Self) -> Self {
        let mut out = [[0.0f32; 3]; 3];
        let mut r = 0;
        while r < 3 {
            let mut c = 0;
            while c < 3 {
                out[r][c] = self.m[r][0] * rhs.m[0][c]
                    + self.m[r][1] * rhs.m[1][c]
                    + self.m[r][2] * rhs.m[2][c];
                c += 1;
            }
            r += 1;
        }
        Self { m: out }
    }

    /// Determinant of the 3×3 matrix.
    #[inline]
    pub fn determinant(&self) -> f32 {
        let m = &self.m;
        m[0][0] * (m[1][1] * m[2][2] - m[1][2] * m[2][1])
            - m[0][1] * (m[1][0] * m[2][2] - m[1][2] * m[2][0])
            + m[0][2] * (m[1][0] * m[2][1] - m[1][1] * m[2][0])
    }

    /// Matrix inverse (`M^-1`), or `None` if singular (`|det| < 1e-12`).
    #[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
    pub fn invert(&self) -> Option<Self> {
        let m = &self.m;
        // Fast path for pure scale + translation (100% of axis-aligned HUD gradients and blits).
        if m[0][1] == 0.0
            && m[1][0] == 0.0
            && m[2][0] == 0.0
            && m[2][1] == 0.0
            && m[2][2] == 1.0
        {
            let sx = m[0][0];
            let sy = m[1][1];
            let det = sx * sy;
            if det.abs() < 1e-12 || !det.is_finite() {
                return None;
            }
            let inv_x = 1.0 / sx;
            let inv_y = 1.0 / sy;
            return Some(Self {
                m: [
                    [inv_x, 0.0, -m[0][2] * inv_x],
                    [0.0, inv_y, -m[1][2] * inv_y],
                    [0.0, 0.0, 1.0],
                ],
            });
        }
        let c00 = m[1][1] * m[2][2] - m[1][2] * m[2][1];
        let c01 = -(m[1][0] * m[2][2] - m[1][2] * m[2][0]);
        let c02 = m[1][0] * m[2][1] - m[1][1] * m[2][0];

        let det = m[0][0] * c00 + m[0][1] * c01 + m[0][2] * c02;
        if det.abs() < 1e-12 || !det.is_finite() {
            return None;
        }

        let c10 = -(m[0][1] * m[2][2] - m[0][2] * m[2][1]);
        let c11 = m[0][0] * m[2][2] - m[0][2] * m[2][0];
        let c12 = -(m[0][0] * m[2][1] - m[0][1] * m[2][0]);

        let c20 = m[0][1] * m[1][2] - m[0][2] * m[1][1];
        let c21 = -(m[0][0] * m[1][2] - m[0][2] * m[1][0]);
        let c22 = m[0][0] * m[1][1] - m[0][1] * m[1][0];

        let inv_det = 1.0 / det;
        Some(Self {
            m: [
                [c00 * inv_det, c10 * inv_det, c20 * inv_det],
                [c01 * inv_det, c11 * inv_det, c21 * inv_det],
                [c02 * inv_det, c12 * inv_det, c22 * inv_det],
            ],
        })
    }

    /// Transform a 2D point `(x, y)` through this matrix (with perspective division if `w != 1`).
    #[inline]
    pub fn transform_point(&self, x: f32, y: f32) -> (f32, f32) {
        let m = &self.m;
        let nx = m[0][0] * x + m[0][1] * y + m[0][2];
        let ny = m[1][0] * x + m[1][1] * y + m[1][2];
        let nw = m[2][0] * x + m[2][1] * y + m[2][2];
        if nw.abs() > 1e-9 && (nw - 1.0).abs() > 1e-7 {
            (nx / nw, ny / nw)
        } else {
            (nx, ny)
        }
    }

    /// Return `true` if the bottom projective row differs from `[0, 0, 1]`.
    #[inline]
    pub fn is_projective(&self) -> bool {
        self.m[2][0].abs() > 1e-7
            || self.m[2][1].abs() > 1e-7
            || (self.m[2][2] - 1.0).abs() > 1e-7
    }
}

/// Hardware GC265 image-unit interpolation coefficients (`0x0A18..0x0A22`).
///
/// For destination pixel `(i, j)`, the GPU samples normalized texture coordinates:
/// `u(i, j) = (u0 + i * ux + j * uy) / (w0 + i * wx + j * wy)`
/// `v(i, j) = (v0 + i * vx + j * vy) / (w0 + i * wx + j * wy)`
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ImageDeltas {
    pub u0: f32,
    pub v0: f32,
    pub w0: f32,
    pub ux: f32,
    pub vx: f32,
    pub wx: f32,
    pub uy: f32,
    pub vy: f32,
    pub wy: f32,
}

/// Compute exact GC265 image-unit interpolation deltas matching Stock `1.0.8.13` `0x10477930`.
///
/// `forward` maps source coordinates `(0..sw, 0..sh)` into destination coordinates.
/// Returns `None` if `sw <= 0`, `sh <= 0`, or `forward` is singular.
#[cfg_attr(target_arch = "arm", unsafe(link_section = ".itcm.gpu"))]
pub fn compute_image_deltas(
    filter: FilterMode,
    forward: &Matrix3,
    sw: f32,
    sh: f32,
) -> Option<ImageDeltas> {
    if sw <= 0.0 || sh <= 0.0 || !sw.is_finite() || !sh.is_finite() {
        return None;
    }
    let inv = forward.invert()?;
    let m = &inv.m;
    let inv_sw = 1.0 / sw;
    let inv_sh = 1.0 / sh;

    let w0 = 0.5 * (m[2][0] + m[2][1]) + m[2][2];
    let wx = m[2][0];
    let wy = m[2][1];

    match filter {
        FilterMode::Linear => {
            // 1D horizontal linear filter: -0.5 * w shift on U only (matches Stock 0x10477956..0x104779f2)
            let ux = (m[0][0] - 0.5 * m[2][0]) * inv_sw;
            let vx = m[1][0] * inv_sh;
            let uy = (m[0][1] - 0.5 * m[2][1]) * inv_sw;
            let vy = m[1][1] * inv_sh;
            let u0 = (-0.25 * (m[2][0] + m[2][1]) + 0.5 * (m[0][0] + m[0][1]) + m[0][2]
                - 0.5 * m[2][2])
                * inv_sw;
            let v0 = (0.5 * (m[1][0] + m[1][1]) + m[1][2]) * inv_sh;
            Some(ImageDeltas {
                u0,
                v0,
                w0,
                ux,
                vx,
                wx,
                uy,
                vy,
                wy,
            })
        }
        FilterMode::BiLinear => {
            // 2D bilinear filter: -0.5 * w shift on both U and V (matches Stock 0x104779fa..0x10477ac2)
            let ux = (m[0][0] - 0.5 * m[2][0]) * inv_sw;
            let vx = (m[1][0] - 0.5 * m[2][0]) * inv_sh;
            let uy = (m[0][1] - 0.5 * m[2][1]) * inv_sw;
            let vy = (m[1][1] - 0.5 * m[2][1]) * inv_sh;
            let u0 = (-0.25 * (m[2][0] + m[2][1]) + 0.5 * (m[0][0] + m[0][1]) + m[0][2]
                - 0.5 * m[2][2])
                * inv_sw;
            let v0 = (-0.25 * (m[2][0] + m[2][1]) + 0.5 * (m[1][0] + m[1][1]) + m[1][2]
                - 0.5 * m[2][2])
                * inv_sh;
            Some(ImageDeltas {
                u0,
                v0,
                w0,
                ux,
                vx,
                wx,
                uy,
                vy,
                wy,
            })
        }
        FilterMode::Point | FilterMode::Gaussian => {
            // Point / Gaussian filter: center sampling at (0.5, 0.5) (matches Stock 0x10477adc..0x10477b24)
            let ux = m[0][0] * inv_sw;
            let vx = m[1][0] * inv_sh;
            let uy = m[0][1] * inv_sw;
            let vy = m[1][1] * inv_sh;
            let u0 = (0.5 * (m[0][0] + m[0][1]) + m[0][2]) * inv_sw;
            let v0 = (0.5 * (m[1][0] + m[1][1]) + m[1][2]) * inv_sh;
            Some(ImageDeltas {
                u0,
                v0,
                w0,
                ux,
                vx,
                wx,
                uy,
                vy,
                wy,
            })
        }
    }
}
