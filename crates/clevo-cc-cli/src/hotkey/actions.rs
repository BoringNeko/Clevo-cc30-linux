//! Hotkey action definitions and D-Bus dispatch through `clevod`.
//!
//! Hardware writes always go through `clevod` (and therefore PolicyKit) and
//! respect `--apply` (dry-run by default). `cycle-perf` intentionally cycles
//! only standard firmware-supported modes and never auto-enters EC Mode 4.

use std::fmt;
use std::process::{Command, Stdio};
use std::str::FromStr;

use crate::dbus::{DbusClient, DbusError, DbusKeyboardState, DbusStatus};
use crate::osd::OsdMessage;

/// Supported hotkey actions.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum HotkeyAction {
    /// Cycle through firmware-supported standard performance modes (never Mode 4).
    CyclePerf,
    /// Set an explicit performance mode (`quiet`, `pwrsaving`, `performance`, `entertainment`, `mode4`).
    SetPerf(String),
    /// Toggle between `max` fan mode and the previously active fan mode (default `auto`).
    ToggleFanMax,
    /// Cycle through standard fan modes (`auto` -> `quiet` -> `maxq` -> `max`).
    CycleFan,
    /// Set an explicit fan mode (`auto`, `quiet`, `maxq`, `max`, `custom`).
    SetFan(String),
    /// Toggle keyboard RGB backlight between `off` and `static`.
    ToggleKbdBacklight,
    /// Increase keyboard RGB brightness by 25%.
    KbdBrightnessUp,
    /// Decrease keyboard RGB brightness by 25%.
    KbdBrightnessDown,
    /// Launch the Clevo Control Center desktop UI.
    OpenUi,
    /// Read cached status from `clevod` and show an OSD summary (read-only).
    ShowStatus,
}

/// Static catalog entry for `clevo-cc hotkey list`.
pub struct ActionDoc {
    /// Action specification string.
    pub name: &'static str,
    /// Whether executing the action writes hardware state (requires `--apply`).
    pub writes_hardware: bool,
    /// Short human-readable summary.
    pub description: &'static str,
}

/// Complete list of supported actions for CLI help and documentation.
pub const ACTION_CATALOG: &[ActionDoc] = &[
    ActionDoc {
        name: "cycle-perf",
        writes_hardware: true,
        description: "Cycle supported standard performance modes (never auto-enters mode4)",
    },
    ActionDoc {
        name: "set-perf:<mode>",
        writes_hardware: true,
        description: "Set performance mode (quiet, pwrsaving, entertainment, performance, mode4)",
    },
    ActionDoc {
        name: "toggle-fan-max",
        writes_hardware: true,
        description: "Toggle max fan speed and restore the previous fan mode",
    },
    ActionDoc {
        name: "cycle-fan",
        writes_hardware: true,
        description: "Cycle fan modes (auto -> quiet -> maxq -> max)",
    },
    ActionDoc {
        name: "set-fan:<mode>",
        writes_hardware: true,
        description: "Set fan mode (auto, quiet, maxq, max, custom)",
    },
    ActionDoc {
        name: "toggle-kbd-backlight",
        writes_hardware: true,
        description: "Toggle keyboard RGB backlight between off and static",
    },
    ActionDoc {
        name: "kbd-brightness-up",
        writes_hardware: true,
        description: "Increase keyboard RGB brightness by 25%",
    },
    ActionDoc {
        name: "kbd-brightness-down",
        writes_hardware: true,
        description: "Decrease keyboard RGB brightness by 25%",
    },
    ActionDoc {
        name: "open-ui",
        writes_hardware: false,
        description: "Launch the Clevo Control Center UI (graceful no-op without GUI)",
    },
    ActionDoc {
        name: "show-status",
        writes_hardware: false,
        description: "Read-only OSD summary of current modes, RPM, and temperatures",
    },
];

impl HotkeyAction {
    /// Whether this action mutates hardware state through `clevod`.
    pub fn writes_hardware(&self) -> bool {
        !matches!(self, Self::OpenUi | Self::ShowStatus)
    }
}

impl FromStr for HotkeyAction {
    type Err = String;

