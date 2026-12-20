//! Double-Click Quick Control Panel (`2 × 3` floating icon-first grid).
//!
//! **THE default showcase of the IMU Subpixel Radial Pointer (`ImuPointer`)!**
//!
//! Design principles:
//! - De-cardified, sleek `2 × 3` floating icon-first grid (no heavy thick rectangular cards).
//! - Clean glowing vector icons from `orange-icons`, crisp minimal label + live value below.
//! - Subtle hairline highlight **only** on the hovered item, combined with simultaneous
//!   binocular hover parallax lift (`depth::SURFACE -> depth::HOVER`) and smooth scale-up
//!   via [`ImuPointer::hover_visual_props`].
//! - Nonlinear spring open/close (`SpringPreset::Snappy`).

use core::fmt::Write;

use heapless::String;
use orange_anim::{DefaultAnimBank, Spring1D, SpringPreset, clamp, clamp01, lerp};
use orange_app_sdk::{SettingDelta, SystemSnapshot};
use orange_icons::Icon;
use orange_protocol::system::WakeMode;
use orange_ui::{
    GridLayout, HitTable, ImuPointer, RectF, RenderBackend, StateHasher, StereoPainter, TextAlign,
    VIEWPORT_CX, VIEWPORT_CY, VIEWPORT_H, VIEWPORT_W, VisualProps, WidgetId, depth, luma,
};

/// Brightness cycle presets mapped to `0..=255` (`40%`, `70%`, `95%`).
pub const BRIGHTNESS_LOW_40: u8 = 102;
pub const BRIGHTNESS_MID_70: u8 = 179;
pub const BRIGHTNESS_HIGH_95: u8 = 242;

/// Continuous crown-rotation brightness increment per detent (`15..=255`).
pub const BRIGHTNESS_CROWN_STEP: i16 = 15;

/// Bounding box of the `3 × 2` Quick Panel floating grid in `540 × 220` waveguide space.
pub const QUICK_GRID_RECT: RectF = RectF::new(54.0, 42.0, 432.0, 152.0);
const QUICK_GRID_GAP_X: f32 = 18.0;
const QUICK_GRID_GAP_Y: f32 = 14.0;
const QUICK_MAGNET_STRENGTH: f32 = 0.48;

/// Velocity impulse applied to `QuickPanel::click_pulse` (`SpringPreset::Bouncy`, `k=240, c=16`)
/// so activating any tile pops its icon crisply `1.0 -> ~1.16 -> 1.0`.
const CLICK_PULSE_IMPULSE: f32 = 5.45;

/// Super-minimal luminance meter hairline dimensions rendered under the `亮度` tile (`index 0`).
pub const BRIGHTNESS_METER_W: f32 = 26.0;
pub const BRIGHTNESS_METER_STROKE_W: f32 = 1.5;

/// The 6 Quick Control Panel actions arranged in a `3 × 2` floating icon-first grid.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum QuickAction {
    /// 1. 亮度 (cycles 40% / 70% / 95%)
    Brightness = 0,
    /// 2. 焦距 (cycles 1.5m / 2.5m / 5.0m)
    FocusDepth = 1,
    /// 3. 自动亮屏 (cycles 抬头 / 低头 / 关闭)
    WakeMode = 2,
    /// 4. 轻打扰 (toggles `light_home`)
    LightHome = 3,
    /// 5. 设置 (closes panel & opens `AppId::Settings`)
    OpenSettings = 4,
    /// 6. 立即熄屏 (closes panel & sleeps immediately)
    SleepNow = 5,
}

impl QuickAction {
    /// All 6 actions in row-major (`3 × 2`) grid order.
    pub const ALL: [QuickAction; 6] = [
        QuickAction::Brightness,
        QuickAction::FocusDepth,
        QuickAction::WakeMode,
        QuickAction::LightHome,
        QuickAction::OpenSettings,
        QuickAction::SleepNow,
    ];

    /// Zero-based row-major cell index (`0..6`).
    #[inline]
    pub const fn index(self) -> usize {
        self as usize
    }

