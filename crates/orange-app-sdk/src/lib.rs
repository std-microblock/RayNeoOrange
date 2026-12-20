#![cfg_attr(not(test), no_std)]
//! Unified Application SDK contract for RayNeoOrange OS.
//!
//! Every built-in OS application (`orange-app-hub`, `orange-app-nav`, `orange-app-reader`,
//! `orange-app-music`, `orange-app-settings`) lives in its own crate and implements
//! [`OrangeApp`], depending only on backend-agnostic primitives (`orange-ui`, `orange-anim`,
//! `orange-icons`, `orange-protocol`) so the exact same code runs on Cortex-M55 + GC265
//! and on the PC 60 fps desktop simulator.

use heapless::{String, Vec};
use orange_anim::DefaultAnimBank;
use orange_icons::Icon;
use orange_protocol::music::MusicControl;
use orange_protocol::notify::{NotificationToast, NotifyAppKind};
use orange_protocol::reader::ReaderProgress;
use orange_protocol::system::WakeMode;
use orange_protocol::AppPayload;
use orange_ui::{HitTable, RenderBackend, StateHasher, StereoPainter, WidgetId};

/// Stable identifier of every built-in RayNeoOrange OS application.
///
/// Discriminants match `GlassesStatus.active_app` in `orange-protocol`.
#[repr(u8)]
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum AppId {
    /// Four-in-one spatial home hub (center clock + surrounding vector app icons).
    #[default]
    Hub = 0,
    /// Amap 3D vector & light-disturbance navigation.
    Nav = 1,
    /// Offline Chinese book reader (pitch-follow & roll-speed auto scroll).
    Reader = 2,
    /// QQ Music spring-scrolled char-by-char gradient lyrics & playback control.
    Music = 3,
    /// Virtual large-screen system settings.
    Settings = 4,
}

impl AppId {
    pub const ALL: [AppId; 5] = [
        AppId::Hub,
        AppId::Nav,
        AppId::Reader,
        AppId::Music,
        AppId::Settings,
    ];

    #[inline]
    pub const fn as_u8(self) -> u8 {
        self as u8
    }

    #[inline]
    pub const fn from_u8(v: u8) -> Option<Self> {
        match v {
            0 => Some(Self::Hub),
            1 => Some(Self::Nav),
            2 => Some(Self::Reader),
            3 => Some(Self::Music),
            4 => Some(Self::Settings),
            _ => None,
        }
    }

    #[inline]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Hub => "主页",
            Self::Nav => "导航",
            Self::Reader => "阅读",
            Self::Music => "QQ音乐",
            Self::Settings => "设置",
        }
    }

    #[inline]
    pub const fn icon(self) -> Icon {
        match self {
            Self::Hub => Icon::AppHome,
            Self::Nav => Icon::AppNav,
            Self::Reader => Icon::AppReader,
            Self::Music => Icon::AppMusic,
            Self::Settings => Icon::AppSettings,
        }
    }
}

/// Capabilities & power-saving render hints advertised by an active [`OrangeApp`].
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub struct AppCapabilities {
    /// Whether this app wants the subpixel radial IMU pointer active.
    ///
    /// By default only the Shell's double-click Quick Panel enables the pointer;
    /// apps opt in selectively as needed.
    pub imu_pointer: bool,
    /// Whether head orientation changes (`ImuMotion`) affect visual layout or scrolling
    /// (e.g., Spatial Hub, Settings list, 3D Nav parallax, Reader head scroll).
    pub uses_imu_spatial: bool,
    /// Whether the app currently has live continuous motion requiring periodic redraws
    /// (e.g., 3D nav advancing, music playing lyrics, reader auto-scrolling).
    /// Returning `false` allows the OS to gate GPU & display clocks to zero power!
    pub continuous_render: bool,
    /// Whether a quick downward nod gesture should be delivered as `NodConfirm`.
    pub allow_nod_confirm: bool,
}