    fn from_str(raw: &str) -> Result<Self, Self::Err> {
        let trimmed = raw.trim();
        let lower = trimmed.to_ascii_lowercase();
        if let Some(mode) = lower.strip_prefix("set-perf:") {
            if matches!(
                mode,
                "quiet" | "pwrsaving" | "performance" | "entertainment" | "mode4"
            ) {
                return Ok(Self::SetPerf(mode.to_string()));
            }
            return Err(format!(
                "unknown performance mode {mode:?}; expected quiet, pwrsaving, entertainment, performance or mode4"
            ));
        }
        if let Some(mode) = lower.strip_prefix("set-fan:") {
            if matches!(mode, "auto" | "quiet" | "maxq" | "max" | "custom") {
                return Ok(Self::SetFan(mode.to_string()));
            }
            return Err(format!(
                "unknown fan mode {mode:?}; expected auto, quiet, maxq, max or custom"
            ));
        }
        match lower.as_str() {
            "cycle-perf" => Ok(Self::CyclePerf),
            "toggle-fan-max" => Ok(Self::ToggleFanMax),
            "cycle-fan" => Ok(Self::CycleFan),
            "toggle-kbd-backlight" => Ok(Self::ToggleKbdBacklight),
            "kbd-brightness-up" => Ok(Self::KbdBrightnessUp),
            "kbd-brightness-down" => Ok(Self::KbdBrightnessDown),
            "open-ui" => Ok(Self::OpenUi),
            "show-status" => Ok(Self::ShowStatus),
            _ => Err(format!(
                "unknown hotkey action {trimmed:?}; run `clevo-cc hotkey list` for valid actions"
            )),
        }
    }
}

impl fmt::Display for HotkeyAction {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::CyclePerf => write!(f, "cycle-perf"),
            Self::SetPerf(mode) => write!(f, "set-perf:{mode}"),
            Self::ToggleFanMax => write!(f, "toggle-fan-max"),
            Self::CycleFan => write!(f, "cycle-fan"),
            Self::SetFan(mode) => write!(f, "set-fan:{mode}"),
            Self::ToggleKbdBacklight => write!(f, "toggle-kbd-backlight"),
            Self::KbdBrightnessUp => write!(f, "kbd-brightness-up"),
            Self::KbdBrightnessDown => write!(f, "kbd-brightness-down"),
            Self::OpenUi => write!(f, "open-ui"),
            Self::ShowStatus => write!(f, "show-status"),
        }
    }
}

/// Session state remembered across presses inside a watcher process.
#[derive(Debug, Clone)]
pub struct ActionState {
    /// Fan mode active before `toggle-fan-max` switched to `max`.
    pub previous_fan_mode: String,
    /// Last non-zero keyboard brightness percentage for restoring from `off`.
    pub last_kbd_brightness: u8,
}

impl Default for ActionState {
    fn default() -> Self {
        Self {
            previous_fan_mode: "auto".into(),
            last_kbd_brightness: 100,
        }
    }
}

/// Structured outcome returned after executing (or previewing) a hotkey action.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ActionOutcome {
    /// Action that was invoked.
    pub action: HotkeyAction,
    /// True when no hardware write was issued because `--apply` was omitted.
    pub dry_run: bool,
    /// Single-line log/CLI summary.
    pub text: String,
    /// OSD payload describing the resulting state.
    pub osd: OsdMessage,
}

/// Backend abstraction allowing hotkey dispatch to be tested offline without D-Bus.
pub trait HotkeyBackend {
    /// Read daemon cached status.
    fn status(&self) -> Result<DbusStatus, DbusError>;
    /// Read daemon capabilities.
    fn capabilities(&self) -> Result<clevo_proto::Capabilities, DbusError>;
    /// Apply a performance mode name through `clevod`.
    fn set_perf_mode(&self, mode: &str) -> Result<u8, DbusError>;
    /// Apply a fan mode name through `clevod`.
    fn set_fan_mode(&self, mode: &str) -> Result<u8, DbusError>;
    /// Read keyboard capability and cached state.
    fn keyboard(&self) -> Result<DbusKeyboardState, DbusError>;
    /// Set keyboard lighting mode through `clevod`.
    fn set_keyboard_mode(&self, mode: &str) -> Result<(), DbusError>;
    /// Set keyboard brightness percentage (`0..=100`) through `clevod`.
    fn set_keyboard_brightness(&self, percent: u8) -> Result<u8, DbusError>;
    /// Launch the desktop UI non-blockingly, returning the launched binary or graceful skip note.
    fn launch_ui(&self) -> Result<String, String>;
}

/// Production backend forwarding all hardware actions over `org.clevo.CC`.
pub struct DbusHotkeyBackend<'a> {
    client: &'a DbusClient,
}

impl<'a> DbusHotkeyBackend<'a> {
    /// Wrap an existing [`DbusClient`].
    pub fn new(client: &'a DbusClient) -> Self {
        Self { client }
    }
}

