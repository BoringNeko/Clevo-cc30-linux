//! Command implementations. All output goes through `writeln!` so it is easy to
//! test and so the CLI stays free of logging/formatting dependencies.

use std::io::{self, Write};

use clevo_proto::capability::Page7Version;
use clevo_proto::command::{
    CMD_FAN_CURVE_READ, CMD_FAN_CURVE_WRITE, CMD_FAN_STATUS, CMD_MAIN, POWER_MODE_MODE4,
    SUB_FAN_MODE, SUB_POWER_MODE,
};
use clevo_proto::fan_curve::{encode_curve, parse_curve, FanCurve, FanPoint};
use clevo_proto::fan_status::parse_fan_status;
use clevo_proto::message::{build_subcommand_payload, empty_payload, payload_from_slice};
use clevo_proto::response::response_first_record;
use clevo_transport::Transport;

use crate::snapshot::{format_json, format_row, FanSnapshot};
use crate::{CliError, ConfigCommand, FanCommand, MuxCommand, PowerCommand, ProfileCommand};

/// Fan mode `121/1` value for automatic control.
pub const FAN_MODE_AUTO: u8 = 0;
/// Fan mode `121/1` value for quiet / slow operation.
pub const FAN_MODE_QUIET: u8 = 8;
/// Fan mode `121/1` value selecting the curve written by command `14`.
pub const FAN_MODE_CUSTOM: u8 = 6;

/// Read the fan status package (command `12`).
pub fn read_fan_status(transport: &dyn Transport) -> Result<clevo_proto::FanStatus, CliError> {
    let raw = transport.execute(CMD_FAN_STATUS.get(), &empty_payload())?;
    let payload = response_first_record(&raw)?;
    Ok(parse_fan_status(payload)?)
}

/// Read the fan curve package (command `13`).
pub fn read_fan_curve(transport: &dyn Transport) -> Result<clevo_proto::FanCurveInfo, CliError> {
    let raw = transport.execute(CMD_FAN_CURVE_READ.get(), &empty_payload())?;
    let payload = response_first_record(&raw)?;
    Ok(parse_curve(payload)?)
}

/// Read a full fan snapshot, using command `13` only to learn the fan count.
///
/// On the mock transport `read_app_settings`/command `12` may be the only
/// supported calls; if the curve read fails the fan count is treated as
/// unknown (`0`) rather than failing the whole snapshot.
pub fn read_fan_snapshot(transport: &dyn Transport) -> Result<FanSnapshot, CliError> {
    let status = read_fan_status(transport)?;
    let fan_count = read_fan_curve(transport)
        .map(|info| info.fan_count)
        .unwrap_or(0);
    Ok(FanSnapshot::from_status(
        &status,
        fan_count,
        cli_tdp_class(),
    ))
}

/// The CPU TDP class the CLI uses to convert the raw CPU temperature.
///
/// Defaults to **no conversion**, which is correct on the reference machine
/// (the raw byte tracks `sensors` within 1-2 °C) and is what the vendor itself
/// does for a CPU its `cpu.ini` does not list. Override with
/// `CLEVO_TDP_CLASS=35W|47W|65W|84W|91W` only when the CPU matches one of the
/// vendor's classes; an unknown value falls back to no conversion.
pub fn cli_tdp_class() -> clevo_proto::TdpClass {
    match std::env::var("CLEVO_TDP_CLASS")
        .ok()
        .map(|v| v.trim().to_ascii_uppercase())
        .as_deref()
    {
        Some("35W") => clevo_proto::TdpClass::W35,
        Some("47W") | Some("45W") => clevo_proto::TdpClass::W47,
        Some("65W") => clevo_proto::TdpClass::W65,
        Some("84W") | Some("88W") => clevo_proto::TdpClass::W84,
        Some("91W") => clevo_proto::TdpClass::W91,
        // No override, or an unrecognised one: report the raw byte, which is
        // what the vendor does for a CPU its cpu.ini does not list.
        _ => clevo_proto::TdpClass::Raw,
    }
}

/// Read capabilities through the shared page 7 / GCMD discovery path.
pub fn read_capabilities(transport: &dyn Transport) -> Result<clevo_proto::Capabilities, CliError> {
    Ok(transport.read_capabilities()?)
}