    /// Look up [`QuickAction`] from row-major index (`0..6`).
    #[inline]
    pub const fn from_index(idx: usize) -> Option<Self> {
        match idx {
            0 => Some(Self::Brightness),
            1 => Some(Self::FocusDepth),
            2 => Some(Self::WakeMode),
            3 => Some(Self::LightHome),
            4 => Some(Self::OpenSettings),
            5 => Some(Self::SleepNow),
            _ => None,
        }
    }

    /// Stable compile-time [`WidgetId`] registered in [`HitTable`] and [`ImuPointer`].
    #[inline]
    pub const fn widget_id(self) -> WidgetId {
        match self {
            Self::Brightness => WidgetId::from_str("qp_brightness"),
            Self::FocusDepth => WidgetId::from_str("qp_focus_depth"),
            Self::WakeMode => WidgetId::from_str("qp_wake_mode"),
            Self::LightHome => WidgetId::from_str("qp_light_home"),
            Self::OpenSettings => WidgetId::from_str("qp_open_settings"),
            Self::SleepNow => WidgetId::from_str("qp_sleep_now"),
        }
    }

    /// Reverse-lookup a [`QuickAction`] from its [`WidgetId`].
    #[inline]
    pub const fn from_widget_id(id: WidgetId) -> Option<Self> {
        let raw = id.raw();
        if raw == Self::Brightness.widget_id().raw() {
            Some(Self::Brightness)
        } else if raw == Self::FocusDepth.widget_id().raw() {
            Some(Self::FocusDepth)
        } else if raw == Self::WakeMode.widget_id().raw() {
            Some(Self::WakeMode)
        } else if raw == Self::LightHome.widget_id().raw() {
            Some(Self::LightHome)
        } else if raw == Self::OpenSettings.widget_id().raw() {
            Some(Self::OpenSettings)
        } else if raw == Self::SleepNow.widget_id().raw() {
            Some(Self::SleepNow)
        } else {
            None
        }
    }

    /// Vector icon from `orange-icons` representing this control given current `sys`.
    #[inline]
    pub const fn icon(self, sys: &SystemSnapshot) -> Icon {
        match self {
            Self::Brightness => Icon::Brightness,
            Self::FocusDepth => Icon::FocusDepth,
            Self::WakeMode => match sys.wake_mode {
                WakeMode::HeadDown => Icon::HeadDown,
                WakeMode::HeadUp | WakeMode::Off => Icon::HeadUp,
            },
            Self::LightHome => Icon::DoNotDisturb,
            Self::OpenSettings => Icon::AppSettings,
            Self::SleepNow => Icon::SleepMoon,
        }
    }

    /// Concise Chinese label shown underneath the icon.
    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Brightness => "亮度",
            Self::FocusDepth => "焦距",
            Self::WakeMode => "自动亮屏",
            Self::LightHome => "轻打扰",
            Self::OpenSettings => "设置",
            Self::SleepNow => "立即熄屏",
        }
    }

    /// Format the live value caption underneath the label into a stack `String<16>`.
    pub fn value_text(self, sys: &SystemSnapshot) -> String<16> {
        let mut s: String<16> = String::new();
        match self {
            Self::Brightness => {
                let pct = ((sys.brightness as u16 * 100 + 127) / 255) as u8;
                let _ = write!(s, "{}%", pct);
            }
            Self::FocusDepth => {
                let _ = s.push_str(sys.distance_label());
            }
            Self::WakeMode => {
                let txt = match sys.wake_mode {
                    WakeMode::HeadUp => "抬头",
                    WakeMode::HeadDown => "低头",
                    WakeMode::Off => "关闭",
                };
                let _ = s.push_str(txt);
            }
            Self::LightHome => {
                let _ = s.push_str(if sys.light_home { "开启" } else { "关闭" });
            }
            Self::OpenSettings => {
                let _ = s.push_str("系统");
            }
            Self::SleepNow => {
                let _ = s.push_str("休眠");
            }
        }
        s
    }

    /// Whether the control is currently in an "accent/on" visual state.
    #[inline]
    pub const fn is_accent_on(self, sys: &SystemSnapshot) -> bool {
        match self {
            Self::WakeMode => !matches!(sys.wake_mode, WakeMode::Off),
            Self::LightHome => sys.light_home,
            Self::Brightness | Self::FocusDepth | Self::OpenSettings | Self::SleepNow => true,
        }
    }
}

