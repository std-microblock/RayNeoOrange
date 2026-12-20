//! Zero-dependency Live Interactive 60 fps HTTP Waveguide Simulator (`--serve [PORT]`).
//!
//! Runs the genuine compiled Rust [`OrangeShell`], all 5 OS applications ([`OrangeAppSet`]),
//! [`orange_ui::DirtyTracker`], and [`SoftBackend`] (with TrueType CJK glyph atlas) inside an
//! embedded pure-`std` HTTP/1.1 keep-alive server so anyone can drive the AR waveguide live in
//! any desktop browser at `http://127.0.0.1:8765`.
//!
//! Endpoints:
//! - `GET /`: embedded dark-mode HTML5 Canvas waveguide viewer (525 nm monochrome emerald green
//!   phosphor LUT + Gray4 Bayer dithering, single-eye 2× & binocular stereo L/R toggle,
//!   mouse-as-IMU, pitch/roll sliders, hardware keys, live Demo Handoff buttons, and real-time
//!   clock-gating telemetry strip).
//! - `GET /api/frame?dt_ms=...&stereo=0|1`: steps the simulation by clamped `dt_ms` (`0..=50`),
//!   rasterizes **only** when `shell.needs_render(&apps)` is `true` (or cache for requested eye
//!   mode is cold), and returns raw `540×220` (`118,800` B) or `1080×220` (`237,600` B) `L8`
//!   luminance bytes (`200 OK`) or `204 No Content` when clock-gated with zero redraw.
//! - `POST /api/input?kind=...&v1=...&v2=...`: injects optical crown, temple tap, long-press
//!   charge hold, shake-to-sleep, head-up wake, 3DoF IMU pose, mock WeChat toast, live Demo
//!   Handoff commands, stereo toggle, or full OS reset.