impl HotkeyBackend for DbusHotkeyBackend<'_> {
    fn status(&self) -> Result<DbusStatus, DbusError> {
        self.client.status()
    }

    fn capabilities(&self) -> Result<clevo_proto::Capabilities, DbusError> {
        self.client.get_capabilities()
    }

    fn set_perf_mode(&self, mode: &str) -> Result<u8, DbusError> {
        self.client.set_perf_mode(mode)
    }

    fn set_fan_mode(&self, mode: &str) -> Result<u8, DbusError> {
        self.client.set_fan_mode(mode)
    }

    fn keyboard(&self) -> Result<DbusKeyboardState, DbusError> {
        self.client.keyboard()
    }

    fn set_keyboard_mode(&self, mode: &str) -> Result<(), DbusError> {
        self.client.set_keyboard_mode(mode)
    }

    fn set_keyboard_brightness(&self, percent: u8) -> Result<u8, DbusError> {
        self.client.set_keyboard_brightness(percent)
    }

    fn launch_ui(&self) -> Result<String, String> {
        launch_installed_ui()
    }
}

/// Standard performance-mode cycle order (intentionally excludes EC Mode 4).
const PERF_CYCLE_ORDER: &[u8] = &[0, 1, 3, 2];
const FAN_CYCLE_ORDER: &[&str] = &["auto", "quiet", "maxq", "max"];
const KBD_BRIGHTNESS_STEP: u8 = 25;

/// Choose the next standard performance mode from firmware capabilities.
/// Never returns EC Mode 4 (`0x42`).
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
    let next = match available.iter().position(|mode| *mode == current) {
        Some(idx) => available[(idx + 1) % available.len()],
        None => available[0],
    };
    clevod::perf_mode_name(next)
}

/// Map numeric fan mode (`121/1`) to its canonical name.
pub fn fan_mode_name(value: u8) -> Option<&'static str> {
    match value {
        0 => Some("auto"),
        1 => Some("max"),
        5 => Some("maxq"),
        6 => Some("custom"),
        8 => Some("quiet"),
        _ => None,
    }
}

