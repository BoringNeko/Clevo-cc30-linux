//! Live-reloading global hotkey listener and XDG OSD manager for the desktop UI.
//!
//! Shared by both the Tauri shell and the headless `--serve` Electron backend:
//! - Reads and writes the same `~/.config/clevo-cc/hotkeys.toml` (schema v1) as
//!   `clevo-cc hotkey`, with defaults mirroring Clevo Windows Control Center 3.0
//!   Fn shortcuts (`Fn+1`, `Fn+3`, `Fn+Esc`, `Fn+*`, `Fn++`, `Fn+-`).
//! - Opens readable `/dev/input/event*` devices read-only without `EVIOCGRAB`
//!   and reloads bindings in place via `Arc<RwLock<_>>` with zero thread leaks.
//! - Pauses trigger dispatch while the UI is recording a new key chord so
//!   re-recording an existing shortcut never fires its old action.
//! - All hardware writes go through `clevod` over D-Bus (and PolicyKit), and
//!   `cycle-perf` never auto-enters EC Mode 4 (`0x42`).

use std::collections::{HashMap, HashSet};
use std::fmt;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, SyncSender, TrySendError};
use std::sync::{Arc, Mutex, OnceLock, RwLock};
use std::thread;
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use zbus::zvariant::Value;

use crate::dbus::DaemonClient;

const HOTKEY_SCHEMA_VERSION: u32 = 1;
const DEFAULT_DEBOUNCE_MS: u64 = 250;
const DEFAULT_OSD_TIMEOUT_MS: i32 = 2_000;
const ACTION_QUEUE_CAPACITY: usize = 8;
const PERF_CYCLE_ORDER: &[u8] = &[0, 1, 3, 2];
const FAN_CYCLE_ORDER: &[&str] = &["auto", "quiet", "maxq", "max"];
const KBD_BRIGHTNESS_STEP: u8 = 25;

const NOTIFICATIONS_BUS_NAME: &str = "org.freedesktop.Notifications";
const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";

const KDE_OSD_BUS_NAME: &str = "org.kde.plasmashell";
const KDE_OSD_PATH: &str = "/org/kde/osdService";
const KDE_OSD_INTERFACE: &str = "org.kde.osdService";

const EV_KEY: u16 = 0x01;
const KEY_RELEASE: i32 = 0;
const KEY_PRESS: i32 = 1;
const KEY_REPEAT: i32 = 2;

#[cfg(target_pointer_width = "64")]
const INPUT_EVENT_SIZE: usize = 24;
#[cfg(target_pointer_width = "32")]
const INPUT_EVENT_SIZE: usize = 16;

const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;

const BIT_LCTRL: u8 = 1 << 0;
const BIT_RCTRL: u8 = 1 << 1;
const BIT_LALT: u8 = 1 << 2;
const BIT_RALT: u8 = 1 << 3;
const BIT_LSHIFT: u8 = 1 << 4;
const BIT_RSHIFT: u8 = 1 << 5;
const BIT_LMETA: u8 = 1 << 6;
const BIT_RMETA: u8 = 1 << 7;

/// Single key-chord to action entry persisted in `hotkeys.toml`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    pub key: String,
    pub action: String,
}

/// On-disk `hotkeys.toml` configuration (schema v1, shared with `clevo-cc`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConfig {
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    #[serde(default = "default_true")]
    pub enabled: bool,
    #[serde(default = "default_true")]
    pub osd: bool,
    #[serde(default = "default_osd_timeout_ms")]
    pub osd_timeout_ms: i32,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    #[serde(default)]
    pub devices: Vec<String>,
    #[serde(default)]
    pub bindings: Vec<HotkeyBinding>,
}

fn default_schema_version() -> u32 {
    HOTKEY_SCHEMA_VERSION
}
fn default_true() -> bool {
    true
}
fn default_osd_timeout_ms() -> i32 {
    DEFAULT_OSD_TIMEOUT_MS
}
fn default_debounce_ms() -> u64 {
    DEFAULT_DEBOUNCE_MS
}

impl Default for HotkeyConfig {
    fn default() -> Self {
        Self {
            schema_version: HOTKEY_SCHEMA_VERSION,
            enabled: true,
            osd: true,
            osd_timeout_ms: DEFAULT_OSD_TIMEOUT_MS,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            devices: Vec::new(),
            // Mirrors Clevo Control Center 3.0 Windows Fn shortcuts using
            // Super+Alt in place of the EC-intercepted hardware Fn key.
            bindings: vec![
                HotkeyBinding {
                    key: "Super+Alt+1".into(),
                    action: "toggle-fan-max".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+3".into(),
                    action: "cycle-perf".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+Esc".into(),
                    action: "open-ui".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+KPAsterisk".into(),
                    action: "toggle-kbd-backlight".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+KPPlus".into(),
                    action: "kbd-brightness-up".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+KPMinus".into(),
                    action: "kbd-brightness-down".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+S".into(),
                    action: "show-status".into(),
                },
            ],
        }
    }
}

/// Summary of one discovered keyboard/hotkey input device.
#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
pub struct InputDeviceSummary {
    pub name: String,
    pub path: String,
    pub readable: bool,
}

/// Payload sent by the frontend when saving hotkey settings.
#[derive(Debug, Clone, Deserialize)]
pub struct HotkeySaveRequest {
    pub enabled: bool,
    pub osd: bool,
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    #[serde(default = "default_osd_timeout_ms")]
    pub osd_timeout_ms: i32,
    pub bindings: Vec<HotkeyBinding>,
}

/// Full hotkey status returned to the frontend "热键" page.
#[derive(Debug, Clone, Serialize)]
pub struct HotkeySnapshot {
    pub enabled: bool,
    pub osd: bool,
    pub debounce_ms: u64,
    pub osd_timeout_ms: i32,
    pub config_path: String,
    pub bindings: Vec<HotkeyBinding>,
    pub listener_active: bool,
    pub readable_devices: Vec<InputDeviceSummary>,
    pub unreadable_count: usize,
    pub total_devices: usize,
    pub permission_hint: Option<String>,
    pub last_event: Option<String>,
}

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
struct Modifiers {
    ctrl: bool,
    alt: bool,
    shift: bool,
    super_key: bool,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    modifiers: Modifiers,
    code: u16,
}

impl KeyChord {
    pub fn parse(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err("快捷键不能为空".into());
        }
        let mut modifiers = Modifiers::default();
        let mut trigger: Option<u16> = None;

        for raw in trimmed.split('+') {
            let token = raw.trim();
            if token.is_empty() {
                return Err(format!("无效组合键：{spec}"));
            }
            let upper = token.to_ascii_uppercase();
            match upper.as_str() {
                "CTRL" | "CONTROL" | "LEFTCTRL" | "RIGHTCTRL" | "KEY_LEFTCTRL"
                | "KEY_RIGHTCTRL" => modifiers.ctrl = true,
                "ALT" | "LEFTALT" | "RIGHTALT" | "KEY_LEFTALT" | "KEY_RIGHTALT" => {
                    modifiers.alt = true
                }
                "SHIFT" | "LEFTSHIFT" | "RIGHTSHIFT" | "KEY_LEFTSHIFT" | "KEY_RIGHTSHIFT" => {
                    modifiers.shift = true
                }
                "SUPER" | "META" | "WIN" | "MOD4" | "LEFTMETA" | "RIGHTMETA" | "KEY_LEFTMETA"
                | "KEY_RIGHTMETA" => modifiers.super_key = true,
                _ => {
                    if trigger.is_some() {
                        return Err(format!("组合键 {spec} 只能包含一个主键"));
                    }
                    let code =
                        parse_key_code(&upper).ok_or_else(|| format!("不支持的按键名：{token}"))?;
                    trigger = Some(code);
                }
            }
        }
        let code = trigger.ok_or_else(|| format!("组合键 {spec} 缺少主键"))?;
        Ok(Self { modifiers, code })
    }
}

