#![cfg_attr(not(test), no_std)]
//! Four-in-One Spatial Virtual Desktop Hub (`AppId::Hub`) for RayNeoOrange OS.
//!
//! Designed with a **de-cardified, icon-first spatial aesthetic** tailored for dual-eye
//! monochrome green AR waveguides (`540 × 220`):
//! - At virtual canvas origin `(0.0, 0.0)` sits the pure typographic **Time & Date centerpiece**
//!   (`HH:MM` with crisp uniform colon, `周X · MM月DD日`, and optional minimal live nav/music
//!   hint — zero bulky box).
//! - When `sys.light_home` is enabled and resting on the center clock, the hub renders an
//!   ultra-minimal airy clock while keeping surrounding icons whisper-faint until the wearer
//!   turns their head or rotates the optical crown.
//! - Surrounding the clock in a balanced spatial constellation sit the four independent OS Apps
//!   (`导航`, `QQ音乐`, `阅读`, and `设置` as a first-class App), each rendered as a borderless
//!   floating vector icon + crisp Chinese label.
//! - Focusing an app via IMU head motion (with gentle magnetic snap) or optical crown smoothly
//!   springs its scale (`0.82 -> 1.18`), lifts its binocular parallax (`depth::SURFACE 2.0 -> 5.5`),
//!   brightens its luminance (`110 -> 255`), and reveals a delicate optical halo + minimal center
//!   corner brackets (`draw_center_focus_brackets`) + subtle subtitle hint.
//! - The virtual canvas finishes with `apply_edge_fade(52.0, 52.0, 20.0, 18.0)` so peripheral
//!   elements melt cleanly into thin air, and `capabilities().continuous_render` drops to `false`
//!   the moment `SpatialCamera` settles for zero idle GPU/display power drain.

use core::fmt::Write as _;

use heapless::String;
use orange_anim::{DefaultAnimBank, SpringPreset, anim_id, clamp, clamp01, lerp, smoothstep};
use orange_app_sdk::{
    AppCapabilities, AppId, AppInput, OrangeApp, ShellCmd, ShellCmdQueue, SystemSnapshot,
};
use orange_icons::Icon;
use orange_ui::{
    HitTable, RectF, RenderBackend, SpatialCamera, StateHasher, StereoPainter, TextAlign, Tilt25D,
    VIEWPORT_CX, VisualProps, depth, draw_center_focus_brackets, luma, widget_id,
};

/// Total number of spatial hub nodes (`Center Clock` + 4 surrounding OS Apps).
pub const HUB_NODE_COUNT: usize = 5;

/// Index of the centerpiece Time & Date node at world origin `(0.0, 0.0)`.
pub const CLOCK_NODE_INDEX: usize = 0;

/// Kind of spatial node anchored on the virtual Hub canvas.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum HubNodeKind {
    /// Centerpiece Time & Date typography at `(0.0, 0.0)`.
    Clock,
    /// Independent OS application entry point.
    App(AppId),
}

/// Static spatial descriptor for each node on the Hub virtual canvas.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct HubNode {
    pub kind: HubNodeKind,
    pub world_x: f32,
    pub world_y: f32,
    pub icon: Option<Icon>,
    pub label: &'static str,
    pub subtitle: &'static str,
}

/// Balanced 2.5D spatial constellation: Center Clock at `(0, 0)` surrounded by 4 OS Apps.
pub const HUB_NODES: [HubNode; HUB_NODE_COUNT] = [
    HubNode {
        kind: HubNodeKind::Clock,
        world_x: 0.0,
        world_y: 0.0,
        icon: None,
        label: "主页",
        subtitle: "",
    },
    HubNode {
        kind: HubNodeKind::App(AppId::Nav),
        world_x: -148.0,
        world_y: -48.0,
        icon: Some(Icon::AppNav),
        label: "导航",
        subtitle: "AR 实景导航",
    },
    HubNode {
        kind: HubNodeKind::App(AppId::Music),
        world_x: 148.0,
        world_y: -48.0,
        icon: Some(Icon::AppMusic),
        label: "QQ音乐",
        subtitle: "渐变同步歌词",
    },
    HubNode {
        kind: HubNodeKind::App(AppId::Reader),
        world_x: -148.0,
        world_y: 52.0,
        icon: Some(Icon::AppReader),
        label: "阅读",
        subtitle: "随动离线书架",
    },
    HubNode {
        kind: HubNodeKind::App(AppId::Settings),
        world_x: 148.0,
        world_y: 52.0,
        icon: Some(Icon::AppSettings),
        label: "设置",
        subtitle: "显示 · 交互 · 系统",
    },
];

// --- Spatial camera & magnetic focus tuning ---

