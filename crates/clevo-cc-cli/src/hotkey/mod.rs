//! Hotkey, macro integration, and OSD subsystem (WP4).
//!
//! Architecture:
//! - Event ingestion (read-only Linux `evdev` reader threads, or single-shot
//!   triggers from KDE/GNOME shortcuts, `keyd`, or `kanata`) is completely
//!   decoupled from `clevod`'s hardware polling loop.
//! - Matched chords are pushed via a bounded non-blocking channel (`try_send`)
//!   to a dedicated action worker thread, so a slow PolicyKit prompt or desktop
//!   notification can never stall keyboard input reading.
//! - OSD popups use XDG `org.freedesktop.Notifications` and degrade cleanly to
//!   plain log output in headless sessions.

pub mod actions;
pub mod config;
pub mod evdev;

use std::fs::{self, File};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::mpsc::{self, TrySendError};
use std::thread;
use std::time::Duration;

use crate::dbus::DbusClient;
use crate::osd::{OsdClient, OsdMessage, OsdOutcome};
use crate::{CliError, HotkeyCommand};

use self::actions::{execute_action, ActionState, DbusHotkeyBackend, HotkeyAction, ACTION_CATALOG};
use self::config::{CompiledBinding, HotkeyConfig};
use self::evdev::{
    discover_keyboard_devices, process_event_stream, select_devices, ChordTracker, KeyChord,
};

const ACTION_QUEUE_CAPACITY: usize = 8;

/// Handle hotkey sub-commands that do not require an active `clevod` D-Bus connection.
pub fn run_local(command: &HotkeyCommand, out: &mut dyn Write) -> Result<bool, CliError> {
    match command {
        HotkeyCommand::List => {
            writeln!(out, "Supported hotkey actions:")?;
            for doc in ACTION_CATALOG {
                let gate = if doc.writes_hardware {
                    "write (--apply)"
                } else {
                    "read/session"
                };
                writeln!(out, "  {:<22} [{:<15}] {}", doc.name, gate, doc.description)?;
            }
            Ok(true)
        }
        HotkeyCommand::Devices => {
            if !cfg!(target_os = "linux") {
                return Err(CliError::Invalid(
                    "evdev device discovery is only supported on Linux".into(),
                ));
            }
            let devices = discover_keyboard_devices(Path::new("/"))?;
            if devices.is_empty() {
                writeln!(out, "No candidate keyboard/hotkey evdev devices found.")?;
            } else {
                for dev in &devices {
                    let readable = File::open(&dev.event_path).is_ok();
                    writeln!(
                        out,
                        "{:<22} readable={:<5} name={}",
                        dev.event_path.display(),
                        readable,
                        dev.name
                    )?;
                }
            }
            Ok(true)
        }
        HotkeyCommand::InitConfig { config, force } => {
            if config.exists() && !*force {
                return Err(CliError::Invalid(format!(
                    "{} already exists; pass --force to overwrite",
                    config.display()
                )));
            }
            if let Some(parent) = config.parent() {
                if !parent.as_os_str().is_empty() {
                    fs::create_dir_all(parent)?;
                }
            }
            fs::write(config, config::default_template())?;
            writeln!(
                out,
                "wrote default hotkey configuration to {}",
                config.display()
            )?;
            Ok(true)
        }
        HotkeyCommand::Validate { config } => {
            let cfg = config::load(config).map_err(CliError::Invalid)?;
            let compiled = config::validate(&cfg).map_err(CliError::Invalid)?;
            writeln!(
                out,
                "valid hotkey config: {} (schema v{}, {} bindings, osd={}, debounce={}ms)",
                config.display(),
                cfg.schema_version,
                compiled.len(),
                cfg.osd,
                cfg.debounce_ms
            )?;
            Ok(true)
        }
        HotkeyCommand::Notify {
            summary,
            body,
            icon,
            timeout_ms,
        } => {
            let mut osd = OsdClient::new();
            let message = OsdMessage::new(summary, body, icon).with_timeout_ms(*timeout_ms);
            match osd.notify(&message) {
                OsdOutcome::Delivered { id } => {
                    writeln!(out, "osd delivered (id={id}): {summary}")?;
                }
                OsdOutcome::Unavailable { reason } => {
                    writeln!(
                        out,
                        "osd fallback (log only): {summary} — {body} ({reason})"
                    )?;
                }
            }
            Ok(true)
        }
        HotkeyCommand::Trigger { .. } | HotkeyCommand::Watch { .. } => Ok(false),
    }
}

/// Handle hotkey sub-commands that dispatch actions through `clevod` over D-Bus.
pub fn run_dbus(
    client: &DbusClient,
    command: &HotkeyCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        HotkeyCommand::Trigger {
            action,
            apply,
            osd,
            osd_timeout_ms,
        } => {
            let parsed: HotkeyAction = action.parse().map_err(CliError::Invalid)?;
            let backend = DbusHotkeyBackend::new(client);
            let mut state = ActionState::default();
            let outcome = execute_action(&backend, &parsed, *apply, &mut state, *osd_timeout_ms)
                .map_err(CliError::Invalid)?;
            writeln!(out, "{}", outcome.text)?;
            if *osd {
                let mut client = OsdClient::new();
                if let OsdOutcome::Unavailable { reason } = client.notify(&outcome.osd) {
                    writeln!(out, "osd fallback (log only): {reason}")?;
                }
            }
            Ok(())
        }
        HotkeyCommand::Watch {
            config,
            devices,
            apply,
            no_osd,
        } => run_watch(client, config, devices, *apply, !*no_osd, out),
        _ => {
            run_local(command, out)?;
            Ok(())
        }
    }
}