impl fmt::Display for KeyChord {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        let mut parts: Vec<String> = Vec::new();
        if self.modifiers.ctrl {
            parts.push("Ctrl".into());
        }
        if self.modifiers.alt {
            parts.push("Alt".into());
        }
        if self.modifiers.shift {
            parts.push("Shift".into());
        }
        if self.modifiers.super_key {
            parts.push("Super".into());
        }
        parts.push(key_name(self.code));
        write!(f, "{}", parts.join("+"))
    }
}

#[derive(Debug, Clone)]
struct CompiledBinding {
    chord: KeyChord,
    action: String,
}

fn validate_action(raw: &str) -> Result<String, String> {
    let lower = raw.trim().to_ascii_lowercase();
    if let Some(mode) = lower.strip_prefix("set-perf:") {
        if matches!(
            mode,
            "quiet" | "pwrsaving" | "performance" | "entertainment" | "mode4"
        ) {
            return Ok(lower);
        }
        return Err(format!("不支持的性能模式：{mode}"));
    }
    if let Some(mode) = lower.strip_prefix("set-fan:") {
        if matches!(mode, "auto" | "quiet" | "maxq" | "max" | "custom") {
            return Ok(lower);
        }
        return Err(format!("不支持的风扇模式：{mode}"));
    }
    if matches!(
        lower.as_str(),
        "cycle-perf"
            | "toggle-fan-max"
            | "cycle-fan"
            | "toggle-kbd-backlight"
            | "kbd-brightness-up"
            | "kbd-brightness-down"
            | "open-ui"
            | "show-status"
    ) {
        return Ok(lower);
    }
    Err(format!("未知热键动作：{raw}"))
}

fn validate_and_compile(config: &HotkeyConfig) -> Result<Vec<CompiledBinding>, String> {
    if config.schema_version != HOTKEY_SCHEMA_VERSION {
        return Err(format!(
            "不支持的热键配置版本 {}（期望 {}）",
            config.schema_version, HOTKEY_SCHEMA_VERSION
        ));
    }
    if config.debounce_ms > 10_000 {
        return Err("防抖时间必须在 0..=10000 ms 之间".into());
    }
    if config.osd_timeout_ms < -1 || config.osd_timeout_ms > 30_000 {
        return Err("OSD 显示时长必须在 -1..=30000 ms 之间".into());
    }
    let mut seen = HashSet::new();
    let mut compiled = Vec::with_capacity(config.bindings.len());
    for (idx, binding) in config.bindings.iter().enumerate() {
        let chord = KeyChord::parse(&binding.key)
            .map_err(|e| format!("第 {} 条绑定键位无效：{e}", idx + 1))?;
        let action = validate_action(&binding.action)
            .map_err(|e| format!("第 {} 条绑定动作无效：{e}", idx + 1))?;
        if !seen.insert(chord) {
            return Err(format!(
                "快捷键 {chord} 重复绑定，请为不同动作设置不同组合键"
            ));
        }
        compiled.push(CompiledBinding { chord, action });
    }
    Ok(compiled)
}

#[derive(Debug, Clone, Copy)]
struct InputEvent {
    kind: u16,
    code: u16,
    value: i32,
}

impl InputEvent {
    fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != INPUT_EVENT_SIZE {
            return None;
        }
        #[cfg(target_pointer_width = "64")]
        {
            let kind = u16::from_ne_bytes(bytes[16..18].try_into().ok()?);
            let code = u16::from_ne_bytes(bytes[18..20].try_into().ok()?);
            let value = i32::from_ne_bytes(bytes[20..24].try_into().ok()?);
            Some(Self { kind, code, value })
        }
        #[cfg(target_pointer_width = "32")]
        {
            let kind = u16::from_ne_bytes(bytes[8..10].try_into().ok()?);
            let code = u16::from_ne_bytes(bytes[10..12].try_into().ok()?);
            let value = i32::from_ne_bytes(bytes[12..16].try_into().ok()?);
            Some(Self { kind, code, value })
        }
    }
}

fn modifier_bit(code: u16) -> Option<u8> {
    match code {
        KEY_LEFTCTRL => Some(BIT_LCTRL),
        KEY_RIGHTCTRL => Some(BIT_RCTRL),
        KEY_LEFTALT => Some(BIT_LALT),
        KEY_RIGHTALT => Some(BIT_RALT),
        KEY_LEFTSHIFT => Some(BIT_LSHIFT),
        KEY_RIGHTSHIFT => Some(BIT_RSHIFT),
        KEY_LEFTMETA => Some(BIT_LMETA),
        KEY_RIGHTMETA => Some(BIT_RMETA),
        _ => None,
    }
}

struct LiveChordMatcher {
    generation: u64,
    last_triggered: Vec<Option<Instant>>,
    mod_bits: u8,
}

impl LiveChordMatcher {
    fn new() -> Self {
        Self {
            generation: 0,
            last_triggered: Vec::new(),
            mod_bits: 0,
        }
    }

    fn feed(
        &mut self,
        event: InputEvent,
        now: Instant,
        runtime: &SharedRuntime,
    ) -> Option<(KeyChord, String)> {
        if event.kind != EV_KEY {
            return None;
        }
        if let Some(bit) = modifier_bit(event.code) {
            match event.value {
                KEY_PRESS | KEY_REPEAT => self.mod_bits |= bit,
                KEY_RELEASE => self.mod_bits &= !bit,
                _ => {}
            }
            return None;
        }
        if event.value != KEY_PRESS || !runtime.enabled {
            return None;
        }
        if self.generation != runtime.generation {
            self.generation = runtime.generation;
            self.last_triggered = vec![None; runtime.compiled.len()];
        }
        let current = KeyChord {
            modifiers: Modifiers {
                ctrl: (self.mod_bits & (BIT_LCTRL | BIT_RCTRL)) != 0,
                alt: (self.mod_bits & (BIT_LALT | BIT_RALT)) != 0,
                shift: (self.mod_bits & (BIT_LSHIFT | BIT_RSHIFT)) != 0,
                super_key: (self.mod_bits & (BIT_LMETA | BIT_RMETA)) != 0,
            },
            code: event.code,
        };
        let idx = runtime.compiled.iter().position(|b| b.chord == current)?;
        if let Some(prev) = self.last_triggered.get(idx).copied().flatten() {
            if now.duration_since(prev) < Duration::from_millis(runtime.debounce_ms) {
                return None;
            }
        }
        if idx < self.last_triggered.len() {
            self.last_triggered[idx] = Some(now);
        }
        let binding = &runtime.compiled[idx];
        Some((binding.chord, binding.action.clone()))
    }
}

struct SharedRuntime {
    generation: u64,
    enabled: bool,
    osd: bool,
    osd_timeout_ms: i32,
    debounce_ms: u64,
    config: HotkeyConfig,
    compiled: Vec<CompiledBinding>,
}

struct QueuedAction {
    label: String,
    action: String,
}

#[derive(Clone)]
struct ShellHooks {
    open_ui: Arc<dyn Fn() -> Result<String, String> + Send + Sync>,
    on_perf_changed: Arc<dyn Fn(u8) + Send + Sync>,
    on_hardware_changed: Arc<dyn Fn() + Send + Sync>,
}

impl Default for ShellHooks {
    fn default() -> Self {
        Self {
            open_ui: Arc::new(|| Ok("已请求打开控制中心".into())),
            on_perf_changed: Arc::new(|_| {}),
            on_hardware_changed: Arc::new(|| {}),
        }
    }
}

struct ActionRuntimeState {
    previous_fan_mode: String,
    last_kbd_brightness: u8,
    cached_power_modes: Option<clevo_proto::PowerModeSupport>,
    osd_replaces_id: u32,
    osd_last_sent: Option<Instant>,
}

impl Default for ActionRuntimeState {
    fn default() -> Self {
        Self {
            previous_fan_mode: "auto".into(),
            last_kbd_brightness: 100,
            cached_power_modes: None,
            osd_replaces_id: 0,
            osd_last_sent: None,
        }
    }
}