/// Dispatch a fan sub-command.
pub fn run_fan(
    transport: &dyn Transport,
    command: &FanCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        FanCommand::Status => {
            let snapshot = read_fan_snapshot(transport)?;
            for (name, reading) in snapshot.readings() {
                if reading.available {
                    let temp = match reading.temp_c {
                        Some(t) => format!("{t}C"),
                        None => "n/a".to_string(),
                    };
                    writeln!(
                        out,
                        "{name:<4} rpm={:<5} period_raw={:<5} temp={}",
                        reading.rpm, reading.period_raw, temp
                    )?;
                } else {
                    writeln!(out, "{name:<4} n/a (channel not present)")?;
                }
            }
            Ok(())
        }
        FanCommand::Curve => {
            let info = read_fan_curve(transport)?;
            writeln!(out, "fan count : {}", info.fan_count)?;
            writeln!(out, "init mode : {}", info.init_mode)?;
            writeln!(out, "kb type   : {}", info.kb_type)?;
            for (name, points) in [
                ("cpu", &info.curve.cpu),
                ("gpu1", &info.curve.gpu1),
                ("gpu2", &info.curve.gpu2),
            ] {
                write!(out, "{name:<4}:")?;
                for point in points {
                    write!(out, " ({}C,{}%)", point.temp, point.duty_pct)?;
                }
                writeln!(out)?;
            }
            Ok(())
        }
        FanCommand::SetMode { mode, apply } => {
            let value = match mode.as_str() {
                "auto" => FAN_MODE_AUTO,
                "quiet" => FAN_MODE_QUIET,
                "maxq" => 5,
                "max" => 1,
                "custom" => FAN_MODE_CUSTOM,
                other => {
                    return Err(CliError::Invalid(format!(
                        "unknown fan mode {other:?}; expected auto, quiet, maxq, max or custom"
                    )))
                }
            };
            set_axis(transport, SUB_FAN_MODE, value, *apply, out, "fan mode")
        }
        FanCommand::SetCurve {
            cpu,
            gpu1,
            gpu2,
            apply,
        } => run_set_curve(
            transport,
            cpu,
            gpu1.as_deref(),
            gpu2.as_deref(),
            *apply,
            out,
        ),
        FanCommand::Watch {
            interval_ms,
            count,
            json,
        } => run_fan_watch(transport, *interval_ms, *count, *json, out),
    }
}

/// Parse a `temp,duty` point list into a four-point curve.
///
/// Exactly four pairs are required; duty must be `0..=100`. Temperatures are
/// only required to increase across the middle pair (T2 < T3) - those are the
/// two points command 14 carries, and the same rule `encode_curve` applies. The
/// first and last points belong to the EC and may be zero on a channel it only
/// partly populates, so checking all four here rejected curves the firmware
/// accepts (see `clevo_proto::fan_curve::validate_curve`).
pub fn parse_curve_arg(text: &str) -> Result<[FanPoint; 4], CliError> {
    let mut points = [FanPoint {
        temp: 0,
        duty_pct: 0,
    }; 4];
    let entries: Vec<&str> = text.split_whitespace().collect();
    if entries.len() != 4 {
        return Err(CliError::Invalid(format!(
            "expected 4 `temp,duty` points, got {} in {text:?}",
            entries.len()
        )));
    }
    for (i, entry) in entries.iter().enumerate() {
        let (temp, duty) = entry
            .split_once(',')
            .ok_or_else(|| CliError::Invalid(format!("point {i} {entry:?} is not `temp,duty`")))?;
        let temp: u8 = temp
            .trim()
            .parse()
            .map_err(|e| CliError::Invalid(format!("point {i} temperature {temp:?}: {e}")))?;
        let duty: u8 = duty
            .trim()
            .parse()
            .map_err(|e| CliError::Invalid(format!("point {i} duty {duty:?}: {e}")))?;
        if duty > 100 {
            return Err(CliError::Invalid(format!(
                "point {i} duty {duty}% exceeds 100%"
            )));
        }
        points[i] = FanPoint {
            temp,
            duty_pct: duty,
        };
    }
    // Only the pair the write carries must increase. Zero middle points mean
    // "leave this channel alone", which is also fine.
    let carries_points = points[1].temp != 0 || points[2].temp != 0;
    if carries_points && points[2].temp <= points[1].temp {
        return Err(CliError::Invalid(format!(
            "temperatures must strictly increase: T2={} >= T3={}",
            points[1].temp, points[2].temp
        )));
    }
    Ok(points)
}