/// World-space pan bounds with a crisp ~1.1° elastic margin past the outermost icons so
/// edge-clamped re-anchoring responds immediately when reversing off any border.
const CAMERA_BOUNDS: RectF = RectF::new(-164.0, -66.0, 328.0, 132.0);
/// Tightened optical focus proximity radius so adjacent vertical icons (100 px apart) stay crisp.
const CAMERA_FOCUS_RADIUS: f32 = 96.0;
/// Head angular speed (deg/s) below which gentle magnetic snap locks cleanly onto a nearby node.
const MAGNET_SLOW_DPS: f32 = 15.0;
/// World radius (px) within which slowed head motion magnetically snaps to the nearest node.
const MAGNET_SNAP_RADIUS: f32 = 64.0;
/// Outer magnetic aura radius (px) applying soft partial attraction while panning past a node.
const MAGNET_AURA_RADIUS: f32 = 82.0;
/// Radius (px) within which panning updates `focused_index` (leaves subtle hysteresis at midpoints).
const FOCUS_CAPTURE_RADIUS: f32 = 68.0;
/// Angular head movement (deg) required to break out of a crown-selected resting lock.
const CROWN_IMU_BREAKOUT_DEG: f32 = 0.8;
/// Angular head rate (deg/s) that immediately breaks out of a crown-selected resting lock.
const CROWN_IMU_BREAKOUT_DPS: f32 = 12.0;

// --- De-cardified optical rendering constants ---

/// Base vector icon diameter (`28..=34 px` range; scaled `0.82..=1.18` by focus spring).
const APP_ICON_BASE_SIZE: f32 = 30.0;
/// Unfocused resting scale of surrounding app icons.
const APP_SCALE_REST: f32 = 0.82;
/// Focused optical-center scale of surrounding app icons.
const APP_SCALE_FOCUS: f32 = 1.18;
/// Stereoscopic binocular parallax lift when an app glides into center focus (`2.0 -> 5.5`).
const APP_DEPTH_FOCUS: f32 = 5.5;
/// Unfocused resting luminance for surrounding app icons (`110 -> 255`).
const APP_LUMA_REST: u8 = 110;
/// Whisper-faint ghost opacity for surrounding icons during `light_home` center-clock mode.
const LIGHT_HOME_GHOST_OPACITY: f32 = 0.14;
/// Pan distance deadzone (px) from origin before head turn reveals surrounding icons in `light_home`.
const LIGHT_HOME_REVEAL_START_PX: f32 = 18.0;
/// Pan distance (px) at which surrounding icons reach full visibility in `light_home`.
const LIGHT_HOME_REVEAL_FULL_PX: f32 = 68.0;
/// Quantization step (px) for camera pan in `state_hash` to suppress sub-threshold wakeups.
const PAN_HASH_QUANT_PX: f32 = 0.25;

/// Wrap an angular difference in degrees cleanly into `(-180.0, 180.0]`.
#[inline]
pub fn wrap_deg_180(deg: f32) -> f32 {
    if !deg.is_finite() {
        return 0.0;
    }
    let mut d = libm::fmodf(deg + 180.0, 360.0);
    if d <= 0.0 {
        d += 360.0;
    }
    d - 180.0
}

/// Four-in-One Spatial Virtual Desktop Hub implementing [`OrangeApp`].
#[derive(Debug, Clone)]
pub struct HubApp {
    camera: SpatialCamera,
    focused_index: usize,

    // IMU coexistence & magnetic focus state
    has_imu_pose: bool,
    last_imu_yaw: f32,
    unwrapped_imu_yaw: f32,
    last_imu_pitch: f32,
    crown_hold_pose: Option<(f32, f32)>,
    stepped_in_imu: bool,

    // Cached SystemSnapshot fields for deterministic `state_hash(&self, ...)`
    last_hour: u8,
    last_minute: u8,
    last_month: u8,
    last_day: u8,
    last_weekday: u8,
    last_light_home: bool,
    last_live_nav_hint: String<64>,
    last_live_music_hint: String<64>,
}

impl Default for HubApp {
    #[inline]
    fn default() -> Self {
        Self::new()
    }
}

impl HubApp {
    /// Construct a new [`HubApp`] resting smoothly on the Center Clock at `(0.0, 0.0)`.
    pub fn new() -> Self {
        let mut camera = SpatialCamera::with_preset(SpringPreset::Gentle);
        camera.set_bounds(Some(CAMERA_BOUNDS));
        camera.focus_radius = CAMERA_FOCUS_RADIUS;

        Self {
            camera,
            focused_index: CLOCK_NODE_INDEX,
            has_imu_pose: false,
            last_imu_yaw: 0.0,
            unwrapped_imu_yaw: 0.0,
            last_imu_pitch: 0.0,
            crown_hold_pose: None,
            stepped_in_imu: false,
            last_hour: 0,
            last_minute: 0,
            last_month: 0,
            last_day: 0,
            last_weekday: 0,
            last_light_home: false,
            last_live_nav_hint: String::new(),
            last_live_music_hint: String::new(),
        }
    }