struct HotkeysManager {
    config_path: PathBuf,
    runtime: Arc<RwLock<SharedRuntime>>,
    recording: Arc<AtomicBool>,
    watched_paths: Mutex<HashSet<PathBuf>>,
    last_event: Arc<Mutex<Option<String>>>,
    action_state: Arc<Mutex<ActionRuntimeState>>,
    daemon_client: Arc<Mutex<Option<DaemonClient>>>,
    osd_conn: Arc<Mutex<Option<zbus::blocking::Connection>>>,
    hooks: Arc<RwLock<ShellHooks>>,
    tx: SyncSender<QueuedAction>,
}

static MANAGER: OnceLock<HotkeysManager> = OnceLock::new();

fn manager() -> &'static HotkeysManager {
    MANAGER.get_or_init(HotkeysManager::new)
}

/// Start global hotkey watching under the Tauri shell (with direct window show + tray refresh).
#[cfg(feature = "tauri-shell")]
pub fn start_for_tauri(app: tauri::AppHandle) {
    use tauri::Emitter;
    let mgr = manager();
    let app_show = app.clone();
    let app_tray = app.clone();
    let app_hw = app;
    if let Ok(mut hooks) = mgr.hooks.write() {
        *hooks = ShellHooks {
            open_ui: Arc::new(move || {
                crate::tray::show_main_window(&app_show)?;
                Ok("已唤起控制中心窗口".into())
            }),
            on_perf_changed: Arc::new(move |value| {
                crate::tray::refresh_tray_mode(&app_tray, Some(value));
            }),
            on_hardware_changed: Arc::new(move || {
                let _ = app_hw.emit("clevo:hardware-changed", ());
            }),
        };
    }
    let _ = mgr.attach_readable_devices();
}

/// Start global hotkey watching under the headless `--serve` Electron backend.
pub fn start_for_serve() {
    let mgr = manager();
    if let Ok(mut hooks) = mgr.hooks.write() {
        *hooks = ShellHooks {
            open_ui: Arc::new(|| {
                println!("CLEVO_CC_EVENT show_main_window");
                let _ = std::io::Write::flush(&mut std::io::stdout());
                Ok("已唤起控制中心窗口".into())
            }),
            on_perf_changed: Arc::new(|value| {
                println!("CLEVO_CC_EVENT refresh_tray {value}");
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }),
            on_hardware_changed: Arc::new(|| {
                println!("CLEVO_CC_EVENT hardware_changed");
                let _ = std::io::Write::flush(&mut std::io::stdout());
            }),
        };
    }
    let _ = mgr.attach_readable_devices();
}

pub fn get_snapshot() -> Result<HotkeySnapshot, String> {
    Ok(manager().snapshot())
}

pub fn save_settings(request: HotkeySaveRequest) -> Result<HotkeySnapshot, String> {
    manager().save(request)
}

pub fn reset_defaults() -> Result<HotkeySnapshot, String> {
    manager().reset()
}

pub fn set_recording(recording: bool) -> Result<(), String> {
    manager().recording.store(recording, Ordering::SeqCst);
    Ok(())
}

pub fn rescan_devices() -> Result<HotkeySnapshot, String> {
    let mgr = manager();
    let _ = mgr.attach_readable_devices();
    Ok(mgr.snapshot())
}

pub fn trigger_action(action: &str) -> Result<String, String> {
    let validated = validate_action(action)?;
    manager().run_action("UI", &validated)
}

impl HotkeysManager {
    fn new() -> Self {
        let config_path = default_config_path();
        let config = load_or_default(&config_path);
        let compiled = validate_and_compile(&config).unwrap_or_default();
        let runtime = Arc::new(RwLock::new(SharedRuntime {
            generation: 1,
            enabled: config.enabled,
            osd: config.osd,
            osd_timeout_ms: config.osd_timeout_ms,
            debounce_ms: config.debounce_ms,
            config,
            compiled,
        }));
        let recording = Arc::new(AtomicBool::new(false));
        let last_event = Arc::new(Mutex::new(None));
        let action_state = Arc::new(Mutex::new(ActionRuntimeState::default()));
        let daemon_client = Arc::new(Mutex::new(None));
        let osd_conn = Arc::new(Mutex::new(None));
        let hooks = Arc::new(RwLock::new(ShellHooks::default()));
        let (tx, rx) = mpsc::sync_channel::<QueuedAction>(ACTION_QUEUE_CAPACITY);

        let worker_runtime = Arc::clone(&runtime);
        let worker_last = Arc::clone(&last_event);
        let worker_state = Arc::clone(&action_state);
        let worker_daemon = Arc::clone(&daemon_client);
        let worker_osd = Arc::clone(&osd_conn);
        let worker_hooks = Arc::clone(&hooks);
        let _ = thread::Builder::new()
            .name("clevo-hotkey-worker".into())
            .spawn(move || {
                for queued in rx {
                    let (osd_enabled, osd_timeout_ms) = worker_runtime
                        .read()
                        .map(|r| (r.osd, r.osd_timeout_ms))
                        .unwrap_or((true, DEFAULT_OSD_TIMEOUT_MS));
                    let outcome = execute_live_action(
                        &queued.action,
                        &worker_state,
                        &worker_daemon,
                        &worker_osd,
                        &worker_hooks,
                        osd_enabled,
                        osd_timeout_ms,
                    );
                    let line = match outcome {
                        Ok(msg) => format!("[{}] {}", queued.label, msg),
                        Err(err) => {
                            if osd_enabled {
                                send_osd_best_effort(
                                    &worker_state,
                                    &worker_osd,
                                    "热键执行失败",
                                    &err,
                                    "dialog-warning",
                                    osd_timeout_ms,
                                );
                            }
                            format!("[{}] 失败：{}", queued.label, err)
                        }
                    };
                    if let Ok(mut guard) = worker_last.lock() {
                        *guard = Some(line);
                    }
                }
            });

        Self {
            config_path,
            runtime,
            recording,
            watched_paths: Mutex::new(HashSet::new()),
            last_event,
            action_state,
            daemon_client,
            osd_conn,
            hooks,
            tx,
        }
    }

    fn run_action(&self, source: &str, action: &str) -> Result<String, String> {
        let (osd_enabled, osd_timeout_ms) = self
            .runtime
            .read()
            .map(|r| (r.osd, r.osd_timeout_ms))
            .unwrap_or((true, DEFAULT_OSD_TIMEOUT_MS));
        let msg = execute_live_action(
            action,
            &self.action_state,
            &self.daemon_client,
            &self.osd_conn,
            &self.hooks,
            osd_enabled,
            osd_timeout_ms,
        )?;
        if let Ok(mut guard) = self.last_event.lock() {
            *guard = Some(format!("[{source}] {msg}"));
        }
        Ok(msg)
    }

    fn attach_readable_devices(&self) -> usize {
        if !cfg!(target_os = "linux") {
            return 0;
        }
        let filters = self
            .runtime
            .read()
            .map(|r| r.config.devices.clone())
            .unwrap_or_default();
        let discovered = discover_keyboard_devices(Path::new("/"));
        let selected = select_devices(&discovered, &filters);
        let mut attached = 0usize;

        for (name, path) in selected {
            let already = self
                .watched_paths
                .lock()
                .map(|set| set.contains(&path))
                .unwrap_or(false);
            if already {
                continue;
            }
            let Ok(mut file) = File::open(&path) else {
                continue;
            };
            if let Ok(mut set) = self.watched_paths.lock() {
                if !set.insert(path.clone()) {
                    continue;
                }
            }
            attached += 1;
            let runtime = Arc::clone(&self.runtime);
            let recording = Arc::clone(&self.recording);
            let tx = self.tx.clone();
            let thread_name = format!(
                "evdev-{}",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("input")
            );
            let _ = thread::Builder::new().name(thread_name).spawn(move || {
                let mut matcher = LiveChordMatcher::new();
                let mut buf = [0u8; INPUT_EVENT_SIZE];
                loop {
                    match file.read_exact(&mut buf) {
                        Ok(()) => {
                            if recording.load(Ordering::Relaxed) {
                                continue;
                            }
                            let Some(ev) = InputEvent::from_bytes(&buf) else {
                                continue;
                            };
                            let matched = runtime
                                .read()
                                .ok()
                                .and_then(|r| matcher.feed(ev, Instant::now(), &r));
                            if let Some((chord, action)) = matched {
                                let queued = QueuedAction {
                                    label: chord.to_string(),
                                    action,
                                };
                                if let Err(TrySendError::Full(_)) = tx.try_send(queued) {
                                    eprintln!(
                                        "hotkeys: action queue full ({name}); dropped trigger"
                                    );
                                }
                            }
                        }
                        Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                        Err(_) => break,
                    }
                }
            });
        }
        attached
    }