/// Build a [`FanCurve`] from the three per-fan point lists.
pub fn curve_from_args(
    cpu: &str,
    gpu1: Option<&str>,
    gpu2: Option<&str>,
) -> Result<FanCurve, CliError> {
    let cpu = parse_curve_arg(cpu)?;
    // Most machines share the CPU and GPU1 curve shape; defaulting to the CPU
    // curve matches what the Control Center does when a user only edits one.
    let gpu1 = match gpu1 {
        Some(text) => parse_curve_arg(text)?,
        None => cpu,
    };
    let gpu2 = match gpu2 {
        Some(text) => parse_curve_arg(text)?,
        None => {
            [FanPoint {
                temp: 0,
                duty_pct: 0,
            }; 4]
        }
    };
    Ok(FanCurve { cpu, gpu1, gpu2 })
}

/// Encode a curve to the daemon's JSON wire format.
pub fn curve_to_json(curve: &FanCurve) -> String {
    let points = |points: &[FanPoint; 4]| {
        points
            .iter()
            .map(|p| format!("[{},{}]", p.temp, p.duty_pct))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{{\"cpu\":[{}],\"gpu1\":[{}],\"gpu2\":[{}]}}",
        points(&curve.cpu),
        points(&curve.gpu1),
        points(&curve.gpu2)
    )
}

/// Write a custom fan curve, or print what would be written.
fn run_set_curve(
    transport: &dyn Transport,
    cpu: &str,
    gpu1: Option<&str>,
    gpu2: Option<&str>,
    apply: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let curve = curve_from_args(cpu, gpu1, gpu2)?;
    let payload = encode_curve(&curve)?;

    if !apply {
        writeln!(
            out,
            "dry run: would write fan curve (command 14) and set custom mode"
        )?;
        for (name, points) in [
            ("cpu", &curve.cpu),
            ("gpu1", &curve.gpu1),
            ("gpu2", &curve.gpu2),
        ] {
            write!(out, "{name:<4}:")?;
            for point in points {
                write!(out, " ({}C,{}%)", point.temp, point.duty_pct)?;
            }
            writeln!(out)?;
        }
        writeln!(
            out,
            "payload: [2]={} [3]={} [4]={} [5]={}",
            payload[2], payload[3], payload[4], payload[5]
        )?;
        writeln!(out, "pass --apply to execute")?;
        return Ok(());
    }

    if !transport.writable() {
        return Err(CliError::Transport(
            clevo_transport::TransportError::NotVerified("fan curve write".into()),
        ));
    }

    transport.execute(CMD_FAN_CURVE_WRITE.get(), &payload_from_slice(&payload)?)?;
    // Selecting `custom` is what makes the firmware use the new table.
    let mode = build_subcommand_payload(u32::from(FAN_MODE_CUSTOM), SUB_FAN_MODE);
    transport.execute(CMD_MAIN.get(), &mode)?;
    writeln!(out, "wrote fan curve and set fan mode to custom")?;
    Ok(())
}

/// Continuously print fan status until `count` samples are emitted (`0` = run
/// until interrupted) or the caller stops reading.
pub fn run_fan_watch(
    transport: &dyn Transport,
    interval_ms: u64,
    count: u64,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let mut emitted: u64 = 0;
    loop {
        let snapshot = read_fan_snapshot(transport)?;
        if json {
            writeln!(out, "{}", format_json(&snapshot))?;
        } else {
            writeln!(out, "{}", format_row(&snapshot))?;
        }
        out.flush()?;

        emitted += 1;
        if count != 0 && emitted >= count {
            return Ok(());
        }
        std::thread::sleep(std::time::Duration::from_millis(interval_ms));
    }
}

/// Print a capability report.
pub fn print_capabilities(caps: &clevo_proto::Capabilities, out: &mut dyn Write) -> io::Result<()> {
    writeln!(
        out,
        "source          : {}",
        if caps.gcmd.is_some() {
            "GCMD"
        } else {
            "AppSettings page 7"
        }
    )?;
    if let Some(version) = caps.version {
        writeln!(out, "page7 version   : {}", version_str(version))?;
    }
    writeln!(
        out,
        "power mode UI id: {}",
        caps.power_mode_ui_id
            .map_or_else(|| "unknown".into(), |id| id.to_string())
    )?;
    let flag = |value: Option<bool>| match value {
        Some(true) => "true",
        Some(false) => "false",
        None => "unknown",
    };
    writeln!(out, "turbo fan       : {}", flag(caps.turbo_fan))?;
    writeln!(out, "ms hybrid switch: {}", flag(caps.ms_hybrid_switch))?;
    writeln!(out, "nvidia power off: {}", flag(caps.nvidia_power_off))?;
    writeln!(out, "slow fan        : {}", flag(caps.slow_fan))?;
    if let Some(raw) = caps.gcmd {
        writeln!(out, "gcmd 122        : 0x{:08x}", raw.features)?;
        writeln!(out, "gcmd 96         : 0x{:08x}", raw.extended_features)?;
        writeln!(out, "gcmd 16         : 0x{:08x}", raw.supported_apps)?;
        writeln!(out, "gcmd 60 (state) : 0x{:08x}", raw.gpu_power_status)?;
        writeln!(out, "gcmd 82         : 0x{:08x}", raw.platform_features)?;
        writeln!(out, "cpu overclock   : {}", raw.features & (1 << 23) != 0)?;
        writeln!(
            out,
            "DTT             : {}",
            raw.extended_features & (1 << 12) != 0
        )?;
        writeln!(
            out,
            "AMD manual mode : {}",
            raw.extended_features & (1 << 13) != 0
        )?;
        writeln!(
            out,
            "Flexikey        : {}",
            raw.supported_apps & (1 << 1) != 0
        )?;
    }
    let modes = [
        (0u8, "quiet"),
        (1u8, "pwrsaving"),
        (2u8, "performance"),
        (3u8, "entertainment"),
        (POWER_MODE_MODE4, "mode4 (0x42)"),
    ];
    for (value, name) in modes {
        writeln!(
            out,
            "{value} {name:<14} {}",
            if caps.power_modes.supports(value) {
                "supported"
            } else {
                "unsupported"
            }
        )?;
    }
    Ok(())
}

/// Dispatch a profile sub-command.
pub fn run_profile(
    transport: &dyn Transport,
    command: &ProfileCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        ProfileCommand::List => {
            let caps = read_capabilities(transport)?;
            print_capabilities(&caps, out)?;
            Ok(())
        }
        ProfileCommand::Set { value, apply } => {
            if !matches!(*value, 0..=3 | POWER_MODE_MODE4) {
                return Err(CliError::Invalid(format!(
                    "performance mode must be 0..=3 or 66 (0x42, mode4), got {value}"
                )));
            }
            let caps = read_capabilities(transport)?;
            if !caps.power_modes.supports(*value) {
                return Err(CliError::Invalid(format!(
                    "performance mode {value} is not supported by this machine"
                )));
            }
            set_axis(
                transport,
                SUB_POWER_MODE,
                *value,
                *apply,
                out,
                "performance mode",
            )
        }
    }
}

fn set_axis(
    transport: &dyn Transport,
    sub: u8,
    value: u8,
    apply: bool,
    out: &mut dyn Write,
    what: &str,
) -> Result<(), CliError> {
    if !apply {
        writeln!(
            out,
            "dry run: would set {what} to {value} (command {} sub {sub}); pass --apply to execute",
            CMD_MAIN.get()
        )?;
        return Ok(());
    }

    if !transport.writable() {
        return Err(CliError::Transport(
            clevo_transport::TransportError::NotVerified(format!("{what} write")),
        ));
    }

    let payload = build_subcommand_payload(u32::from(value), sub);
    transport.execute(CMD_MAIN.get(), &payload)?;
    writeln!(out, "set {what} to {value}")?;
    Ok(())
}

fn version_str(version: Page7Version) -> &'static str {
    match version {
        Page7Version::V0 => "v0 (0x0000)",
        Page7Version::V1 => "v1 (0x0100)",
    }
}