/// Unified input events routed from `orange-shell` to the active [`OrangeApp`].
#[derive(Debug, Clone, Copy, PartialEq)]
pub enum AppInput {
    /// Optical crown rotated by signed detents (`<0` prev/up, `>0` next/down).
    CrownRotate(i16),
    /// Short crown press ("confirm").
    CrownPress,
    /// Temple side tap detected by IMU high-pass impulse detector.
    TempleTap,
    /// Contextual nod confirmation (only delivered when `allow_nod_confirm` is true).
    NodConfirm,
    /// Click on a hit-tested interactive widget when `imu_pointer` is enabled.
    PointerClick(WidgetId),
    /// Currently hovered hit-tested widget (or `None`) when `imu_pointer` is enabled.
    PointerHover(Option<WidgetId>),
    /// Continuous 3DoF head orientation & rates (delivered while screen is active).
    ImuMotion {
        yaw_deg: f32,
        pitch_deg: f32,
        roll_deg: f32,
        yaw_rate_dps: f32,
        pitch_rate_dps: f32,
        dt_s: f32,
    },
}

/// Read-only system telemetry & preference snapshot visible to every app.
#[derive(Debug, Clone)]
pub struct SystemSnapshot {
    pub year: u16,
    pub month: u8,
    pub day: u8,
    /// 1 = Monday .. 7 = Sunday (0 = unknown).
    pub weekday: u8,
    pub hour: u8,
    pub minute: u8,
    pub second: u8,

    pub battery_left_pct: u8,
    pub battery_right_pct: u8,
    pub phone_battery_pct: u8,
    pub phone_charging: bool,

    pub ble_connected: bool,
    pub temple_open: bool,
    pub ambient_lux: u16,

    /// Unread notification icons surfaced on Glance status bar.
    pub unread_count: u8,
    pub unread_apps: [NotifyAppKind; 4],

    /// User preferences synced between Glasses Settings, Quick Panel, and Companion App.
    pub wake_mode: WakeMode,
    /// `0` = Near 1.5m, `1` = Med 2.5m, `2` = Far 5.0m.
    pub distance_preset: u8,
    /// `0..=255` panel brightness level.
    pub brightness: u8,
    /// `0..=160` stereo parallax intensity percentage (100 = 1.0x).
    pub parallax_pct: u8,
    /// Ultra-clean light-disturbance home clock mode.
    pub light_home: bool,
    /// `0` = Low, `1` = Medium, `2` = High temple tap sensitivity.
    pub tap_sensitivity: u8,
    /// Auto-wake pitch threshold angle in degrees (12..=32).
    pub wake_angle_deg: u8,
    /// Top-left real-time FPS / GPU / Atlas / IMU debug overlay toggle.
    pub debug_hud: bool,

    /// Active ear-touch handoff projection state & hardware telemetry.
    pub handoff_active: bool,
    pub font_ready: bool,
    pub fps_x10: u16,

    /// Live render/hardware performance telemetry surfaced in the optional top-left Debug HUD.
    pub perf_build_us: u32,
    pub perf_gpu_us: u32,
    pub perf_pack_us: u32,
    pub perf_scan_us: u32,
    pub perf_draws: u16,
    pub perf_replayed: bool,
    pub perf_atlas_hits: u32,
    pub perf_atlas_misses: u32,
    pub perf_atlas_evicts: u32,
    pub imu_yaw_x10: i16,
    pub imu_pitch_x10: i16,

    /// Optional ultra-minimal live activity lines for Glance / Hub footer.
    pub live_nav_hint: String<64>,
    pub live_music_hint: String<64>,
}