    fn save(&self, request: HotkeySaveRequest) -> Result<HotkeySnapshot, String> {
        let existing_devices = self
            .runtime
            .read()
            .map(|r| r.config.devices.clone())
            .unwrap_or_default();
        let normalized_bindings: Vec<HotkeyBinding> = request
            .bindings
            .into_iter()
            .map(|b| {
                let chord = KeyChord::parse(&b.key)?;
                let action = validate_action(&b.action)?;
                Ok(HotkeyBinding {
                    key: chord.to_string(),
                    action,
                })
            })
            .collect::<Result<Vec<_>, String>>()?;

        let next = HotkeyConfig {
            schema_version: HOTKEY_SCHEMA_VERSION,
            enabled: request.enabled,
            osd: request.osd,
            osd_timeout_ms: request.osd_timeout_ms,
            debounce_ms: request.debounce_ms,
            devices: existing_devices,
            bindings: normalized_bindings,
        };
        let compiled = validate_and_compile(&next)?;
        write_config_atomic(&self.config_path, &next)?;
        self.apply_in_memory(next, compiled);
        let _ = self.attach_readable_devices();
        Ok(self.snapshot())
    }

    fn reset(&self) -> Result<HotkeySnapshot, String> {
        let next = HotkeyConfig::default();
        let compiled = validate_and_compile(&next)?;
        write_config_atomic(&self.config_path, &next)?;
        self.apply_in_memory(next, compiled);
        let _ = self.attach_readable_devices();
        Ok(self.snapshot())
    }

    fn apply_in_memory(&self, config: HotkeyConfig, compiled: Vec<CompiledBinding>) {
        if let Ok(mut guard) = self.runtime.write() {
            guard.generation = guard.generation.saturating_add(1);
            guard.enabled = config.enabled;
            guard.osd = config.osd;
            guard.osd_timeout_ms = config.osd_timeout_ms;
            guard.debounce_ms = config.debounce_ms;
            guard.config = config;
            guard.compiled = compiled;
        }
    }

    fn snapshot(&self) -> HotkeySnapshot {
        let (enabled, osd, debounce_ms, osd_timeout_ms, bindings, filters) = self
            .runtime
            .read()
            .map(|r| {
                (
                    r.enabled,
                    r.osd,
                    r.debounce_ms,
                    r.osd_timeout_ms,
                    r.config.bindings.clone(),
                    r.config.devices.clone(),
                )
            })
            .unwrap_or_else(|_| {
                let def = HotkeyConfig::default();
                (
                    def.enabled,
                    def.osd,
                    def.debounce_ms,
                    def.osd_timeout_ms,
                    def.bindings,
                    def.devices,
                )
            });

        let discovered = discover_keyboard_devices(Path::new("/"));
        let selected = select_devices(&discovered, &filters);
        let total_devices = selected.len();
        let mut readable_devices = Vec::new();
        let mut unreadable_count = 0usize;

        for (name, path) in selected {
            let readable = File::open(&path).is_ok();
            if readable {
                readable_devices.push(InputDeviceSummary {
                    name,
                    path: path.display().to_string(),
                    readable: true,
                });
            } else {
                unreadable_count += 1;
            }
        }

        let watched_count = self.watched_paths.lock().map(|s| s.len()).unwrap_or(0);
        let listener_active = enabled && (watched_count > 0 || !readable_devices.is_empty());
        let permission_hint = if total_devices > 0 && readable_devices.is_empty() {
            Some(
                "当前用户无权读取 /dev/input/event*，请执行一次 `sudo usermod -aG input \"$USER\"` 并重新登录后即可全局生效。"
                    .into(),
            )
        } else {
            None
        };
        let last_event = self.last_event.lock().ok().and_then(|g| g.clone());

        HotkeySnapshot {
            enabled,
            osd,
            debounce_ms,
            osd_timeout_ms,
            config_path: self.config_path.display().to_string(),
            bindings,
            listener_active,
            readable_devices,
            unreadable_count,
            total_devices,
            permission_hint,
            last_event,
        }
    }
}

fn get_or_connect_daemon(slot: &Arc<Mutex<Option<DaemonClient>>>) -> Result<DaemonClient, String> {
    if let Ok(guard) = slot.lock() {
        if let Some(client) = guard.as_ref() {
            return Ok(client.clone());
        }
    }
    let fresh = DaemonClient::system().map_err(|e| e.message)?;
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(fresh.clone());
    }
    Ok(fresh)
}

fn reset_daemon_client(slot: &Arc<Mutex<Option<DaemonClient>>>) {
    if let Ok(mut guard) = slot.lock() {
        *guard = None;
    }
}

/// Run a read-only daemon query against the persistent client, reconnecting once
/// if the cached bus connection went stale (for example after `clevod` restarts).
fn query_daemon<T>(
    slot: &Arc<Mutex<Option<DaemonClient>>>,
    op: impl Fn(&DaemonClient) -> Result<T, crate::dbus::UiError>,
) -> Result<(DaemonClient, T), String> {
    let client = get_or_connect_daemon(slot)?;
    match op(&client) {
        Ok(val) => Ok((client, val)),
        Err(_) => {
            reset_daemon_client(slot);
            let fresh = get_or_connect_daemon(slot)?;
            let val = op(&fresh).map_err(|e| e.message)?;
            Ok((fresh, val))
        }
    }
}

