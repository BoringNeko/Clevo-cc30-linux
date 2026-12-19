//! Best-effort, read-only diagnostics. A failed probe never hides later checks.

use std::fs;
use std::io::{self, Write};
use std::path::{Path, PathBuf};

use clevo_transport::{Transport, TransportKind};
use serde::Serialize;

use crate::dbus::DbusClient;
use crate::{commands, Cli, CliError, Commands, TransportChoice};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
enum Status {
    Pass,
    Warn,
    Fail,
    Skip,
}

#[cfg(all(test, target_os = "linux"))]
mod tests;

#[derive(Debug, Serialize)]
struct Check {
    id: String,
    status: Status,
    detail: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    suggestion: Option<String>,
}

#[derive(Default, Serialize)]
struct Summary {
    pass: usize,
    warn: usize,
    fail: usize,
    skip: usize,
}

#[derive(Serialize)]
struct Report {
    report_version: u8,
    transport: String,
    os: &'static str,
    arch: &'static str,
    changes_made: bool,
    checks: Vec<Check>,
}

impl Report {
    fn new(transport: impl Into<String>) -> Self {
        Self {
            report_version: 1,
            transport: transport.into(),
            os: std::env::consts::OS,
            arch: std::env::consts::ARCH,
            changes_made: false,
            checks: Vec::new(),
        }
    }

    fn add(
        &mut self,
        id: impl Into<String>,
        status: Status,
        detail: impl Into<String>,
        suggestion: &str,
    ) {
        self.checks.push(Check {
            id: id.into(),
            status,
            detail: detail.into(),
            suggestion: (!suggestion.is_empty()).then(|| suggestion.into()),
        });
    }

    fn summary(&self) -> Summary {
        let mut summary = Summary::default();
        for check in &self.checks {
            match check.status {
                Status::Pass => summary.pass += 1,
                Status::Warn => summary.warn += 1,
                Status::Fail => summary.fail += 1,
                Status::Skip => summary.skip += 1,
            }
        }
        summary
    }

    fn write(&self, json: bool, out: &mut dyn Write) -> Result<bool, CliError> {
        let summary = self.summary();
        if json {
            let mut value = serde_json::to_value(self).map_err(io::Error::other)?;
            value["summary"] = serde_json::to_value(&summary).map_err(io::Error::other)?;
            serde_json::to_writer_pretty(&mut *out, &value).map_err(io::Error::other)?;
            writeln!(out)?;
        } else {
            writeln!(out, "clevo-cc doctor")?;
            writeln!(out, "transport    : {}", self.transport)?;
            writeln!(out, "os / arch    : {} / {}", self.os, self.arch)?;
            for check in &self.checks {
                writeln!(out, "[{:?}] {}: {}", check.status, check.id, check.detail)?;
                if let Some(suggestion) = &check.suggestion {
                    writeln!(out, "  suggestion: {suggestion}")?;
                }
            }
            writeln!(
                out,
                "summary: {} pass, {} warn, {} fail, {} skip",
                summary.pass, summary.warn, summary.fail, summary.skip
            )?;
            writeln!(out, "no changes were made.")?;
        }
        Ok(summary.fail == 0)
    }
}

/// Run diagnostics before normal command dispatch. Returns false for failures;
/// warnings and optional unsupported features do not produce a failure exit.
pub fn run(cli: &Cli, out: &mut dyn Write) -> Result<bool, CliError> {
    let Commands::Doctor { config, json } = &cli.command else {
        return Err(CliError::Invalid("expected doctor command".into()));
    };
    let mut report = Report::new(format!("{:?}", cli.transport));
    if cli.transport == TransportChoice::Mock {
        report.add(
            "system",
            Status::Skip,
            "offline mock: host hardware, services and configuration are not probed",
            "Use --transport dbus doctor to diagnose the installed system.",
        );
    } else {
        System::new(PathBuf::from("/"), cli.transport).collect(config, &mut report);
        match DbusClient::diagnostics(cli.dbus_session) {
            Ok(client) => probe_dbus(&client, cli.transport == TransportChoice::Dbus, &mut report),
            Err(error) => report.add("dbus.connection", if cli.transport == TransportChoice::Dbus { Status::Fail } else { Status::Warn }, error.to_string(), "Check the selected bus and run: systemctl status clevod; journalctl -u clevod -b --no-pager. For a test daemon use --dbus-session."),
        }
    }
    if cli.transport != TransportChoice::Dbus {
        match crate::build_transport(cli) {
            Ok(transport) => probe_transport(transport.as_ref(), &mut report),
            Err(error) => report.add(
                "transport",
                Status::Fail,
                error.to_string(),
                "Check --fixture and its contents for the mock backend.",
            ),
        }
    }
    report.write(*json, out)
}

/// Diagnose an already constructed transport, including offline fixtures.
pub fn run_transport(transport: &dyn Transport, out: &mut dyn Write) -> Result<(), CliError> {
    let choice = match transport.kind() {
        TransportKind::Mock => TransportChoice::Mock,
        TransportKind::Driver => TransportChoice::Driver,
        TransportKind::AcpiCall => TransportChoice::AcpiCall,
    };
    let mut report = Report::new(format!("{:?}", choice));
    if choice != TransportChoice::Mock {
        System::new(PathBuf::from("/"), choice)
            .collect(&clevod::config::default_path(), &mut report);
    }
    probe_transport(transport, &mut report);
    report.write(false, out).map(|_| ())
}

/// Diagnose an already connected daemon without performing writes or Poll.
pub fn run_connected(
    client: &DbusClient,
    config: &Path,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut report = Report::new("Dbus");
    System::new(PathBuf::from("/"), TransportChoice::Dbus).collect(config, &mut report);
    probe_dbus(client, true, &mut report);
    report.write(json, out).map(|_| ())
}

fn probe_transport(transport: &dyn Transport, report: &mut Report) {
    report.add(
        "transport",
        Status::Pass,
        format!(
            "{:?}; writable API={} (actual permissions are checked separately)",
            transport.kind(),
            transport.writable()
        ),
        "",
    );
    if transport.kind() == TransportKind::Mock {
        report.add(
            "fixture",
            Status::Pass,
            "fixture parsed; writes refused; no hardware queries",
            "",
        );
        return;
    }
    let advice = "Check driver/module permissions; inspect journalctl -k -b for ACPI/_DSM errors. Do not bypass validation with raw EC writes.";
    match commands::read_fan_status(transport) {
        Ok(_) => report.add(
            "hardware.fan_status",
            Status::Pass,
            "command 12 returned a valid fan status",
            "",
        ),
        Err(error) => report.add(
            "hardware.fan_status",
            Status::Fail,
            error.to_string(),
            advice,
        ),
    }
    match commands::read_fan_curve(transport) {
        Ok(curve) => {
            report.add(
                "hardware.fan_curve",
                Status::Pass,
                format!(
                    "command 13: fan_count={}, kb_type={}",
                    curve.fan_count, curve.kb_type
                ),
                "",
            );
            if matches!(curve.kb_type, 6 | 22)
                && report
                    .checks
                    .iter()
                    .any(|check| check.id == "keyboard.rgb15" && check.status != Status::Pass)
            {
                report.add("hardware.keyboard", Status::Warn, format!("firmware advertises RGB15 (kb_type={}) but keyboard_rgb is missing", curve.kb_type), "Check the loaded driver version and reload the matching module; inspect journalctl -k -b.");
            }
        }
        Err(error) => report.add(
            "hardware.fan_curve",
            Status::Fail,
            error.to_string(),
            advice,
        ),
    }
    match transport.read_capabilities() {
        Ok(caps) => report.add(
            "hardware.capabilities",
            Status::Pass,
            format!(
                "source={}; supported performance modes={:?}",
                if caps.gcmd.is_some() {
                    "GCMD"
                } else {
                    "AppSettings page 7"
                },
                caps.power_modes
            ),
            "",
        ),
        Err(error) => report.add(
            "hardware.capabilities",
            Status::Fail,
            error.to_string(),
            advice,
        ),
    }
}