use std::io::{self, BufRead, BufReader, Read, Write};
use std::net::{TcpListener, TcpStream};
use std::path::Path;
use std::sync::{Arc, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use heapless::String as HString;
use orange_app_sdk::AppId;
use orange_protocol::notify::{NotificationToast, NotifyAppKind, NotifyMessage};
use orange_protocol::system::{ClockSync, HandoffCmd, PhoneState, SystemMessage};
use orange_shell::{OrangeShell, PowerState, ShellInput, ShellOutbound};
use orange_ui::StereoPainter;

use crate::app_set::OrangeAppSet;
use crate::soft_backend::{CANVAS_H, CANVAS_LEN, CANVAS_W, SoftBackend};

/// Default loopback TCP port for `--serve`.
pub const DEFAULT_LIVE_PORT: u16 = 8765;

/// Default frame step when `dt_ms` query parameter is omitted (`60 Hz`).
pub const DEFAULT_DT_MS: f32 = 1000.0 / 60.0;

/// Maximum permitted `dt_ms` per `/api/frame` request (prevents tab-switch physics jumps).
pub const MAX_DT_MS: f32 = 50.0;

/// Maximum HTTP request body size drained on keep-alive connections (`64 KiB`).
const MAX_REQ_BODY_BYTES: usize = 64 * 1024;

/// Maximum HTTP headers accepted per request.
const MAX_REQ_HEADERS: usize = 64;

/// Embedded dark-mode HTML5 Canvas waveguide viewer (`GET /`).
const INDEX_HTML: &str = include_str!("live_ui.html");

/// Windows system TrueType fallback candidates probed only when workspace CJK fonts are absent.
const WINDOWS_FALLBACK_FONTS: &[&str] = &[
    r"C:\Windows\Fonts\simhei.ttf",
    r"C:\Windows\Fonts\Deng.ttf",
    r"C:\Windows\Fonts\simkai.ttf",
    r"C:\Windows\Fonts\simfang.ttf",
    r"C:\Windows\Fonts\arial.ttf",
    r"C:\Windows\Fonts\segoeui.ttf",
];

/// HTTP response produced by [`LiveSimulator::handle_http_request`].
#[derive(Debug, Clone)]
pub struct HttpResponse {
    pub status_code: u16,
    pub status_text: &'static str,
    pub content_type: Option<&'static str>,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl HttpResponse {
    fn new(status_code: u16, status_text: &'static str) -> Self {
        Self {
            status_code,
            status_text,
            content_type: None,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    fn with_header(mut self, name: impl Into<String>, value: impl Into<String>) -> Self {
        self.headers.push((name.into(), value.into()));
        self
    }

    fn with_body(mut self, content_type: &'static str, body: Vec<u8>) -> Self {
        self.content_type = Some(content_type);
        self.body = body;
        self
    }

    /// Look up a response header value (case-insensitive).
    pub fn header(&self, name: &str) -> Option<&str> {
        self.headers
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
    }

    /// Serialize this response as valid HTTP/1.1 bytes into `writer`.
    pub fn write_to<W: Write>(&self, writer: &mut W, keep_alive: bool) -> io::Result<()> {
        write!(
            writer,
            "HTTP/1.1 {} {}\r\nConnection: {}\r\nCache-Control: no-store\r\n",
            self.status_code,
            self.status_text,
            if keep_alive { "keep-alive" } else { "close" }
        )?;
        if let Some(ct) = self.content_type {
            write!(writer, "Content-Type: {ct}\r\n")?;
        }
        for (k, v) in &self.headers {
            write!(writer, "{k}: {v}\r\n")?;
        }
        // RFC 9112 §6.3: 204 No Content must not include a message body or Content-Length.
        if self.status_code != 204 {
            write!(writer, "Content-Length: {}\r\n", self.body.len())?;
        }
        writer.write_all(b"\r\n")?;
        if self.status_code != 204 && !self.body.is_empty() {
            writer.write_all(&self.body)?;
        }
        writer.flush()
    }
}

/// Construct a [`SoftBackend`] for the live simulator, auto-probing workspace `NotoSansSC` /
/// `SourceHanSansCN` first and falling back cleanly to Windows system TrueType fonts when needed.
pub fn load_live_backend(font_path: Option<&Path>) -> Result<SoftBackend, String> {
    let backend = SoftBackend::with_font_path(font_path)?;
    if font_path.is_some() || backend.has_ttf() {
        return Ok(backend);
    }
    for candidate in WINDOWS_FALLBACK_FONTS {
        let p = Path::new(candidate);
        if p.is_file()
            && let Ok(fallback) = SoftBackend::with_font_path(Some(p))
        {
            return Ok(fallback);
        }
    }
    Ok(backend)
}

/// Live interactive RayNeoOrange OS simulator holding genuine [`OrangeShell`], [`OrangeAppSet`],
/// and [`SoftBackend`] with zero-redraw clock-gating telemetry and stereoscopic eye caching.
pub struct LiveSimulator {
    shell: OrangeShell,
    apps: OrangeAppSet,
    backend: SoftBackend,

    stereo: bool,
    cached_mono: Vec<u8>,
    cached_stereo: Vec<u8>,
    left_scratch: Vec<u8>,
    cached_mono_valid: bool,
    cached_stereo_valid: bool,
    last_display_on: bool,
    last_sent_stereo: bool,

    total_frames: u64,
    rendered_frames: u64,
    skipped_frames: u64,

    imu_yaw_deg: f32,
    imu_pitch_deg: f32,
    imu_roll_deg: f32,
    last_imu_at: Option<Instant>,

    toast_seq: u32,
    last_outbound: String,
    use_system_clock: bool,
}

impl LiveSimulator {
    /// Construct a deterministic live simulator seeded at `2026-12-20 18:47:00` in `Active` Hub
    /// (ideal for deterministic unit tests with zero wall-clock minute-rollover flakiness).
    pub fn new(backend: SoftBackend) -> Self {
        Self::build(backend, false)
    }

    /// Construct a live simulator seeded with the current host wall clock (UTC+8) in `Active` Hub.
    pub fn new_live(backend: SoftBackend) -> Self {
        Self::build(backend, true)
    }

    fn build(backend: SoftBackend, use_system_clock: bool) -> Self {
        let (shell, apps) = make_live_seeded_os(backend.has_ttf(), use_system_clock);
        let display_on = shell.should_power_display();
        Self {
            shell,
            apps,
            backend,
            stereo: false,
            cached_mono: vec![0u8; CANVAS_LEN],
            cached_stereo: vec![0u8; CANVAS_LEN * 2],
            left_scratch: vec![0u8; CANVAS_LEN],
            cached_mono_valid: false,
            cached_stereo_valid: false,
            last_display_on: display_on,
            last_sent_stereo: false,
            total_frames: 0,
            rendered_frames: 0,
            skipped_frames: 0,
            imu_yaw_deg: 0.0,
            imu_pitch_deg: 0.0,
            imu_roll_deg: 0.0,
            last_imu_at: None,
            toast_seq: 0,
            last_outbound: String::from("None"),
            use_system_clock,
        }
    }

    /// Reset OS shell, all 5 apps, IMU angles, and frame counters while keeping the loaded TTF font.
    pub fn reset(&mut self) {
        let (shell, apps) = make_live_seeded_os(self.backend.has_ttf(), self.use_system_clock);
        self.shell = shell;
        self.apps = apps;
        self.cached_mono.fill(0);
        self.cached_stereo.fill(0);
        self.cached_mono_valid = false;
        self.cached_stereo_valid = false;
        self.last_display_on = self.shell.should_power_display();
        self.total_frames = 0;
        self.rendered_frames = 0;
        self.skipped_frames = 0;
        self.imu_yaw_deg = 0.0;
        self.imu_pitch_deg = 0.0;
        self.imu_roll_deg = 0.0;
        self.last_imu_at = None;
        self.toast_seq = 0;
        self.last_outbound = String::from("None");
    }

    /// Read-only access to the live [`OrangeShell`].
    #[inline]
    pub fn shell(&self) -> &OrangeShell {
        &self.shell
    }

    /// Read-only access to the live [`OrangeAppSet`].
    #[inline]
    pub fn apps(&self) -> &OrangeAppSet {
        &self.apps
    }

    /// Read-only access to the [`SoftBackend`] and its glyph atlas metrics.
    #[inline]
    pub fn backend(&self) -> &SoftBackend {
        &self.backend
    }

    /// Current binocular stereo side-by-side mode flag.
    #[inline]
    pub fn stereo(&self) -> bool {
        self.stereo
    }

    /// Total frames stepped via `/api/frame` since boot or last [`Self::reset`].
    #[inline]
    pub fn total_frames(&self) -> u64 {
        self.total_frames
    }

    /// Number of frames that actually invoked software rasterization (`X-Rendered: 1`).
    #[inline]
    pub fn rendered_frames(&self) -> u64 {
        self.rendered_frames
    }

    /// Number of frames skipped cleanly by `DirtyTracker` clock-gating (`X-Rendered: 0`).
    #[inline]
    pub fn skipped_frames(&self) -> u64 {
        self.skipped_frames
    }

    /// Dispatch one HTTP request (`method`, `target` such as `"/api/frame?dt_ms=16.67&stereo=0"`).
    pub fn handle_http_request(&mut self, method: &str, target: &str) -> HttpResponse {
        let (path, query) = match target.split_once('?') {
            Some((p, q)) => (p, q),
            None => (target, ""),
        };

        if method.eq_ignore_ascii_case("OPTIONS") {
            return HttpResponse::new(204, "No Content")
                .with_header("Allow", "GET, POST, OPTIONS");
        }

        match path {
            "/" | "/index.html" => {
                if !method.eq_ignore_ascii_case("GET") {
                    return HttpResponse::new(405, "Method Not Allowed")
                        .with_header("Allow", "GET")
                        .with_body("text/plain; charset=utf-8", b"method not allowed".to_vec());
                }
                HttpResponse::new(200, "OK")
                    .with_body("text/html; charset=utf-8", INDEX_HTML.as_bytes().to_vec())
            }

            "/api/frame" => {
                if !method.eq_ignore_ascii_case("GET") {
                    return HttpResponse::new(405, "Method Not Allowed")
                        .with_header("Allow", "GET")
                        .with_body("text/plain; charset=utf-8", b"method not allowed".to_vec());
                }
                self.handle_frame_request(query)
            }

            "/api/input" => {
                if !method.eq_ignore_ascii_case("POST") {
                    return HttpResponse::new(405, "Method Not Allowed")
                        .with_header("Allow", "POST")
                        .with_body("text/plain; charset=utf-8", b"method not allowed".to_vec());
                }
                self.handle_input_request(query)
            }

            _ => HttpResponse::new(404, "Not Found")
                .with_body("text/plain; charset=utf-8", b"not found".to_vec()),
        }
    }

    fn handle_frame_request(&mut self, query: &str) -> HttpResponse {
        let params = parse_query(query);

        let dt_ms = match query_f32(&params, "dt_ms") {
            Some(v) => v.clamp(0.0, MAX_DT_MS),
            None => DEFAULT_DT_MS,
        };
        if let Some(req_stereo) = query_bool(&params, "stereo") {
            self.stereo = req_stereo;
        }
        let stereo = self.stereo;
        let force_full = query_bool(&params, "full").unwrap_or(false);

        let prev_display_on = self.last_display_on;
        let dt_s = dt_ms * 0.001;
        if dt_s > 0.0 {
            self.shell.tick(dt_s, &mut self.apps);
        }
        self.drain_outbound_telemetry();

        let display_on = self.shell.should_power_display();
        let needs_render = self.shell.needs_render(&self.apps);

        let (rendered, send_body) = if !display_on {
            // Waveguide display is physically unpowered: zero-power clock-gated off.
            let just_turned_off = prev_display_on;
            if just_turned_off {
                self.cached_mono.fill(0);
                self.cached_stereo.fill(0);
            }
            self.cached_mono_valid = true;
            self.cached_stereo_valid = true;
            self.skipped_frames = self.skipped_frames.saturating_add(1);
            self.total_frames = self.total_frames.saturating_add(1);
            (false, just_turned_off || force_full || stereo != self.last_sent_stereo)
        } else {
            let cache_valid = if stereo {
                self.cached_stereo_valid
            } else {
                self.cached_mono_valid
            };

            if needs_render || !cache_valid {
                if stereo {
                    self.render_stereo_into_cache();
                } else {
                    self.render_mono_into_cache();
                }
                self.rendered_frames = self.rendered_frames.saturating_add(1);
                self.total_frames = self.total_frames.saturating_add(1);
                (true, true)
            } else {
                // True DirtyTracker zero-redraw clock-gating: skip rasterization completely!
                self.skipped_frames = self.skipped_frames.saturating_add(1);
                self.total_frames = self.total_frames.saturating_add(1);
                (false, force_full || stereo != self.last_sent_stereo)
            }
        };

        self.last_display_on = display_on;
        self.last_sent_stereo = stereo;

        let mut resp = if send_body {
            let payload = if stereo {
                self.cached_stereo.clone()
            } else {
                self.cached_mono.clone()
            };
            HttpResponse::new(200, "OK").with_body("application/octet-stream", payload)
        } else {
            HttpResponse::new(204, "No Content")
        };

        self.attach_telemetry_headers(&mut resp, rendered, display_on, stereo);
        resp
    }

    fn handle_input_request(&mut self, query: &str) -> HttpResponse {
        let params = parse_query(query);
        let Some(kind) = query_str(&params, "kind") else {
            return HttpResponse::new(400, "Bad Request").with_body(
                "application/json; charset=utf-8",
                br#"{"ok":false,"error":"missing kind parameter"}"#.to_vec(),
            );
        };

        match kind {
            "crown_rotate" => {
                let delta = query_i16(&params, "v1").unwrap_or(1);
                self.shell
                    .handle_input(ShellInput::CrownRotate(delta), &mut self.apps);
            }
            "crown_press" => {
                self.shell
                    .handle_input(ShellInput::CrownShortPress, &mut self.apps);
            }
            "crown_double_click" => {
                self.shell
                    .handle_input(ShellInput::CrownDoubleClick, &mut self.apps);
            }
            "crown_hold" => {
                let holding = query_bool(&params, "v1").unwrap_or(true);
                let input = if holding {
                    ShellInput::CrownLongPressStart
                } else {
                    ShellInput::CrownLongPressEnd
                };
                self.shell.handle_input(input, &mut self.apps);
            }
            "temple_tap" => {
                self.shell
                    .handle_input(ShellInput::TempleTap, &mut self.apps);
            }
            "shake_sleep" => {
                self.shell
                    .handle_input(ShellInput::ShakeSleep, &mut self.apps);
            }
            "wake_gesture" => {
                self.shell
                    .handle_input(ShellInput::WakeGesture, &mut self.apps);
            }
            "nod_confirm" => {
                self.shell
                    .handle_input(ShellInput::NodConfirm, &mut self.apps);
            }
            "imu" => {
                let yaw = query_f32(&params, "v1").unwrap_or(self.imu_yaw_deg);
                let pitch = query_f32(&params, "v2").unwrap_or(self.imu_pitch_deg);
                let roll = query_f32(&params, "v3").unwrap_or(self.imu_roll_deg);

                let now = Instant::now();
                let dt_s = match self.last_imu_at {
                    Some(prev) => now
                        .saturating_duration_since(prev)
                        .as_secs_f32()
                        .clamp(0.008, 0.05),
                    None => 1.0 / 60.0,
                };
                self.last_imu_at = Some(now);

                let yaw_rate_dps = ((yaw - self.imu_yaw_deg) / dt_s).clamp(-180.0, 180.0);
                let pitch_rate_dps = ((pitch - self.imu_pitch_deg) / dt_s).clamp(-180.0, 180.0);
                self.imu_yaw_deg = yaw;
                self.imu_pitch_deg = pitch;
                self.imu_roll_deg = roll;

                if self.shell.pointer().enabled
                    && let (Some(sx), Some(sy)) =
                        (query_f32(&params, "sx"), query_f32(&params, "sy"))
                {
                    let _ = self.shell.set_pointer_screen_pos(
                        sx.clamp(0.0, CANVAS_W as f32),
                        sy.clamp(0.0, CANVAS_H as f32),
                        dt_s,
                    );
                } else {
                    self.shell.handle_input(
                        ShellInput::ImuMotion {
                            yaw_deg: yaw,
                            pitch_deg: pitch,
                            roll_deg: roll,
                            yaw_rate_dps,
                            pitch_rate_dps,
                            dt_s,
                        },
                        &mut self.apps,
                    );
                }
            }
            "toast" => {
                let toast = self.next_mock_toast();
                self.shell.on_notify_message(NotifyMessage::Toast(toast));
            }
            "handoff_nav" => {
                self.shell.on_system_message(
                    SystemMessage::HandoffCmd(HandoffCmd::StartNav),
                    &mut self.apps,
                );
            }
            "handoff_music" => {
                self.shell.on_system_message(
                    SystemMessage::HandoffCmd(HandoffCmd::StartMusic),
                    &mut self.apps,
                );
            }
            "handoff_reader" => {
                self.shell.on_system_message(
                    SystemMessage::HandoffCmd(HandoffCmd::StartReader),
                    &mut self.apps,
                );
            }
            "handoff_settings" => {
                self.open_settings_app();
            }
            "handoff_home" => {
                self.shell.on_system_message(
                    SystemMessage::HandoffCmd(HandoffCmd::WakeHome),
                    &mut self.apps,
                );
            }
            "toggle_stereo" => {
                self.stereo = match query_bool(&params, "v1") {
                    Some(explicit) => explicit,
                    None => !self.stereo,
                };
            }
            "reset" => {
                self.reset();
            }
            _ => {
                return HttpResponse::new(400, "Bad Request").with_body(
                    "application/json; charset=utf-8",
                    format!(r#"{{"ok":false,"error":"unknown input kind '{kind}'"}}"#).into_bytes(),
                );
            }
        }

        self.drain_outbound_telemetry();
        let display_on = self.shell.should_power_display();
        let power = power_name(self.shell.power_state());
        let app = app_name(self.shell.active_app());
        let body = format!(
            r#"{{"ok":true,"power":"{power}","app":"{app}","display_on":{display_on},"stereo":{},"quick_panel":{},"pointer_active":{},"toast_visible":{}}}"#,
            self.stereo,
            self.shell.quick_panel().is_open(),
            self.shell.pointer().enabled,
            self.shell.toast().is_visible(),
        );

        let mut resp = HttpResponse::new(200, "OK")
            .with_body("application/json; charset=utf-8", body.into_bytes());
        self.attach_telemetry_headers(&mut resp, false, display_on, self.stereo);
        resp
    }

    fn open_settings_app(&mut self) {
        if self.shell.quick_panel().is_open() {
            self.shell
                .handle_input(ShellInput::CrownDoubleClick, &mut self.apps);
        }
        if self.shell.active_app() == AppId::Settings
            && self.shell.power_state() == PowerState::Active
        {
            return;
        }
        self.shell.on_system_message(
            SystemMessage::HandoffCmd(HandoffCmd::StopProjection),
            &mut self.apps,
        );
        self.shell.wake_to_active(&mut self.apps);
        self.apps.hub.recenter_to_clock();
        self.shell
            .handle_input(ShellInput::CrownRotate(4), &mut self.apps);
        self.shell
            .handle_input(ShellInput::CrownShortPress, &mut self.apps);
    }

    fn next_mock_toast(&mut self) -> NotificationToast {
        self.toast_seq = self.toast_seq.wrapping_add(1);
        let id = 200u32.wrapping_add(self.toast_seq);
        match (self.toast_seq - 1) % 3 {
            0 => NotificationToast {
                id,
                app: NotifyAppKind::WeChat,
                ttl_ms: 4500,
                sender: hstr("微信 · 林晓"),
                preview: hstr("在复兴中路全家便利店门口等你，到了说一声！"),
                icon_16x16: None,
            },
            1 => NotificationToast {
                id,
                app: NotifyAppKind::Lark,
                ttl_ms: 4500,
                sender: hstr("飞书 · 光学固件组"),
                preview: hstr("RayNeoOrange OS v0.9 实机功耗评审 19:00 开始"),
                icon_16x16: None,
            },
            _ => NotificationToast {
                id,
                app: NotifyAppKind::Calendar,
                ttl_ms: 4500,
                sender: hstr("日程提醒 · 10分钟后"),
                preview: hstr("新天地北里咖啡厅 · 产品实景测试"),
                icon_16x16: None,
            },
        }
    }

    fn render_mono_into_cache(&mut self) {
        {
            let mut painter = StereoPainter::new(&mut self.backend);
            self.shell.render_eye(&mut painter, 0.0, &mut self.apps);
        }
        self.shell.finish_frame(&self.apps);
        self.cached_mono.copy_from_slice(self.backend.pixels());
        self.cached_mono_valid = true;
        self.cached_stereo_valid = false;
    }

    fn render_stereo_into_cache(&mut self) {
        {
            let mut painter = StereoPainter::new(&mut self.backend);
            self.shell.render_eye(&mut painter, 1.0, &mut self.apps);
        }
        self.left_scratch.copy_from_slice(self.backend.pixels());

        {
            let mut painter = StereoPainter::new(&mut self.backend);
            self.shell.render_eye(&mut painter, -1.0, &mut self.apps);
        }
        let right = self.backend.pixels();
        self.shell.finish_frame(&self.apps);

        let stereo_stride = CANVAS_W * 2;
        for y in 0..CANVAS_H {
            let src_off = y * CANVAS_W;
            let dst_off = y * stereo_stride;
            self.cached_stereo[dst_off..dst_off + CANVAS_W]
                .copy_from_slice(&self.left_scratch[src_off..src_off + CANVAS_W]);
            self.cached_stereo[dst_off + CANVAS_W..dst_off + stereo_stride]
                .copy_from_slice(&right[src_off..src_off + CANVAS_W]);
        }
        self.cached_stereo_valid = true;
        self.cached_mono_valid = false;
    }

    fn drain_outbound_telemetry(&mut self) {
        for ev in self.shell.drain_outbound() {
            // Keep meaningful user/BLE actions visible instead of overwriting with routine status ticks.
            if !matches!(ev, ShellOutbound::PushGlassesStatus(_)) || self.last_outbound == "None" {
                self.last_outbound = format!("{ev:?}");
            }
        }
    }

    fn attach_telemetry_headers(
        &self,
        resp: &mut HttpResponse,
        rendered: bool,
        display_on: bool,
        stereo: bool,
    ) {
        let atlas = self.backend.atlas();
        let hits = atlas.cache_hits();
        let misses = atlas.cache_misses();
        let total_glyph = hits.saturating_add(misses);
        let atlas_hit_pct = if total_glyph == 0 {
            0.0
        } else {
            (hits as f64) * 100.0 / (total_glyph as f64)
        };
        let skipped_pct = if self.total_frames == 0 {
            0.0
        } else {
            (self.skipped_frames as f64) * 100.0 / (self.total_frames as f64)
        };

        let width = if stereo { CANVAS_W * 2 } else { CANVAS_W };
        let sys = self.shell.system();

        resp.headers.extend([
            (
                String::from("X-Rendered"),
                String::from(if rendered { "1" } else { "0" }),
            ),
            (
                String::from("X-Power"),
                String::from(power_name(self.shell.power_state())),
            ),
            (
                String::from("X-App"),
                String::from(app_name(self.shell.active_app())),
            ),
            (
                String::from("X-Display-On"),
                String::from(if display_on { "1" } else { "0" }),
            ),
            (
                String::from("X-Atlas-HitPct"),
                format!("{atlas_hit_pct:.1}"),
            ),
            (String::from("X-Skipped-Pct"), format!("{skipped_pct:.1}")),
            (
                String::from("X-Stereo"),
                String::from(if stereo { "1" } else { "0" }),
            ),
            (String::from("X-Width"), width.to_string()),
            (String::from("X-Height"), CANVAS_H.to_string()),
            (
                String::from("X-Sleep-Ms"),
                self.shell.recommended_sleep_ms().to_string(),
            ),
            (String::from("X-Brightness"), sys.brightness.to_string()),
            (
                String::from("X-Has-Ttf"),
                String::from(if self.backend.has_ttf() { "1" } else { "0" }),
            ),
            (
                String::from("X-Quick-Panel"),
                String::from(if self.shell.quick_panel().is_open() {
                    "1"
                } else {
                    "0"
                }),
            ),
            (
                String::from("X-Pointer-Active"),
                String::from(if self.shell.pointer().enabled {
                    "1"
                } else {
                    "0"
                }),
            ),
            (
                String::from("X-Toast-Visible"),
                String::from(if self.shell.toast().is_visible() {
                    "1"
                } else {
                    "0"
                }),
            ),
            (
                String::from("X-Handoff"),
                String::from(if sys.handoff_active { "1" } else { "0" }),
            ),
            (
                String::from("X-Rendered-Frames"),
                self.rendered_frames.to_string(),
            ),
            (
                String::from("X-Skipped-Frames"),
                self.skipped_frames.to_string(),
            ),
            (String::from("X-Atlas-Hits"), hits.to_string()),
            (String::from("X-Atlas-Misses"), misses.to_string()),
            (
                String::from("X-Last-Outbound"),
                sanitize_header_val(&self.last_outbound),
            ),
        ]);
    }
}

/// Start the blocking loopback HTTP/1.1 Live Interactive 60 fps Simulator server on
/// `127.0.0.1:<port>`.
pub fn serve_live_simulator(port: u16, font_path: Option<&Path>) -> io::Result<()> {
    let backend = load_live_backend(font_path).map_err(io::Error::other)?;
    let font_desc = match backend.font_path() {
        Some(fp) => format!("{} (CJK TTF active)", fp.display()),
        None => String::from("built-in ASCII fallback (no TTF found)"),
    };

    let listener = TcpListener::bind(("127.0.0.1", port))?;
    let actual_port = listener.local_addr()?.port();
    let sim = Arc::new(Mutex::new(LiveSimulator::new_live(backend)));

    println!("=========================================================================");
    println!(" RayNeoOrange OS · Live Interactive 60 fps PC Waveguide Simulator");
    println!("=========================================================================");
    println!(" Open in browser : http://127.0.0.1:{actual_port}");
    println!(" Font            : {font_desc}");
    println!(" Controls        : Wheel=Crown | Click=Press | DblClick/Q=QuickPanel");
    println!("                   Hold Space=0.85s Exit | T=Temple | W=Wake | S=Sleep");
    println!("                   N=WeChat Toast | B=Stereo L/R | Mouse=3DoF IMU");
    println!(" Press Ctrl+C to stop.");
    println!("-------------------------------------------------------------------------");

    for incoming in listener.incoming() {
        match incoming {
            Ok(stream) => {
                let sim_ref = Arc::clone(&sim);
                thread::spawn(move || {
                    handle_client_stream(stream, sim_ref);
                });
            }
            Err(err) => {
                eprintln!("warning: accept error: {err}");
            }
        }
    }
    Ok(())
}

/// Handle one persistent HTTP/1.1 client TCP connection (keep-alive + `TCP_NODELAY`).
pub fn handle_client_stream(stream: TcpStream, sim: Arc<Mutex<LiveSimulator>>) {
    let _ = stream.set_nodelay(true);
    let _ = stream.set_read_timeout(Some(Duration::from_secs(15)));
    let _ = stream.set_write_timeout(Some(Duration::from_secs(15)));

    let Ok(mut writer) = stream.try_clone() else {
        return;
    };
    let mut reader = BufReader::new(stream);
    let mut line = String::new();

    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) | Err(_) => break,
            Ok(_) => {}
        }

        let req_line = line.trim_end_matches(['\r', '\n']);
        if req_line.is_empty() {
            continue;
        }

        let mut parts = req_line.split_whitespace();
        let (Some(method_s), Some(target_s), Some(version_s)) =
            (parts.next(), parts.next(), parts.next())
        else {
            let bad = HttpResponse::new(400, "Bad Request")
                .with_body("text/plain; charset=utf-8", b"malformed request".to_vec());
            let _ = bad.write_to(&mut writer, false);
            break;
        };
        let method = method_s.to_owned();
        let target = target_s.to_owned();
        let is_http10 = version_s.eq_ignore_ascii_case("HTTP/1.0");

        let mut content_length: usize = 0;
        let mut keep_alive = !is_http10;
        let mut header_count = 0usize;
        let mut bad_headers = false;

        loop {
            line.clear();
            match reader.read_line(&mut line) {
                Ok(0) | Err(_) => {
                    bad_headers = true;
                    break;
                }
                Ok(_) => {}
            }
            let hline = line.trim_end_matches(['\r', '\n']);
            if hline.is_empty() {
                break;
            }
            header_count += 1;
            if header_count > MAX_REQ_HEADERS {
                bad_headers = true;
                break;
            }
            if let Some((name, val)) = hline.split_once(':') {
                let name = name.trim();
                let val = val.trim();
                if name.eq_ignore_ascii_case("Content-Length") {
                    content_length = val.parse::<usize>().unwrap_or(0);
                } else if name.eq_ignore_ascii_case("Connection") {
                    if val.eq_ignore_ascii_case("close") {
                        keep_alive = false;
                    } else if val.eq_ignore_ascii_case("keep-alive") {
                        keep_alive = true;
                    }
                }
            }
        }

        if bad_headers {
            break;
        }

        if content_length > 0 {
            if content_length > MAX_REQ_BODY_BYTES {
                let err = HttpResponse::new(413, "Payload Too Large")
                    .with_body("text/plain; charset=utf-8", b"payload too large".to_vec());
                let _ = err.write_to(&mut writer, false);
                break;
            }
            let mut discard = vec![0u8; content_length];
            if reader.read_exact(&mut discard).is_err() {
                break;
            }
        }

        let resp = match sim.lock() {
            Ok(mut guard) => guard.handle_http_request(&method, &target),
            Err(poisoned) => poisoned.into_inner().handle_http_request(&method, &target),
        };

        if resp.write_to(&mut writer, keep_alive).is_err() || !keep_alive {
            break;
        }
    }
}

// ============================================================================
// Internal OS Seeding & Zero-Dependency Parsing Helpers
// ============================================================================

fn hstr<const N: usize>(s: &str) -> HString<N> {
    let mut out = HString::new();
    for ch in s.chars() {
        if out.push(ch).is_err() {
            break;
        }
    }
    out
}

fn default_clock_sync() -> ClockSync {
    ClockSync {
        year: 2026,
        month: 12,
        day: 20,
        weekday: 7,
        hour: 18,
        minute: 47,
        second: 0,
    }
}

/// Convert current host `SystemTime` to UTC+8 (Shanghai/Beijing) `ClockSync` with zero deps.
fn system_clock_sync_utc8() -> ClockSync {
    let Ok(dur) = SystemTime::now().duration_since(UNIX_EPOCH) else {
        return default_clock_sync();
    };
    let secs_utc8 = dur.as_secs().saturating_add(8 * 3600);
    let days = (secs_utc8 / 86_400) as i64;
    let rem = (secs_utc8 % 86_400) as u32;

    let hour = (rem / 3600) as u8;
    let minute = ((rem % 3600) / 60) as u8;
    let second = (rem % 60) as u8;

    // 1970-01-01 was Thursday (4); map Monday..Sunday -> 1..=7.
    let weekday = (((days + 3).rem_euclid(7)) + 1) as u8;

    // Howard Hinnant civil-from-days algorithm (exact proleptic Gregorian calendar).
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u32; // [0, 146096]
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = (y + i64::from(m <= 2)) as u16;

    ClockSync {
        year,
        month: m as u8,
        day: d as u8,
        weekday,
        hour,
        minute,
        second,
    }
}

fn make_live_seeded_os(font_ready: bool, use_system_clock: bool) -> (OrangeShell, OrangeAppSet) {
    let mut shell = OrangeShell::new();
    let mut apps = OrangeAppSet::new();

    let clock = if use_system_clock {
        system_clock_sync_utc8()
    } else {
        default_clock_sync()
    };
    shell.on_system_message(SystemMessage::ClockSync(clock), &mut apps);
    shell.on_system_message(
        SystemMessage::PhoneState(PhoneState {
            battery_pct: 74,
            charging: false,
            screen_on: false,
            rssi_dbm: -58,
        }),
        &mut apps,
    );

    {
        let sys = shell.system_mut();
        sys.battery_left_pct = 82;
        sys.battery_right_pct = 80;
        sys.font_ready = font_ready;
        sys.unread_count = 2;
        sys.unread_apps = [
            NotifyAppKind::WeChat,
            NotifyAppKind::Calendar,
            NotifyAppKind::Generic,
            NotifyAppKind::Generic,
        ];
        sys.live_nav_hint = hstr("200米 右转进入 复兴中路");
    }

    // Boot directly into Active Spatial Hub so opening http://127.0.0.1:8765 immediately
    // showcases the optical wake transition followed by DirtyTracker zero-redraw clock-gating.
    shell.wake_to_active(&mut apps);
    let _ = shell.drain_outbound();
    (shell, apps)
}

#[inline]
const fn power_name(state: PowerState) -> &'static str {
    match state {
        PowerState::Off => "Off",
        PowerState::Glance => "Glance",
        PowerState::Active => "Active",
    }
}