fn execute_live_action(
    action: &str,
    state: &Arc<Mutex<ActionRuntimeState>>,
    daemon_slot: &Arc<Mutex<Option<DaemonClient>>>,
    osd_conn: &Arc<Mutex<Option<zbus::blocking::Connection>>>,
    hooks: &Arc<RwLock<ShellHooks>>,
    osd_enabled: bool,
    osd_timeout_ms: i32,
) -> Result<String, String> {
    if action == "open-ui" {
        let msg = hooks
            .read()
            .map_err(|_| "internal hook lock poisoned".to_string())?
            .open_ui
            .as_ref()()?;
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "Clevo 控制中心",
                &msg,
                "preferences-system",
                osd_timeout_ms,
            );
        }
        return Ok(msg);
    }

    if action == "show-status" {
        let (_, snap) = query_daemon(daemon_slot, DaemonClient::snapshot)?;
        let perf = perf_label_by_value(snap.perf_mode);
        let fan = fan_label_by_value(snap.fan_mode);
        let cpu_temp = snap
            .cpu
            .temp_c
            .map(|t| format!("{t}°C"))
            .unwrap_or_else(|| "未知".into());
        let gpu_temp = snap
            .gpu1
            .temp_c
            .map(|t| format!("{t}°C"))
            .unwrap_or_else(|| "未知".into());
        let body = format!(
            "性能：{perf} | 风扇：{fan}\nCPU：{} RPM（{cpu_temp}）| GPU：{} RPM（{gpu_temp}）",
            snap.cpu.rpm, snap.gpu1.rpm
        );
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "Clevo 控制中心",
                &body,
                "computer",
                osd_timeout_ms,
            );
        }
        return Ok(format!("状态：性能={perf}，风扇={fan}"));
    }

    if action == "cycle-perf" {
        let (client, current_perf) = query_daemon(daemon_slot, DaemonClient::perf_mode)?;
        let power_modes = {
            let cached = state.lock().ok().and_then(|s| s.cached_power_modes);
            match cached {
                Some(modes) => modes,
                None => {
                    let caps = client.capabilities().map_err(|e| e.message)?;
                    if let Ok(mut st) = state.lock() {
                        st.cached_power_modes = Some(caps.power_modes);
                    }
                    caps.power_modes
                }
            }
        };
        let next = next_standard_perf_mode(current_perf, &power_modes)
            .ok_or_else(|| "固件未报告可用的标准性能模式".to_string())?;
        let applied = client.set_perf_mode(next).map_err(|e| {
            reset_daemon_client(daemon_slot);
            e.message
        })?;
        let label = perf_label_by_name(next);
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "性能模式",
                label,
                perf_icon_by_name(next),
                osd_timeout_ms,
            );
        }
        notify_hardware_changed(hooks);
        notify_perf_changed(hooks, applied);
        return Ok(format!("性能模式已切换为 {label}"));
    }

    if let Some(mode) = action.strip_prefix("set-perf:") {
        let client = get_or_connect_daemon(daemon_slot)?;
        let applied = client.set_perf_mode(mode).map_err(|e| {
            reset_daemon_client(daemon_slot);
            e.message
        })?;
        let label = perf_label_by_name(mode);
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "性能模式",
                label,
                perf_icon_by_name(mode),
                osd_timeout_ms,
            );
        }
        notify_hardware_changed(hooks);
        notify_perf_changed(hooks, applied);
        return Ok(format!("性能模式已切换为 {label}"));
    }

    if action == "toggle-fan-max" {
        let (client, fan_mode_val) = query_daemon(daemon_slot, DaemonClient::fan_mode)?;
        let current = fan_name_by_value(fan_mode_val);
        let target = {
            let mut st = state.lock().unwrap();
            if current == Some("max") {
                st.previous_fan_mode.clone()
            } else {
                if let Some(prev) = current {
                    st.previous_fan_mode = prev.to_string();
                }
                "max".to_string()
            }
        };
        let _ = client.set_fan_mode(&target).map_err(|e| {
            reset_daemon_client(daemon_slot);
            e.message
        })?;
        let label = fan_label_by_name(&target);
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "风扇模式",
                label,
                "speedometer",
                osd_timeout_ms,
            );
        }
        notify_hardware_changed(hooks);
        return Ok(format!("风扇模式已切换为 {label}"));
    }

    if action == "cycle-fan" {
        let (client, fan_mode_val) = query_daemon(daemon_slot, DaemonClient::fan_mode)?;
        let current = fan_name_by_value(fan_mode_val);
        let next = match current
            .and_then(|name| FAN_CYCLE_ORDER.iter().position(|entry| *entry == name))
        {
            Some(idx) => FAN_CYCLE_ORDER[(idx + 1) % FAN_CYCLE_ORDER.len()],
            None => FAN_CYCLE_ORDER[0],
        };
        let _ = client.set_fan_mode(next).map_err(|e| {
            reset_daemon_client(daemon_slot);
            e.message
        })?;
        let label = fan_label_by_name(next);
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "风扇模式",
                label,
                "speedometer",
                osd_timeout_ms,
            );
        }
        notify_hardware_changed(hooks);
        return Ok(format!("风扇模式已切换为 {label}"));
    }

    if let Some(mode) = action.strip_prefix("set-fan:") {
        let client = get_or_connect_daemon(daemon_slot)?;
        let _ = client.set_fan_mode(mode).map_err(|e| {
            reset_daemon_client(daemon_slot);
            e.message
        })?;
        let label = fan_label_by_name(mode);
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "风扇模式",
                label,
                "speedometer",
                osd_timeout_ms,
            );
        }
        notify_hardware_changed(hooks);
        return Ok(format!("风扇模式已切换为 {label}"));
    }

    if matches!(
        action,
        "toggle-kbd-backlight" | "kbd-brightness-up" | "kbd-brightness-down"
    ) {
        let (client, kbd) = query_daemon(daemon_slot, DaemonClient::keyboard)?;
        if !kbd.available || !kbd.writable {
            let reason = kbd
                .reason
                .unwrap_or_else(|| "当前没有可写的键盘背光控制器".into());
            return Err(format!("键盘背光不可用：{reason}"));
        }
        if action == "toggle-kbd-backlight" {
            let turning_on = kbd.mode == "off" || kbd.brightness == 0;
            if turning_on {
                let restore = {
                    let st = state.lock().unwrap();
                    if kbd.brightness > 0 {
                        kbd.brightness
                    } else {
                        st.last_kbd_brightness.max(KBD_BRIGHTNESS_STEP)
                    }
                };
                client.set_keyboard_mode("static").map_err(|e| {
                    reset_daemon_client(daemon_slot);
                    e.message
                })?;
                if kbd.brightness == 0 {
                    client.set_keyboard_brightness(restore).map_err(|e| {
                        reset_daemon_client(daemon_slot);
                        e.message
                    })?;
                }
                let body = format!("已开启（{restore}%）");
                if osd_enabled {
                    send_osd_best_effort(
                        state,
                        osd_conn,
                        "键盘背光",
                        &body,
                        "input-keyboard-brightness",
                        osd_timeout_ms,
                    );
                }
                notify_hardware_changed(hooks);
                return Ok(format!("键盘背光：{body}"));
            } else {
                if kbd.brightness > 0 {
                    state.lock().unwrap().last_kbd_brightness = kbd.brightness;
                }
                client.set_keyboard_mode("off").map_err(|e| {
                    reset_daemon_client(daemon_slot);
                    e.message
                })?;
                if osd_enabled {
                    send_osd_best_effort(
                        state,
                        osd_conn,
                        "键盘背光",
                        "已关闭",
                        "input-keyboard-brightness",
                        osd_timeout_ms,
                    );
                }
                notify_hardware_changed(hooks);
                return Ok("键盘背光：已关闭".into());
            }
        }

        let current = if kbd.mode == "off" { 0 } else { kbd.brightness };
        let target = if action == "kbd-brightness-up" {
            current.saturating_add(KBD_BRIGHTNESS_STEP).min(100)
        } else {
            current.saturating_sub(KBD_BRIGHTNESS_STEP)
        };
        if target > 0 {
            state.lock().unwrap().last_kbd_brightness = target;
        }
        if target == 0 {
            client.set_keyboard_brightness(0).map_err(|e| {
                reset_daemon_client(daemon_slot);
                e.message
            })?;
            client.set_keyboard_mode("off").map_err(|e| {
                reset_daemon_client(daemon_slot);
                e.message
            })?;
        } else {
            if kbd.mode == "off" {
                client.set_keyboard_mode("static").map_err(|e| {
                    reset_daemon_client(daemon_slot);
                    e.message
                })?;
            }
            client.set_keyboard_brightness(target).map_err(|e| {
                reset_daemon_client(daemon_slot);
                e.message
            })?;
        }
        let body = format!("{target}%");
        if osd_enabled {
            send_osd_best_effort(
                state,
                osd_conn,
                "键盘背光亮度",
                &body,
                "input-keyboard-brightness",
                osd_timeout_ms,
            );
        }
        notify_hardware_changed(hooks);
        return Ok(format!("键盘背光亮度：{target}%"));
    }

    Err(format!("未知热键动作：{action}"))
}

fn notify_perf_changed(hooks: &Arc<RwLock<ShellHooks>>, value: u8) {
    if let Ok(guard) = hooks.read() {
        (guard.on_perf_changed)(value);
    }
}

fn notify_hardware_changed(hooks: &Arc<RwLock<ShellHooks>>) {
    if let Ok(guard) = hooks.read() {
        (guard.on_hardware_changed)();
    }
}

fn perf_icon_by_name(name: &str) -> &'static str {
    match name {
        "quiet" | "pwrsaving" => "battery-profile-powersave",
        "entertainment" => "battery-profile-balanced",
        "performance" | "mode4" => "battery-profile-performance",
        _ => "preferences-system-power-management",
    }
}