/// Action emitted back to `OrangeShell` when the user clicks a Quick Panel control.
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum QuickPanelOutcome {
    /// Apply a system setting mutation (Quick Panel remains open for instant inspection).
    ApplySetting(SettingDelta),
    /// Close Quick Panel and navigate to `AppId::Settings` from `anchor`.
    OpenSettings { anchor: (f32, f32) },
    /// Close Quick Panel and immediately sleep the OS display.
    SleepNow,
}

/// Compute the next brightness level cycling cleanly across `40% -> 70% -> 95% -> 40%`.
#[inline]
pub const fn next_brightness_preset(current: u8) -> u8 {
    if current < 140 {
        BRIGHTNESS_MID_70
    } else if current < 215 {
        BRIGHTNESS_HIGH_95
    } else {
        BRIGHTNESS_LOW_40
    }
}

/// Double-click Quick Control Panel controller & renderer.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct QuickPanel {
    /// Logical open state (toggled by `CrownDoubleClick`).
    open: bool,
    /// Nonlinear spring (`0.0` closed -> `1.0` open) with `SpringPreset::Snappy`.
    open_spring: Spring1D,
    /// Last sampled hover factors `[0.0..=1.0]` for the 6 actions (synced from `ImuPointer`).
    hover_factors: [f32; 6],
    /// Focused index used when stepping across cells with the optical crown.
    crown_index: usize,
    /// Row-major index (`0..6`) of the most recently clicked tile for tactile bounce feedback.
    last_clicked_idx: Option<usize>,
    /// Tactile click confirmation bounce spring (`1.0 -> ~1.16 -> 1.0`, `SpringPreset::Bouncy`).
    click_pulse: Spring1D,
}

impl Default for QuickPanel {
    fn default() -> Self {
        Self::new()
    }
}

impl QuickPanel {
    /// Construct a closed, settled [`QuickPanel`].
    pub const fn new() -> Self {
        Self {
            open: false,
            open_spring: Spring1D::new(0.0, SpringPreset::Snappy),
            hover_factors: [0.0; 6],
            crown_index: 0,
            last_clicked_idx: None,
            click_pulse: Spring1D::new(1.0, SpringPreset::Bouncy),
        }
    }

    /// Construct the deterministic `3 × 2` [`GridLayout`] for the 6 quick actions.
    #[inline]
    pub fn grid() -> GridLayout {
        GridLayout::new(QUICK_GRID_RECT, 3, 2, QUICK_GRID_GAP_X, QUICK_GRID_GAP_Y)
    }

    /// Bounding rectangle for `action` in logical waveguide coordinates.
    #[inline]
    pub fn cell_rect(action: QuickAction) -> RectF {
        Self::grid().cell_index(action.index())
    }

    /// Center coordinate `(cx, cy)` for `action`.
    #[inline]
    pub fn cell_center(action: QuickAction) -> (f32, f32) {
        Self::cell_rect(action).center()
    }

    /// Populate `hits` with all 6 interactive Quick Panel targets on [`depth::ELEVATED`].
    pub fn populate_hits(&self, hits: &mut HitTable<32>) {
        hits.clear();
        if !self.open {
            return;
        }
        let grid = Self::grid();
        for action in QuickAction::ALL {
            let rect = grid.cell_index(action.index());
            hits.push(
                action.widget_id(),
                rect,
                depth::ELEVATED,
                QUICK_MAGNET_STRENGTH,
            );
        }
    }

    /// Open the Quick Control Panel with a snappy nonlinear spring entrance.
    pub fn open(&mut self) {
        self.open = true;
        self.open_spring.set_target(1.0);
        self.last_clicked_idx = None;
        self.click_pulse.snap(1.0);
    }

    /// Close the Quick Control Panel with a snappy nonlinear spring exit.
    pub fn close(&mut self) {
        self.open = false;
        self.open_spring.set_target(0.0);
    }