fn probe_dbus(client: &DbusClient, selected: bool, report: &mut Report) {
    let missing = if selected { Status::Fail } else { Status::Warn };
    report.add(
        "dbus.connection",
        Status::Pass,
        "selected bus connected",
        "",
    );
    let client = match client.diagnostic_service() {
        Ok(Some(instance)) => {
            report.add(
                "dbus.service",
                Status::Pass,
                "org.clevo.CC owns its bus name; no service activation requested",
                "",
            );
            instance
        }
        Ok(None) => {
            report.add("dbus.service", missing, "org.clevo.CC has no owner on the selected bus", "Run systemctl status clevod and journalctl -u clevod -b --no-pager; start the installed service with sudo systemctl enable --now clevod. For a test daemon check --session-bus and --dbus-session.");
            return;
        }
        Err(error) => {
            report.add(
                "dbus.service",
                missing,
                error.to_string(),
                "Check D-Bus availability and policy; inspect journalctl -u clevod -b --no-pager.",
            );
            return;
        }
    };
    if !selected {
        return;
    }
    match client.status() {
        Ok(status) => {
            report.add(
                "daemon.status",
                Status::Pass,
                format!(
                    "writable={}, curve_writable={}, fan_count={}, fan_mode={}, perf_mode={}",
                    status.writable,
                    status.curve_writable,
                    status.fan_count,
                    status.fan_mode,
                    status.perf_mode
                ),
                "",
            );
            report.add("daemon.telemetry", if status.freshness == "fresh" { Status::Pass } else { Status::Warn }, format!("fan cache freshness={}; doctor does not call Poll", status.freshness), if status.freshness == "fresh" { "" } else { "Inspect journalctl -u clevod -b for polling errors; an unknown cache may indicate polling is disabled." });
        }
        Err(error) => report.add(
            "daemon.status",
            Status::Fail,
            error.to_string(),
            "Check that CLI and daemon versions match; inspect journalctl -u clevod -b --no-pager.",
        ),
    }
    match client.get_capabilities() {
        Ok(caps) => report.add("daemon.capabilities", Status::Pass, format!("source={}; supported performance modes={:?}", if caps.gcmd.is_some() { "GCMD" } else { "AppSettings page 7" }, caps.power_modes), ""),
        Err(error) => report.add("daemon.capabilities", Status::Fail, error.to_string(), "Inspect journalctl -u clevod -b and journalctl -k -b for GCMD/_DSM errors; rebuild and reload the matching driver if necessary."),
    }
    match client.keyboard_available() {
        Ok(true) => report.add("daemon.keyboard", Status::Pass, "daemon reports an available keyboard RGB backend", ""),
        Ok(false) => match client.keyboard_firmware_type() {
            Ok(6 | 22) => report.add("daemon.keyboard", Status::Warn, "firmware advertises RGB15 but the daemon has no available backend", "Check keyboard_rgb and the loaded driver version; restart clevod after replacing the module."),
            Ok(kind) => report.add("daemon.keyboard", Status::Skip, format!("no keyboard RGB backend; firmware kb_type={kind}"), ""),
            Err(error) => report.add("daemon.keyboard", Status::Warn, error.to_string(), "Check CLI/daemon versions."),
        },
        Err(error) => report.add("daemon.keyboard", Status::Warn, error.to_string(), "Check CLI/daemon versions."),
    }
    match client.mux_status() {
        Ok(mux) => report.add("daemon.mux", Status::Pass, format_mux_status(mux), ""),
        Err(error) if error.is_not_supported() => report.add(
            "daemon.mux",
            Status::Skip,
            "graphics MUX is not supported by the active daemon backend",
            "",
        ),
        Err(error) => report.add(
            "daemon.mux",
            Status::Warn,
            error.to_string(),
            "Check CLI/daemon versions and inspect journalctl -u clevod -b --no-pager.",
        ),
    }
    match client.power() {
        Ok(power) if !power.available => report.add(
            "daemon.power",
            Status::Skip,
            "power subsystem is not enabled on this daemon instance",
            "",
        ),
        Ok(power) => {
            let status = if power.errors.is_empty() {
                Status::Pass
            } else {
                Status::Warn
            };
            let suggestion = if power.errors.is_empty() {
                ""
            } else {
                "Inspect `clevo-cc --transport dbus power status --json` and journalctl -u clevod -b for power read errors."
            };
            report.add(
                "daemon.power",
                status,
                format_daemon_power(&power),
                suggestion,
            );
        }
        Err(error) => report.add(
            "daemon.power",
            Status::Warn,
            error.to_string(),
            "Check CLI/daemon versions and inspect journalctl -u clevod -b --no-pager.",
        ),
    }
}

fn parse_lockdown_mode(text: &str) -> Option<&str> {
    text.split_whitespace().find_map(|token| {
        token
            .strip_prefix('[')
            .and_then(|rest| rest.strip_suffix(']'))
            .filter(|mode| !mode.is_empty())
    })
}

fn format_mux_status(mux: clevo_transport::MuxStatus) -> String {
    let current = clevo_transport::MuxMode::from_u8(mux.current_mode)
        .map_or("unknown", clevo_transport::MuxMode::as_str);
    let supported = mux
        .supported_modes()
        .into_iter()
        .map(clevo_transport::MuxMode::as_str)
        .collect::<Vec<_>>()
        .join(", ");
    let requested = if mux.requested_mode == 0 {
        "none (0)".to_string()
    } else {
        let name = clevo_transport::MuxMode::from_u8(mux.requested_mode)
            .map_or("unknown", clevo_transport::MuxMode::as_str);
        format!("{name} ({})", mux.requested_mode)
    };
    format!(
        "current={current} ({}), supported=0x{:02x} [{supported}], requested={requested}",
        mux.current_mode, mux.supported_mask
    )
}

fn format_daemon_power(power: &clevod::power::PowerSnapshot) -> String {
    let batteries = if power.batteries.is_empty() {
        "none".to_string()
    } else {
        power
            .batteries
            .iter()
            .map(|battery| {
                let backend = battery
                    .charge_control
                    .as_ref()
                    .map(|control| control.backend.as_str())
                    .unwrap_or(if battery.end_supported {
                        "standard"
                    } else {
                        "none"
                    });
                let window = match battery.thresholds {
                    Some(thresholds) => {
                        let mut parts = Vec::new();
                        if let Some(enabled) = thresholds.enabled {
                            parts.push(format!("enabled={enabled}"));
                        }
                        match thresholds.start {
                            Some(start) => parts.push(format!("{start}-{}%", thresholds.end)),
                            None => parts.push(format!("end={}%", thresholds.end)),
                        }
                        format!(" ({})", parts.join(", "))
                    }
                    None => String::new(),
                };
                format!("{}: {backend}{window}", battery.name)
            })
            .collect::<Vec<_>>()
            .join("; ")
    };
    let profile = &power.platform_profile;
    let profile_text = format!(
        "current={}, driver={}, choices=[{}]",
        profile.current.as_deref().unwrap_or("unknown"),
        profile.driver.as_deref().unwrap_or("unknown"),
        profile.choices.join(", ")
    );
    if power.errors.is_empty() {
        format!("batteries=[{batteries}]; platform_profile=({profile_text})")
    } else {
        format!(
            "batteries=[{batteries}]; platform_profile=({profile_text}); errors={:?}",
            power.errors
        )
    }
}