    /// Currently focused spatial node index (`0` = Center Clock, `1..=4` = OS Apps).
    #[inline]
    pub const fn focused_index(&self) -> usize {
        self.focused_index
    }

    /// Currently focused [`HubNode`] descriptor.
    #[inline]
    pub const fn focused_node(&self) -> HubNode {
        HUB_NODES[self.focused_index]
    }

    /// Currently focused independent [`AppId`], or `None` when resting on the Center Clock.
    #[inline]
    pub const fn focused_app(&self) -> Option<AppId> {
        match HUB_NODES[self.focused_index].kind {
            HubNodeKind::Clock => None,
            HubNodeKind::App(app) => Some(app),
        }
    }

    /// Borrow the spatial virtual canvas [`SpatialCamera`].
    #[inline]
    pub const fn camera(&self) -> &SpatialCamera {
        &self.camera
    }

    /// Mutably borrow the spatial virtual canvas [`SpatialCamera`].
    #[inline]
    pub fn camera_mut(&mut self) -> &mut SpatialCamera {
        &mut self.camera
    }

    /// Focus spatial node `index` (clamped/wrapped into `0..HUB_NODE_COUNT`) and glide the camera
    /// smoothly onto its world anchor.
    pub fn focus_index(&mut self, index: usize) {
        let idx = index % HUB_NODE_COUNT;
        self.focused_index = idx;
        let node = HUB_NODES[idx];
        self.camera.focus_on(node.world_x, node.world_y);
        if self.has_imu_pose {
            self.camera
                .recenter_imu(self.unwrapped_imu_yaw, self.last_imu_pitch);
            self.crown_hold_pose = Some((self.last_imu_yaw, self.last_imu_pitch));
        }
    }

    /// Focus the spatial node corresponding to `app`. Returns `true` if found.
    pub fn focus_app(&mut self, app: AppId) -> bool {
        if app == AppId::Hub {
            self.recenter_to_clock();
            return true;
        }
        for (idx, node) in HUB_NODES.iter().enumerate() {
            if node.kind == HubNodeKind::App(app) {
                self.focus_index(idx);
                return true;
            }
        }
        false
    }

    /// Smoothly glide the camera back to the Center Clock at `(0.0, 0.0)`.
    pub fn recenter_to_clock(&mut self) {
        self.focus_index(CLOCK_NODE_INDEX);
    }

    /// Synchronize display-relevant fields from [`SystemSnapshot`] for `state_hash`.
    fn sync_sys(&mut self, sys: &SystemSnapshot) {
        self.last_hour = sys.hour;
        self.last_minute = sys.minute;
        self.last_month = sys.month;
        self.last_day = sys.day;
        self.last_weekday = sys.weekday;
        self.last_light_home = sys.light_home;
        if self.last_live_nav_hint.as_str() != sys.live_nav_hint.as_str() {
            self.last_live_nav_hint.clone_from(&sys.live_nav_hint);
        }
        if self.last_live_music_hint.as_str() != sys.live_music_hint.as_str() {
            self.last_live_music_hint.clone_from(&sys.live_music_hint);
        }
    }

    /// Snap the camera cleanly to exact target with zero velocity once settled.
    fn snap_camera_if_settled(&mut self) {
        if !self.camera.is_active() {
            let (tx, ty) = self.camera.target();
            self.camera.snap_to(tx, ty);
        }
    }

    /// Find the closest [`HUB_NODES`] entry and Euclidean distance to world coordinate `(x, y)`.
    fn nearest_node(x: f32, y: f32) -> (usize, f32) {
        let mut best_idx = CLOCK_NODE_INDEX;
        let mut best_dist = f32::INFINITY;
        for (idx, node) in HUB_NODES.iter().enumerate() {
            let d = libm::hypotf(node.world_x - x, node.world_y - y);
            if d < best_dist {
                best_dist = d;
                best_idx = idx;
            }
        }
        (best_idx, best_dist)
    }

    /// Live projected screen coordinate `(tr.screen_x, tr.screen_y)` for spatial node `index`.
    #[inline]
    pub fn projected_node_anchor(&self, index: usize) -> (f32, f32) {
        let idx = index % HUB_NODE_COUNT;
        let node = HUB_NODES[idx];
        let focus = if idx == self.focused_index { 1.0 } else { 0.0 };
        let tr = self.camera.project_item(node.world_x, node.world_y, focus);
        (tr.screen_x, tr.screen_y)
    }