    /// Immediately close & snap hidden (used by `ShakeSleep` / hard power cut).
    pub fn close_immediate(&mut self) {
        self.open = false;
        self.open_spring.snap(0.0);
        self.hover_factors = [0.0; 6];
        self.last_clicked_idx = None;
        self.click_pulse.snap(1.0);
    }

    /// Toggle open/closed state and return the new logical `is_open()` state.
    pub fn toggle(&mut self) -> bool {
        if self.open {
            self.close();
        } else {
            self.open();
        }
        self.open
    }

    /// Logical open flag (`true` while open and capturing input).
    #[inline]
    pub const fn is_open(&self) -> bool {
        self.open
    }

    /// Visual visibility flag (`true` while open OR spring-animating closed).
    #[inline]
    pub fn is_visible(&self) -> bool {
        self.open
            || self.open_progress() > 0.008
            || !self.open_spring.is_settled(Spring1D::DEFAULT_EPS)
    }

    /// Returns `true` while a tile click confirmation pulse spring is still active.
    #[inline]
    pub fn is_click_pulse_active(&self) -> bool {
        self.last_clicked_idx.is_some() && !self.click_pulse.is_settled(Spring1D::DEFAULT_EPS)
    }

    /// Returns `true` while the open/close spring OR tile click confirmation bounce is still moving.
    #[inline]
    pub fn is_animating(&self) -> bool {
        !self.open_spring.is_settled(Spring1D::DEFAULT_EPS) || self.is_click_pulse_active()
    }

    /// Row-major index (`0..6`) of the tile currently bouncing after a click, if any.
    #[inline]
    pub const fn last_clicked_index(&self) -> Option<usize> {
        self.last_clicked_idx
    }

    /// Current click-confirmation scale multiplier (`1.0 -> ~1.16 -> 1.0`) for `action`.
    #[inline]
    pub fn click_pulse_scale(&self, action: QuickAction) -> f32 {
        if self.last_clicked_idx == Some(action.index()) {
            clamp(self.click_pulse.value(), 0.88, 1.25)
        } else {
            1.0
        }
    }

    /// Current clamped open animation progress in `[0.0, 1.0]`.
    #[inline]
    pub fn open_progress(&self) -> f32 {
        clamp01(self.open_spring.value())
    }

    /// Cached smooth hover spring factor (`0.0..=1.0`) for `action`.
    #[inline]
    pub const fn hover_factor(&self, action: QuickAction) -> f32 {
        self.hover_factors[action.index()]
    }

    /// Effective binocular optical depth for `action`, lifting smoothly from
    /// [`depth::SURFACE`] to [`depth::HOVER`] on pointer hover.
    #[inline]
    pub fn hover_depth(&self, action: QuickAction) -> f32 {
        lerp(depth::SURFACE, depth::HOVER, self.hover_factors[action.index()])
    }

    /// Step the panel open/close spring, click confirmation pulse, and per-action hover springs.
    pub fn tick(&mut self, dt_s: f32, pointer: &ImuPointer, anim: &mut DefaultAnimBank) {
        if dt_s.is_finite() && dt_s > 0.0 {
            self.open_spring.step(dt_s);
            if self.open_spring.is_settled(Spring1D::DEFAULT_EPS) {
                self.open_spring.snap(self.open_spring.target());
            }
            if self.is_click_pulse_active() {
                self.click_pulse.step(dt_s);
                if self.click_pulse.is_settled(Spring1D::DEFAULT_EPS) {
                    self.click_pulse.snap(1.0);
                    self.last_clicked_idx = None;
                }
            }
        }
        if self.is_visible() {
            for action in QuickAction::ALL {
                let hf = pointer.hover_factor(anim, action.widget_id());
                self.hover_factors[action.index()] = hf;
                if pointer.is_hovered(action.widget_id()) {
                    self.crown_index = action.index();
                }
            }
        } else {
            self.hover_factors = [0.0; 6];
            if self.last_clicked_idx.is_some()
                || !self.click_pulse.is_settled(Spring1D::DEFAULT_EPS)
            {
                self.click_pulse.snap(1.0);
                self.last_clicked_idx = None;
            }
        }
    }