struct VerifiedModel {
    name: &'static str,
    sys_vendor: &'static str,
    product_name: &'static str,
    board_name: &'static str,
    verified_bios: &'static str,
    features: &'static str,
}

/// Models whose ACPI CLV0001 / `_DSM` offsets and write paths have been
/// hardware-verified (Tier A in `docs/support-matrix.md`).
/// Keep DMI match fields aligned with `clevo_cc_mux_write_dmi` in
/// `kernel/clevo-cc/clevo-cc.c`.
const VERIFIED_TIER_A_MODELS: &[VerifiedModel] = &[VerifiedModel {
    name: "COLORFUL P15 23 (Clevo V25xRNx)",
    sys_vendor: "COLORFUL",
    product_name: "P15 23",
    board_name: "P15 23",
    verified_bios: "1.07.04COLO2, 1.07.09COLO1",
    features: "fan/curve, perf/mode4, RGB15, FlexiCharger, platform_profile, MUX",
}];

struct System {
    root: PathBuf,
    choice: TransportChoice,
}

impl System {
    fn new(root: PathBuf, choice: TransportChoice) -> Self {
        Self { root, choice }
    }

    fn path(&self, path: impl AsRef<Path>) -> PathBuf {
        let path = path.as_ref();
        if self.root == Path::new("/") {
            path.to_path_buf()
        } else {
            self.root.join(path.strip_prefix("/").unwrap_or(path))
        }
    }

    fn read(
        &self,
        report: &mut Report,
        id: &str,
        path: &str,
        missing: Status,
        suggestion: &str,
    ) -> Option<String> {
        match fs::read_to_string(self.path(path)) {
            Ok(text) if !text.trim().is_empty() => {
                let text = text.trim().to_string();
                report.add(id, Status::Pass, format!("{path}: {text}"), "");
                Some(text)
            }
            Ok(_) => {
                report.add(id, Status::Warn, format!("{path}: empty"), suggestion);
                None
            }
            Err(error) => {
                let suggestion = if error.kind() == io::ErrorKind::PermissionDenied {
                    "Access denied. Prefer --transport dbus for hardware access; check the clevo-cc group/udev rule for direct access, or run doctor with sudo when privileged read evidence is needed."
                } else {
                    suggestion
                };
                report.add(
                    id,
                    if error.kind() == io::ErrorKind::NotFound {
                        missing
                    } else if missing == Status::Fail {
                        Status::Fail
                    } else {
                        Status::Warn
                    },
                    format!("{path}: {error}"),
                    suggestion,
                );
                None
            }
        }
    }

    fn entries(&self, report: &mut Report, id: &str, path: &str) -> Vec<PathBuf> {
        match fs::read_dir(self.path(path)) {
            Ok(entries) => {
                let mut paths = Vec::new();
                for entry in entries {
                    match entry {
                        Ok(entry) => paths.push(entry.path()),
                        Err(error) => report.add(
                            id,
                            Status::Warn,
                            error.to_string(),
                            "Check directory read permissions.",
                        ),
                    }
                }
                paths.sort();
                paths
            }
            Err(error) => {
                report.add(
                    id,
                    if error.kind() == io::ErrorKind::NotFound {
                        Status::Skip
                    } else {
                        Status::Warn
                    },
                    format!("{path}: {error}"),
                    "",
                );
                Vec::new()
            }
        }
    }

    fn collect(&self, config: &Path, report: &mut Report) {
        if !cfg!(target_os = "linux") {
            report.add(
                "system",
                Status::Skip,
                "Linux system checks unavailable on this OS",
                "Run diagnostics on the target Linux machine.",
            );
            return;
        }
        self.kernel(report);
        self.lockdown(report);
        self.dmi(report);
        let required = if self.choice == TransportChoice::Driver {
            Status::Fail
        } else {
            Status::Warn
        };
        if let Some(status) = self.read(report, "acpi.device", "/sys/bus/acpi/devices/CLV0001:00/status", required, "Check CLV0001 in the firmware/DSDT and journalctl -k -b; this driver is verified only on supported Clevo models.") {
            let value = status.strip_prefix("0x").map_or_else(|| status.parse::<u32>().ok(), |hex| u32::from_str_radix(hex, 16).ok());
            if value != Some(15) {
                report.add("acpi.device_status", required, format!("_STA={status}; expected 15 (0x0f)"), "Check firmware device availability before using this driver.");
            }
        }
        for module in ["clevo_cc", "acpi_call"] {
            let present = self.path(format!("/sys/module/{module}")).is_dir();
            report.add(
                format!("module.{module}"),
                if present { Status::Pass } else { Status::Skip },
                if present {
                    "loaded"
                } else {
                    "not loaded (may be optional or built into the kernel)"
                },
                "",
            );
        }
        match fs::read_link(self.path("/sys/devices/platform/CLV0001:00/driver")) {
            Ok(path) if path.file_name().is_some_and(|name| name == "clevo-cc") => report.add("driver.binding", Status::Pass, format!("bound to {}", path.display()), ""),
            Ok(path) => report.add("driver.binding", required, format!("bound to another driver: {}", path.display()), "Inspect the platform driver binding and journalctl -k -b before changing drivers."),
            Err(error) => report.add("driver.binding", required, format!("no readable clevo-cc binding: {error}"), "Install the driver for the running kernel, check its headers/DKMS status, then inspect journalctl -k -b."),
        }
        for attr in ["fan_mode", "perf_mode"] {
            let path = format!("/sys/devices/platform/CLV0001:00/{attr}");
            self.read(
                report,
                &format!("driver.{attr}"),
                &path,
                if self.choice == TransportChoice::Driver {
                    Status::Fail
                } else {
                    Status::Skip
                },
                "Check that the current clevo-cc module is loaded; inspect journalctl -k -b.",
            );
            if self.path(&path).exists() {
                self.permission(
                    report,
                    &format!("permissions.{attr}"),
                    &self.path(&path),
                    self.choice == TransportChoice::Driver,
                );
            }
        }
        self.ec_perf_reg(report);
        let mux_status = self.mux(report);
        let hwmon = self.entries(
            report,
            "driver.hwmon",
            "/sys/devices/platform/CLV0001:00/hwmon",
        );
        for dir in &hwmon {
            if let Some(name) = dir.file_name().and_then(|name| name.to_str()) {
                self.read(
                    report,
                    "driver.fan1_input",
                    &format!("/sys/devices/platform/CLV0001:00/hwmon/{name}/fan1_input"),
                    required,
                    "Check driver hwmon registration and read permissions.",
                );
            }
        }
        if hwmon.is_empty() && self.choice == TransportChoice::Driver {
            report.add(
                "driver.fans",
                Status::Fail,
                "no driver hwmon fan inputs found",
                "Check the running driver and journalctl -k -b.",
            );
        }
        let acpi = self.path("/proc/acpi/call");
        report.add(
            "acpi_call.interface",
            if acpi.exists() {
                Status::Pass
            } else if self.choice == TransportChoice::AcpiCall {
                Status::Fail
            } else {
                Status::Skip
            },
            if acpi.exists() {
                "/proc/acpi/call available; supports read-only fan and GCMD queries"
            } else {
                "/proc/acpi/call absent; not needed by the driver/D-Bus driver backend"
            },
            if self.choice == TransportChoice::AcpiCall {
                "Install/load acpi_call for the running kernel, or use --transport dbus/driver."
            } else {
                ""
            },
        );
        if acpi.exists() && self.choice == TransportChoice::AcpiCall {
            self.permission(report, "permissions.acpi_call", &acpi, true);
        }
        self.keyboard(report);
        self.power(report);
        let parsed_config = self.installation(config, report);
        self.mux_pending(mux_status, parsed_config.as_ref(), report);
        self.hotkeys(report);
    }

