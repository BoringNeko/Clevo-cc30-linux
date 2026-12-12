//! Offline tests for WP4: evdev input decoding, chord matching, TOML config
//! validation, action safety gates, and local hotkey CLI sub-commands.

use std::cell::RefCell;
use std::io::Cursor;
use std::path::Path;
use std::time::{Duration, Instant};

use clevo_cc_cli::dbus::{DbusError, DbusKeyboardState, DbusStatus};
use clevo_cc_cli::hotkey::actions::{
    execute_action, next_standard_perf_mode, ActionState, HotkeyAction, HotkeyBackend,
};
use clevo_cc_cli::hotkey::config::{self, HotkeyBinding, HotkeyConfig};
use clevo_cc_cli::hotkey::evdev::{
    parse_proc_input_devices, process_event_stream, select_devices, ChordTracker, InputEvent,
    KeyChord, EV_KEY, KEY_PRESS, KEY_RELEASE, KEY_REPEAT,
};
use clevo_cc_cli::hotkey::run_local;
use clevo_cc_cli::HotkeyCommand;
use clevo_proto::{Capabilities, PowerModeSupport};

fn key_event(code: u16, value: i32) -> InputEvent {
    InputEvent {
        sec: 1,
        usec: 0,
        kind: EV_KEY,
        code,
        value,
    }
}

#[test]
fn input_event_round_trips_bytes_safely() {
    let ev = key_event(148, KEY_PRESS);
    let bytes = ev.to_bytes();
    assert_eq!(InputEvent::from_bytes(&bytes), Some(ev));
    assert_eq!(InputEvent::from_bytes(&bytes[..bytes.len() - 1]), None);
}

#[test]
fn key_chord_parser_normalizes_aliases_and_rejects_invalid_specs() {
    let a = KeyChord::parse("Super+Alt+p").unwrap();
    let b = KeyChord::parse("meta + leftalt + KEY_P").unwrap();
    assert_eq!(a, b);
    assert_eq!(a.to_string(), "Alt+Super+P");

    let launch = KeyChord::parse("XF86Launch1").unwrap();
    assert_eq!(launch, KeyChord::parse("KEY_PROG1").unwrap());
    assert_eq!(launch.to_string(), "KEY_PROG1");

    let raw = KeyChord::parse("Ctrl+KEY_240").unwrap();
    assert_eq!(raw.code, 240);
    assert!(raw.modifiers.ctrl);

    let kp = KeyChord::parse("Super+Alt+NumpadMultiply").unwrap();
    assert_eq!(kp, KeyChord::parse("Super+Alt+KPAsterisk").unwrap());
    assert_eq!(kp.to_string(), "Alt+Super+KPAsterisk");
    assert_eq!(
        KeyChord::parse("Super+Alt+NumpadAdd").unwrap().to_string(),
        "Alt+Super+KPPlus"
    );
    assert_eq!(
        KeyChord::parse("Super+Alt+Escape").unwrap().to_string(),
        "Alt+Super+Esc"
    );

    assert!(KeyChord::parse("").is_err());
    assert!(KeyChord::parse("Super+Alt").is_err());
    assert!(KeyChord::parse("Super+A+B").is_err());
    assert!(KeyChord::parse("Super+NOT_A_KEY").is_err());
}

#[test]
fn chord_tracker_handles_modifiers_repeats_and_debounce() {
    let bindings = vec![
        KeyChord::parse("Ctrl+P").unwrap(),
        KeyChord::parse("KEY_PROG1").unwrap(),
    ];
    let mut tracker = ChordTracker::new(bindings, Duration::from_millis(250));
    let t0 = Instant::now();

    // Hold both LeftCtrl (29) and RightCtrl (97), release LeftCtrl -> Ctrl still active.
    assert_eq!(tracker.handle_event(key_event(29, KEY_PRESS), t0), None);
    assert_eq!(tracker.handle_event(key_event(97, KEY_PRESS), t0), None);
    assert_eq!(tracker.handle_event(key_event(29, KEY_RELEASE), t0), None);

    // Trigger Ctrl+P (P = 25).
    assert_eq!(tracker.handle_event(key_event(25, KEY_PRESS), t0), Some(0));
    // Auto-repeat is ignored.
    assert_eq!(
        tracker.handle_event(key_event(25, KEY_REPEAT), t0 + Duration::from_millis(500)),
        None
    );
    // Debounce suppresses rapid second press.
    assert_eq!(
        tracker.handle_event(key_event(25, KEY_PRESS), t0 + Duration::from_millis(100)),
        None
    );
    // Once debounce expires, triggers again.
    assert_eq!(
        tracker.handle_event(key_event(25, KEY_PRESS), t0 + Duration::from_millis(300)),
        Some(0)
    );
    // Release RightCtrl; bare P no longer matches Ctrl+P.
    assert_eq!(
        tracker.handle_event(key_event(97, KEY_RELEASE), t0 + Duration::from_millis(310)),
        None
    );
    assert_eq!(
        tracker.handle_event(key_event(25, KEY_PRESS), t0 + Duration::from_millis(600)),
        None
    );
    // Bare KEY_PROG1 (148) triggers binding 1.
    assert_eq!(
        tracker.handle_event(key_event(148, KEY_PRESS), t0 + Duration::from_millis(610)),
        Some(1)
    );
}