#[inline]
const fn app_name(app: AppId) -> &'static str {
    match app {
        AppId::Hub => "Hub",
        AppId::Nav => "Nav",
        AppId::Reader => "Reader",
        AppId::Music => "Music",
        AppId::Settings => "Settings",
    }
}

fn sanitize_header_val(raw: &str) -> String {
    raw.chars()
        .filter(|&c| c != '\r' && c != '\n' && c.is_ascii() && !c.is_ascii_control())
        .take(96)
        .collect()
}

fn parse_query(query: &str) -> Vec<(String, String)> {
    let mut out = Vec::new();
    if query.is_empty() {
        return out;
    }
    for pair in query.split('&') {
        if pair.is_empty() {
            continue;
        }
        let (k, v) = match pair.split_once('=') {
            Some((k, v)) => (k, v),
            None => (pair, ""),
        };
        out.push((percent_decode(k), percent_decode(v)));
    }
    out
}

fn percent_decode(s: &str) -> String {
    let bytes = s.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0usize;
    while i < bytes.len() {
        match bytes[i] {
            b'+' => {
                out.push(b' ');
                i += 1;
            }
            b'%' if i + 2 < bytes.len() => {
                if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                    out.push((hi << 4) | lo);
                    i += 3;
                } else {
                    out.push(b'%');
                    i += 1;
                }
            }
            b => {
                out.push(b);
                i += 1;
            }
        }
    }
    String::from_utf8_lossy(&out).into_owned()
}

#[inline]
fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

fn query_str<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k == key)
        .map(|(_, v)| v.as_str())
}

fn query_f32(params: &[(String, String)], key: &str) -> Option<f32> {
    query_str(params, key)
        .and_then(|v| v.parse::<f32>().ok())
        .filter(|v| v.is_finite())
}

fn query_i16(params: &[(String, String)], key: &str) -> Option<i16> {
    query_str(params, key).and_then(|v| v.parse::<i16>().ok())
}

fn query_bool(params: &[(String, String)], key: &str) -> Option<bool> {
    let raw = query_str(params, key)?;
    match raw.to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" | "start" => Some(true),
        "0" | "false" | "no" | "off" | "end" => Some(false),
        _ => None,
    }
}