    fn dmi(&self, report: &mut Report) {
        let vendor = self.read(
            report,
            "dmi.sys_vendor",
            "/sys/class/dmi/id/sys_vendor",
            Status::Warn,
            "DMI is unavailable; use firmware/ACPI information to identify the machine.",
        );
        let product = self.read(
            report,
            "dmi.product_name",
            "/sys/class/dmi/id/product_name",
            Status::Warn,
            "DMI is unavailable; use firmware/ACPI information to identify the machine.",
        );
        let board = self.read(
            report,
            "dmi.board_name",
            "/sys/class/dmi/id/board_name",
            Status::Warn,
            "DMI is unavailable; use firmware/ACPI information to identify the machine.",
        );
        let bios = fs::read_to_string(self.path("/sys/class/dmi/id/bios_version"))
            .ok()
            .map(|text| text.trim().to_string())
            .filter(|text| !text.is_empty());

        match (vendor.as_deref(), product.as_deref(), board.as_deref()) {
            (None, None, None) => report.add(
                "dmi.support_tier",
                Status::Warn,
                "tier=unknown (DMI identity unavailable; cannot match against verified model matrix)",
                "Run scripts/verify-acpi.sh and follow docs/porting-checklist.md before enabling hardware writes.",
            ),
            (Some(v), Some(p), Some(b)) => {
                if let Some(model) = VERIFIED_TIER_A_MODELS.iter().find(|m| {
                    m.sys_vendor == v && m.product_name == p && m.board_name == b
                }) {
                    let bios_part = match bios.as_deref() {
                        Some(ver) => format!("; bios={ver} (verified BIOS: {})", model.verified_bios),
                        None => format!(" (verified BIOS: {})", model.verified_bios),
                    };
                    report.add(
                        "dmi.support_tier",
                        Status::Pass,
                        format!(
                            "tier=A (verified): {}{bios_part}; verified features: {}",
                            model.name, model.features
                        ),
                        "",
                    );
                } else {
                    let bios_part = bios
                        .as_deref()
                        .map(|ver| format!(", bios={ver}"))
                        .unwrap_or_default();
                    report.add(
                        "dmi.support_tier",
                        Status::Warn,
                        format!(
                            "tier=C (unverified model): sys_vendor={v}, product_name={p}, board_name={b}{bios_part}; protocol offsets are not verified for this chassis"
                        ),
                        "Follow docs/porting-checklist.md (starting with scripts/verify-acpi.sh) to verify CLV0001/_DSM offsets and submit a compatibility report. See docs/support-matrix.md.",
                    );
                }
            }
            (v, p, b) => {
                let bios_part = bios
                    .as_deref()
                    .map(|ver| format!(", bios={ver}"))
                    .unwrap_or_default();
                report.add(
                    "dmi.support_tier",
                    Status::Warn,
                    format!(
                        "tier=C (incomplete DMI): sys_vendor={}, product_name={}, board_name={}{bios_part}",
                        v.unwrap_or("<missing>"),
                        p.unwrap_or("<missing>"),
                        b.unwrap_or("<missing>"),
                    ),
                    "Follow docs/porting-checklist.md (starting with scripts/verify-acpi.sh) to verify CLV0001/_DSM offsets and submit a compatibility report. See docs/support-matrix.md.",
                );
            }
        }
    }

