//! Pure-safe Linux `evdev` input event decoding, key-chord parsing, and
//! non-grabbing device discovery.
//!
//! No `unsafe` code is used: raw `struct input_event` records are decoded from
//! byte slices according to the Linux kernel ABI (24 bytes on 64-bit targets,
//! 16 bytes on 32-bit targets), and devices are opened read-only without
//! `EVIOCGRAB` so normal typing is never intercepted or stalled.

use std::fmt;
use std::fs;
use std::io::Read;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

/// Linux `EV_KEY` input event type.
pub const EV_KEY: u16 = 0x01;
/// Key release event value.
pub const KEY_RELEASE: i32 = 0;
/// Key press event value.
pub const KEY_PRESS: i32 = 1;
/// Auto-repeat event value (ignored for hotkey triggers).
pub const KEY_REPEAT: i32 = 2;

/// Size in bytes of Linux `struct input_event` on the current target pointer width.
#[cfg(target_pointer_width = "64")]
pub const INPUT_EVENT_SIZE: usize = 24;
/// Size in bytes of Linux `struct input_event` on 32-bit targets.
#[cfg(target_pointer_width = "32")]
pub const INPUT_EVENT_SIZE: usize = 16;

// Linux input-event-codes.h key constants for modifiers.
const KEY_LEFTSHIFT: u16 = 42;
const KEY_RIGHTSHIFT: u16 = 54;
const KEY_LEFTCTRL: u16 = 29;
const KEY_RIGHTCTRL: u16 = 97;
const KEY_LEFTALT: u16 = 56;
const KEY_RIGHTALT: u16 = 100;
const KEY_LEFTMETA: u16 = 125;
const KEY_RIGHTMETA: u16 = 126;

/// Decoded Linux `struct input_event`.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct InputEvent {
    /// Timestamp seconds component.
    pub sec: i64,
    /// Timestamp microseconds component.
    pub usec: i64,
    /// Event type (`EV_KEY`, `EV_SYN`, etc.).
    pub kind: u16,
    /// Event code (`KEY_*`).
    pub code: u16,
    /// Event value (`0` release, `1` press, `2` repeat).
    pub value: i32,
}

impl InputEvent {
    /// Decode one native-endian `struct input_event` from a byte slice.
    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        if bytes.len() != INPUT_EVENT_SIZE {
            return None;
        }
        #[cfg(target_pointer_width = "64")]
        {
            let sec = i64::from_ne_bytes(bytes[0..8].try_into().ok()?);
            let usec = i64::from_ne_bytes(bytes[8..16].try_into().ok()?);
            let kind = u16::from_ne_bytes(bytes[16..18].try_into().ok()?);
            let code = u16::from_ne_bytes(bytes[18..20].try_into().ok()?);
            let value = i32::from_ne_bytes(bytes[20..24].try_into().ok()?);
            Some(Self {
                sec,
                usec,
                kind,
                code,
                value,
            })
        }
        #[cfg(target_pointer_width = "32")]
        {
            let sec = i32::from_ne_bytes(bytes[0..4].try_into().ok()?) as i64;
            let usec = i32::from_ne_bytes(bytes[4..8].try_into().ok()?) as i64;
            let kind = u16::from_ne_bytes(bytes[8..10].try_into().ok()?);
            let code = u16::from_ne_bytes(bytes[10..12].try_into().ok()?);
            let value = i32::from_ne_bytes(bytes[12..16].try_into().ok()?);
            Some(Self {
                sec,
                usec,
                kind,
                code,
                value,
            })
        }
    }

    /// Encode this event into native-endian kernel `struct input_event` bytes.
    pub fn to_bytes(self) -> [u8; INPUT_EVENT_SIZE] {
        let mut out = [0u8; INPUT_EVENT_SIZE];
        #[cfg(target_pointer_width = "64")]
        {
            out[0..8].copy_from_slice(&self.sec.to_ne_bytes());
            out[8..16].copy_from_slice(&self.usec.to_ne_bytes());
            out[16..18].copy_from_slice(&self.kind.to_ne_bytes());
            out[18..20].copy_from_slice(&self.code.to_ne_bytes());
            out[20..24].copy_from_slice(&self.value.to_ne_bytes());
        }
        #[cfg(target_pointer_width = "32")]
        {
            out[0..4].copy_from_slice(&(self.sec as i32).to_ne_bytes());
            out[4..8].copy_from_slice(&(self.usec as i32).to_ne_bytes());
            out[8..10].copy_from_slice(&self.kind.to_ne_bytes());
            out[10..12].copy_from_slice(&self.code.to_ne_bytes());
            out[12..16].copy_from_slice(&self.value.to_ne_bytes());
        }
        out
    }
}