/// Execute (or dry-run) one hotkey action against `backend`.
pub fn execute_action(
    backend: &dyn HotkeyBackend,
    action: &HotkeyAction,
    apply: bool,
    state: &mut ActionState,
    osd_timeout_ms: i32,
) -> Result<ActionOutcome, String> {
    match action {
        HotkeyAction::CyclePerf => {
            let status = backend.status().map_err(|e| e.to_string())?;
            let caps = backend.capabilities().map_err(|e| e.to_string())?;
            let next =
                next_standard_perf_mode(status.perf_mode, &caps.power_modes).ok_or_else(|| {
                    "firmware reports no supported standard performance modes".to_string()
                })?;
            apply_perf(backend, action.clone(), next, apply, osd_timeout_ms)
        }
        HotkeyAction::SetPerf(mode) => {
            apply_perf(backend, action.clone(), mode, apply, osd_timeout_ms)
        }
        HotkeyAction::ToggleFanMax => {
            let status = backend.status().map_err(|e| e.to_string())?;
            let current = fan_mode_name(status.fan_mode);
            let target = if current == Some("max") {
                state.previous_fan_mode.clone()
            } else {
                if let Some(prev) = current {
                    state.previous_fan_mode = prev.to_string();
                }
                "max".to_string()
            };
            apply_fan(backend, action.clone(), &target, apply, osd_timeout_ms)
        }
        HotkeyAction::CycleFan => {
            let status = backend.status().map_err(|e| e.to_string())?;
            let current = fan_mode_name(status.fan_mode);
            let next = match current
                .and_then(|name| FAN_CYCLE_ORDER.iter().position(|entry| *entry == name))
            {
                Some(idx) => FAN_CYCLE_ORDER[(idx + 1) % FAN_CYCLE_ORDER.len()],
                None => FAN_CYCLE_ORDER[0],
            };
            apply_fan(backend, action.clone(), next, apply, osd_timeout_ms)
        }
        HotkeyAction::SetFan(mode) => {
            apply_fan(backend, action.clone(), mode, apply, osd_timeout_ms)
        }
        HotkeyAction::ToggleKbdBacklight => {
            let kbd = require_writable_keyboard(backend)?;
            let turning_on = kbd.mode == "off" || kbd.brightness == 0;
            if turning_on {
                let restore_pct = if kbd.brightness > 0 {
                    kbd.brightness
                } else {
                    state.last_kbd_brightness.max(KBD_BRIGHTNESS_STEP)
                };
                if !apply {
                    let msg = format!(
                        "dry-run: would enable keyboard backlight (static, {restore_pct}%) — pass --apply to write"
                    );
                    return Ok(ActionOutcome {
                        action: action.clone(),
                        dry_run: true,
                        text: msg.clone(),
                        osd: OsdMessage::new(
                            "Keyboard Backlight (Dry Run)",
                            format!("Would turn on ({restore_pct}%)"),
                            "keyboard-brightness",
                        )
                        .with_timeout_ms(osd_timeout_ms),
                    });
                }
                backend
                    .set_keyboard_mode("static")
                    .map_err(|e| e.to_string())?;
                if kbd.brightness == 0 {
                    backend
                        .set_keyboard_brightness(restore_pct)
                        .map_err(|e| e.to_string())?;
                }
                let text = format!("keyboard backlight: on ({restore_pct}%)");
                Ok(ActionOutcome {
                    action: action.clone(),
                    dry_run: false,
                    text,
                    osd: OsdMessage::new(
                        "Keyboard Backlight",
                        format!("On ({restore_pct}%)"),
                        "keyboard-brightness",
                    )
                    .with_timeout_ms(osd_timeout_ms),
                })
            } else {
                if kbd.brightness > 0 {
                    state.last_kbd_brightness = kbd.brightness;
                }
                if !apply {
                    let msg = "dry-run: would turn keyboard backlight off — pass --apply to write"
                        .to_string();
                    return Ok(ActionOutcome {
                        action: action.clone(),
                        dry_run: true,
                        text: msg,
                        osd: OsdMessage::new(
                            "Keyboard Backlight (Dry Run)",
                            "Would turn off",
                            "keyboard-brightness",
                        )
                        .with_timeout_ms(osd_timeout_ms),
                    });
                }
                backend
                    .set_keyboard_mode("off")
                    .map_err(|e| e.to_string())?;
                Ok(ActionOutcome {
                    action: action.clone(),
                    dry_run: false,
                    text: "keyboard backlight: off".into(),
                    osd: OsdMessage::new("Keyboard Backlight", "Off", "keyboard-brightness")
                        .with_timeout_ms(osd_timeout_ms),
                })
            }
        }
        HotkeyAction::KbdBrightnessUp | HotkeyAction::KbdBrightnessDown => {
            let kbd = require_writable_keyboard(backend)?;
            let current = if kbd.mode == "off" { 0 } else { kbd.brightness };
            let target = match action {
                HotkeyAction::KbdBrightnessUp => {
                    current.saturating_add(KBD_BRIGHTNESS_STEP).min(100)
                }
                HotkeyAction::KbdBrightnessDown => current.saturating_sub(KBD_BRIGHTNESS_STEP),
                _ => unreachable!(),
            };
            if target > 0 {
                state.last_kbd_brightness = target;
            }
            if !apply {
                let text = format!(
                    "dry-run: would set keyboard brightness to {target}% — pass --apply to write"
                );
                return Ok(ActionOutcome {
                    action: action.clone(),
                    dry_run: true,
                    text,
                    osd: OsdMessage::new(
                        "Keyboard Brightness (Dry Run)",
                        format!("Would set to {target}%"),
                        "keyboard-brightness",
                    )
                    .with_timeout_ms(osd_timeout_ms),
                });
            }
            if target == 0 {
                backend
                    .set_keyboard_brightness(0)
                    .map_err(|e| e.to_string())?;
                backend
                    .set_keyboard_mode("off")
                    .map_err(|e| e.to_string())?;
            } else {
                if kbd.mode == "off" {
                    backend
                        .set_keyboard_mode("static")
                        .map_err(|e| e.to_string())?;
                }
                backend
                    .set_keyboard_brightness(target)
                    .map_err(|e| e.to_string())?;
            }
            Ok(ActionOutcome {
                action: action.clone(),
                dry_run: false,
                text: format!("keyboard brightness: {target}%"),
                osd: OsdMessage::new(
                    "Keyboard Brightness",
                    format!("{target}%"),
                    "keyboard-brightness",
                )
                .with_timeout_ms(osd_timeout_ms),
            })
        }
        HotkeyAction::OpenUi => {
            let launched = backend.launch_ui()?;
            Ok(ActionOutcome {
                action: action.clone(),
                dry_run: false,
                text: launched.clone(),
                osd: OsdMessage::new("Clevo Control Center", launched, "preferences-system")
                    .with_timeout_ms(osd_timeout_ms),
            })
        }
        HotkeyAction::ShowStatus => {
            let status = backend.status().map_err(|e| e.to_string())?;
            let perf = clevod::perf_mode_name(status.perf_mode).unwrap_or("unknown");
            let fan = fan_mode_name(status.fan_mode).unwrap_or("unknown");
            let body = format!(
                "Perf: {perf} | Fan: {fan}\nCPU: {} RPM ({}°C) | GPU: {} RPM ({}°C)",
                status.cpu_rpm, status.cpu_temp_c, status.gpu_rpm, status.gpu_temp_c
            );
            let text = format!(
                "status: perf={perf}, fan={fan}, cpu={}rpm/{}C, gpu={}rpm/{}C",
                status.cpu_rpm, status.cpu_temp_c, status.gpu_rpm, status.gpu_temp_c
            );
            Ok(ActionOutcome {
                action: action.clone(),
                dry_run: false,
                text,
                osd: OsdMessage::new("Clevo Control Center", body, "computer")
                    .with_timeout_ms(osd_timeout_ms),
            })
        }
    }
}