impl Default for SystemSnapshot {
    fn default() -> Self {
        Self {
            year: 2026,
            month: 12,
            day: 20,
            weekday: 7,
            hour: 18,
            minute: 47,
            second: 0,
            battery_left_pct: 82,
            battery_right_pct: 80,
            phone_battery_pct: 74,
            phone_charging: false,
            ble_connected: false,
            temple_open: true,
            ambient_lux: 220,
            unread_count: 0,
            unread_apps: [NotifyAppKind::Generic; 4],
            wake_mode: WakeMode::HeadUp,
            distance_preset: 1,
            brightness: 210,
            parallax_pct: 100,
            light_home: false,
            tap_sensitivity: 1,
            wake_angle_deg: 19,
            debug_hud: false,
            handoff_active: false,
            font_ready: false,
            fps_x10: 600,
            perf_build_us: 0,
            perf_gpu_us: 0,
            perf_pack_us: 0,
            perf_scan_us: 0,
            perf_draws: 0,
            perf_replayed: true,
            perf_atlas_hits: 0,
            perf_atlas_misses: 0,
            perf_atlas_evicts: 0,
            imu_yaw_x10: 0,
            imu_pitch_x10: 0,
            live_nav_hint: String::new(),
            live_music_hint: String::new(),
        }
    }
}

impl SystemSnapshot {
    #[inline]
    pub const fn weekday_zh(&self) -> &'static str {
        match self.weekday {
            1 => "周一",
            2 => "周二",
            3 => "周三",
            4 => "周四",
            5 => "周五",
            6 => "周六",
            7 => "周日",
            _ => "",
        }
    }

    #[inline]
    pub const fn distance_label(&self) -> &'static str {
        match self.distance_preset {
            0 => "1.5m",
            2 => "5.0m",
            _ => "2.5m",
        }
    }

    #[inline]
    pub const fn wake_mode_label(&self) -> &'static str {
        match self.wake_mode {
            WakeMode::Off => "关闭",
            WakeMode::HeadUp => "抬头亮屏",
            WakeMode::HeadDown => "低头亮屏",
        }
    }

    #[inline]
    pub const fn tap_sensitivity_label(&self) -> &'static str {
        match self.tap_sensitivity {
            0 => "低（防误触）",
            2 => "高（灵敏）",
            _ => "中（推荐）",
        }
    }

    #[inline]
    pub fn parallax_scale(&self) -> f32 {
        (self.parallax_pct as f32) * 0.01
    }

    /// Hash fields that commonly appear in status bars / app headers for `DirtyTracker`.
    pub fn hash_clock_and_power(&self, h: &mut StateHasher) {
        h.write_u8(self.hour);
        h.write_u8(self.minute);
        h.write_u8(self.day);
        h.write_u8(self.weekday);
        h.write_u8(self.battery_left_pct);
        h.write_u8(self.battery_right_pct);
        h.write_u8(self.phone_battery_pct);
        h.write_bool(self.ble_connected);
        h.write_u8(self.unread_count);
    }
}

/// Settings mutations emitted by Settings App or Quick Panel.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SettingDelta {
    CycleWakeMode,
    SetWakeMode(WakeMode),
    CycleDistancePreset,
    SetDistancePreset(u8),
    StepBrightness(i16),
    SetBrightness(u8),
    CycleParallax,
    SetParallaxPct(u8),
    ToggleLightHome,
    ToggleDebugHud,
    SetDebugHud(bool),
    CycleTapSensitivity,
    SetTapSensitivity(u8),
    StepWakeAngle(i8),
    RequestStockRollback,
}

/// Commands an [`OrangeApp`] emits back to `orange-shell`.
#[derive(Debug, Clone)]
pub enum ShellCmd {
    /// Launch another app with a spatial zoom anchor `(x, y)` in viewport coordinates.
    OpenApp { app: AppId, anchor: (f32, f32) },
    /// Exit the current app and return to the four-in-one Spatial Hub.
    CloseApp,
    /// Immediately power down displays and enter sleep.
    SleepNow,
    /// Apply a system setting change (and mirror to Companion App if connected).
    UpdateSetting(SettingDelta),
    /// Push a playback control command to the phone (QQ Music / MediaSession).
    SendMusicControl(MusicControl),
    /// Sync reading progress back to phone Bookshelf.
    SendReaderProgress(ReaderProgress),
    /// Request the next UTF-8 text chunk from phone Bookshelf.
    RequestReaderChunk { book_id: u32, offset: u32 },
    /// Surface a brief top-level preview notification toast.
    ShowToast(NotificationToast),
    /// Update background Glance/Hub summary hint for Nav or Music.
    SetLiveNavHint(String<64>),
    SetLiveMusicHint(String<64>),
}