    /// Step crown focus by `delta` detents and return the target cell center `(cx, cy)`
    /// so `ImuPointer` smoothly glides to highlight that control.
    pub fn step_crown_focus(&mut self, delta: i16, current_hovered: Option<WidgetId>) -> (f32, f32) {
        if let Some(action) = current_hovered.and_then(QuickAction::from_widget_id) {
            self.crown_index = action.index();
        }
        let count = QuickAction::ALL.len() as i32;
        let next = ((self.crown_index as i32) + (delta as i32)).rem_euclid(count) as usize;
        self.crown_index = next;
        let action = QuickAction::ALL[next];
        Self::cell_center(action)
    }

    /// Activate the currently hovered Quick Panel target (on `TempleTap` or `CrownShortPress`).
    pub fn activate_widget(
        &mut self,
        id: WidgetId,
        sys: &SystemSnapshot,
    ) -> Option<QuickPanelOutcome> {
        let action = QuickAction::from_widget_id(id)?;
        Some(self.activate_action(action, sys))
    }

    /// Adjust the hovered Quick Panel setting continuously via optical crown detents.
    ///
    /// Returns `Some(QuickPanelOutcome::ApplySetting(_))` for adjustable controls
    /// (`Brightness`, `FocusDepth`, `WakeMode`, `LightHome`), or `None` when rotating
    /// on action buttons (`OpenSettings`, `SleepNow`) or when no change occurred.
    pub fn rotate_widget(
        &mut self,
        id: WidgetId,
        delta: i16,
        sys: &SystemSnapshot,
    ) -> Option<QuickPanelOutcome> {
        if delta == 0 {
            return None;
        }
        let action = QuickAction::from_widget_id(id)?;
        let setting = match action {
            QuickAction::Brightness => {
                let next = (sys.brightness as i16 + delta.saturating_mul(BRIGHTNESS_CROWN_STEP))
                    .clamp(15, 255) as u8;
                if next == sys.brightness {
                    return None;
                }
                SettingDelta::SetBrightness(next)
            }
            QuickAction::FocusDepth => {
                let next = (sys.distance_preset as i16 + delta).clamp(0, 2) as u8;
                if next == sys.distance_preset {
                    return None;
                }
                SettingDelta::SetDistancePreset(next)
            }
            QuickAction::WakeMode => {
                let cur = match sys.wake_mode {
                    WakeMode::Off => 0i32,
                    WakeMode::HeadUp => 1,
                    WakeMode::HeadDown => 2,
                };
                let next = match (cur + delta as i32).rem_euclid(3) {
                    0 => WakeMode::Off,
                    1 => WakeMode::HeadUp,
                    _ => WakeMode::HeadDown,
                };
                if next == sys.wake_mode {
                    return None;
                }
                SettingDelta::SetWakeMode(next)
            }
            QuickAction::LightHome => {
                let want_on = delta > 0;
                if sys.light_home == want_on {
                    return None;
                }
                SettingDelta::ToggleLightHome
            }
            QuickAction::OpenSettings | QuickAction::SleepNow => return None,
        };
        self.last_clicked_idx = Some(action.index());
        self.click_pulse.snap(1.0);
        self.click_pulse.impulse(CLICK_PULSE_IMPULSE * 0.65);
        Some(QuickPanelOutcome::ApplySetting(setting))
    }

    /// Execute a [`QuickAction`] and return the resulting [`QuickPanelOutcome`].
    pub fn activate_action(
        &mut self,
        action: QuickAction,
        sys: &SystemSnapshot,
    ) -> QuickPanelOutcome {
        self.last_clicked_idx = Some(action.index());
        self.click_pulse.snap(1.0);
        self.click_pulse.impulse(CLICK_PULSE_IMPULSE);
        match action {
            QuickAction::Brightness => {
                let next = next_brightness_preset(sys.brightness);
                QuickPanelOutcome::ApplySetting(SettingDelta::SetBrightness(next))
            }
            QuickAction::FocusDepth => {
                QuickPanelOutcome::ApplySetting(SettingDelta::CycleDistancePreset)
            }
            QuickAction::WakeMode => QuickPanelOutcome::ApplySetting(SettingDelta::CycleWakeMode),
            QuickAction::LightHome => {
                QuickPanelOutcome::ApplySetting(SettingDelta::ToggleLightHome)
            }
            QuickAction::OpenSettings => {
                self.close();
                QuickPanelOutcome::OpenSettings {
                    anchor: Self::cell_center(QuickAction::OpenSettings),
                }
            }
            QuickAction::SleepNow => {
                self.close();
                QuickPanelOutcome::SleepNow
            }
        }
    }