#[test]
fn event_stream_processes_raw_bytes_until_eof() {
    let mut raw = Vec::new();
    raw.extend_from_slice(&key_event(125, KEY_PRESS).to_bytes()); // LeftMeta
    raw.extend_from_slice(&key_event(56, KEY_PRESS).to_bytes()); // LeftAlt
    raw.extend_from_slice(&key_event(25, KEY_PRESS).to_bytes()); // P
    raw.extend_from_slice(&key_event(25, KEY_RELEASE).to_bytes());

    let mut cursor = Cursor::new(raw);
    let mut tracker = ChordTracker::new(
        vec![KeyChord::parse("Super+Alt+P").unwrap()],
        Duration::from_millis(50),
    );
    let mut hits = Vec::new();
    process_event_stream(&mut cursor, &mut tracker, |idx| hits.push(idx)).unwrap();
    assert_eq!(hits, vec![0]);
}

#[test]
fn proc_input_devices_discovers_keyboards_and_filters_properly() {
    let sample = r#"
I: Bus=0019 Vendor=0000 Product=0001 Version=0000
N: Name="Power Button"
H: Handlers=kbd event0 
B: KEY=8000 10000000000000 0

I: Bus=0011 Vendor=0001 Product=0001 Version=ab83
N: Name="AT Translated Set 2 keyboard"
H: Handlers=sysrq kbd leds event4 
B: KEY=402000007 ff803078f800d001

I: Bus=0003 Vendor=0000 Product=0000 Version=0001
N: Name="keyd virtual keyboard"
H: Handlers=sysrq kbd event21 
B: KEY=ffffffffffffffff

I: Bus=0000 Vendor=0000 Product=0000 Version=0000
N: Name="HDA Intel PCH Front Headphone"
H: Handlers=event29 
"#;
    let devices = parse_proc_input_devices(sample, Path::new("/"));
    let candidates: Vec<_> = devices
        .into_iter()
        .filter(|d| d.keyboard_candidate)
        .collect();
    assert_eq!(candidates.len(), 2);
    assert_eq!(candidates[0].name, "AT Translated Set 2 keyboard");
    assert_eq!(candidates[0].event_path, Path::new("/dev/input/event4"));
    assert_eq!(candidates[1].name, "keyd virtual keyboard");

    let by_name = select_devices(&candidates, &["keyd".into()]);
    assert_eq!(by_name.len(), 1);
    assert_eq!(by_name[0].1, Path::new("/dev/input/event21"));

    let by_path = select_devices(&candidates, &["/dev/input/event4".into()]);
    assert_eq!(by_path.len(), 1);
    assert_eq!(by_path[0].0, "AT Translated Set 2 keyboard");
}

#[test]
fn hotkey_config_template_validates_and_rejects_duplicates_or_bad_schema() {
    let cfg = config::parse(&config::default_template()).unwrap();
    let compiled = config::validate(&cfg).unwrap();
    assert!(compiled.len() >= 5);

    // Duplicate binding via alias must be rejected.
    let dup = HotkeyConfig {
        bindings: vec![
            HotkeyBinding {
                key: "Super+Alt+P".into(),
                action: "cycle-perf".into(),
            },
            HotkeyBinding {
                key: "Meta+Alt+p".into(),
                action: "show-status".into(),
            },
        ],
        ..Default::default()
    };
    assert!(config::validate(&dup).unwrap_err().contains("duplicate"));

    // Wrong schema version rejected.
    let bad_schema = HotkeyConfig {
        schema_version: 99,
        ..Default::default()
    };
    assert!(config::validate(&bad_schema)
        .unwrap_err()
        .contains("schema_version"));
}

struct FakeBackend {
    perf_mode: RefCell<u8>,
    fan_mode: RefCell<u8>,
    supported_perf: Vec<u8>,
    keyboard: RefCell<DbusKeyboardState>,
    writes: RefCell<Vec<String>>,
}

