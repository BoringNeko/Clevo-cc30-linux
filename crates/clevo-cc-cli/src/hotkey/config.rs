//! TOML configuration for `clevo-cc hotkey watch`.

use std::collections::HashSet;
use std::fs;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::actions::HotkeyAction;
use super::evdev::KeyChord;

/// Current hotkey configuration schema version.
pub const HOTKEY_SCHEMA_VERSION: u32 = 1;
/// Default debounce interval in milliseconds.
pub const DEFAULT_DEBOUNCE_MS: u64 = 250;
/// Default OSD popup timeout in milliseconds.
pub const DEFAULT_OSD_TIMEOUT_MS: i32 = 2_000;

/// Single key-chord to action mapping.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyBinding {
    /// Key chord such as `"Super+Alt+P"` or `"KEY_PROG1"`.
    pub key: String,
    /// Action name such as `"cycle-perf"`, `"toggle-fan-max"`, or `"open-ui"`.
    pub action: String,
}

/// Persistent user configuration for the hotkey watcher (`hotkeys.toml`).
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct HotkeyConfig {
    /// Configuration schema version (`1`).
    #[serde(default = "default_schema_version")]
    pub schema_version: u32,
    /// Show desktop OSD notifications over `org.freedesktop.Notifications`.
    #[serde(default = "default_true")]
    pub osd: bool,
    /// OSD display duration in milliseconds.
    #[serde(default = "default_osd_timeout_ms")]
    pub osd_timeout_ms: i32,
    /// Minimum delay between repeated triggers of the same binding.
    #[serde(default = "default_debounce_ms")]
    pub debounce_ms: u64,
    /// Optional device filters: explicit `/dev/input/eventX` paths or name substrings.
    /// Empty means listen to all discovered keyboard/hotkey devices.
    #[serde(default)]
    pub devices: Vec<String>,
    /// Key-chord bindings.
    #[serde(default)]
    pub bindings: Vec<HotkeyBinding>,
}

/// Validated, compiled binding ready for the evdev tracker.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CompiledBinding {
    /// Compiled key chord.
    pub chord: KeyChord,
    /// Validated action.
    pub action: HotkeyAction,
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
            osd: true,
            osd_timeout_ms: DEFAULT_OSD_TIMEOUT_MS,
            debounce_ms: DEFAULT_DEBOUNCE_MS,
            devices: Vec::new(),
            bindings: vec![
                HotkeyBinding {
                    key: "Super+Alt+P".into(),
                    action: "cycle-perf".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+F".into(),
                    action: "toggle-fan-max".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+K".into(),
                    action: "toggle-kbd-backlight".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+C".into(),
                    action: "open-ui".into(),
                },
                HotkeyBinding {
                    key: "Super+Alt+S".into(),
                    action: "show-status".into(),
                },
            ],
        }
    }
}

/// Default per-user configuration path (`$XDG_CONFIG_HOME/clevo-cc/hotkeys.toml`).
pub fn default_path() -> PathBuf {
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

/// Parse TOML text into a [`HotkeyConfig`].
pub fn parse(text: &str) -> Result<HotkeyConfig, String> {
    let config: HotkeyConfig =
        toml::from_str(text).map_err(|error| format!("invalid hotkeys TOML: {error}"))?;
    validate(&config)?;
    Ok(config)
}

/// Load and validate a hotkey configuration file.
pub fn load(path: &Path) -> Result<HotkeyConfig, String> {
    let text = fs::read_to_string(path)
        .map_err(|error| format!("could not read {}: {error}", path.display()))?;
    parse(&text)
}

/// Validate schema version, timing limits, key chords, duplicate bindings, and actions.
pub fn validate(config: &HotkeyConfig) -> Result<Vec<CompiledBinding>, String> {
    if config.schema_version != HOTKEY_SCHEMA_VERSION {
        return Err(format!(
            "unsupported hotkeys schema_version {}; expected {HOTKEY_SCHEMA_VERSION}",
            config.schema_version
        ));
    }
    if config.debounce_ms > 10_000 {
        return Err(format!(
            "debounce_ms {} is out of range (expected 0..=10000)",
            config.debounce_ms
        ));
    }
    if config.osd_timeout_ms < -1 || config.osd_timeout_ms > 30_000 {
        return Err(format!(
            "osd_timeout_ms {} is out of range (expected -1..=30000)",
            config.osd_timeout_ms
        ));
    }

    let mut seen = HashSet::new();
    let mut compiled = Vec::with_capacity(config.bindings.len());
    for (index, binding) in config.bindings.iter().enumerate() {
        let chord = KeyChord::parse(&binding.key)
            .map_err(|error| format!("bindings[{index}].key: {error}"))?;
        let action: HotkeyAction = binding
            .action
            .parse()
            .map_err(|error| format!("bindings[{index}].action: {error}"))?;
        if !seen.insert(chord) {
            return Err(format!(
                "duplicate hotkey binding for {chord} at bindings[{index}]"
            ));
        }
        compiled.push(CompiledBinding { chord, action });
    }
    Ok(compiled)
}

/// Return a documented starter `hotkeys.toml` file.
pub fn default_template() -> String {
    r#"# Clevo Control Center hotkey configuration (WP4)
#
# Use with:
#   clevo-cc --transport dbus hotkey watch --apply
# Or trigger single actions directly from KDE/GNOME shortcuts, keyd, or kanata:
#   clevo-cc --transport dbus hotkey trigger cycle-perf --apply --osd

schema_version = 1
osd = true
osd_timeout_ms = 2000
debounce_ms = 250

# Optional device filter: leave empty to listen to all discovered keyboards,
# or specify exact paths ("/dev/input/event4") / name substrings ("AT Translated", "keyd").
devices = []

# Cycle through firmware-supported normal performance modes (never auto-enters Mode 4).
[[bindings]]
key = "Super+Alt+P"
action = "cycle-perf"

# Toggle maximum fan speed and restore the previous fan mode on second press.
[[bindings]]
key = "Super+Alt+F"
action = "toggle-fan-max"

# Toggle keyboard RGB backlight on/off (requires an available keyboard backend).
[[bindings]]
key = "Super+Alt+K"
action = "toggle-kbd-backlight"

# Launch the Clevo Control Center desktop UI.
[[bindings]]
key = "Super+Alt+C"
action = "open-ui"

# Show a read-only OSD summary of current modes, RPM, and temperatures.
[[bindings]]
key = "Super+Alt+S"
action = "show-status"
"#
    .to_string()
}