    /// Confirm the currently focused node: open an App or recenter onto the Center Clock.
    fn confirm_focused(&mut self, cmds: &mut ShellCmdQueue) {
        match HUB_NODES[self.focused_index].kind {
            HubNodeKind::App(app) => {
                let anchor = self.projected_node_anchor(self.focused_index);
                let _ = cmds.push(ShellCmd::OpenApp { app, anchor });
            }
            HubNodeKind::Clock => {
                self.recenter_to_clock();
            }
        }
    }

    /// Handle continuous 3DoF IMU head orientation with gentle magnetic node attraction/snap.
    fn handle_imu_motion(
        &mut self,
        yaw_deg: f32,
        pitch_deg: f32,
        yaw_rate_dps: f32,
        pitch_rate_dps: f32,
        dt_s: f32,
    ) {
        if !yaw_deg.is_finite() || !pitch_deg.is_finite() {
            return;
        }
        let safe_dt = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s
        } else {
            0.0
        };
        let safe_yr = if yaw_rate_dps.is_finite() {
            yaw_rate_dps
        } else {
            0.0
        };
        let safe_pr = if pitch_rate_dps.is_finite() {
            pitch_rate_dps
        } else {
            0.0
        };

        if self.has_imu_pose {
            self.unwrapped_imu_yaw += wrap_deg_180(yaw_deg - self.last_imu_yaw);
        } else {
            self.unwrapped_imu_yaw = yaw_deg;
        }
        self.has_imu_pose = true;
        self.last_imu_yaw = yaw_deg;
        self.last_imu_pitch = pitch_deg;

        let head_speed_dps = libm::hypotf(safe_yr, safe_pr);

        // If user just stepped via optical crown, ignore micro-tremor until head actually turns.
        if let Some((hold_yaw, hold_pitch)) = self.crown_hold_pose {
            let dyaw = wrap_deg_180(yaw_deg - hold_yaw);
            let dpitch = pitch_deg - hold_pitch;
            let head_delta = libm::hypotf(dyaw, dpitch);
            if head_delta < CROWN_IMU_BREAKOUT_DEG && head_speed_dps < CROWN_IMU_BREAKOUT_DPS {
                self.camera.step(safe_dt);
                self.snap_camera_if_settled();
                self.stepped_in_imu = true;
                return;
            }
            self.crown_hold_pose = None;
        }

        // Compute clamped raw IMU world target without advancing the spring yet (zero jitter!).
        self.camera
            .update_from_imu(self.unwrapped_imu_yaw, pitch_deg, 0.0);
        let (raw_x, raw_y) = self.camera.target();
        let (nearest_idx, nearest_dist) = Self::nearest_node(raw_x, raw_y);
        let nearest = HUB_NODES[nearest_idx];

        if head_speed_dps <= MAGNET_SLOW_DPS && nearest_dist <= MAGNET_SNAP_RADIUS {
            // Head slowed near a spatial node: magnetically snap smoothly onto its anchor.
            self.focused_index = nearest_idx;
            self.camera.focus_on(nearest.world_x, nearest.world_y);
        } else if nearest_dist <= MAGNET_AURA_RADIUS {
            // Head gliding through magnetic basin: apply subtle pull toward node center.
            let pull = (1.0 - smoothstep(38.0, MAGNET_AURA_RADIUS, nearest_dist)) * 0.35;
            let tx = lerp(raw_x, nearest.world_x, pull);
            let ty = lerp(raw_y, nearest.world_y, pull);
            self.camera.focus_on(tx, ty);
            if nearest_dist <= FOCUS_CAPTURE_RADIUS {
                self.focused_index = nearest_idx;
            }
        } else {
            // Free panning between spatial nodes: update focus only once clearly inside a basin.
            let (pan_x, pan_y) = self.camera.pan();
            let (pan_nearest, pan_dist) = Self::nearest_node(pan_x, pan_y);
            if pan_dist <= FOCUS_CAPTURE_RADIUS {
                self.focused_index = pan_nearest;
            }
        }

