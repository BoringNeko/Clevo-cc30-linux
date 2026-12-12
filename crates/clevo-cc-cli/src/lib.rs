//! Scriptable CLI for the Clevo control center.
//!
//! Safety rules enforced here:
//!
//! * The default transport is the offline [`MockTransport`]. The `acpi-call`
//!   backend supports read-only queries.
//! * Every write command is a **dry run** unless `--apply` is passed; even then
//!   the transport's own verification gate (e.g. `allow_write`) still applies.
//! * Hardware commands go through [`Transport`]. Doctor also reads system
//!   metadata and checks permissions without changing settings.
//!
//! The CLI is structured as a library (`run`) plus a thin `main`, so command
//! dispatch can be tested against a mock transport without spawning a process.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod commands;
pub mod dbus;
pub mod doctor;
pub mod hotkey;
pub mod osd;
pub mod snapshot;

use std::path::PathBuf;

use clap::{Parser, Subcommand};

use clevo_transport::{MockTransport, Transport};

/// Top-level CLI definition.
#[derive(Debug, Parser)]
#[command(
    name = "clevo-cc",
    version,
    about = "Clevo control center (read-only by default)"
)]
pub struct Cli {
    /// Which transport backend to use.
    #[arg(long, value_enum, default_value_t = TransportChoice::Mock, global = true)]
    pub transport: TransportChoice,

    /// Fixture file used by the mock transport.
    #[arg(long, global = true)]
    pub fixture: Option<PathBuf>,

    /// Talk to `clevod` on the per-user session bus instead of the system bus.
    ///
    /// Use this together with a daemon started with `--session-bus` (for
    /// offline/testing): `dbus-run-session -- clevo-cc --transport dbus
    /// --dbus-session fan status`.
    #[arg(long, global = true)]
    pub dbus_session: bool,

    /// The sub-command to run.
    #[command(subcommand)]
    pub command: Commands,
}

/// Selectable transport backends.
#[derive(Debug, Clone, Copy, PartialEq, Eq, clap::ValueEnum)]
pub enum TransportChoice {
    /// Replay recorded fixtures; never touches hardware.
    Mock,
    /// Linux `/proc/acpi/call` (read-only fan and GCMD capability queries).
    AcpiCall,
    /// Kernel `clevo-cc` driver sysfs/hwmon (read/write; no `acpi_call`).
    Driver,
    /// Talk to the `clevod` daemon over D-Bus (no direct hardware access).
    Dbus,
}

/// Available sub-commands.
#[derive(Debug, Subcommand)]
pub enum Commands {
    /// Diagnose hardware, services, permissions and configuration without changes.
    Doctor {
        /// Daemon configuration file to validate (match clevod's --config).
        #[arg(long, default_value_os_t = clevod::config::default_path())]
        config: PathBuf,
        /// Print a machine-readable diagnostic report.
        #[arg(long)]
        json: bool,
    },
    /// Print capabilities from AppSettings page 7 or read-only GCMD queries.
    Capabilities,
    /// Fan-related operations.
    #[command(subcommand)]
    Fan(FanCommand),
    /// Performance-profile operations.
    #[command(subcommand)]
    Profile(ProfileCommand),
    /// Battery state and standard or native charge thresholds.
    #[command(subcommand)]
    Power(PowerCommand),
    /// Graphics MUX status and reboot-applied mode switching.
    #[command(subcommand)]
    Mux(MuxCommand),
    /// Daemon TOML configuration validation, export and import.
    #[command(subcommand)]
    Config(ConfigCommand),
    /// Hotkey actions, evdev listener, keyd/kanata triggers and XDG OSD notifications.
    #[command(subcommand)]
    Hotkey(HotkeyCommand),
}