    /// Contribute Quick Panel state into [`StateHasher`].
    pub fn state_hash(&self, h: &mut StateHasher) {
        h.write_bool(self.open);
        h.write_f32_quantized(self.open_spring.value(), 0.005);
        for &hf in &self.hover_factors {
            h.write_f32_quantized(hf, 0.01);
        }
        h.write_u8(self.last_clicked_idx.map_or(u8::MAX, |i| i as u8));
        h.write_f32_quantized(self.click_pulse.value(), 0.005);
    }

    /// Render the sleek de-cardified `2 × 3` Quick Control Panel with simultaneous hover
    /// parallax lift (`depth::SURFACE -> depth::HOVER`) + smooth scale + subtle hovered hairline.
    pub fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        pointer: &ImuPointer,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    ) {
        let open_p = self.open_progress();
        if open_p <= 0.008 {
            return;
        }

        // Refresh interactive hit targets while logically open
        if self.open {
            self.populate_hits(hits);
        }

        // Full-viewport translucent optical dark scrim behind the floating icon grid so the
        // underlying app melts completely away with zero ghosting behind centered icons.
        painter.with_abs_depth(depth::CHROME, |bg| {
            bg.fill_rect(
                RectF::new(0.0, 0.0, VIEWPORT_W, VIEWPORT_H),
                0.0,
                luma::BG,
                luma::scale_alpha(232, open_p),
            );
        });

        let panel_scale = lerp(0.88, 1.0, open_p);
        let root_props = VisualProps::scaled_around(VIEWPORT_CX, VIEWPORT_CY, panel_scale)
            .with_opacity(open_p);

        painter.with_layer(root_props, |p| {
            // Minimal header whisper + subtle horizontal hairline
            p.with_abs_depth(depth::SURFACE, |hdr| {
                hdr.draw_text(
                    "快捷控制",
                    VIEWPORT_CX,
                    22.0,
                    13,
                    luma::TEXT,
                    235,
                    TextAlign::Center,
                );
                hdr.stroke_line(
                    VIEWPORT_CX - 64.0,
                    33.0,
                    VIEWPORT_CX + 64.0,
                    33.0,
                    1.0,
                    true,
                    luma::SUBTLE,
                    150,
                );
            });

            // 3 × 2 borderless floating icon-first grid (strictly de-cardified!)
            let grid = Self::grid();
            for action in QuickAction::ALL {
                let cell = grid.cell_index(action.index());
                let (cx, cy) = cell.center();
                let wid = action.widget_id();
                let hover = pointer.hover_factor(anim, wid);
                self.hover_factors[action.index()] = hover;

                // Strong binocular hover parallax lift (`depth::SURFACE` -> `depth::HOVER`) + crisp scale
                let item_scale = lerp(1.0, 1.10, hover);
                let item_depth = lerp(depth::SURFACE, depth::HOVER, hover);
                let item_props = VisualProps::scaled_around(cx, cy, item_scale)
                    .with_depth(item_depth);

                p.with_layer(item_props, |cell_p| {
                    let icon_cy = cy - 15.0;

                    // Sleek borderless optical focus treatment ONLY when hovered:
                    // subtle circular halo behind the floating icon + glowing bottom accent hairline.
                    if hover > 0.04 {
                        // Soft inner ambient optical glow behind the floating icon
                        cell_p.fill_circle(
                            cx,
                            icon_cy,
                            lerp(14.0, 18.0, hover),
                            luma::SUBTLE,
                            luma::scale_alpha(40, hover),
                        );

                        // Delicate thin circular halo ring framing the icon
                        let halo_luma = luma::lerp_luma(luma::DIM, luma::TEXT, hover);
                        cell_p.stroke_circle(
                            cx,
                            icon_cy,
                            lerp(20.5, 18.5, hover),
                            1.15,
                            halo_luma,
                            luma::scale_alpha(185, hover),
                        );

                        // Crisp glowing bottom optical accent hairline expanding from center
                        let accent_y = cell.bottom() - 1.5;
                        let glow_w = lerp(18.0, 56.0, hover);
                        let core_w = lerp(16.0, 48.0, hover);
                        cell_p.stroke_line(
                            cx - glow_w * 0.5,
                            accent_y,
                            cx + glow_w * 0.5,
                            accent_y,
                            2.6,
                            true,
                            luma::DIM,
                            luma::scale_alpha(90, hover),
                        );
                        cell_p.stroke_line(
                            cx - core_w * 0.5,
                            accent_y,
                            cx + core_w * 0.5,
                            accent_y,
                            1.5,
                            true,
                            luma::BRIGHT,
                            luma::scale_alpha(255, hover),
                        );
                    }

                    // Floating brightened vector icon from `orange-icons` (pops 1.0 -> ~1.16 -> 1.0 on click)
                    let click_scale = self.click_pulse_scale(action);
                    let base_icon_luma = if action.is_accent_on(sys) {
                        165
                    } else {
                        105
                    };
                    let icon_luma = ImuPointer::hover_luma(hover, base_icon_luma, luma::BRIGHT);
                    cell_p.draw_icon(
                        action.icon(sys),
                        cx,
                        icon_cy,
                        24.0 * click_scale,
                        0.0,
                        icon_luma,
                        255,
                    );

                    // Crisp minimal label
                    let label_luma = ImuPointer::hover_luma(hover, 165, luma::BRIGHT);
                    cell_p.draw_text(
                        action.label(),
                        cx,
                        cy + 12.0,
                        13,
                        label_luma,
                        250,
                        TextAlign::Center,
                    );

                    // Live value caption underneath
                    let value = action.value_text(sys);
                    let value_luma = ImuPointer::hover_luma(hover, 115, luma::TEXT);
                    cell_p.draw_text(
                        value.as_str(),
                        cx,
                        cy + 25.0,
                        11,
                        value_luma,
                        235,
                        TextAlign::Center,
                    );

                    // Super-minimal 26 px × 1.5 px luminance meter hairline under `亮度` (index 0)
                    if action == QuickAction::Brightness {
                        let meter_y = cell.bottom() + 3.0;
                        let meter_x0 = cx - BRIGHTNESS_METER_W * 0.5;
                        let meter_x1 = cx + BRIGHTNESS_METER_W * 0.5;
                        let frac = clamp01((sys.brightness as f32) / 255.0);
                        let track_luma = ImuPointer::hover_luma(hover, luma::FAINT, luma::SUBTLE);
                        let track_alpha = luma::scale_alpha(255, lerp(0.55, 0.78, hover));
                        cell_p.stroke_line(
                            meter_x0,
                            meter_y,
                            meter_x1,
                            meter_y,
                            1.0,
                            true,
                            track_luma,
                            track_alpha,
                        );
                        let fill_w = BRIGHTNESS_METER_W * frac;
                        if fill_w > 0.5 {
                            let fill_luma =
                                ImuPointer::hover_luma(hover, luma::DIM, luma::BRIGHT);
                            let fill_alpha = luma::scale_alpha(255, lerp(0.75, 1.0, hover));
                            cell_p.stroke_line(
                                meter_x0,
                                meter_y,
                                meter_x0 + fill_w,
                                meter_y,
                                BRIGHTNESS_METER_STROKE_W,
                                true,
                                fill_luma,
                                fill_alpha,
                            );
                        }
                    }
                });
            }

            // Minimal bottom interaction cue
            p.with_abs_depth(depth::CHROME, |ftr| {
                ftr.draw_text(
                    "双击表冠关闭 · 旋转调节 · 轻点/短按确认",
                    VIEWPORT_CX,
                    206.0,
                    11,
                    luma::SUBTLE,
                    210,
                    TextAlign::Center,
                );
            });
        });
    }
}