impl FakeBackend {
    fn new(keyboard_available: bool) -> Self {
        Self {
            perf_mode: RefCell::new(0),
            fan_mode: RefCell::new(8), // quiet
            supported_perf: vec![0, 1, 2, 3, 66],
            keyboard: RefCell::new(DbusKeyboardState {
                available: keyboard_available,
                writable: keyboard_available,
                firmware_kb_type: Some(6),
                backend: if keyboard_available {
                    "acpi-rgb15".into()
                } else {
                    "none".into()
                },
                reason: (!keyboard_available).then(|| "no keyboard backend".into()),
                mode: "static".into(),
                modes: vec!["off".into(), "static".into()],
                brightness: 75,
            }),
            writes: RefCell::new(Vec::new()),
        }
    }
}

impl HotkeyBackend for FakeBackend {
    fn status(&self) -> Result<DbusStatus, DbusError> {
        Ok(DbusStatus {
            writable: true,
            freshness: "fresh".into(),
            fan_mode: *self.fan_mode.borrow(),
            perf_mode: *self.perf_mode.borrow(),
            fan_count: 2,
            cpu_rpm: 2400,
            gpu_rpm: 2100,
            cpu_temp_c: 55,
            gpu_temp_c: 48,
            curve_writable: true,
        })
    }

    fn capabilities(&self) -> Result<Capabilities, DbusError> {
        let mut modes = PowerModeSupport {
            quiet: false,
            power_saving: false,
            performance: false,
            entertainment: false,
        };
        for &m in &self.supported_perf {
            match m {
                0 => modes.quiet = true,
                1 => modes.power_saving = true,
                2 => modes.performance = true,
                3 => modes.entertainment = true,
                _ => {}
            }
        }
        Ok(Capabilities {
            version: None,
            gcmd: None,
            power_modes: modes,
            power_mode_ui_id: None,
            turbo_fan: None,
            ms_hybrid_switch: None,
            nvidia_power_off: None,
            slow_fan: None,
        })
    }

    fn set_perf_mode(&self, mode: &str) -> Result<u8, DbusError> {
        let value = match mode {
            "quiet" => 0,
            "pwrsaving" => 1,
            "performance" => 2,
            "entertainment" => 3,
            "mode4" => 66,
            _ => unreachable!(),
        };
        *self.perf_mode.borrow_mut() = value;
        self.writes.borrow_mut().push(format!("perf:{mode}"));
        Ok(value)
    }

    fn set_fan_mode(&self, mode: &str) -> Result<u8, DbusError> {
        let value = match mode {
            "auto" => 0,
            "max" => 1,
            "maxq" => 5,
            "custom" => 6,
            "quiet" => 8,
            _ => unreachable!(),
        };
        *self.fan_mode.borrow_mut() = value;
        self.writes.borrow_mut().push(format!("fan:{mode}"));
        Ok(value)
    }

    fn keyboard(&self) -> Result<DbusKeyboardState, DbusError> {
        Ok(self.keyboard.borrow().clone())
    }

    fn set_keyboard_mode(&self, mode: &str) -> Result<(), DbusError> {
        self.keyboard.borrow_mut().mode = mode.to_string();
        self.writes.borrow_mut().push(format!("kbd_mode:{mode}"));
        Ok(())
    }

    fn set_keyboard_brightness(&self, percent: u8) -> Result<u8, DbusError> {
        self.keyboard.borrow_mut().brightness = percent;
        self.writes
            .borrow_mut()
            .push(format!("kbd_brightness:{percent}"));
        Ok(percent)
    }

    fn launch_ui(&self) -> Result<String, String> {
        Ok("launched test-ui".into())
    }
}

#[test]
fn cycle_perf_never_auto_enters_mode4_and_exits_mode4_safely() {
    let all = PowerModeSupport {
        quiet: true,
        power_saving: true,
        performance: true,
        entertainment: true,
    };
    assert_eq!(next_standard_perf_mode(0, &all), Some("pwrsaving"));
    assert_eq!(next_standard_perf_mode(1, &all), Some("entertainment"));
    assert_eq!(next_standard_perf_mode(3, &all), Some("performance"));
    assert_eq!(next_standard_perf_mode(2, &all), Some("quiet"));
    // Active Mode 4 safely cycles back to the first standard mode.
    assert_eq!(next_standard_perf_mode(66, &all), Some("quiet"));
    assert_eq!(
        next_standard_perf_mode(
            0,
            &PowerModeSupport {
                quiet: false,
                power_saving: false,
                performance: false,
                entertainment: false,
            }
        ),
        None
    );
}