/// Hotkey, macro integration and desktop OSD sub-commands.
#[derive(Debug, Subcommand)]
pub enum HotkeyCommand {
    /// List all supported hotkey action names and safety gates.
    List,
    /// Discover candidate Linux keyboard/hotkey evdev devices and check readability.
    Devices,
    /// Write a documented starter `hotkeys.toml` configuration file.
    InitConfig {
        /// Destination path (defaults to `$XDG_CONFIG_HOME/clevo-cc/hotkeys.toml`).
        #[arg(long, default_value_os_t = crate::hotkey::config::default_path())]
        config: PathBuf,
        /// Overwrite an existing configuration file.
        #[arg(long)]
        force: bool,
    },
    /// Validate a `hotkeys.toml` file without starting a listener or touching hardware.
    Validate {
        /// Configuration file path.
        #[arg(long, default_value_os_t = crate::hotkey::config::default_path())]
        config: PathBuf,
    },
    /// Send a test XDG desktop OSD notification (gracefully logs when headless).
    Notify {
        /// Notification summary title.
        #[arg(long)]
        summary: String,
        /// Notification detail body.
        #[arg(long, default_value = "")]
        body: String,
        /// Freedesktop icon name.
        #[arg(long, default_value = "preferences-system")]
        icon: String,
        /// Auto-dismiss timeout in milliseconds.
        #[arg(long, default_value_t = crate::hotkey::config::DEFAULT_OSD_TIMEOUT_MS)]
        timeout_ms: i32,
    },
    /// Execute a single hotkey action through `clevod` (ideal for KDE/GNOME/keyd/kanata).
    Trigger {
        /// Action name (run `clevo-cc hotkey list` for supported actions).
        action: String,
        /// Apply hardware writes after PolicyKit authorization; otherwise dry run.
        #[arg(long)]
        apply: bool,
        /// Emit an XDG desktop OSD notification (gracefully falls back to log if headless).
        #[arg(long)]
        osd: bool,
        /// OSD auto-dismiss timeout in milliseconds.
        #[arg(long, default_value_t = crate::hotkey::config::DEFAULT_OSD_TIMEOUT_MS)]
        osd_timeout_ms: i32,
    },
    /// Run a non-blocking read-only evdev hotkey listener backed by `clevod` over D-Bus.
    Watch {
        /// Hotkey configuration file path (falls back to built-in defaults if absent).
        #[arg(long, default_value_os_t = crate::hotkey::config::default_path())]
        config: PathBuf,
        /// Optional `/dev/input/eventX` path or device-name substring filter (repeatable).
        #[arg(long = "device")]
        devices: Vec<String>,
        /// Apply hardware writes after PolicyKit authorization; otherwise dry run.
        #[arg(long)]
        apply: bool,
        /// Disable XDG OSD notifications even if enabled in `hotkeys.toml`.
        #[arg(long)]
        no_osd: bool,
    },
}