/// Print a diagnostic report. Does not modify the system.
pub fn run_doctor(transport: &dyn Transport, out: &mut dyn Write) -> Result<(), CliError> {
    crate::doctor::run_transport(transport, out)
}

/// Default empty output writer helper for tests.
pub fn string_output() -> io::BufWriter<Vec<u8>> {
    io::BufWriter::new(Vec::new())
}

/// Run the CLI against the `clevod` daemon over D-Bus.
///
/// This is the preferred path: the daemon owns the hardware, validates writes
/// and gates them through PolicyKit, and the CLI only formats its replies.
pub fn run_dbus(
    client: &crate::dbus::DbusClient,
    command: &crate::Commands,
    watch: Option<(u64, u64, bool)>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        crate::Commands::Doctor { config, json } => {
            crate::doctor::run_connected(client, config, *json, out)
        }
        crate::Commands::Capabilities => {
            print_capabilities(&client.get_capabilities()?, out)?;
            Ok(())
        }
        crate::Commands::Fan(fan) => run_fan_dbus(client, fan, watch, out),
        crate::Commands::Profile(profile) => run_profile_dbus(client, profile, out),
        crate::Commands::Power(power) => {
            let snapshot = client.power()?;
            match power {
                PowerCommand::Status { json } => print_power(&snapshot, *json, out),
                PowerCommand::SetThresholds {
                    battery,
                    start,
                    end,
                    enabled,
                    apply,
                } => {
                    let target = snapshot
                        .batteries
                        .iter()
                        .find(|item| &item.name == battery)
                        .ok_or_else(|| {
                            CliError::Invalid(format!("battery {battery:?} not found"))
                        })?;
                    if !target.end_supported || (start.is_some() && !target.start_supported) {
                        return Err(CliError::Invalid(
                            "current driver does not provide charging threshold control".into(),
                        ));
                    }
                    if !target.present
                        || target.thresholds.is_none()
                        || (target.start_supported && target.thresholds.unwrap().start.is_none())
                    {
                        return Err(CliError::Invalid(
                            "battery or current charge thresholds are unavailable".into(),
                        ));
                    }
                    let requested = clevod::power::ChargeThresholds {
                        enabled: *enabled,
                        start: start.or(target.thresholds.and_then(|value| value.start)),
                        end: *end,
                    };
                    clevod::power::validate_thresholds(requested).map_err(CliError::Invalid)?;
                    if let Some(native) = &target.charge_control {
                        if !requested
                            .start
                            .is_some_and(|start| native.start_values.contains(&start))
                            || !native.end_values.contains(end)
                        {
                            return Err(CliError::Invalid(format!(
                                "firmware allows start={:?}, end={:?}",
                                native.start_values, native.end_values
                            )));
                        }
                    } else if enabled.is_some() {
                        return Err(CliError::Invalid(
                            "enable state is only supported by FlexiCharger".into(),
                        ));
                    }
                    if !apply {
                        writeln!(out, "dry run: would set {battery} charge thresholds start={:?}, end={end}, enabled={:?}; pass --apply", requested.start, enabled.or(target.charge_control.as_ref().map(|_| true)))?;
                    } else {
                        let applied = client.set_charge_window(battery, *start, *end, *enabled)?;
                        writeln!(
                            out,
                            "set {battery} charge thresholds: start={:?}, end={}, enabled={:?}",
                            applied.start, applied.end, applied.enabled
                        )?;
                    }
                    Ok(())
                }
            }
        }
        crate::Commands::Mux(mux) => run_mux_dbus(client, mux, out),
        crate::Commands::Config(config) => run_config(config, out),
        crate::Commands::Hotkey(hotkey) => crate::hotkey::run_dbus(client, hotkey, out),
    }
}