fn load_or_default_config(path: &Path) -> Result<(HotkeyConfig, Vec<CompiledBinding>), CliError> {
    let cfg = if path.exists() {
        config::load(path).map_err(CliError::Invalid)?
    } else {
        HotkeyConfig::default()
    };
    let compiled = config::validate(&cfg).map_err(CliError::Invalid)?;
    Ok((cfg, compiled))
}

#[derive(Debug, Clone)]
struct QueuedTrigger {
    chord: KeyChord,
    action: HotkeyAction,
}

fn run_watch(
    client: &DbusClient,
    config_path: &Path,
    cli_devices: &[String],
    apply: bool,
    enable_osd: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    if !cfg!(target_os = "linux") {
        return Err(CliError::Invalid(
            "evdev hotkey watching is only supported on Linux".into(),
        ));
    }
    let (cfg, compiled) = load_or_default_config(config_path)?;
    if compiled.is_empty() {
        return Err(CliError::Invalid(format!(
            "no hotkey bindings configured in {}",
            config_path.display()
        )));
    }
    let filters = if cli_devices.is_empty() {
        &cfg.devices
    } else {
        cli_devices
    };
    let discovered = discover_keyboard_devices(Path::new("/"))?;
    let selected = select_devices(&discovered, filters);
    if selected.is_empty() {
        return Err(CliError::Invalid(
            "no matching keyboard/hotkey evdev devices found; run `clevo-cc hotkey devices`".into(),
        ));
    }

    let mut opened: Vec<(String, PathBuf, File)> = Vec::new();
    for (name, path) in &selected {
        match File::open(path) {
            Ok(file) => opened.push((name.clone(), path.clone(), file)),
            Err(error) => {
                writeln!(
                    out,
                    "skipping unreadable input device {} ({name}): {error}",
                    path.display()
                )?;
            }
        }
    }
    if opened.is_empty() {
        return Err(CliError::Invalid(
            "none of the selected /dev/input/event* devices are readable; add your user to the `input` group, or bind desktop/keyd shortcuts to `clevo-cc --transport dbus hotkey trigger ...`".into(),
        ));
    }

    let osd_active = enable_osd && cfg.osd;
    writeln!(
        out,
        "clevo-cc hotkey watch started ({} devices, {} bindings, apply={}, osd={})",
        opened.len(),
        compiled.len(),
        apply,
        osd_active
    )?;
    for (name, path, _) in &opened {
        writeln!(out, "  listening: {} ({name})", path.display())?;
    }
    out.flush()?;

    // Bounded channel ensures input-reading threads never block on PolicyKit or D-Bus.
    let (tx, rx) = mpsc::sync_channel::<QueuedTrigger>(ACTION_QUEUE_CAPACITY);
    let debounce = Duration::from_millis(cfg.debounce_ms);
    let chords: Vec<KeyChord> = compiled.iter().map(|b| b.chord).collect();

    for (name, path, mut file) in opened {
        let tx = tx.clone();
        let bindings = compiled.clone();
        let chords = chords.clone();
        thread::Builder::new()
            .name(format!(
                "evdev-{}",
                path.file_name().and_then(|s| s.to_str()).unwrap_or("input")
            ))
            .spawn(move || {
                let mut tracker = ChordTracker::new(chords, debounce);
                let result = process_event_stream(&mut file, &mut tracker, |index| {
                    let binding = &bindings[index];
                    let trigger = QueuedTrigger {
                        chord: binding.chord,
                        action: binding.action.clone(),
                    };
                    if let Err(TrySendError::Full(_)) = tx.try_send(trigger) {
                        eprintln!(
                            "warning: hotkey action queue full; dropped {} -> {}",
                            binding.chord, binding.action
                        );
                    }
                });
                if let Err(error) = result {
                    eprintln!(
                        "warning: input listener stopped for {} ({name}): {error}",
                        path.display()
                    );
                }
            })?;
    }
    drop(tx);

    // Worker loop executes queued actions synchronously on this thread, isolated from readers.
    let backend = DbusHotkeyBackend::new(client);
    let mut state = ActionState::default();
    let mut osd = OsdClient::new();

    for trigger in rx {
        match execute_action(
            &backend,
            &trigger.action,
            apply,
            &mut state,
            cfg.osd_timeout_ms,
        ) {
            Ok(outcome) => {
                writeln!(out, "[{}] {}", trigger.chord, outcome.text)?;
                if osd_active {
                    if let OsdOutcome::Unavailable { reason } = osd.notify(&outcome.osd) {
                        writeln!(out, "[{}] osd fallback (log only): {reason}", trigger.chord)?;
                    }
                }
            }
            Err(error) => {
                writeln!(
                    out,
                    "[{}] action {} failed: {error}",
                    trigger.chord, trigger.action
                )?;
                if osd_active {
                    let err_osd = OsdMessage::new("Clevo Hotkey Error", error, "dialog-warning")
                        .with_timeout_ms(cfg.osd_timeout_ms);
                    let _ = osd.notify(&err_osd);
                }
            }
        }
        out.flush()?;
    }

    Ok(())
}