        self.camera.step(safe_dt);
        self.snap_camera_if_settled();
        self.stepped_in_imu = true;
    }

    /// Compute the target visibility factor (`0.0..=1.0`) for surrounding apps under `light_home`.
    fn target_surround_reveal(&self, light_home: bool) -> f32 {
        if !light_home || self.focused_index != CLOCK_NODE_INDEX {
            return 1.0;
        }
        let (px, py) = self.camera.pan();
        let pan_dist = libm::hypotf(px, py);
        smoothstep(
            LIGHT_HOME_REVEAL_START_PX,
            LIGHT_HOME_REVEAL_FULL_PX,
            pan_dist,
        )
    }

    /// Resolve the live or default subtitle hint for a surrounding App node.
    fn app_subtitle<'a>(node: &'a HubNode, sys: &'a SystemSnapshot) -> &'a str {
        match node.kind {
            HubNodeKind::App(AppId::Nav) if !sys.live_nav_hint.is_empty() => {
                sys.live_nav_hint.as_str()
            }
            HubNodeKind::App(AppId::Music) if !sys.live_music_hint.is_empty() => {
                sys.live_music_hint.as_str()
            }
            _ => node.subtitle,
        }
    }

    /// Render the pure typographic Time & Date centerpiece at virtual origin `(0.0, 0.0)`.
    fn render_center_clock<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        focus_spring: f32,
        reveal_01: f32,
        hits: &mut HitTable<32>,
    ) {
        let tr = self.camera.project_item(0.0, 0.0, focus_spring);
        if !tr.is_visible() {
            return;
        }

        let base_proj_scale = lerp(0.88, 1.14, tr.focus_01);
        let curve_scale = if base_proj_scale > 0.01 {
            clamp(tr.scale / base_proj_scale, 0.72, 1.0)
        } else {
            1.0
        };
        let scale = lerp(0.76, 1.0, tr.focus_01) * curve_scale;
        let clock_depth = lerp(depth::CHROME + 0.5, depth::ELEVATED, tr.focus_01);
        let clock_opacity = clamp01(tr.opacity * lerp(0.52, 1.0, tr.focus_01));
        if clock_opacity <= 0.01 {
            return;
        }

        let props = VisualProps {
            depth: clock_depth,
            opacity: clock_opacity,
            offset_x: tr.screen_x,
            offset_y: tr.screen_y,
            scale,
            tilt: Tilt25D::new(0.0, tr.yaw_tilt, 0.0),
        };

        let mut hh = String::<4>::new();
        let mut mm = String::<4>::new();
        let _ = write!(hh, "{:02}", sys.hour);
        let _ = write!(mm, "{:02}", sys.minute);

        let mut date_str = String::<32>::new();
        let wd = sys.weekday_zh();
        if !wd.is_empty() {
            let _ = write!(date_str, "{} · {:02}月{:02}日", wd, sys.month, sys.day);
        } else {
            let _ = write!(date_str, "{:02}月{:02}日", sys.month, sys.day);
        }

        let digit_luma = luma::lerp_luma(luma::DIM, luma::BRIGHT, tr.focus_01);
        let colon_luma = digit_luma;
        let colon_alpha = 255u8;
        let date_luma = luma::lerp_luma(luma::SUBTLE, luma::TEXT, tr.focus_01);

        // Live nav/music hint is shown cleanly underneath when not in airy light_home resting mode.
        let show_live_hint = tr.focus_01 > 0.25 && (!sys.light_home || reveal_01 > 0.25);
        let live_hint: Option<(Icon, &str)> = if show_live_hint {
            if !sys.live_nav_hint.is_empty() {
                Some((Icon::AppNav, sys.live_nav_hint.as_str()))
            } else if !sys.live_music_hint.is_empty() {
                Some((Icon::MusicNote, sys.live_music_hint.as_str()))
            } else {
                None
            }
        } else {
            None
        };

        const CLOCK_SIZE_PX: u8 = 44;
        const DATE_SIZE_PX: u8 = 14;
        const HINT_SIZE_PX: u8 = 11;

        painter.with_layer(props, |p| {
            let (colon_w, _) = p.measure_text(":", CLOCK_SIZE_PX);
            let half_gap = clamp(colon_w * 0.50, 5.0, 14.0);
            let time_y = -12.0;

            // Pure typographic HH : MM centerpiece (zero bulky box!)
            p.draw_text(
                hh.as_str(),
                -half_gap,
                time_y,
                CLOCK_SIZE_PX,
                digit_luma,
                255,
                TextAlign::Right,
            );
            p.draw_text(
                ":",
                0.0,
                time_y - 1.5,
                CLOCK_SIZE_PX,
                colon_luma,
                colon_alpha,
                TextAlign::Center,
            );
            p.draw_text(
                mm.as_str(),
                half_gap,
                time_y,
                CLOCK_SIZE_PX,
                digit_luma,
                255,
                TextAlign::Left,
            );

            // Clean Chinese date underneath
            p.draw_text(
                date_str.as_str(),
                0.0,
                22.0,
                DATE_SIZE_PX,
                date_luma,
                235,
                TextAlign::Center,
            );

            // Optional ultra-minimal floating live nav/music hint underneath
            if let Some((hint_icon, hint_text)) = live_hint {
                let hint_alpha = luma::scale_alpha(210, smoothstep(0.25, 0.85, tr.focus_01));
                let div_alpha = luma::scale_alpha(110, smoothstep(0.25, 0.85, tr.focus_01));
                p.stroke_line(-18.0, 34.0, 18.0, 34.0, 1.0, true, luma::SUBTLE, div_alpha);

                let icon_sz = 11.0;
                let gap = 4.0;
                let (tw, _) = p.measure_text(hint_text, HINT_SIZE_PX);
                let total_w = icon_sz + gap + tw;
                let start_x = -total_w * 0.5;
                p.draw_icon(
                    hint_icon,
                    start_x + icon_sz * 0.5,
                    46.0,
                    icon_sz,
                    0.0,
                    luma::TEXT,
                    hint_alpha,
                );
                p.draw_text(
                    hint_text,
                    start_x + icon_sz + gap,
                    46.0,
                    HINT_SIZE_PX,
                    luma::DIM,
                    hint_alpha,
                    TextAlign::Left,
                );
            }
        });

        let hit_rect = RectF::from_center(tr.screen_x, tr.screen_y, 152.0 * scale, 82.0 * scale);
        hits.push(
            widget_id!("hub_node", CLOCK_NODE_INDEX),
            hit_rect,
            clock_depth,
            0.40,
        );
    }

    /// Render one borderless floating OS App icon + Chinese label + focus aura.
    #[allow(clippy::too_many_arguments)]
    fn render_app_node<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        index: usize,
        focus_spring: f32,
        reveal_01: f32,
        hits: &mut HitTable<32>,
    ) {
        let node = &HUB_NODES[index];
        let Some(icon) = node.icon else {
            return;
        };

        let tr = self
            .camera
            .project_item(node.world_x, node.world_y, focus_spring);
        if !tr.is_visible() {
            return;
        }

        let reveal_mult = lerp(LIGHT_HOME_GHOST_OPACITY, 1.0, reveal_01);
        let effective_opacity = clamp01(tr.opacity * reveal_mult);
        if effective_opacity <= 0.01 {
            return;
        }

        // Preserve SpatialCamera's subtle peripheral curvature while driving exact focus springs.
        let base_proj_scale = lerp(0.88, 1.14, tr.focus_01);
        let curve_scale = if base_proj_scale > 0.01 {
            clamp(tr.scale / base_proj_scale, 0.75, 1.0)
        } else {
            1.0
        };
        let scale = lerp(APP_SCALE_REST, APP_SCALE_FOCUS, tr.focus_01) * curve_scale;

        let sag_recess = (1.0 - curve_scale) * 15.0;
        let raw_depth = lerp(depth::SURFACE, APP_DEPTH_FOCUS, tr.focus_01) - sag_recess;
        let item_depth = if raw_depth < depth::CHROME {
            depth::CHROME
        } else {
            raw_depth
        };

        let icon_luma = luma::lerp_luma(APP_LUMA_REST, luma::BRIGHT, tr.focus_01);
        let label_luma = luma::lerp_luma(APP_LUMA_REST, luma::BRIGHT, tr.focus_01);

        let props = VisualProps {
            depth: item_depth,
            opacity: effective_opacity,
            offset_x: tr.screen_x,
            offset_y: tr.screen_y,
            scale,
            tilt: Tilt25D::new(0.0, tr.yaw_tilt, 0.0),
        };

        let subtitle = Self::app_subtitle(node, sys);
        let label_alpha = luma::scale_alpha(255, smoothstep(0.15, 0.65, reveal_01));

        painter.with_layer(props, |p| {
            // Delicate thin optical halo ring around focused floating icon (NO card boxes!)
            if tr.focus_01 > 0.08 && reveal_01 > 0.25 {
                let halo_t = smoothstep(0.08, 0.95, tr.focus_01) * reveal_01;
                let halo_r = lerp(23.5, 20.5, tr.focus_01);
                let halo_luma = luma::lerp_luma(luma::SUBTLE, luma::TEXT, tr.focus_01);
                let halo_alpha = luma::scale_alpha(155, halo_t);
                p.stroke_circle(0.0, -9.0, halo_r, 1.1, halo_luma, halo_alpha);
            }

            // Borderless floating vector icon (30 px base -> ~24.6..35.4 px across spring range)
            p.draw_icon(icon, 0.0, -9.0, APP_ICON_BASE_SIZE, 0.0, icon_luma, 255);

            // Crisp Chinese label beneath icon
            if label_alpha > 0 {
                p.draw_text(
                    node.label,
                    0.0,
                    20.0,
                    14,
                    label_luma,
                    label_alpha,
                    TextAlign::Center,
                );
            }

            // Subtle subtitle hint revealed smoothly on focus
            if !subtitle.is_empty() && tr.focus_01 > 0.20 && reveal_01 > 0.35 {
                let sub_t = smoothstep(0.20, 0.85, tr.focus_01) * reveal_01;
                let sub_alpha = luma::scale_alpha(215, sub_t);
                p.draw_text(subtitle, 0.0, 33.5, 10, luma::DIM, sub_alpha, TextAlign::Center);
            }

            // Subtle minimal focus glow underline & center beacon dot beneath focused icon (no boxy card!)
            if tr.focus_01 > 0.25 && reveal_01 > 0.35 {
                let glow_t = smoothstep(0.25, 0.92, tr.focus_01) * reveal_01;
                let accent_y = if !subtitle.is_empty() { 43.0 } else { 30.5 };
                let half_w = lerp(3.0, 11.0, glow_t);
                p.stroke_line(
                    -half_w,
                    accent_y,
                    half_w,
                    accent_y,
                    1.2,
                    true,
                    luma::BRIGHT,
                    luma::scale_alpha(175, glow_t),
                );
                p.fill_circle(
                    0.0,
                    accent_y,
                    1.8,
                    luma::BRIGHT,
                    luma::scale_alpha(230, glow_t),
                );
            }
        });

        let hit_rect = RectF::from_center(tr.screen_x, tr.screen_y, 76.0 * scale, 64.0 * scale);
        hits.push(widget_id!("hub_node", index), hit_rect, item_depth, 0.55);
    }

    /// Render delicate optical center focus brackets when an App occupies the focus zone.
    fn render_focus_reticle<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        reticle_t: f32,
        reveal_01: f32,
    ) {
        let strength = clamp01(reticle_t * reveal_01);
        if strength <= 0.04 {
            return;
        }
        // Frame icon + halo + label + subtitle symmetrically with generous breathing room.
        let w = lerp(136.0, 122.0, strength);
        let h = lerp(114.0, 104.0, strength);
        let alpha = luma::scale_alpha(190, strength);
        let bracket_luma = luma::lerp_luma(luma::DIM, luma::TEXT, strength);
        let reticle_props = VisualProps::IDENTITY
            .with_depth(APP_DEPTH_FOCUS - painter.current().depth)
            .with_offset(0.0, 4.5);
        painter.with_layer(reticle_props, |p| {
            draw_center_focus_brackets(p, w, h, bracket_luma, alpha);
        });
    }

    /// Render whisper-subtle spatial constellation dots near the bottom edge when resting on
    /// the center clock (fades smoothly away as the camera pans toward surrounding apps so
    /// peripheral icons never collide with the indicator).
    fn render_spatial_dots<B: RenderBackend>(
        &self,
        painter: &mut StereoPainter<'_, B>,
        reveal_01: f32,
    ) {
        if reveal_01 <= 0.25 {
            return;
        }
        let (px, py) = self.camera.pan();
        let center_vis = 1.0 - smoothstep(12.0, 62.0, libm::hypotf(px, py));
        let vis = smoothstep(0.25, 0.85, reveal_01) * center_vis;
        if vis <= 0.04 {
            return;
        }
        // Extra collision guard: hide if any peripheral node projects into the bottom zone.
        for node in HUB_NODES.iter().skip(1) {
            let tr = self.camera.project_item(node.world_x, node.world_y, 0.0);
            if tr.is_visible() && tr.screen_y > 185.0 {
                return;
            }
        }

        let gap = 10.0;
        let total_w = gap * ((HUB_NODE_COUNT - 1) as f32);
        let start_x = VIEWPORT_CX - total_w * 0.5;
        let y = 212.0;

        painter.with_abs_depth(depth::CHROME, |p| {
            for idx in 0..HUB_NODE_COUNT {
                let x = start_x + (idx as f32) * gap;
                if idx == self.focused_index {
                    p.stroke_line(
                        x - 3.5,
                        y,
                        x + 3.5,
                        y,
                        1.8,
                        true,
                        luma::BRIGHT,
                        luma::scale_alpha(235, vis),
                    );
                } else {
                    p.fill_circle(x, y, 1.3, luma::DIM, luma::scale_alpha(190, vis));
                }
            }
        });
    }
}