fn mux_mode_name(mode: u8) -> &'static str {
    if mode == 0 {
        "none"
    } else {
        clevo_transport::MuxMode::from_u8(mode).map_or("unknown", clevo_transport::MuxMode::as_str)
    }
}

fn parse_mux_target(mode: &str) -> Result<clevo_transport::MuxMode, CliError> {
    match mode {
        "integrated" => Ok(clevo_transport::MuxMode::Integrated),
        "discrete" => Ok(clevo_transport::MuxMode::Discrete),
        "hybrid" => Ok(clevo_transport::MuxMode::Hybrid),
        other => Err(CliError::Invalid(format!(
            "unknown graphics MUX mode {other:?}; expected integrated, discrete or hybrid"
        ))),
    }
}

fn print_mux_status(
    status: clevo_transport::MuxStatus,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let supported_modes = status
        .supported_modes()
        .into_iter()
        .map(clevo_transport::MuxMode::as_str)
        .collect::<Vec<_>>();
    if json {
        let value = serde_json::json!({
            "current_mode": status.current_mode,
            "current_name": mux_mode_name(status.current_mode),
            "supported_mask": status.supported_mask,
            "supported_modes": supported_modes,
            "requested_mode": status.requested_mode,
            "requested_name": mux_mode_name(status.requested_mode),
        });
        serde_json::to_writer_pretty(&mut *out, &value).map_err(io::Error::other)?;
        writeln!(out)?;
        return Ok(());
    }
    writeln!(
        out,
        "current mode   : {} ({})",
        mux_mode_name(status.current_mode),
        status.current_mode
    )?;
    writeln!(
        out,
        "supported modes: {} (mask=0x{:02x})",
        supported_modes.join(", "),
        status.supported_mask
    )?;
    writeln!(
        out,
        "pending target : {} ({})",
        mux_mode_name(status.requested_mode),
        status.requested_mode
    )?;
    Ok(())
}