/// Fixed-capacity command queue passed into [`OrangeApp`] callbacks.
pub type ShellCmdQueue = Vec<ShellCmd, 4>;

/// Core application trait implemented by every standalone app crate in `crates/apps/*`.
pub trait OrangeApp {
    /// Stable app identifier.
    fn id(&self) -> AppId;

    /// Current interaction & power-saving capabilities.
    fn capabilities(&self) -> AppCapabilities;

    /// Called once when this app becomes the active foreground app.
    fn on_enter(&mut self, _sys: &SystemSnapshot) {}

    /// Called once when leaving this app.
    fn on_exit(&mut self) {}

    /// Handle hardware input, gestures, pointer click, or IMU motion.
    fn on_input(
        &mut self,
        input: AppInput,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    );

    /// Handle inbound BLE application payloads decoded by `orange-protocol`.
    fn on_protocol(
        &mut self,
        _payload: &AppPayload,
        _sys: &SystemSnapshot,
        _cmds: &mut ShellCmdQueue,
    ) {
    }

    /// Periodic time step (`dt_s` in seconds) for app-local timers/scrolls/simulations.
    fn tick(
        &mut self,
        _dt_s: f32,
        _sys: &SystemSnapshot,
        _anim: &mut DefaultAnimBank,
        _cmds: &mut ShellCmdQueue,
    ) {
    }

    /// Contribute visible app state into `hasher` so `DirtyTracker` skips redundant frames
    /// and sleeps GPU/display clocks whenever nothing on screen has changed.
    fn state_hash(&self, hasher: &mut StateHasher);

    /// Render the app into `painter` using `anim` for nonlinear springs/transitions
    /// and registering any clickable pointer regions into `hits`.
    fn render<B: RenderBackend>(
        &mut self,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    );
}

/// Static dispatch registry implemented by the OS assembler (`orange-firmware` / `orange-desktop-sim`)
/// to expose all independent app crates to `orange-shell` with zero dynamic allocation or trait-object overhead.
pub trait AppRegistry {
    fn capabilities(&self, id: AppId) -> AppCapabilities;
    fn on_enter(&mut self, id: AppId, sys: &SystemSnapshot);
    fn on_exit(&mut self, id: AppId);
    fn on_input(
        &mut self,
        id: AppId,
        input: AppInput,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    );
    /// Route an inbound `0xF1` protocol payload to its owning app (even when running in background!).
    fn on_protocol(
        &mut self,
        payload: &AppPayload,
        sys: &SystemSnapshot,
        cmds: &mut ShellCmdQueue,
    );
    fn tick(
        &mut self,
        id: AppId,
        dt_s: f32,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        cmds: &mut ShellCmdQueue,
    );
    fn state_hash(&self, id: AppId, hasher: &mut StateHasher);
    fn render<B: RenderBackend>(
        &mut self,
        id: AppId,
        painter: &mut StereoPainter<'_, B>,
        sys: &SystemSnapshot,
        anim: &mut DefaultAnimBank,
        hits: &mut HitTable<32>,
    );
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn app_id_roundtrips_and_metadata_valid() {
        for app in AppId::ALL {
            assert_eq!(AppId::from_u8(app.as_u8()), Some(app));
            assert!(!app.label().is_empty());
        }
        assert_eq!(AppId::from_u8(99), None);
    }

    #[test]
    fn system_snapshot_defaults_and_labels() {
        let sys = SystemSnapshot::default();
        assert_eq!(sys.distance_label(), "2.5m");
        assert_eq!(sys.wake_mode_label(), "抬头亮屏");
        assert_eq!(sys.weekday_zh(), "周日");
        assert!((sys.parallax_scale() - 1.0).abs() < 1e-6);
    }
}