/// Only reuse `replaces_id` while the previous notification is still likely on
/// screen. On KDE Plasma (bug #513275), passing an already-expired `replaces_id`
/// silently fails to display a new popup.
fn effective_replaces_id(
    replaces_id: u32,
    last_sent: Option<Instant>,
    now: Instant,
    timeout_ms: i32,
) -> u32 {
    if replaces_id == 0 {
        return 0;
    }
    let Some(sent_at) = last_sent else {
        return 0;
    };
    let window = if timeout_ms > 0 {
        Duration::from_millis((timeout_ms as u64).saturating_sub(300))
    } else {
        Duration::from_millis(1_500)
    };
    if !window.is_zero() && now.duration_since(sent_at) < window {
        replaces_id
    } else {
        0
    }
}

fn format_kde_osd_text(summary: &str, body: &str) -> String {
    if body.is_empty() {
        summary.to_string()
    } else if summary == "Clevo 控制中心" {
        body.replace('\n', " · ")
    } else {
        format!("{summary}：{body}")
    }
}

fn get_or_connect_session(
    slot: &Arc<Mutex<Option<zbus::blocking::Connection>>>,
) -> Result<zbus::blocking::Connection, zbus::Error> {
    if let Ok(guard) = slot.lock() {
        if let Some(conn) = guard.as_ref() {
            return Ok(conn.clone());
        }
    }
    let conn = zbus::blocking::connection::Builder::session()?
        .method_timeout(Duration::from_secs(2))
        .build()?;
    if let Ok(mut guard) = slot.lock() {
        *guard = Some(conn.clone());
    }
    Ok(conn)
}

fn try_kde_osd(conn: &zbus::blocking::Connection, icon: &str, text: &str) -> bool {
    let Ok(proxy) = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(conn)
        .destination(KDE_OSD_BUS_NAME)
        .and_then(|b| b.path(KDE_OSD_PATH))
        .and_then(|b| b.interface(KDE_OSD_INTERFACE))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
    else {
        return false;
    };
    proxy.call_method("showText", &(icon, text)).is_ok()
}

fn send_xdg_notification(
    conn: &zbus::blocking::Connection,
    state: &Arc<Mutex<ActionRuntimeState>>,
    summary: &str,
    body: &str,
    icon: &str,
    timeout_ms: i32,
) -> Result<(), zbus::Error> {
    let now = Instant::now();
    let replaces_id = state
        .lock()
        .map(|s| effective_replaces_id(s.osd_replaces_id, s.osd_last_sent, now, timeout_ms))
        .unwrap_or(0);
    let proxy: zbus::blocking::Proxy<'_> =
        zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(conn)
            .destination(NOTIFICATIONS_BUS_NAME)?
            .path(NOTIFICATIONS_PATH)?
            .interface(NOTIFICATIONS_INTERFACE)?
            .cache_properties(zbus::proxy::CacheProperties::No)
            .build()?;
    let actions: Vec<&str> = Vec::new();
    let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
    hints.insert("transient", Value::Bool(true));
    hints.insert("category", Value::Str("device".into()));
    hints.insert("urgency", Value::U8(1));
    hints.insert(
        "x-canonical-private-synchronous",
        Value::Str("clevo-cc-osd".into()),
    );
    let reply = proxy.call_method(
        "Notify",
        &(
            "Clevo Control Center",
            replaces_id,
            icon,
            summary,
            body,
            actions,
            hints,
            timeout_ms,
        ),
    )?;
    if let Ok(id) = reply.body().deserialize::<u32>() {
        if let Ok(mut st) = state.lock() {
            st.osd_replaces_id = id;
            st.osd_last_sent = Some(Instant::now());
        }
    }
    Ok(())
}

fn send_osd_best_effort(
    state: &Arc<Mutex<ActionRuntimeState>>,
    osd_conn: &Arc<Mutex<Option<zbus::blocking::Connection>>>,
    summary: &str,
    body: &str,
    icon: &str,
    timeout_ms: i32,
) {
    let kde_text = format_kde_osd_text(summary, body);
    for attempt in 0..2 {
        let conn = match get_or_connect_session(osd_conn) {
            Ok(conn) => conn,
            Err(err) => {
                if attempt == 1 {
                    eprintln!("hotkeys: session D-Bus unavailable for OSD: {err}");
                }
                return;
            }
        };
        // Prefer KDE Plasma's native centered OSD overlay when available: it
        // replaces instantaneously, works over fullscreen apps, and avoids
        // notification history clutter.
        if try_kde_osd(&conn, icon, &kde_text) {
            return;
        }
        match send_xdg_notification(&conn, state, summary, body, icon, timeout_ms) {
            Ok(()) => return,
            Err(err) => {
                if let Ok(mut guard) = osd_conn.lock() {
                    *guard = None;
                }
                if attempt == 1 {
                    eprintln!("hotkeys: could not deliver OSD notification: {err}");
                }
            }
        }
    }
}

pub fn next_standard_perf_mode(
    current: u8,
    supported: &clevo_proto::PowerModeSupport,
) -> Option<&'static str> {
    let available: Vec<u8> = PERF_CYCLE_ORDER
        .iter()
        .copied()
        .filter(|mode| supported.supports(*mode))
        .collect();
    if available.is_empty() {
        return None;
    }
    let next = match available.iter().position(|m| *m == current) {
        Some(idx) => available[(idx + 1) % available.len()],
        None => available[0],
    };
    match next {
        0 => Some("quiet"),
        1 => Some("pwrsaving"),
        2 => Some("performance"),
        3 => Some("entertainment"),
        _ => None,
    }
}

fn perf_label_by_name(name: &str) -> &'static str {
    match name {
        "quiet" => "静音",
        "pwrsaving" => "节能",
        "entertainment" => "娱乐",
        "performance" => "性能",
        "mode4" => "增强（EC Mode 4）",
        _ => "未知",
    }
}

fn perf_label_by_value(value: u8) -> &'static str {
    match value {
        0 => "静音",
        1 => "节能",
        2 => "性能",
        3 => "娱乐",
        0x42 => "增强",
        _ => "未知",
    }
}

fn fan_name_by_value(value: u8) -> Option<&'static str> {
    match value {
        0 => Some("auto"),
        1 => Some("max"),
        5 => Some("maxq"),
        6 => Some("custom"),
        8 => Some("quiet"),
        _ => None,
    }
}

fn fan_label_by_name(name: &str) -> &'static str {
    match name {
        "auto" => "自动",
        "quiet" => "安静",
        "maxq" => "Max-Q",
        "max" => "全速",
        "custom" => "自定义",
        _ => "未知",
    }
}

fn fan_label_by_value(value: u8) -> &'static str {
    fan_name_by_value(value).map_or("未知", fan_label_by_name)
}

pub fn default_config_path() -> PathBuf {
    if let Ok(xdg) = std::env::var("XDG_CONFIG_HOME") {
        if !xdg.trim().is_empty() {
            return PathBuf::from(xdg).join("clevo-cc/hotkeys.toml");
        }
    }
    if let Ok(home) = std::env::var("HOME") {
        if !home.trim().is_empty() {
            return PathBuf::from(home).join(".config/clevo-cc/hotkeys.toml");
        }
    }
    PathBuf::from("/etc/clevo-cc/hotkeys.toml")
}

fn load_or_default(path: &Path) -> HotkeyConfig {
    fs::read_to_string(path)
        .ok()
        .and_then(|text| toml::from_str::<HotkeyConfig>(&text).ok())
        .filter(|cfg| validate_and_compile(cfg).is_ok())
        .unwrap_or_default()
}

fn write_config_atomic(path: &Path, config: &HotkeyConfig) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        if !parent.as_os_str().is_empty() {
            fs::create_dir_all(parent).map_err(|e| format!("无法创建配置目录：{e}"))?;
        }
    }
    let body = toml::to_string_pretty(config).map_err(|e| format!("无法序列化热键配置：{e}"))?;
    let content = format!(
        "# Clevo Control Center hotkeys configuration (shared by UI and clevo-cc CLI)\n\n{body}"
    );
    let tmp = path.with_extension("toml.tmp");
    fs::write(&tmp, content).map_err(|e| format!("无法写入热键配置：{e}"))?;
    fs::rename(&tmp, path).map_err(|e| format!("无法保存热键配置：{e}"))?;
    Ok(())
}