    fn ec_perf_reg(&self, report: &mut Report) {
        let path = self.path("/sys/devices/platform/CLV0001:00/ec_perf_reg");
        match fs::read_to_string(&path) {
            Ok(text) => match clevo_transport::parse_ec_perf_reg_text(&text) {
                Some(ec) => {
                    let mask = ec.raw & 0x0D;
                    match ec.mode {
                        Some(mode) if mode == clevo_proto::command::POWER_MODE_MODE4 => report.add(
                            "driver.ec_perf_reg",
                            Status::Pass,
                            format!(
                                "raw=0x{:02x} mask=0x{:02x} (mode4, EC Mode 4 active)",
                                ec.raw, mask
                            ),
                            "",
                        ),
                        Some(mode) => {
                            let name = clevod::perf_mode_name(mode).unwrap_or("unknown");
                            report.add(
                                "driver.ec_perf_reg",
                                Status::Pass,
                                format!(
                                    "raw=0x{:02x} mask=0x{:02x} ({name}, EC Mode 4 inactive)",
                                    ec.raw, mask
                                ),
                                "",
                            );
                        }
                        None => report.add(
                            "driver.ec_perf_reg",
                            Status::Warn,
                            format!(
                                "raw=0x{:02x} mask=0x{:02x} (unrecognized EC performance mode)",
                                ec.raw, mask
                            ),
                            "Check EC_RAM[0x01D9] encoding for this firmware before relying on H2RAM readback.",
                        ),
                    }
                }
                None => report.add(
                    "driver.ec_perf_reg",
                    Status::Warn,
                    format!("malformed ec_perf_reg value: {:?}", text.trim()),
                    "Inspect /sys/devices/platform/CLV0001:00/ec_perf_reg and journalctl -k -b.",
                ),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => report.add(
                "driver.ec_perf_reg",
                Status::Skip,
                "optional EC H2RAM performance register is not exposed by this driver/firmware",
                "",
            ),
            Err(err) => report.add(
                "driver.ec_perf_reg",
                Status::Warn,
                format!("could not read {}: {err}", path.display()),
                "Check read permissions on /sys/devices/platform/CLV0001:00/ec_perf_reg.",
            ),
        }
    }

    fn mux(&self, report: &mut Report) -> Option<clevo_transport::MuxStatus> {
        let status_path = self.path("/sys/devices/platform/CLV0001:00/mux_status");
        match fs::read_to_string(&status_path) {
            Ok(text) => match clevo_transport::parse_mux_status_text(&text) {
                Some(mux) => {
                    report.add(
                        "driver.mux_status",
                        Status::Pass,
                        format_mux_status(mux),
                        "",
                    );
                    let mode_path = self.path("/sys/devices/platform/CLV0001:00/mux_mode");
                    if mode_path.exists() {
                        report.add(
                            "driver.mux_mode",
                            Status::Pass,
                            "/sys/devices/platform/CLV0001:00/mux_mode: switching enabled (root / clevod PolicyKit)",
                            "",
                        );
                    } else {
                        report.add(
                            "driver.mux_mode",
                            Status::Skip,
                            "mux_mode not exposed (read-only MUX probe)",
                            "MUX switching is enabled automatically on verified models; pass clevo_cc.force_mux=1 if you intentionally want to unlock switching on an unverified model.",
                        );
                    }
                    Some(mux)
                }
                None => {
                    report.add(
                        "driver.mux_status",
                        Status::Warn,
                        format!("malformed mux_status value: {:?}", text.trim()),
                        "Inspect /sys/devices/platform/CLV0001:00/mux_status and journalctl -k -b.",
                    );
                    None
                }
            },
            Err(err)
                if err.kind() == io::ErrorKind::NotFound
                    || err.kind() == io::ErrorKind::Unsupported
                    || err.raw_os_error() == Some(95) =>
            {
                report.add(
                    "driver.mux_status",
                    Status::Skip,
                    "optional graphics MUX interface is not exposed by this driver/firmware",
                    "",
                );
                None
            }
            Err(err) => {
                report.add(
                    "driver.mux_status",
                    Status::Warn,
                    format!("could not read {}: {err}", status_path.display()),
                    "Check read permissions on /sys/devices/platform/CLV0001:00/mux_status and inspect journalctl -k -b.",
                );
                None
            }
        }
    }

    fn mux_pending(
        &self,
        mux: Option<clevo_transport::MuxStatus>,
        config: Option<&clevod::config::Config>,
        report: &mut Report,
    ) {
        let (Some(mux), Some(pending)) = (mux, config.and_then(|c| c.mux_pending)) else {
            return;
        };
        let name = |mode: u8| {
            clevo_transport::MuxMode::from_u8(mode)
                .map_or("unknown", clevo_transport::MuxMode::as_str)
        };
        let target_name = name(pending.target_mode);
        let actual_name = name(mux.current_mode);
        if mux.current_mode == pending.target_mode {
            report.add(
                "driver.mux_pending",
                Status::Pass,
                format!(
                    "pending MUX transition to {target_name} ({}) is active (clevod clears mux_pending on startup)",
                    pending.target_mode
                ),
                "",
            );
        } else if mux.requested_mode == pending.target_mode {
            report.add(
                "driver.mux_pending",
                Status::Pass,
                format!(
                    "MUX transition {} ({}) -> {target_name} ({}) submitted and awaiting reboot",
                    name(pending.from_mode),
                    pending.from_mode,
                    pending.target_mode
                ),
                "",
            );
        } else {
            report.add(
                "driver.mux_pending",
                Status::Warn,
                format!(
                    "MUX transition to {target_name} ({}) did not take effect after reboot (booted into {actual_name} ({}))",
                    pending.target_mode, mux.current_mode
                ),
                "Retry via 'clevo-cc --transport dbus mux set <mode> --apply', inspect 'journalctl -u clevod -b', or check BIOS Graphics Switch.",
            );
        }
    }

    fn kernel(&self, report: &mut Report) {
        let Some(release) = self.read(
            report,
            "kernel.release",
            "/proc/sys/kernel/osrelease",
            Status::Warn,
            "Check that procfs is mounted.",
        ) else {
            return;
        };
        // The release becomes a path component, so reject malformed input.
        if release.contains('/') || release.contains("..") {
            report.add(
                "kernel.config",
                Status::Warn,
                "invalid kernel release",
                "Check procfs.",
            );
            return;
        }
        let mut contents = None;
        for path in [
            format!("/boot/config-{release}"),
            format!("/lib/modules/{release}/build/.config"),
            format!("/usr/lib/modules/{release}/build/.config"),
        ] {
            if let Ok(text) = fs::read_to_string(self.path(&path)) {
                contents = Some((path, text));
                break;
            }
        }
        if contents.is_none() && self.path("/proc/config.gz").exists() {
            match std::process::Command::new("gzip")
                .arg("-cd")
                .arg(self.path("/proc/config.gz"))
                .output()
            {
                Ok(output) if output.status.success() => {
                    contents = Some((
                        "/proc/config.gz".into(),
                        String::from_utf8_lossy(&output.stdout).into_owned(),
                    ))
                }
                _ => report.add(
                    "kernel.config_reader",
                    Status::Warn,
                    "could not decompress /proc/config.gz",
                    "Install gzip or inspect a readable /boot/config-<kernel> file.",
                ),
            }
        }
        match contents {
            Some((path, text)) if text.lines().any(|line| line == "CONFIG_ACPI=y") => report.add("kernel.acpi", Status::Pass, format!("CONFIG_ACPI=y ({path})"), ""),
            Some((path, _)) => report.add("kernel.acpi", Status::Fail, format!("CONFIG_ACPI=y not found in {path}"), "Use a kernel built with CONFIG_ACPI=y."),
            None => report.add("kernel.acpi", Status::Warn, "CONFIG_ACPI unknown: running kernel config not readable", "Inspect /proc/config.gz or /boot/config-<kernel>; missing config evidence does not prove ACPI is disabled."),
        }
        let headers = self.path(format!("/lib/modules/{release}/build"));
        report.add("kernel.headers", if headers.is_dir() { Status::Pass } else { Status::Warn }, format!("{}: {}", headers.display(), if headers.is_dir() { "available" } else { "missing" }), if headers.is_dir() { "" } else { "Install headers matching the running kernel before rebuilding DKMS; if the kernel was upgraded, reboot into the matching installed kernel." });
    }

    fn lockdown(&self, report: &mut Report) {
        let path = "/sys/kernel/security/lockdown";
        match fs::read_to_string(self.path(path)) {
            Ok(text) => match parse_lockdown_mode(&text) {
                Some("none") => report.add(
                    "kernel.lockdown",
                    Status::Pass,
                    format!("{path}: none (unsigned/local DKMS modules allowed)"),
                    "",
                ),
                Some(mode @ ("integrity" | "confidentiality")) => {
                    if self.path("/sys/module/clevo_cc").is_dir() {
                        report.add(
                            "kernel.lockdown",
                            Status::Pass,
                            format!(
                                "{path}: {mode} (clevo_cc is loaded; module signature accepted)"
                            ),
                            "",
                        );
                    } else {
                        let mok_pub = if self.path("/var/lib/dkms/mok.pub").exists() {
                            "/var/lib/dkms/mok.pub"
                        } else if self.path("/var/lib/shim-signed/mok/MOK.der").exists() {
                            "/var/lib/shim-signed/mok/MOK.der"
                        } else {
                            "/var/lib/dkms/mok.pub"
                        };
                        report.add(
                            "kernel.lockdown",
                            Status::Warn,
                            format!(
                                "{path}: {mode}; clevo_cc is not loaded and unenrolled DKMS modules are rejected (Key was rejected by service)"
                            ),
                            &format!(
                                "Enroll the DKMS MOK key once (`sudo mokutil --import {mok_pub}` and reboot to complete MOK enrollment), or disable Secure Boot / boot a kernel without forced lockdown. See docs/install.md."
                            ),
                        );
                    }
                }
                Some(other) => report.add(
                    "kernel.lockdown",
                    Status::Warn,
                    format!("{path}: unrecognized mode {other:?}"),
                    "Inspect /sys/kernel/security/lockdown and journalctl -k -b.",
                ),
                None => report.add(
                    "kernel.lockdown",
                    Status::Warn,
                    format!("{path}: malformed value {:?}", text.trim()),
                    "Inspect /sys/kernel/security/lockdown and journalctl -k -b.",
                ),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => report.add(
                "kernel.lockdown",
                Status::Skip,
                format!("{path}: not present (kernel lockdown LSM unavailable)"),
                "",
            ),
            Err(error) => report.add(
                "kernel.lockdown",
                Status::Warn,
                format!("{path}: {error}"),
                "Check read permissions on /sys/kernel/security/lockdown.",
            ),
        }
    }

    fn keyboard(&self, report: &mut Report) {
        let rgb = self.path("/sys/devices/platform/CLV0001:00/keyboard_rgb");
        let has_rgb = rgb.exists();
        report.add(
            "keyboard.rgb15",
            if has_rgb { Status::Pass } else { Status::Skip },
            if has_rgb {
                "keyboard_rgb sysfs interface available"
            } else {
                "RGB15 interface not provided; hardware may use another backend"
            },
            "",
        );
        if has_rgb {
            self.permission(report, "permissions.keyboard_rgb", &rgb, false);
        }
        let mut compatible = 0;
        for device in self.entries(report, "keyboard.hidraw", "/sys/class/hidraw") {
            match fs::read_to_string(device.join("device/uevent")) {
                Ok(text) => {
                    let matches = text
                        .lines()
                        .find_map(|line| line.strip_prefix("HID_ID="))
                        .is_some_and(|id| {
                            let fields = id.split(':').collect::<Vec<_>>();
                            fields.len() == 3
                                && u32::from_str_radix(fields[1], 16) == Ok(0x048d)
                                && u32::from_str_radix(fields[2], 16) == Ok(0x8910)
                        });
                    if matches {
                        compatible += 1;
                        let node = self
                            .path(Path::new("/dev").join(device.file_name().unwrap_or_default()));
                        report.add(
                            "keyboard.ite",
                            Status::Pass,
                            format!("ITE 048d:8910 at {}", node.display()),
                            "",
                        );
                        self.permission(report, "permissions.hidraw", &node, false);
                    }
                }
                Err(error) => report.add(
                    "keyboard.hidraw",
                    Status::Warn,
                    format!("{}: {error}", device.display()),
                    "Check hidraw sysfs read permissions.",
                ),
            }
        }
        if compatible == 0 {
            report.add(
                "keyboard.ite",
                Status::Skip,
                "no ITE 048d:8910 found; this is normal on RGB15 machines",
                "",
            );
        }
    }

    fn power(&self, report: &mut Report) {
        let mut batteries = Vec::new();
        for device in self.entries(report, "power_supply", "/sys/class/power_supply") {
            match fs::read_to_string(device.join("type")) {
                Ok(kind) if kind.trim() == "Battery" => {
                    let name = device
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    batteries.push((name.clone(), device));
                    for attr in [
                        "capacity",
                        "status",
                        "health",
                        "charge_control_start_threshold",
                        "charge_control_end_threshold",
                    ] {
                        self.read(report, &format!("battery.{name}.{attr}"), &format!("/sys/class/power_supply/{name}/{attr}"), Status::Skip, "This battery driver may not provide the attribute; do not infer EC charging support from its absence.");
                    }
                }
                Ok(_) => {}
                Err(error) => report.add(
                    "power_supply.type",
                    Status::Warn,
                    format!("{}: {error}", device.display()),
                    "Check power_supply read permissions.",
                ),
            }
        }
        if batteries.is_empty() {
            report.add(
                "battery",
                Status::Skip,
                "no battery reported by power_supply",
                "",
            );
        }
        self.flexicharger(&batteries, report);
        self.platform_profile(report);
    }

    fn flexicharger(&self, batteries: &[(String, PathBuf)], report: &mut Report) {
        let display_path = "/sys/devices/platform/CLV0001:00/flexicharger";
        let path = self.path(display_path);
        match fs::read_to_string(&path) {
            Ok(text) => match clevod::power::parse_flexicharger(&text) {
                Ok(fc) => {
                    let matched = batteries
                        .iter()
                        .filter(|(_, battery_path)| fc.matches_battery(battery_path))
                        .map(|(name, _)| name.as_str())
                        .collect::<Vec<_>>();
                    let detail = format!(
                        "battery={} ({}), enabled={}, window={}-{}%, allowed start={:?}, end={:?}",
                        fc.battery,
                        if matched.is_empty() {
                            "no matching power_supply battery".to_string()
                        } else {
                            format!("matched: {}", matched.join(", "))
                        },
                        fc.enabled,
                        fc.start,
                        fc.end,
                        fc.start_values,
                        fc.end_values
                    );
                    if matched.is_empty() {
                        report.add(
                            "power.flexicharger",
                            Status::Warn,
                            detail,
                            "Check /sys/class/power_supply/BAT*/device/path or device/firmware_node/path; clevod only binds FlexiCharger to a battery whose ACPI path matches.",
                        );
                    } else {
                        report.add("power.flexicharger", Status::Pass, detail, "");
                    }
                }
                Err(reason) => report.add(
                    "power.flexicharger",
                    Status::Warn,
                    format!("malformed {display_path}: {reason}"),
                    "Inspect /sys/devices/platform/CLV0001:00/flexicharger and journalctl -k -b.",
                ),
            },
            Err(err) if err.kind() == io::ErrorKind::NotFound => report.add(
                "power.flexicharger",
                Status::Skip,
                format!("{display_path}: not exposed by this driver"),
                "",
            ),
            Err(err)
                if err.kind() == io::ErrorKind::Unsupported || err.raw_os_error() == Some(95) =>
            {
                report.add(
                    "power.flexicharger",
                    Status::Skip,
                    format!("{display_path}: firmware does not provide FlexiCharger (EOPNOTSUPP)"),
                    "",
                )
            }
            Err(err) => {
                let suggestion = if err.kind() == io::ErrorKind::PermissionDenied {
                    "Access denied. Prefer --transport dbus for hardware access, or run doctor with sudo when privileged read evidence is needed."
                } else {
                    "Inspect /sys/devices/platform/CLV0001:00/flexicharger and journalctl -k -b."
                };
                report.add(
                    "power.flexicharger",
                    Status::Warn,
                    format!("{display_path}: {err}"),
                    suggestion,
                );
            }
        }
    }

    fn read_profile_attr(
        &self,
        report: &mut Report,
        id: &str,
        display_path: &str,
        label: Option<&str>,
        missing: Status,
        missing_suggestion: &str,
    ) {
        let prefix = match label {
            Some(label) => format!("{display_path} ({label})"),
            None => display_path.to_string(),
        };
        match fs::read_to_string(self.path(display_path)) {
            Ok(text) if !text.trim().is_empty() => {
                report.add(id, Status::Pass, format!("{prefix}: {}", text.trim()), "");
            }
            Ok(_) => {
                report.add(
                    id,
                    Status::Warn,
                    format!("{prefix}: empty"),
                    missing_suggestion,
                );
            }
            Err(error) if error.raw_os_error() == Some(61) => {
                report.add(
                    id,
                    Status::Warn,
                    format!("{prefix}: no profile yet (ENODATA)"),
                    "No performance mode has been written in this session and EC H2RAM readback is unavailable; writing any performance mode initializes it.",
                );
            }
            Err(error) => {
                let suggestion = if error.kind() == io::ErrorKind::PermissionDenied {
                    "Access denied. Prefer --transport dbus for hardware access; check permissions if direct read evidence is needed."
                } else {
                    missing_suggestion
                };
                report.add(
                    id,
                    if error.kind() == io::ErrorKind::NotFound {
                        missing
                    } else {
                        Status::Warn
                    },
                    format!("{prefix}: {error}"),
                    suggestion,
                );
            }
        }
    }

    fn platform_profile(&self, report: &mut Report) {
        let class_dir = self.path("/sys/class/platform-profile");
        match fs::read_dir(&class_dir) {
            Ok(entries) => {
                let mut paths = Vec::new();
                for entry in entries {
                    match entry {
                        Ok(entry) => paths.push(entry.path()),
                        Err(error) => report.add(
                            "platform_profile.providers",
                            Status::Warn,
                            error.to_string(),
                            "Check directory read permissions.",
                        ),
                    }
                }
                paths.sort();
                let mut summaries = Vec::new();
                let mut clevo_provider = None;
                for entry_path in &paths {
                    let entry_name = entry_path
                        .file_name()
                        .unwrap_or_default()
                        .to_string_lossy()
                        .into_owned();
                    match fs::read_to_string(entry_path.join("name")) {
                        Ok(name) if !name.trim().is_empty() => {
                            let name = name.trim().to_string();
                            if name == "clevo-cc" && clevo_provider.is_none() {
                                clevo_provider = Some(entry_name.clone());
                            }
                            summaries.push(format!("{entry_name}={name}"));
                        }
                        Ok(_) => summaries.push(format!("{entry_name}=<empty>")),
                        Err(_) => summaries.push(format!("{entry_name}=<unreadable>")),
                    }
                }
                if let Some(entry_name) = clevo_provider {
                    report.add(
                        "platform_profile.providers",
                        Status::Pass,
                        format!(
                            "/sys/class/platform-profile: clevo-cc at {entry_name} (providers: {})",
                            summaries.join(", ")
                        ),
                        "",
                    );
                    self.read_profile_attr(
                        report,
                        "platform_profile",
                        &format!("/sys/class/platform-profile/{entry_name}/profile"),
                        Some("clevo-cc"),
                        Status::Warn,
                        "Check platform-profile sysfs readability and journalctl -k -b.",
                    );
                    self.read_profile_attr(
                        report,
                        "platform_profile_choices",
                        &format!("/sys/class/platform-profile/{entry_name}/choices"),
                        Some("clevo-cc"),
                        Status::Warn,
                        "Check platform-profile sysfs readability and journalctl -k -b.",
                    );
                    return;
                }
                if !summaries.is_empty() {
                    report.add(
                        "platform_profile.providers",
                        Status::Warn,
                        format!(
                            "/sys/class/platform-profile: no clevo-cc provider (found: {})",
                            summaries.join(", ")
                        ),
                        "clevod only operates on the clevo-cc platform_profile provider; check CONFIG_ACPI_PLATFORM_PROFILE and journalctl -k -b.",
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Err(error) => report.add(
                "platform_profile.providers",
                Status::Warn,
                format!("/sys/class/platform-profile: {error}"),
                "Check sysfs read permissions.",
            ),
        }

        let driver_label = match fs::read_to_string(
            self.path("/sys/devices/platform/CLV0001:00/platform_profile_available"),
        ) {
            Ok(text) if text.trim() == "1" => Some("driver=clevo-cc"),
            _ => None,
        };
        for attr in ["platform_profile", "platform_profile_choices"] {
            self.read_profile_attr(
                report,
                attr,
                &format!("/sys/firmware/acpi/{attr}"),
                driver_label,
                Status::Skip,
                "Optional desktop power-profile interface is not provided by this kernel/platform driver.",
            );
        }
    }

    fn permission(&self, report: &mut Report, id: &str, path: &Path, required: bool) {
        #[cfg(target_os = "linux")]
        {
            // faccessat2 checks effective credentials and ACLs without opening
            // an attribute for writing or exercising a hardware operation.
            use rustix::fs::{accessat, Access, AtFlags, CWD};
            match accessat(CWD, path, Access::WRITE_OK, AtFlags::EACCESS) {
                Ok(()) => report.add(id, Status::Pass, format!("{}: effective-user write access allowed (not exercised)", path.display()), ""),
                Err(error) => report.add(id, if required { Status::Warn } else { Status::Skip }, format!("{}: no effective-user write access ({error}); daemon access is separate", path.display()), if self.choice == TransportChoice::Dbus { "Direct sysfs/hidraw access is optional for D-Bus clients; writes are authorized by the daemon through PolicyKit." } else { "Prefer --transport dbus. For deliberate direct access check the clevo-cc group/udev rule and log in again after group changes." }),
            }
        }
        #[cfg(not(target_os = "linux"))]
        {
            let _ = (path, required);
            report.add(
                id,
                Status::Skip,
                "effective-user permission checks require Linux",
                "",
            );
        }
    }

    fn installation(&self, config: &Path, report: &mut Report) -> Option<clevod::config::Config> {
        let identity = self.read(
            report,
            "permissions.identity",
            "/proc/self/status",
            Status::Warn,
            "Check procfs permissions.",
        );
        // Keep the identity report compact rather than dumping process details.
        if let Some(text) = &identity {
            if let Some(check) = report.checks.last_mut() {
                check.detail = text
                    .lines()
                    .filter(|line| {
                        line.starts_with("Uid:")
                            || line.starts_with("Gid:")
                            || line.starts_with("Groups:")
                    })
                    .collect::<Vec<_>>()
                    .join("; ");
            }
        }
        match fs::read_to_string(self.path("/etc/group")) {
            Ok(text) => {
                let group = text.lines().find(|line| line.starts_with("clevo-cc:"));
                match group
                    .and_then(|line| line.split(':').nth(2))
                    .and_then(|gid| gid.parse::<u32>().ok())
                {
                    Some(gid) => {
                        let member = identity.as_deref().is_some_and(|text| {
                            text.lines().any(|line| {
                                if let Some(groups) = line.strip_prefix("Groups:") {
                                    groups
                                        .split_whitespace()
                                        .any(|value| value.parse::<u32>() == Ok(gid))
                                } else if let Some(gids) = line.strip_prefix("Gid:") {
                                    gids.split_whitespace()
                                        .nth(1)
                                        .is_some_and(|value| value.parse::<u32>() == Ok(gid))
                                } else {
                                    false
                                }
                            })
                        });
                        report.add("permissions.group", if member { Status::Pass } else { Status::Skip }, format!("clevo-cc gid={gid}; effective process member={member}; membership is optional for D-Bus clients"), "");
                    }
                    None => report.add(
                        "permissions.group",
                        Status::Skip,
                        "clevo-cc group absent; optional for D-Bus clients",
                        "For direct access use the installer-provided group and udev rule.",
                    ),
                }
            }
            Err(error) => report.add(
                "permissions.group",
                Status::Warn,
                format!("/etc/group: {error}"),
                "Check group database availability.",
            ),
        }
        let rules = [
            "/etc/udev/rules.d/99-clevo-cc.rules",
            "/usr/lib/udev/rules.d/99-clevo-cc.rules",
            "/lib/udev/rules.d/99-clevo-cc.rules",
        ];
        let rule = rules.iter().find(|path| {
            fs::read_to_string(self.path(path))
                .is_ok_and(|text| text.contains("CLV0001") && text.contains("clevo-cc"))
        });
        report.add(
            "permissions.udev",
            if rule.is_some() {
                Status::Pass
            } else {
                Status::Skip
            },
            rule.map_or(
                "installer udev rule not found; optional for D-Bus clients",
                |path| *path,
            ),
            "",
        );
        for (id, paths) in [
            (
                "installation.service",
                vec![
                    "/etc/systemd/system/clevod.service",
                    "/usr/lib/systemd/system/clevod.service",
                    "/lib/systemd/system/clevod.service",
                ],
            ),
            (
                "installation.dbus_policy",
                vec![
                    "/etc/dbus-1/system.d/org.clevo.CC.conf",
                    "/usr/share/dbus-1/system.d/org.clevo.CC.conf",
                ],
            ),
            (
                "installation.polkit",
                vec!["/usr/share/polkit-1/actions/org.clevo.CC.policy"],
            ),
        ] {
            let installed = paths.iter().find(|path| self.path(path).is_file());
            report.add(id, if installed.is_some() { Status::Pass } else { Status::Warn }, installed.map_or("installed file not found", |path| *path), if installed.is_none() { "Check the installation prefix and packaging/install.sh; diagnostics do not install or restart anything." } else { "" });
        }
        let path = self.path(config);
        if let Some(parent) = path.parent() {
            report.add("config.directory", if parent.is_dir() { Status::Pass } else { Status::Warn }, format!("{}: {}", parent.display(), if parent.is_dir() { "exists" } else { "absent" }), if parent.is_dir() { "" } else { "Check the daemon --config path and installation; the daemon creates this directory when saving." });
        }
        match fs::read_to_string(&path) {
            Ok(text) => match clevod::config::parse(&text) {
                Ok(parsed) => {
                    report.add(
                        "config.schema",
                        Status::Pass,
                        format!(
                            "{}: accepted by daemon schema {} parser (legacy migrations stay in memory)",
                            config.display(),
                            clevod::config::SCHEMA_VERSION
                        ),
                        "",
                    );
                    Some(parsed)
                }
                Err(error) => {
                    report.add(
                        "config.schema",
                        Status::Fail,
                        format!("{}: {error}", config.display()),
                        "Fix TOML/field types, or use the matching daemon version for a newer schema; doctor never rewrites configuration.",
                    );
                    None
                }
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => {
                report.add(
                    "config.schema",
                    Status::Skip,
                    format!("{}: absent; daemon uses defaults", config.display()),
                    "",
                );
                None
            }
            Err(error) => {
                report.add(
                    "config.schema",
                    Status::Warn,
                    format!("{}: unreadable ({error})", config.display()),
                    "Check the daemon --config path; if root-owned, run doctor with sudo to validate it. Permission failure does not imply invalid TOML.",
                );
                None
            }
        }
    }

    fn hotkeys(&self, report: &mut Report) {
        let config_path = if self.root == Path::new("/") {
            let user_path = crate::hotkey::config::default_path();
            if user_path.exists() {
                user_path
            } else {
                PathBuf::from("/etc/clevo-cc/hotkeys.toml")
            }
        } else {
            self.path("/etc/clevo-cc/hotkeys.toml")
        };

        match fs::read_to_string(&config_path) {
            Ok(text) => match crate::hotkey::config::parse(&text) {
                Ok(cfg) => report.add(
                    "hotkey.config",
                    Status::Pass,
                    format!(
                        "{}: valid (schema v{}, {} bindings, osd={}, debounce={}ms)",
                        config_path.display(),
                        cfg.schema_version,
                        cfg.bindings.len(),
                        cfg.osd,
                        cfg.debounce_ms
                    ),
                    "",
                ),
                Err(error) => report.add(
                    "hotkey.config",
                    Status::Fail,
                    format!("{}: {error}", config_path.display()),
                    "Fix hotkeys.toml or regenerate a starter config with `clevo-cc hotkey init-config`.",
                ),
            },
            Err(error) if error.kind() == io::ErrorKind::NotFound => report.add(
                "hotkey.config",
                Status::Skip,
                format!(
                    "{}: absent (optional; `hotkey watch` uses built-in defaults or desktop/keyd shortcuts can call `hotkey trigger`)",
                    config_path.display()
                ),
                "",
            ),
            Err(error) => report.add(
                "hotkey.config",
                Status::Warn,
                format!("{}: unreadable ({error})", config_path.display()),
                "Check file permissions on hotkeys.toml.",
            ),
        }

        match crate::hotkey::evdev::discover_keyboard_devices(&self.root) {
            Ok(devices) if devices.is_empty() => report.add(
                "hotkey.evdev",
                Status::Skip,
                "no candidate keyboard/hotkey evdev devices reported by /proc/bus/input/devices",
                "",
            ),
            Ok(devices) => {
                let mut readable = Vec::new();
                for dev in &devices {
                    if can_read_without_open(&dev.event_path) {
                        readable.push(format!("{} ({})", dev.event_path.display(), dev.name));
                    }
                }
                if !readable.is_empty() {
                    report.add(
                        "hotkey.evdev",
                        Status::Pass,
                        format!(
                            "{}/{} keyboard/hotkey evdev devices readable: {}",
                            readable.len(),
                            devices.len(),
                            readable.join(", ")
                        ),
                        "",
                    );
                } else {
                    report.add(
                        "hotkey.evdev",
                        Status::Skip,
                        format!(
                            "{} keyboard/hotkey evdev devices found, none readable by current user (optional)",
                            devices.len()
                        ),
                        "For `clevo-cc hotkey watch`, add your user to the `input` group and re-login; or bind KDE/GNOME/keyd/kanata shortcuts directly to `clevo-cc --transport dbus hotkey trigger ...` without `input` group access.",
                    );
                }
            }
            Err(error) if error.kind() == io::ErrorKind::NotFound => report.add(
                "hotkey.evdev",
                Status::Skip,
                "/proc/bus/input/devices absent",
                "",
            ),
            Err(error) => report.add(
                "hotkey.evdev",
                Status::Warn,
                format!("/proc/bus/input/devices: {error}"),
                "Check procfs permissions.",
            ),
        }

        if self.root != Path::new("/") {
            report.add(
                "hotkey.osd",
                Status::Skip,
                "isolated test fixture: session notification daemon not probed",
                "",
            );
            return;
        }
        match crate::osd::probe_notification_daemon() {
            Ok(Some(owner)) => report.add(
                "hotkey.osd",
                Status::Pass,
                format!("org.freedesktop.Notifications active (owner={owner})"),
                "",
            ),
            Ok(None) => report.add(
                "hotkey.osd",
                Status::Skip,
                "org.freedesktop.Notifications has no active owner; OSD gracefully falls back to logs",
                "",
            ),
            Err(reason) => report.add(
                "hotkey.osd",
                Status::Skip,
                format!("session bus unavailable ({reason}); OSD gracefully falls back to logs"),
                "",
            ),
        }
    }
}

fn can_read_without_open(path: &Path) -> bool {
    #[cfg(target_os = "linux")]
    {
        use rustix::fs::{accessat, Access, AtFlags, CWD};
        accessat(CWD, path, Access::READ_OK, AtFlags::EACCESS).is_ok()
    }
    #[cfg(not(target_os = "linux"))]
    {
        let _ = path;
        false
    }
}