#[test]
fn actions_enforce_dry_run_remember_toggle_state_and_check_capabilities() {
    let backend = FakeBackend::new(true);
    let mut state = ActionState::default();

    // Dry-run never mutates hardware.
    let dry = execute_action(&backend, &HotkeyAction::CyclePerf, false, &mut state, 2000).unwrap();
    assert!(dry.dry_run);
    assert!(backend.writes.borrow().is_empty());

    // Apply cycles quiet(0) -> pwrsaving(1).
    let applied =
        execute_action(&backend, &HotkeyAction::CyclePerf, true, &mut state, 2000).unwrap();
    assert!(!applied.dry_run);
    assert_eq!(*backend.perf_mode.borrow(), 1);

    // toggle-fan-max remembers previous mode (`quiet`) and restores it on second press.
    execute_action(
        &backend,
        &HotkeyAction::ToggleFanMax,
        true,
        &mut state,
        2000,
    )
    .unwrap();
    assert_eq!(*backend.fan_mode.borrow(), 1);
    execute_action(
        &backend,
        &HotkeyAction::ToggleFanMax,
        true,
        &mut state,
        2000,
    )
    .unwrap();
    assert_eq!(*backend.fan_mode.borrow(), 8);

    // Keyboard toggle turns off (remembering 75%) and restores static on next press.
    execute_action(
        &backend,
        &HotkeyAction::ToggleKbdBacklight,
        true,
        &mut state,
        2000,
    )
    .unwrap();
    assert_eq!(backend.keyboard.borrow().mode, "off");
    execute_action(
        &backend,
        &HotkeyAction::ToggleKbdBacklight,
        true,
        &mut state,
        2000,
    )
    .unwrap();
    assert_eq!(backend.keyboard.borrow().mode, "static");

    // Brightness up caps at 100%; down steps by 25%.
    execute_action(
        &backend,
        &HotkeyAction::KbdBrightnessUp,
        true,
        &mut state,
        2000,
    )
    .unwrap();
    assert_eq!(backend.keyboard.borrow().brightness, 100);
    execute_action(
        &backend,
        &HotkeyAction::KbdBrightnessDown,
        true,
        &mut state,
        2000,
    )
    .unwrap();
    assert_eq!(backend.keyboard.borrow().brightness, 75);

    // Read-only show-status works without --apply.
    let status =
        execute_action(&backend, &HotkeyAction::ShowStatus, false, &mut state, 2000).unwrap();
    assert!(!status.dry_run);
    assert!(status.osd.body.contains("2400 RPM"));

    // Capability gate: unavailable keyboard fails clearly without issuing writes.
    let no_kbd = FakeBackend::new(false);
    let err = execute_action(
        &no_kbd,
        &HotkeyAction::ToggleKbdBacklight,
        true,
        &mut state,
        2000,
    )
    .unwrap_err();
    assert!(err.contains("keyboard RGB unavailable"));
    assert!(no_kbd.writes.borrow().is_empty());
}

#[test]
fn local_hotkey_commands_init_validate_and_list() {
    let dir = std::env::temp_dir().join(format!("clevo-hotkey-cli-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&dir);
    std::fs::create_dir_all(&dir).unwrap();
    let cfg_path = dir.join("hotkeys.toml");

    let mut out = Vec::new();
    assert!(run_local(&HotkeyCommand::List, &mut out).unwrap());
    let list_text = String::from_utf8(out).unwrap();
    assert!(list_text.contains("cycle-perf"));
    assert!(list_text.contains("toggle-fan-max"));
    assert!(list_text.contains("show-status"));

    let mut out = Vec::new();
    assert!(run_local(
        &HotkeyCommand::InitConfig {
            config: cfg_path.clone(),
            force: false,
        },
        &mut out
    )
    .unwrap());
    assert!(cfg_path.is_file());

    // Refuses overwrite without --force.
    let mut out = Vec::new();
    assert!(run_local(
        &HotkeyCommand::InitConfig {
            config: cfg_path.clone(),
            force: false,
        },
        &mut out
    )
    .is_err());

    // Validates cleanly.
    let mut out = Vec::new();
    assert!(run_local(
        &HotkeyCommand::Validate {
            config: cfg_path.clone(),
        },
        &mut out
    )
    .unwrap());
    assert!(String::from_utf8(out)
        .unwrap()
        .contains("valid hotkey config"));

    std::fs::remove_dir_all(&dir).unwrap();
}