#[derive(Debug, Clone)]
struct DiscoveredDevice {
    name: String,
    event_path: PathBuf,
}

fn discover_keyboard_devices(root: &Path) -> Vec<DiscoveredDevice> {
    let Ok(text) = fs::read_to_string(root.join("proc/bus/input/devices")) else {
        return Vec::new();
    };
    let mut devices = Vec::new();
    let mut name: Option<String> = None;
    let mut handlers: Vec<String> = Vec::new();
    let mut has_key_bitmap = false;

    let flush = |devices: &mut Vec<DiscoveredDevice>,
                 name: &mut Option<String>,
                 handlers: &mut Vec<String>,
                 has_key_bitmap: &mut bool| {
        if let Some(dev_name) = name.take() {
            if let Some(event_handler) = handlers.iter().find(|h| h.starts_with("event")).cloned() {
                let has_kbd = handlers.iter().any(|h| h == "kbd");
                let ignored = matches!(
                    dev_name.as_str(),
                    "Power Button" | "Sleep Button" | "Lid Switch" | "PC Speaker" | "Video Bus"
                ) || dev_name.contains("HDMI/DP")
                    || dev_name.contains("Headphone")
                    || dev_name.contains("Mic");
                if has_kbd && *has_key_bitmap && !ignored {
                    devices.push(DiscoveredDevice {
                        name: dev_name,
                        event_path: root.join("dev/input").join(event_handler),
                    });
                }
            }
        }
        handlers.clear();
        *has_key_bitmap = false;
    };

    for line in text.lines() {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            flush(&mut devices, &mut name, &mut handlers, &mut has_key_bitmap);
            continue;
        }
        if let Some(rest) = trimmed.strip_prefix("N: Name=") {
            name = Some(rest.trim_matches('"').to_string());
        } else if let Some(rest) = trimmed.strip_prefix("H: Handlers=") {
            handlers = rest.split_whitespace().map(str::to_string).collect();
        } else if trimmed.starts_with("B: KEY=") {
            has_key_bitmap = true;
        }
    }
    flush(&mut devices, &mut name, &mut handlers, &mut has_key_bitmap);
    devices
}

fn select_devices(discovered: &[DiscoveredDevice], filters: &[String]) -> Vec<(String, PathBuf)> {
    if filters.is_empty() {
        return discovered
            .iter()
            .map(|d| (d.name.clone(), d.event_path.clone()))
            .collect();
    }
    let mut out = Vec::new();
    for filter in filters {
        let trimmed = filter.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') {
            let path = PathBuf::from(trimmed);
            let label = discovered
                .iter()
                .find(|d| d.event_path == path)
                .map_or_else(|| trimmed.to_string(), |d| d.name.clone());
            if !out.iter().any(|(_, p)| p == &path) {
                out.push((label, path));
            }
        } else {
            let needle = trimmed.to_ascii_lowercase();
            for dev in discovered {
                if dev.name.to_ascii_lowercase().contains(&needle)
                    && !out.iter().any(|(_, p)| p == &dev.event_path)
                {
                    out.push((dev.name.clone(), dev.event_path.clone()));
                }
            }
        }
    }
    out
}

const NAMED_KEYS: &[(&str, u16)] = &[
    ("ESC", 1),
    ("1", 2),
    ("2", 3),
    ("3", 4),
    ("4", 5),
    ("5", 6),
    ("6", 7),
    ("7", 8),
    ("8", 9),
    ("9", 10),
    ("0", 11),
    ("MINUS", 12),
    ("EQUAL", 13),
    ("BACKSPACE", 14),
    ("TAB", 15),
    ("Q", 16),
    ("W", 17),
    ("E", 18),
    ("R", 19),
    ("T", 20),
    ("Y", 21),
    ("U", 22),
    ("I", 23),
    ("O", 24),
    ("P", 25),
    ("LEFTBRACE", 26),
    ("RIGHTBRACE", 27),
    ("ENTER", 28),
    ("A", 30),
    ("S", 31),
    ("D", 32),
    ("F", 33),
    ("G", 34),
    ("H", 35),
    ("J", 36),
    ("K", 37),
    ("L", 38),
    ("SEMICOLON", 39),
    ("APOSTROPHE", 40),
    ("GRAVE", 41),
    ("BACKSLASH", 43),
    ("Z", 44),
    ("X", 45),
    ("C", 46),
    ("V", 47),
    ("B", 48),
    ("N", 49),
    ("M", 50),
    ("COMMA", 51),
    ("DOT", 52),
    ("SLASH", 53),
    ("KPASTERISK", 55),
    ("SPACE", 57),
    ("CAPSLOCK", 58),
    ("F1", 59),
    ("F2", 60),
    ("F3", 61),
    ("F4", 62),
    ("F5", 63),
    ("F6", 64),
    ("F7", 65),
    ("F8", 66),
    ("F9", 67),
    ("F10", 68),
    ("KP7", 71),
    ("KP8", 72),
    ("KP9", 73),
    ("KPMINUS", 74),
    ("KP4", 75),
    ("KP5", 76),
    ("KP6", 77),
    ("KPPLUS", 78),
    ("KP1", 79),
    ("KP2", 80),
    ("KP3", 81),
    ("KP0", 82),
    ("KPDOT", 83),
    ("F11", 87),
    ("F12", 88),
    ("KPENTER", 96),
    ("KPSLASH", 98),
    ("SYSRQ", 99),
    ("HOME", 102),
    ("UP", 103),
    ("PAGEUP", 104),
    ("LEFT", 105),
    ("RIGHT", 106),
    ("END", 107),
    ("DOWN", 108),
    ("PAGEDOWN", 109),
    ("INSERT", 110),
    ("DELETE", 111),
    ("MUTE", 113),
    ("VOLUMEDOWN", 114),
    ("VOLUMEUP", 115),
    ("PAUSE", 119),
    ("CALC", 140),
    ("SLEEP", 142),
    ("PROG1", 148),
    ("PROG2", 149),
    ("WWW", 150),
    ("PLAYPAUSE", 164),
    ("F13", 183),
    ("F14", 184),
    ("F15", 185),
    ("F16", 186),
    ("F17", 187),
    ("F18", 188),
    ("F19", 189),
    ("F20", 190),
    ("F21", 191),
    ("F22", 192),
    ("F23", 193),
    ("F24", 194),
    ("PROG3", 202),
    ("PROG4", 203),
    ("BRIGHTNESSDOWN", 224),
    ("BRIGHTNESSUP", 225),
    ("KBDILLUMTOGGLE", 228),
    ("KBDILLUMDOWN", 229),
    ("KBDILLUMUP", 230),
    ("MICMUTE", 248),
    ("FN", 464),
    ("TOUCHPAD_TOGGLE", 530),
];