impl OrangeApp for HubApp {
    #[inline]
    fn id(&self) -> AppId {
        AppId::Hub
    }

    #[inline]
    fn capabilities(&self) -> AppCapabilities {
        AppCapabilities {
            imu_pointer: false,
            uses_imu_spatial: true,
            continuous_render: self.camera.is_active(),
            allow_nod_confirm: true,
        }
    }

    fn on_enter(&mut self, sys: &SystemSnapshot) {
        self.sync_sys(sys);
        self.stepped_in_imu = false;
        let node = HUB_NODES[self.focused_index];
        self.camera.focus_on(node.world_x, node.world_y);
        if self.has_imu_pose {
            self.camera
                .recenter_imu(self.unwrapped_imu_yaw, self.last_imu_pitch);
            self.crown_hold_pose = Some((self.last_imu_yaw, self.last_imu_pitch));
        }
    }

    fn on_exit(&mut self) {
        self.stepped_in_imu = false;
    }

    fn on_input(
        &mut self,
        input: AppInput,
        sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    ) {
        self.sync_sys(sys);

        match input {
            AppInput::CrownRotate(steps) => {
                if steps == 0 {
                    return;
                }
                let count = HUB_NODE_COUNT as isize;
                let next =
                    ((self.focused_index as isize) + (steps as isize)).rem_euclid(count) as usize;
                self.focus_index(next);
            }
            AppInput::CrownPress | AppInput::TempleTap | AppInput::NodConfirm => {
                self.confirm_focused(cmds);
            }
            AppInput::PointerClick(wid) => {
                for (idx, node) in HUB_NODES.iter().enumerate() {
                    if widget_id!("hub_node", idx) == wid {
                        let anchor = self.projected_node_anchor(idx);
                        self.focus_index(idx);
                        if let HubNodeKind::App(app) = node.kind {
                            let _ = cmds.push(ShellCmd::OpenApp { app, anchor });
                        }
                        break;
                    }
                }
            }
            AppInput::ImuMotion {
                yaw_deg,
                pitch_deg,
                roll_deg: _,
                yaw_rate_dps,
                pitch_rate_dps,
                dt_s,
            } => {
                self.handle_imu_motion(yaw_deg, pitch_deg, yaw_rate_dps, pitch_rate_dps, dt_s);
            }
        }
    }