/// Canonical modifier key set (side-agnostic).
#[derive(Debug, Default, Clone, Copy, PartialEq, Eq, Hash)]
pub struct Modifiers {
    /// Either LeftCtrl or RightCtrl.
    pub ctrl: bool,
    /// Either LeftAlt or RightAlt.
    pub alt: bool,
    /// Either LeftShift or RightShift.
    pub shift: bool,
    /// Either LeftMeta or RightMeta (Super / Win).
    pub super_key: bool,
}

/// Parsed hotkey chord: optional modifiers plus one non-modifier trigger key.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct KeyChord {
    /// Required modifiers held when the trigger key is pressed.
    pub modifiers: Modifiers,
    /// Linux `KEY_*` numeric code of the trigger key.
    pub code: u16,
}

impl KeyChord {
    /// Parse a chord string such as `"Super+Alt+P"`, `"Ctrl+Shift+F12"`, or `"KEY_PROG1"`.
    pub fn parse(spec: &str) -> Result<Self, String> {
        let trimmed = spec.trim();
        if trimmed.is_empty() {
            return Err("empty key binding".into());
        }

        let mut modifiers = Modifiers::default();
        let mut trigger: Option<u16> = None;

        for raw_token in trimmed.split('+') {
            let token = raw_token.trim();
            if token.is_empty() {
                return Err(format!("empty token in key binding {spec:?}"));
            }
            let norm = token.to_ascii_uppercase();
            match norm.as_str() {
                "CTRL" | "CONTROL" | "LEFTCTRL" | "RIGHTCTRL" | "KEY_LEFTCTRL"
                | "KEY_RIGHTCTRL" => {
                    modifiers.ctrl = true;
                }
                "ALT" | "LEFTALT" | "RIGHTALT" | "KEY_LEFTALT" | "KEY_RIGHTALT" => {
                    modifiers.alt = true;
                }
                "SHIFT" | "LEFTSHIFT" | "RIGHTSHIFT" | "KEY_LEFTSHIFT" | "KEY_RIGHTSHIFT" => {
                    modifiers.shift = true;
                }
                "SUPER" | "META" | "WIN" | "MOD4" | "LEFTMETA" | "RIGHTMETA" | "KEY_LEFTMETA"
                | "KEY_RIGHTMETA" => {
                    modifiers.super_key = true;
                }
                _ => {
                    if trigger.is_some() {
                        return Err(format!(
                            "key binding {spec:?} specifies more than one trigger key"
                        ));
                    }
                    let code = parse_key_code(&norm)
                        .ok_or_else(|| format!("unknown key name {token:?} in {spec:?}"))?;
                    trigger = Some(code);
                }
            }
        }

        let code = trigger.ok_or_else(|| {
            format!("key binding {spec:?} contains only modifiers and no trigger key")
        })?;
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

/// Stateful key-chord matcher with per-binding debounce.
pub struct ChordTracker {
    bindings: Vec<KeyChord>,
    debounce: Duration,
    last_triggered: Vec<Option<Instant>>,
    // Track left/right modifiers independently so releasing one does not clear the other.
    mod_bits: u8,
}

impl ChordTracker {
    /// Create a tracker for the compiled hotkey bindings.
    pub fn new(bindings: Vec<KeyChord>, debounce: Duration) -> Self {
        let count = bindings.len();
        Self {
            bindings,
            debounce,
            last_triggered: vec![None; count],
            mod_bits: 0,
        }
    }

    /// Feed a decoded input event at `now`; returns the matched binding index if triggered.
    pub fn handle_event(&mut self, event: InputEvent, now: Instant) -> Option<usize> {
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
        if event.value != KEY_PRESS {
            return None;
        }
        let current = KeyChord {
            modifiers: self.modifiers(),
            code: event.code,
        };
        let index = self
            .bindings
            .iter()
            .position(|binding| *binding == current)?;
        if let Some(previous) = self.last_triggered[index] {
            if now.duration_since(previous) < self.debounce {
                return None;
            }
        }
        self.last_triggered[index] = Some(now);
        Some(index)
    }

    fn modifiers(&self) -> Modifiers {
        Modifiers {
            ctrl: (self.mod_bits & (BIT_LCTRL | BIT_RCTRL)) != 0,
            alt: (self.mod_bits & (BIT_LALT | BIT_RALT)) != 0,
            shift: (self.mod_bits & (BIT_LSHIFT | BIT_RSHIFT)) != 0,
            super_key: (self.mod_bits & (BIT_LMETA | BIT_RMETA)) != 0,
        }
    }
}

const BIT_LCTRL: u8 = 1 << 0;
const BIT_RCTRL: u8 = 1 << 1;
const BIT_LALT: u8 = 1 << 2;
const BIT_RALT: u8 = 1 << 3;
const BIT_LSHIFT: u8 = 1 << 4;
const BIT_RSHIFT: u8 = 1 << 5;
const BIT_LMETA: u8 = 1 << 6;
const BIT_RMETA: u8 = 1 << 7;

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

/// Read raw `struct input_event` records from `reader` until EOF or error,
/// invoking `on_match(binding_index)` for each debounced chord match.
pub fn process_event_stream<R, F>(
    reader: &mut R,
    tracker: &mut ChordTracker,
    mut on_match: F,
) -> std::io::Result<()>
where
    R: Read,
    F: FnMut(usize),
{
    let mut buf = [0u8; INPUT_EVENT_SIZE];
    loop {
        match reader.read_exact(&mut buf) {
            Ok(()) => {
                if let Some(event) = InputEvent::from_bytes(&buf) {
                    if let Some(index) = tracker.handle_event(event, Instant::now()) {
                        on_match(index);
                    }
                }
            }
            Err(error) if error.kind() == std::io::ErrorKind::UnexpectedEof => return Ok(()),
            Err(error) if error.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
}

/// Summary of an input device discovered from `/proc/bus/input/devices`.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InputDeviceInfo {
    /// Human-readable kernel device name (`N: Name="..."`).
    pub name: String,
    /// Event node path (for example `/dev/input/event4`).
    pub event_path: PathBuf,
    /// Whether this device looks like a keyboard or hotkey source.
    pub keyboard_candidate: bool,
}

/// Parse `/proc/bus/input/devices` content into structured device entries.
pub fn parse_proc_input_devices(text: &str, dev_root: &Path) -> Vec<InputDeviceInfo> {
    let mut devices = Vec::new();
    let mut name: Option<String> = None;
    let mut handlers: Vec<String> = Vec::new();
    let mut has_key_bitmap = false;

    let flush = |devices: &mut Vec<InputDeviceInfo>,
                 name: &mut Option<String>,
                 handlers: &mut Vec<String>,
                 has_key_bitmap: &mut bool| {
        if let Some(dev_name) = name.take() {
            if let Some(event_handler) = handlers
                .iter()
                .find(|token| token.starts_with("event"))
                .cloned()
            {
                let has_kbd = handlers.iter().any(|token| token == "kbd");
                let ignored = matches!(
                    dev_name.as_str(),
                    "Power Button" | "Sleep Button" | "Lid Switch" | "PC Speaker" | "Video Bus"
                ) || dev_name.contains("HDMI/DP")
                    || dev_name.contains("Headphone")
                    || dev_name.contains("Mic");
                let candidate = has_kbd && *has_key_bitmap && !ignored;
                devices.push(InputDeviceInfo {
                    name: dev_name,
                    event_path: dev_root.join("dev/input").join(event_handler),
                    keyboard_candidate: candidate,
                });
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

/// Discover candidate keyboard/hotkey devices from `<root>/proc/bus/input/devices`.
pub fn discover_keyboard_devices(root: &Path) -> std::io::Result<Vec<InputDeviceInfo>> {
    let text = fs::read_to_string(root.join("proc/bus/input/devices"))?;
    Ok(parse_proc_input_devices(&text, root)
        .into_iter()
        .filter(|dev| dev.keyboard_candidate)
        .collect())
}

/// Resolve configured device filters (explicit `/dev/input/...` paths or case-insensitive
/// device-name substrings) against discovered devices. Empty `filters` selects all
/// discovered keyboard candidates.
pub fn select_devices(
    discovered: &[InputDeviceInfo],
    filters: &[String],
) -> Vec<(String, PathBuf)> {
    if filters.is_empty() {
        return discovered
            .iter()
            .map(|dev| (dev.name.clone(), dev.event_path.clone()))
            .collect();
    }

    let mut selected = Vec::new();
    for filter in filters {
        let trimmed = filter.trim();
        if trimmed.is_empty() {
            continue;
        }
        if trimmed.starts_with('/') {
            let path = PathBuf::from(trimmed);
            let label = discovered
                .iter()
                .find(|dev| dev.event_path == path)
                .map_or_else(|| trimmed.to_string(), |dev| dev.name.clone());
            if !selected.iter().any(|(_, existing)| existing == &path) {
                selected.push((label, path));
            }
        } else {
            let needle = trimmed.to_ascii_lowercase();
            for dev in discovered {
                if dev.name.to_ascii_lowercase().contains(&needle)
                    && !selected
                        .iter()
                        .any(|(_, existing)| existing == &dev.event_path)
                {
                    selected.push((dev.name.clone(), dev.event_path.clone()));
                }
            }
        }
    }
    selected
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
    ("PROG3", 202),
    ("PROG4", 203),
    ("KBDILLUMTOGGLE", 228),
    ("KBDILLUMDOWN", 229),
    ("KBDILLUMUP", 230),
    ("BRIGHTNESSDOWN", 224),
    ("BRIGHTNESSUP", 225),
    ("MICMUTE", 248),
    ("TOUCHPAD_TOGGLE", 530),
    ("FN", 464),
];

/// Parse a normalized uppercase Linux key name or numeric `KEY_<decimal>` code.
pub fn parse_key_code(upper: &str) -> Option<u16> {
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

/// Format a Linux `KEY_*` numeric code back into a canonical name.
pub fn key_name(code: u16) -> String {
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