/// Read graphics MUX status directly from a transport; writes require D-Bus.
pub fn run_mux(
    transport: &dyn Transport,
    command: &MuxCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        MuxCommand::Status { json } => print_mux_status(transport.read_mux_status()?, *json, out),
        MuxCommand::Set { .. } => Err(CliError::Invalid(
            "use --transport dbus for authorized graphics MUX changes".into(),
        )),
    }
}

fn run_mux_dbus(
    client: &crate::dbus::DbusClient,
    command: &MuxCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        MuxCommand::Status { json } => print_mux_status(client.mux_status()?, *json, out),
        MuxCommand::Set { mode, apply } => {
            let target = parse_mux_target(mode)?;
            let status = client.mux_status()?;
            let target_bit = 1u8 << (target as u8 - 1);
            if (status.supported_mask & target_bit) == 0 {
                let supported = status
                    .supported_modes()
                    .into_iter()
                    .map(clevo_transport::MuxMode::as_str)
                    .collect::<Vec<_>>()
                    .join(", ");
                return Err(CliError::Invalid(format!(
                    "graphics MUX mode {mode:?} is not supported by this firmware (supported: {supported})"
                )));
            }
            if !*apply {
                writeln!(
                    out,
                    "dry run: would submit graphics MUX mode {mode:?} (current: {}, applied on next reboot); pass --apply",
                    mux_mode_name(status.current_mode)
                )?;
                return Ok(());
            }
            client.set_mux_mode(mode)?;
            if target as u8 == status.current_mode {
                writeln!(
                    out,
                    "submitted graphics MUX mode {mode:?} (matches current boot mode; pending switch cleared)"
                )?;
            } else {
                writeln!(
                    out,
                    "submitted graphics MUX mode {mode:?} (current: {}); reboot to apply",
                    mux_mode_name(status.current_mode)
                )?;
            }
            Ok(())
        }
    }
}

fn load_validated_config(path: &std::path::Path) -> Result<clevod::config::Config, CliError> {
    let text = std::fs::read_to_string(path)?;
    let parsed = clevod::config::parse(&text)
        .map_err(|err| CliError::Invalid(format!("{}: {err}", path.display())))?;
    clevod::config::validate(&parsed)
        .map_err(|err| CliError::Invalid(format!("{}: {err}", path.display())))?;
    Ok(parsed)
}

/// Validate, export or import a local daemon TOML configuration file.
pub fn run_config(command: &ConfigCommand, out: &mut dyn Write) -> Result<(), CliError> {
    match command {
        ConfigCommand::Validate { config } => {
            let parsed = load_validated_config(config)?;
            writeln!(
                out,
                "{}: valid (schema {}, fan_mode={:?}, perf_mode={:?}, apply_on_start={})",
                config.display(),
                parsed.schema_version,
                parsed.fan_mode,
                parsed.perf_mode,
                parsed.apply_on_start
            )?;
            Ok(())
        }
        ConfigCommand::Export { config, output } => {
            let parsed = load_validated_config(config)?;
            let toml = clevod::config::to_toml(&parsed)
                .map_err(|err| CliError::Invalid(err.to_string()))?;
            match output {
                Some(path) => {
                    if let Some(parent) = path.parent().filter(|p| !p.as_os_str().is_empty()) {
                        std::fs::create_dir_all(parent)?;
                    }
                    std::fs::write(path, toml)?;
                    writeln!(
                        out,
                        "exported validated config (schema {}) to {}",
                        parsed.schema_version,
                        path.display()
                    )?;
                }
                None => {
                    write!(out, "{toml}")?;
                }
            }
            Ok(())
        }
        ConfigCommand::Import {
            file,
            config,
            apply,
        } => {
            let parsed = load_validated_config(file)?;
            if !apply {
                writeln!(
                    out,
                    "dry run: validated {} (schema {}); would write to {}; pass --apply to import",
                    file.display(),
                    parsed.schema_version,
                    config.display()
                )?;
                return Ok(());
            }
            clevod::config::save(config, &parsed).map_err(|err| match err {
                clevod::config::ConfigError::Io(io_err) => CliError::Io(io_err),
                other => CliError::Invalid(other.to_string()),
            })?;
            writeln!(
                out,
                "imported {} to {} (schema {}); restart clevod to apply",
                file.display(),
                config.display(),
                parsed.schema_version
            )?;
            Ok(())
        }
    }
}