    fn tick(
        &mut self,
        dt_s: f32,
        sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
        self.sync_sys(sys);

        let safe_dt = if dt_s.is_finite() && dt_s > 0.0 {
            dt_s
        } else {
            0.0
        };

        if self.stepped_in_imu {
            self.stepped_in_imu = false;
        } else if safe_dt > 0.0 {
            self.camera.step(safe_dt);
            self.snap_camera_if_settled();
        }
    }

    fn state_hash(&self, hasher: &mut StateHasher) {
        hasher.write_u8(self.last_hour);
        hasher.write_u8(self.last_minute);
        hasher.write_u8(self.last_month);
        hasher.write_u8(self.last_day);
        hasher.write_u8(self.last_weekday);
        hasher.write_bool(self.last_light_home);
        hasher.write_u8(self.focused_index as u8);

        let (px, py) = self.camera.pan();
        hasher.write_f32_quantized(px, PAN_HASH_QUANT_PX);
        hasher.write_f32_quantized(py, PAN_HASH_QUANT_PX);

        hasher.write_str(self.last_live_nav_hint.as_str());
        hasher.write_str(self.last_live_music_hint.as_str());
    }

    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    ) {
        self.sync_sys(sys);

        // Smooth ambient reveal factor for `light_home` airy clock vs active constellation.
        let target_reveal = self.target_surround_reveal(sys.light_home);
        let reveal_01 = clamp01(anim.spring(
            anim_id!("hub_surround_reveal"),
            target_reveal,
            SpringPreset::Gentle,
        ));

        // Update smooth nonlinear focus springs for all 5 spatial nodes.
        let mut focus_springs = [0.0f32; HUB_NODE_COUNT];
        for (idx, slot) in focus_springs.iter_mut().enumerate() {
            let target = if self.focused_index == idx { 1.0 } else { 0.0 };
            *slot = clamp01(anim.spring(
                anim_id!("hub_node_focus", idx),
                target,
                SpringPreset::Snappy,
            ));
        }

        let reticle_target = if self.focused_index != CLOCK_NODE_INDEX {
            1.0
        } else {
            0.0
        };
        let reticle_t = clamp01(anim.spring(
            anim_id!("hub_reticle"),
            reticle_target,
            SpringPreset::Snappy,
        ));

        // 1. Render non-focused items first (painter's order: recessed before elevated).
        if self.focused_index != CLOCK_NODE_INDEX {
            self.render_center_clock(
                painter,
                sys,
                focus_springs[CLOCK_NODE_INDEX],
                reveal_01,
                hits,
            );
        }
        for (idx, &focus_spring) in focus_springs.iter().enumerate().skip(1) {
            if idx != self.focused_index {
                self.render_app_node(painter, sys, idx, focus_spring, reveal_01, hits);
            }
        }

        // 2. Render the focused node last on its elevated stereoscopic parallax plane.
        if self.focused_index == CLOCK_NODE_INDEX {
            self.render_center_clock(
                painter,
                sys,
                focus_springs[CLOCK_NODE_INDEX],
                reveal_01,
                hits,
            );
        } else {
            self.render_app_node(
                painter,
                sys,
                self.focused_index,
                focus_springs[self.focused_index],
                reveal_01,
                hits,
            );
        }

        // 3. Minimal center optical corner brackets when an App is focused.
        self.render_focus_reticle(painter, reticle_t, reveal_01);

        // 4. Ultra-subtle bottom constellation indicator (suppressed in airy light_home resting state).
        self.render_spatial_dots(painter, reveal_01);

        // 5. Finish virtual canvas with waveguide edge fade so distant items melt into thin air.
        painter.apply_edge_fade(52.0, 52.0, 20.0, 18.0);
    }
}

#[cfg(test)]
mod tests;