fn require_writable_keyboard(backend: &dyn HotkeyBackend) -> Result<DbusKeyboardState, String> {
    let kbd = backend.keyboard().map_err(|e| e.to_string())?;
    if !kbd.available || !kbd.writable {
        let reason = kbd
            .reason
            .unwrap_or_else(|| "no writable keyboard RGB backend available".into());
        return Err(format!("keyboard RGB unavailable: {reason}"));
    }
    Ok(kbd)
}

fn apply_perf(
    backend: &dyn HotkeyBackend,
    action: HotkeyAction,
    mode: &str,
    apply: bool,
    osd_timeout_ms: i32,
) -> Result<ActionOutcome, String> {
    if !apply {
        let text = format!("dry-run: would set performance mode to {mode} — pass --apply to write");
        return Ok(ActionOutcome {
            action,
            dry_run: true,
            text,
            osd: OsdMessage::new(
                "Performance Mode (Dry Run)",
                format!("Would switch to {mode}"),
                "preferences-system-power",
            )
            .with_timeout_ms(osd_timeout_ms),
        });
    }
    let applied = backend.set_perf_mode(mode).map_err(|e| e.to_string())?;
    let label = perf_label(mode);
    Ok(ActionOutcome {
        action,
        dry_run: false,
        text: format!("performance mode set to {mode} ({applied})"),
        osd: OsdMessage::new("Performance Mode", label, "preferences-system-power")
            .with_timeout_ms(osd_timeout_ms),
    })
}

fn apply_fan(
    backend: &dyn HotkeyBackend,
    action: HotkeyAction,
    mode: &str,
    apply: bool,
    osd_timeout_ms: i32,
) -> Result<ActionOutcome, String> {
    if !apply {
        let text = format!("dry-run: would set fan mode to {mode} — pass --apply to write");
        return Ok(ActionOutcome {
            action,
            dry_run: true,
            text,
            osd: OsdMessage::new(
                "Fan Mode (Dry Run)",
                format!("Would switch to {mode}"),
                "weather-windy",
            )
            .with_timeout_ms(osd_timeout_ms),
        });
    }
    let applied = backend.set_fan_mode(mode).map_err(|e| e.to_string())?;
    Ok(ActionOutcome {
        action,
        dry_run: false,
        text: format!("fan mode set to {mode} ({applied})"),
        osd: OsdMessage::new("Fan Mode", mode.to_string(), "weather-windy")
            .with_timeout_ms(osd_timeout_ms),
    })
}

fn perf_label(mode: &str) -> String {
    match mode {
        "quiet" => "Quiet".into(),
        "pwrsaving" => "Power Saving".into(),
        "entertainment" => "Balanced / Entertainment".into(),
        "performance" => "Performance".into(),
        "mode4" => "Boost (EC Mode 4)".into(),
        other => other.to_string(),
    }
}

fn has_gui_session() -> bool {
    std::env::var_os("WAYLAND_DISPLAY").is_some() || std::env::var_os("DISPLAY").is_some()
}

fn launch_installed_ui() -> Result<String, String> {
    if !has_gui_session() {
        return Ok("headless session: skipped launching desktop UI".into());
    }
    let mut candidates: Vec<String> = Vec::new();
    if let Ok(override_bin) = std::env::var("CLEVO_CC_UI_BIN") {
        if !override_bin.trim().is_empty() {
            candidates.push(override_bin);
        }
    }
    candidates.push("clevo-cc-ui-electron".into());
    candidates.push("clevo-cc-ui".into());

    for bin in &candidates {
        match Command::new(bin)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
        {
            Ok(child) => {
                return Ok(format!("launched {bin} (pid {})", child.id()));
            }
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => continue,
            Err(error) => {
                return Err(format!("could not launch {bin}: {error}"));
            }
        }
    }
    Err(format!(
        "no Clevo Control Center UI binary found (tried: {})",
        candidates.join(", ")
    ))
}