/// Read standard power interfaces directly; charge writes are D-Bus-only.
pub fn run_power(
    transport: &dyn Transport,
    command: &PowerCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        PowerCommand::Status { json } => {
            let snapshot = if transport.kind() == clevo_transport::TransportKind::Mock {
                clevod::power::PowerSnapshot::default()
            } else {
                clevod::power::Power::system().snapshot()
            };
            print_power(&snapshot, *json, out)
        }
        PowerCommand::SetThresholds { .. } => Err(CliError::Invalid(
            "use --transport dbus for authorized charge threshold changes".into(),
        )),
    }
}

fn print_power(
    snapshot: &clevod::power::PowerSnapshot,
    json: bool,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    if json {
        serde_json::to_writer_pretty(&mut *out, snapshot).map_err(io::Error::other)?;
        writeln!(out)?;
        return Ok(());
    }
    writeln!(
        out,
        "power backend: {}",
        if snapshot.available {
            "Linux power_supply"
        } else {
            "unavailable (mock)"
        }
    )?;
    writeln!(
        out,
        "AC online: {}",
        snapshot
            .ac_online
            .map(|value| value.to_string())
            .unwrap_or_else(|| "unknown".into())
    )?;
    for battery in &snapshot.batteries {
        writeln!(
            out,
            "{}: present={}, charge={}, status={}, health={}, cycles={}",
            battery.name,
            battery.present,
            battery
                .capacity
                .map(|value| format!("{value}%"))
                .unwrap_or_else(|| "unknown".into()),
            battery.status.as_deref().unwrap_or("unknown"),
            battery
                .health_percent
                .map(|value| format!("{value:.1}%"))
                .unwrap_or_else(|| battery.health.clone().unwrap_or_else(|| "unknown".into())),
            battery
                .cycle_count
                .map(|value| value.to_string())
                .unwrap_or_else(|| "unknown".into())
        )?;
        writeln!(
            out,
            "  charge thresholds: {:?} (start supported={}, end supported={})",
            battery.thresholds, battery.start_supported, battery.end_supported
        )?;
        if let Some(native) = &battery.charge_control {
            writeln!(
                out,
                "  charge control: {}; allowed start={:?}, end={:?}",
                native.backend, native.start_values, native.end_values
            )?;
        }
        for error in &battery.errors {
            writeln!(out, "  error: {error}")?;
        }
    }
    writeln!(
        out,
        "platform profile: {}; choices={:?}; driver={:?}",
        snapshot
            .platform_profile
            .current
            .as_deref()
            .unwrap_or("unknown"),
        snapshot.platform_profile.choices,
        snapshot.platform_profile.driver
    )?;
    if let Some(reason) = &snapshot.platform_profile.reason {
        writeln!(out, "  {reason}")?;
    }
    for error in &snapshot.errors {
        writeln!(out, "error: {error}")?;
    }
    Ok(())
}

fn run_fan_dbus(
    client: &crate::dbus::DbusClient,
    command: &FanCommand,
    watch: Option<(u64, u64, bool)>,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        FanCommand::Status => print_dbus_status(client, out),
        FanCommand::Curve => {
            let json = client.get_curve()?;
            writeln!(out, "{json}")?;
            Ok(())
        }
        FanCommand::Watch { .. } => {
            let (interval_ms, count, json) =
                watch.ok_or_else(|| CliError::Invalid("missing watch parameters".into()))?;
            let mut emitted = 0u64;
            loop {
                if json {
                    let status = client.status()?;
                    writeln!(out, "{}", dbus_json(&status))?;
                } else {
                    print_dbus_status(client, out)?;
                }
                out.flush()?;
                emitted += 1;
                if count != 0 && emitted >= count {
                    return Ok(());
                }
                std::thread::sleep(std::time::Duration::from_millis(interval_ms));
            }
        }
        FanCommand::SetMode { mode, apply } => {
            if !*apply {
                writeln!(out, "dry run: would set fan mode to {mode:?}; pass --apply")?;
                return Ok(());
            }
            let value = client.set_fan_mode(mode)?;
            writeln!(out, "set fan mode {mode:?} (121/1 = {value})")?;
            Ok(())
        }
        FanCommand::SetCurve {
            cpu,
            gpu1,
            gpu2,
            apply,
        } => {
            let curve = curve_from_args(cpu, gpu1.as_deref(), gpu2.as_deref())?;
            if !*apply {
                writeln!(
                    out,
                    "dry run: would write fan curve and set custom mode via the daemon"
                )?;
                writeln!(out, "{}", curve_to_json(&curve))?;
                writeln!(out, "pass --apply to execute")?;
                return Ok(());
            }
            client.set_curve(&curve_to_json(&curve))?;
            writeln!(out, "wrote fan curve and set fan mode to custom")?;
            Ok(())
        }
    }
}