/// Graphics MUX operations; switching requires D-Bus and explicit `--apply`.
#[derive(Debug, Subcommand)]
pub enum MuxCommand {
    /// Read the active boot mode, supported modes and any pending reboot target.
    Status {
        /// Print machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Submit a graphics MUX mode for the next reboot (`integrated`, `discrete` or `hybrid`).
    Set {
        /// Target graphics mode (`integrated`, `discrete` or `hybrid`).
        mode: String,
        /// Apply the switch after PolicyKit authorization; otherwise dry run.
        #[arg(long)]
        apply: bool,
    },
}

/// Local TOML configuration validation, export and import.
#[derive(Debug, Subcommand)]
pub enum ConfigCommand {
    /// Validate a daemon TOML configuration file without modifying it.
    Validate {
        /// Configuration file path.
        #[arg(long, default_value_os_t = clevod::config::default_path())]
        config: PathBuf,
    },
    /// Export a normalized TOML configuration to stdout or a file.
    Export {
        /// Source configuration file path.
        #[arg(long, default_value_os_t = clevod::config::default_path())]
        config: PathBuf,
        /// Write exported TOML to this file instead of stdout.
        #[arg(long)]
        output: Option<PathBuf>,
    },
    /// Validate and import a TOML configuration file into `--config`.
    Import {
        /// Source TOML file to import.
        file: PathBuf,
        /// Target daemon configuration file path.
        #[arg(long, default_value_os_t = clevod::config::default_path())]
        config: PathBuf,
        /// Atomically write the validated configuration to `--config` (otherwise dry run).
        #[arg(long)]
        apply: bool,
    },
}

/// Battery operations; charge writes require D-Bus and explicit --apply.
#[derive(Debug, Subcommand)]
pub enum PowerCommand {
    /// Read batteries, external supply and desktop power-profile state.
    Status {
        /// Print the complete machine-readable snapshot.
        #[arg(long)]
        json: bool,
    },
    /// Set supported battery charging thresholds through clevod.
    SetThresholds {
        /// Kernel battery name, for example BAT0.
        battery: String,
        /// Start threshold, if supported (otherwise leave unchanged).
        #[arg(long)]
        start: Option<u8>,
        /// Stop threshold in 1..=100.
        #[arg(long)]
        end: u8,
        /// Enable or disable native FlexiCharger (standard drivers omit this).
        #[arg(long, action = clap::ArgAction::Set)]
        enabled: Option<bool>,
        /// Apply the change after PolicyKit authorization; otherwise dry run.
        #[arg(long)]
        apply: bool,
    },
}

/// Fan sub-commands.
#[derive(Debug, Subcommand)]
pub enum FanCommand {
    /// Print current fan speeds, duty and raw temperatures.
    Status,
    /// Print the configured fan curve.
    Curve,
    /// Continuously refresh the fan status until interrupted.
    Watch {
        /// Refresh interval in milliseconds.
        #[arg(long, default_value_t = 1000)]
        interval_ms: u64,
        /// Number of samples to print, then exit (`0` = run until interrupted).
        #[arg(long, default_value_t = 0)]
        count: u64,
        /// Print one sample as machine-readable JSON.
        #[arg(long)]
        json: bool,
    },
    /// Set the fan mode (`121/1`).
    SetMode {
        /// `auto`, `quiet`, `maxq`, `max` or `custom`.
        mode: String,
        /// Actually perform the write (otherwise dry run).
        #[arg(long)]
        apply: bool,
    },
    /// Write a custom four-point fan curve (command `14`) and select `custom`.
    ///
    /// The curve is given as four `temp,duty` pairs per fan. Fans may be
    /// omitted; `gpu2` defaults to a flat zero curve on two-fan machines.
    SetCurve {
        /// CPU curve, e.g. `40,25 60,36 80,53 100,100`.
        #[arg(long)]
        cpu: String,
        /// GPU1 curve; defaults to the CPU curve.
        #[arg(long)]
        gpu1: Option<String>,
        /// GPU2 curve; defaults to a flat zero curve.
        #[arg(long)]
        gpu2: Option<String>,
        /// Actually perform the write (otherwise dry run).
        #[arg(long)]
        apply: bool,
    },
}

/// Performance-profile sub-commands.
#[derive(Debug, Subcommand)]
pub enum ProfileCommand {
    /// List available performance modes.
    List,
    /// Set the performance mode (`121/25`).
    Set {
        /// Numeric mode value (`0..=3`, or `66` / `0x42` for EC Mode 4), validated against capabilities.
        value: u8,
        /// Actually perform the write (otherwise dry run).
        #[arg(long)]
        apply: bool,
    },
}

/// Errors surfaced by the CLI.
#[derive(Debug)]
pub enum CliError {
    /// Fixture loading or parsing failed.
    Fixture(String),
    /// The requested transport is not available yet.
    TransportUnavailable(String),
    /// An operation failed at the transport layer.
    Transport(clevo_transport::TransportError),
    /// A response could not be decoded.
    Protocol(clevo_proto::ProtoError),
    /// Writing command output failed.
    Io(std::io::Error),
    /// The user asked for something invalid (bad mode, unsupported profile).
    Invalid(String),
    /// The daemon (D-Bus backend) returned an error.
    Dbus(crate::dbus::DbusError),
}

impl std::fmt::Display for CliError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Fixture(msg) => write!(f, "fixture error: {msg}"),
            Self::TransportUnavailable(msg) => write!(f, "transport unavailable: {msg}"),
            Self::Transport(err) => write!(f, "transport error: {err}"),
            Self::Protocol(err) => write!(f, "protocol error: {err}"),
            Self::Io(err) => write!(f, "i/o error: {err}"),
            Self::Invalid(msg) => write!(f, "{msg}"),
            Self::Dbus(err) => write!(f, "{err}"),
        }
    }
}

impl std::error::Error for CliError {}

impl From<clevo_transport::TransportError> for CliError {
    fn from(value: clevo_transport::TransportError) -> Self {
        Self::Transport(value)
    }
}

impl From<clevo_proto::ProtoError> for CliError {
    fn from(value: clevo_proto::ProtoError) -> Self {
        Self::Protocol(value)
    }
}

impl From<std::io::Error> for CliError {
    fn from(value: std::io::Error) -> Self {
        Self::Io(value)
    }
}

impl From<crate::dbus::DbusError> for CliError {
    fn from(value: crate::dbus::DbusError) -> Self {
        Self::Dbus(value)
    }
}

/// Build the transport selected by `cli`, or fail for unimplemented backends.
pub fn build_transport(cli: &Cli) -> Result<Box<dyn Transport>, CliError> {
    match cli.transport {
        TransportChoice::Mock => {
            let text = match &cli.fixture {
                Some(path) => std::fs::read_to_string(path)
                    .map_err(|e| CliError::Fixture(format!("{}: {e}", path.display())))?,
                None => String::new(),
            };
            let mock = MockTransport::from_fixture_str(&text).map_err(|e| {
                CliError::Fixture(format!(
                    "{}: {e}",
                    cli.fixture
                        .as_ref()
                        .map_or("<empty>", |p| { p.to_str().unwrap_or("<fixture>") })
                ))
            })?;
            Ok(Box::new(mock))
        }
        TransportChoice::AcpiCall => Ok(Box::new(clevo_transport::AcpiCallTransport::new())),
        TransportChoice::Driver => Ok(Box::new(clevo_transport::DriverTransport::new())),
        TransportChoice::Dbus => Err(CliError::TransportUnavailable(
            "the dbus backend is handled separately from raw transports".into(),
        )),
    }
}