fn parse_key_code(upper: &str) -> Option<u16> {
    let stripped = upper.strip_prefix("KEY_").unwrap_or(upper);
    let aliased = match stripped {
        "ESCAPE" => "ESC",
        "RETURN" => "ENTER",
        "NUMPADMULTIPLY" | "KP*" => "KPASTERISK",
        "NUMPADADD" | "KP+" => "KPPLUS",
        "NUMPADSUBTRACT" | "KP-" => "KPMINUS",
        "NUMPADDIVIDE" | "KP/" => "KPSLASH",
        "NUMPADDECIMAL" => "KPDOT",
        "NUMPADENTER" => "KPENTER",
        "NUMPAD0" => "KP0",
        "NUMPAD1" => "KP1",
        "NUMPAD2" => "KP2",
        "NUMPAD3" => "KP3",
        "NUMPAD4" => "KP4",
        "NUMPAD5" => "KP5",
        "NUMPAD6" => "KP6",
        "NUMPAD7" => "KP7",
        "NUMPAD8" => "KP8",
        "NUMPAD9" => "KP9",
        "PRINTSCREEN" => "SYSRQ",
        "ARROWUP" => "UP",
        "ARROWDOWN" => "DOWN",
        "ARROWLEFT" => "LEFT",
        "ARROWRIGHT" => "RIGHT",
        "XF86LAUNCH1" => "PROG1",
        "XF86LAUNCH2" => "PROG2",
        "XF86LAUNCH3" => "PROG3",
        "XF86LAUNCH4" => "PROG4",
        "XF86KBDLIGHTONOFF" => "KBDILLUMTOGGLE",
        "XF86KBDBRIGHTNESSDOWN" => "KBDILLUMDOWN",
        "XF86KBDBRIGHTNESSUP" => "KBDILLUMUP",
        other => other,
    };
    if let Some((_, code)) = NAMED_KEYS.iter().find(|(name, _)| *name == aliased) {
        return Some(*code);
    }
    if let Some(num) = upper.strip_prefix("KEY_") {
        return num.parse::<u16>().ok().filter(|code| *code > 0);
    }
    None
}

fn key_name(code: u16) -> String {
    match code {
        1 => "Esc".into(),
        14 => "Backspace".into(),
        15 => "Tab".into(),
        28 => "Enter".into(),
        55 => "KPAsterisk".into(),
        57 => "Space".into(),
        74 => "KPMinus".into(),
        78 => "KPPlus".into(),
        83 => "KPDot".into(),
        96 => "KPEnter".into(),
        98 => "KPSlash".into(),
        99 => "PrintScreen".into(),
        102 => "Home".into(),
        103 => "Up".into(),
        104 => "PageUp".into(),
        105 => "Left".into(),
        106 => "Right".into(),
        107 => "End".into(),
        108 => "Down".into(),
        109 => "PageDown".into(),
        110 => "Insert".into(),
        111 => "Delete".into(),
        _ => {
            if let Some((name, _)) = NAMED_KEYS.iter().find(|(_, c)| *c == code) {
                if name.len() == 1 || name.starts_with('F') || name.starts_with("KP") {
                    (*name).to_string()
                } else {
                    format!("KEY_{name}")
                }
            } else {
                format!("KEY_{code}")
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_synced_defaults_validate_cleanly() {
        let cfg = HotkeyConfig::default();
        let compiled = validate_and_compile(&cfg).unwrap();
        assert_eq!(compiled.len(), 7);
        assert_eq!(compiled[0].action, "toggle-fan-max");
        assert_eq!(compiled[0].chord, KeyChord::parse("Super+Alt+1").unwrap());
        assert_eq!(compiled[1].action, "cycle-perf");
        assert_eq!(compiled[1].chord, KeyChord::parse("Super+Alt+3").unwrap());
        assert_eq!(compiled[2].action, "open-ui");
        assert_eq!(compiled[2].chord, KeyChord::parse("Super+Alt+Esc").unwrap());
        assert_eq!(
            compiled[3].chord,
            KeyChord::parse("Super+Alt+KPAsterisk").unwrap()
        );
    }

    #[test]
    fn duplicate_key_chords_are_rejected_even_with_aliases() {
        let cfg = HotkeyConfig {
            bindings: vec![
                HotkeyBinding {
                    key: "Super+Alt+1".into(),
                    action: "toggle-fan-max".into(),
                },
                HotkeyBinding {
                    key: "Meta+LeftAlt+1".into(),
                    action: "cycle-perf".into(),
                },
            ],
            ..Default::default()
        };
        assert!(validate_and_compile(&cfg).unwrap_err().contains("重复绑定"));
    }

    #[test]
    fn live_matcher_hot_reloads_when_generation_bumps() {
        let cfg1 = HotkeyConfig {
            bindings: vec![HotkeyBinding {
                key: "Super+Alt+1".into(),
                action: "toggle-fan-max".into(),
            }],
            ..Default::default()
        };
        let compiled1 = validate_and_compile(&cfg1).unwrap();
        let mut runtime = SharedRuntime {
            generation: 1,
            enabled: true,
            osd: true,
            osd_timeout_ms: 2000,
            debounce_ms: 250,
            config: cfg1,
            compiled: compiled1,
        };
        let mut matcher = LiveChordMatcher::new();
        let t0 = Instant::now();

        matcher.feed(
            InputEvent {
                kind: EV_KEY,
                code: KEY_LEFTMETA,
                value: KEY_PRESS,
            },
            t0,
            &runtime,
        );
        matcher.feed(
            InputEvent {
                kind: EV_KEY,
                code: KEY_LEFTALT,
                value: KEY_PRESS,
            },
            t0,
            &runtime,
        );
        let hit = matcher.feed(
            InputEvent {
                kind: EV_KEY,
                code: 2,
                value: KEY_PRESS,
            },
            t0,
            &runtime,
        );
        assert_eq!(hit.map(|(_, a)| a), Some("toggle-fan-max".into()));

        // Rebind to Super+Alt+3 without creating a new thread.
        let cfg2 = HotkeyConfig {
            bindings: vec![HotkeyBinding {
                key: "Super+Alt+3".into(),
                action: "cycle-perf".into(),
            }],
            ..Default::default()
        };
        runtime.compiled = validate_and_compile(&cfg2).unwrap();
        runtime.config = cfg2;
        runtime.generation = 2;

        // Old key no longer triggers; new key triggers immediately.
        assert!(matcher
            .feed(
                InputEvent {
                    kind: EV_KEY,
                    code: 2,
                    value: KEY_PRESS
                },
                t0 + Duration::from_millis(500),
                &runtime
            )
            .is_none());
        let hit2 = matcher.feed(
            InputEvent {
                kind: EV_KEY,
                code: 4,
                value: KEY_PRESS,
            },
            t0 + Duration::from_millis(500),
            &runtime,
        );
        assert_eq!(hit2.map(|(_, a)| a), Some("cycle-perf".into()));
    }

    #[test]
    fn cycle_perf_never_auto_enters_mode4() {
        let all = clevo_proto::PowerModeSupport {
            quiet: true,
            power_saving: true,
            performance: true,
            entertainment: true,
        };
        assert_eq!(next_standard_perf_mode(2, &all), Some("quiet"));
        assert_eq!(next_standard_perf_mode(0x42, &all), Some("quiet"));
    }

    #[test]
    fn config_round_trips_atomically() {
        let dir = std::env::temp_dir().join(format!("clevo-ui-hotkeys-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        let path = dir.join("hotkeys.toml");
        let cfg = HotkeyConfig::default();
        write_config_atomic(&path, &cfg).unwrap();
        assert_eq!(load_or_default(&path), cfg);
        fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn replaces_id_resets_after_expiry_to_avoid_silent_kde_drop() {
        let t0 = Instant::now();
        // Rapid press within 2000ms timeout reuses the existing popup in place.
        assert_eq!(
            effective_replaces_id(7, Some(t0), t0 + Duration::from_millis(500), 2000),
            7
        );
        // Once the popup has likely expired, reset to 0 so KDE spawns a fresh popup.
        assert_eq!(
            effective_replaces_id(7, Some(t0), t0 + Duration::from_millis(1800), 2000),
            0
        );
        assert_eq!(effective_replaces_id(0, Some(t0), t0, 2000), 0);
        assert_eq!(effective_replaces_id(7, None, t0, 2000), 0);
    }

    #[test]
    fn kde_osd_text_is_concise() {
        assert_eq!(format_kde_osd_text("性能模式", "性能"), "性能模式：性能");
        assert_eq!(
            format_kde_osd_text("性能模式", perf_label_by_name("entertainment")),
            "性能模式：娱乐"
        );
        assert_eq!(perf_label_by_name("entertainment"), perf_label_by_value(3));
        assert_eq!(format_kde_osd_text("性能模式", ""), "性能模式");
        assert_eq!(format_kde_osd_text("Clevo 控制中心", "A\nB"), "A · B");
    }
}