fn run_profile_dbus(
    client: &crate::dbus::DbusClient,
    command: &ProfileCommand,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    match command {
        ProfileCommand::List => {
            print_capabilities(&client.get_capabilities()?, out)?;
            Ok(())
        }
        ProfileCommand::Set { value, apply } => {
            if !matches!(*value, 0..=3 | POWER_MODE_MODE4) {
                return Err(CliError::Invalid(format!(
                    "performance mode must be 0..=3 or 66 (0x42, mode4), got {value}"
                )));
            }
            let name = perf_mode_name(*value)
                .ok_or_else(|| CliError::Invalid(format!("no such performance mode {value}")))?;
            let caps = client.get_capabilities()?;
            if !caps.power_modes.supports(*value) {
                return Err(CliError::Invalid(format!(
                    "performance mode {value} is not supported by this machine"
                )));
            }
            if !*apply {
                writeln!(
                    out,
                    "dry run: would set performance mode {name:?}; pass --apply"
                )?;
                return Ok(());
            }
            let applied = client.set_perf_mode(name)?;
            writeln!(out, "set performance mode {name:?} (121/25 = {applied})")?;
            Ok(())
        }
    }
}

fn perf_mode_name(value: u8) -> Option<&'static str> {
    match value {
        0 => Some("quiet"),
        1 => Some("pwrsaving"),
        2 => Some("performance"),
        3 => Some("entertainment"),
        POWER_MODE_MODE4 => Some("mode4"),
        _ => None,
    }
}

fn print_dbus_status(
    client: &crate::dbus::DbusClient,
    out: &mut dyn Write,
) -> Result<(), CliError> {
    let status = client.status()?;
    let temp = |c: u8| {
        if c == 0 {
            "n/a".to_string()
        } else {
            format!("{c}C")
        }
    };
    writeln!(
        out,
        "CPU  rpm={:<5} temp={}",
        status.cpu_rpm,
        temp(status.cpu_temp_c)
    )?;
    if status.fan_count == 0 || status.fan_count >= 2 {
        writeln!(
            out,
            "GPU1 rpm={:<5} temp={}",
            status.gpu_rpm,
            temp(status.gpu_temp_c)
        )?;
    } else {
        writeln!(out, "GPU1 n/a (channel not present)")?;
    }
    if status.fan_count < 3 {
        writeln!(out, "GPU2 n/a (channel not present)")?;
    }
    writeln!(
        out,
        "freshness: {}  fan_mode: {}  perf_mode: {}",
        status.freshness, status.fan_mode, status.perf_mode
    )?;
    Ok(())
}

fn dbus_json(status: &crate::dbus::DbusStatus) -> String {
    let temp = |c: u8| {
        if c == 0 {
            "null".to_string()
        } else {
            c.to_string()
        }
    };
    let gpu1 = if status.fan_count == 0 || status.fan_count >= 2 {
        format!(
            "{{\"rpm\":{},\"temp_c\":{}}}",
            status.gpu_rpm,
            temp(status.gpu_temp_c)
        )
    } else {
        "null".to_string()
    };
    format!(
        "{{\"cpu\":{{\"rpm\":{},\"temp_c\":{}}},\"gpu1\":{},\"freshness\":\"{}\",\"fan_mode\":{},\"perf_mode\":{}}}",
        status.cpu_rpm,
        temp(status.cpu_temp_c),
        gpu1,
        status.freshness,
        status.fan_mode,
        status.perf_mode
    )
}
