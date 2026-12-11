//! Kernel-driver transport: talk to the in-tree `clevo-cc` platform driver.
//!
//! The driver exposes a higher-level sysfs/hwmon interface than raw `_DSM`
//! commands, so this transport **synthesizes** standard DCHU reply buffers from
//! the driver's files. That lets the rest of the stack (`clevo-proto` parsers,
//! `clevod`, the CLI) work unchanged while gaining a *writable* backend that
//! does not need `/proc/acpi/call` or the `acpi_call` module.
//!
//! File mapping:
//!
//! | Command | Driver interface |
//! |---|---|
//! | `12` fan status | sysfs `raw_status` (legacy fallback: hwmon fan inputs) |
//! | RPM-only polling | sysfs `fan_periods` (optional, verified firmware only) |
//! | Graphics MUX | sysfs `mux_status` and `mux_mode` (verified firmware only) |
//! | `13` fan curve  | sysfs `fan_curve` |
//! | `14` fan curve write | sysfs `fan_curve` |
//! | `121/1` fan mode | sysfs `fan_mode` |
//! | `121/25` perf mode | sysfs `perf_mode` |
//! | `122/96/16/60/82` GCMD reads | sysfs `capabilities` |
//!
//! The raw status preserves the EC's periods and temperatures in one read.
//! With a legacy driver only the reported speeds are filled in.

use std::io::{ErrorKind, Write};
use std::path::Path;

use crate::error::{TransportError, TransportResult};
use crate::{
    parse_ec_perf_reg_text, EcPerfReg, MuxMode, MuxStatus, Transport, TransportKind, PAYLOAD_BYTES,
};
use clevo_proto::fan_status::MIN_FAN_STATUS_LEN;

/// Default platform device path for the `CLV0001` ACPI device.
pub const DEFAULT_PLATFORM_PATH: &str = "/sys/devices/platform/CLV0001:00";

/// `clevo-cc` transport backed by the kernel driver's sysfs and hwmon.
#[derive(Debug, Clone)]
pub struct DriverTransport {
    platform: std::path::PathBuf,
}

impl Default for DriverTransport {
    fn default() -> Self {
        Self::new()
    }
}

impl DriverTransport {
    /// Use the default platform device path.
    pub fn new() -> Self {
        Self {
            platform: std::path::PathBuf::from(DEFAULT_PLATFORM_PATH),
        }
    }

    /// Use an explicit platform device path (tests, non-standard installs).
    pub fn with_platform_path(path: impl Into<std::path::PathBuf>) -> Self {
        Self {
            platform: path.into(),
        }
    }

    fn attr(&self, name: &str) -> std::path::PathBuf {
        self.platform.join(name)
    }

    fn read_attr(&self, name: &str) -> TransportResult<String> {
        std::fs::read_to_string(self.attr(name))
            .map(|s| s.trim().to_string())
            .map_err(|e| TransportError::Io(format!("{}: {e}", self.attr(name).display())))
    }

    fn write_attr(&self, name: &str, value: &str) -> TransportResult<()> {
        std::fs::write(self.attr(name), format!("{value}\n"))
            .map_err(|e| TransportError::Io(format!("{}: {e}", self.attr(name).display())))
    }

    /// Locate this driver's hwmon directory under `self.platform/hwmon`.
    fn hwmon_dir(&self) -> TransportResult<std::path::PathBuf> {
        let base = self.attr("hwmon");
        let entries = std::fs::read_dir(&base)
            .map_err(|e| TransportError::Io(format!("{}: {e}", base.display())))?;
        for entry in entries.flatten() {
            let path = entry.path();
            if path.join("fan1_input").exists() {
                return Ok(path);
            }
        }
        Err(TransportError::Io(format!(
            "no hwmon fan inputs under {}",
            base.display()
        )))
    }

    fn read_rpm(&self, which: &str) -> TransportResult<u32> {
        let dir = self.hwmon_dir()?;
        let path = dir.join(which);
        let text = std::fs::read_to_string(&path)
            .map_err(|e| TransportError::Io(format!("{}: {e}", path.display())))?;
        text.trim()
            .parse()
            .map_err(|e| TransportError::MalformedResponse(format!("{}: {e}", path.display())))
    }

    fn fan_status_reply(&self) -> TransportResult<Vec<u8>> {
        let path = self.attr("raw_status");
        match std::fs::read_to_string(&path) {
            Ok(text) => return Self::parse_raw_status(&text).map(|raw| wrap_payload(&raw)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
            Err(err) => return Err(TransportError::Io(format!("{}: {err}", path.display()))),
        }
        let cpu_rpm = self.read_rpm("fan1_input")?;
        let gpu_rpm = self.read_rpm("fan2_input").unwrap_or(0);
        let mut payload = [0u8; MIN_FAN_STATUS_LEN];
        payload[2..4].copy_from_slice(&rpm_to_period(cpu_rpm).to_be_bytes());
        payload[4..6].copy_from_slice(&rpm_to_period(gpu_rpm).to_be_bytes());
        Ok(wrap_payload(&payload))
    }

    fn parse_raw_status(text: &str) -> TransportResult<Vec<u8>> {
        let invalid = || TransportError::MalformedResponse("invalid raw_status hex dump".into());
        let (header, hex) = text.split_once('\n').ok_or_else(invalid)?;
        let len: usize = header
            .strip_prefix("len=")
            .and_then(|value| value.parse().ok())
            .filter(|len| (MIN_FAN_STATUS_LEN..=PAYLOAD_BYTES).contains(len))
            .ok_or_else(invalid)?;
        let hex = hex.trim();
        if hex.len() != len * 2 || !hex.bytes().all(|byte| byte.is_ascii_hexdigit()) {
            return Err(invalid());
        }
        (0..len)
            .map(|index| {
                u8::from_str_radix(&hex[index * 2..index * 2 + 2], 16).map_err(|_| invalid())
            })
            .collect()
    }

    /// Write a command `14` payload to the sysfs `fan_curve` attribute.
    ///
    /// Decodes the on-wire layout the protocol layer produced and emits the
    /// driver's textual form (the inverse of [`Self::fan_curve_reply`]) so the
    /// driver can hand it to the EC unchanged.
    fn write_fan_curve(&self, payload: &[u8; PAYLOAD_BYTES]) -> TransportResult<Vec<u8>> {
        let text = decode_curve_for_driver(payload)?;
        self.write_attr("fan_curve", text.trim_end())?;
        Ok(wrap_integer(14))
    }

    /// Build a synthetic command `13` reply from the sysfs curve file.
    fn fan_curve_reply(&self) -> TransportResult<Vec<u8>> {
        let text = self.read_attr("fan_curve")?;
        let mut payload = vec![0u8; 0x28];
        for line in text.lines() {
            if let Some(rest) = line.strip_prefix("fan_count=") {
                let mut parts = rest.split_whitespace();
                let count: u8 = parts.next().and_then(|s| s.parse().ok()).unwrap_or(0);
                let kb: u8 = parts
                    .find_map(|s| s.strip_prefix("kb_type="))
                    .and_then(|s| s.parse().ok())
                    .unwrap_or(0);
                payload[0x0c] = count;
                payload[0x0f] = kb;
            } else if let Some((name, points)) = line.split_once(':') {
                let offset = match name.trim() {
                    "cpu" => 0x10,
                    "gpu1" => 0x18,
                    "gpu2" => 0x20,
                    _ => continue,
                };
                let mut bytes = Vec::new();
                for pair in points.split_whitespace() {
                    for value in pair.split(',') {
                        if let Ok(v) = value.parse::<u8>() {
                            bytes.push(v);
                        }
                    }
                }
                for (i, value) in bytes.into_iter().take(8).enumerate() {
                    payload[offset + i] = value;
                }
            }
        }
        Ok(wrap_payload(&payload))
    }

    /// Handle a `121` main-command write by dispatching on the sub-command.
    ///
    /// `build_subcommand_payload` stores the sub-command in `payload[3]` and the
    /// scalar value's low byte in `payload[0]`.
    fn main_command(&self, payload: &[u8; PAYLOAD_BYTES]) -> TransportResult<Vec<u8>> {
        let sub = payload[3];
        let value = u32::from(payload[0]);
        match sub {
            1 => {
                let name = fan_mode_name(value)?;
                self.write_attr("fan_mode", name)?;
            }
            25 => {
                let name = perf_mode_name(value)?;
                self.write_attr("perf_mode", name)?;
            }
            other => {
                return Err(TransportError::Unsupported(format!(
                    "121/{other} is not supported by the driver transport"
                )))
            }
        }
        Ok(wrap_integer(121))
    }

    fn capability_reply(&self, command: u32) -> TransportResult<Vec<u8>> {
        let text = self.read_attr("capabilities")?;
        Ok(wrap_integer(parse_gcmd_value(&text, command)?))
    }
}

fn parse_gcmd_value(text: &str, command: u32) -> TransportResult<u32> {
    let key = command.to_string();
    let mut value = None;
    for line in text.lines() {
        if let Some((name, hex)) = line.split_once('=') {
            if name.trim() == key {
                if value.is_some() {
                    return Err(TransportError::MalformedResponse(format!(
                        "duplicate GCMD capability command {command}"
                    )));
                }
                let hex = hex.trim().strip_prefix("0x").ok_or_else(|| {
                    TransportError::MalformedResponse(format!(
                        "GCMD {command}: expected a hexadecimal integer"
                    ))
                })?;
                value = Some(u32::from_str_radix(hex, 16).map_err(|e| {
                    TransportError::MalformedResponse(format!("GCMD {command}: {e}"))
                })?);
            }
        }
    }
    value.ok_or_else(|| {
        TransportError::MalformedResponse(format!("capabilities is missing GCMD command {command}"))
    })
}

/// Decode a command `14` payload into the driver's `fan_curve` text form.
///
/// The on-wire payload only carries points 2 and 3 (`T1`/`D1` and `T4`/`D4` are
/// not sent by the Windows stack, and the EC keeps its own first and last
/// points), so the text form reports the two points it can honestly describe.
/// Slopes are not needed by the driver: it recomputes nothing and passes the
/// points through.
///
/// Only the three fan lines are emitted. The read side also carries
/// `fan_count=` / `kb_type=` lines, but the driver's `fan_curve_store` requires
/// every line it parses to contain a `:` - and checks that *before* it looks at
/// the line's name - so those `=`-separated informational lines made every
/// write through this transport fail with `-EINVAL`. They carry nothing the
/// write needs, so they are simply not produced here.
pub fn decode_curve_for_driver(payload: &[u8; PAYLOAD_BYTES]) -> Result<String, TransportError> {
    let mut out = String::new();
    for (fan, base) in [("cpu", 2usize), ("gpu1", 6), ("gpu2", 10)] {
        let t2 = payload[base];
        let d2 = payload[base + 1];
        let t3 = payload[base + 2];
        let d3 = payload[base + 3];
        if t2 == 0 && t3 == 0 {
            // An untouched fan: keep it out of the write so the EC retains its
            // own curve for that channel.
            out.push_str(&format!("{fan}: 0,0 0,0 0,0 0,0\n"));
            continue;
        }
        if t3 <= t2 {
            return Err(TransportError::MalformedResponse(format!(
                "{fan}: curve write has non-increasing temperatures T2={t2} T3={t3}"
            )));
        }
        out.push_str(&format!("{fan}: 0,0 {t2},{d2} {t3},{d3} 0,0\n"));
    }
    Ok(out)
}

/// Convert an rpm value from hwmon into the rotation period the DCHU reply is
/// expected to carry.
///
/// `clevo_proto::fan_status::period_raw_to_rpm` uses `rpm = 2_156_250 / period`,
/// so the inverse is `period = 2_156_250 / rpm`. rpm 0 (stopped) maps to 0, which
/// the parser also treats as 0.
pub fn rpm_to_period(rpm: u32) -> u16 {
    clevo_proto::fan_status::rpm_to_period_raw(rpm)
}

/// Map a `121/1` value to the name the driver's `fan_mode` accepts.
///
/// `custom` (6) is the curve mode: the driver makes the firmware use the curve
/// stored in the EC, so it is what `set_curve` selects after a successful write.
fn fan_mode_name(value: u32) -> TransportResult<&'static str> {
    match value {
        0 => Ok("auto"),
        1 => Ok("max"),
        5 => Ok("maxq"),
        6 => Ok("custom"),
        8 => Ok("quiet"),
        other => Err(TransportError::Unsupported(format!(
            "fan mode {other} has no driver name"
        ))),
    }
}

/// Map a `121/25` value to the name the driver's `perf_mode` accepts.
fn perf_mode_name(value: u32) -> TransportResult<&'static str> {
    match value {
        0 => Ok("quiet"),
        1 => Ok("pwrsaving"),
        2 => Ok("performance"),
        3 => Ok("entertainment"),
        0x42 => Ok("mode4"),
        other => Err(TransportError::Unsupported(format!(
            "performance mode {other} has no driver name"
        ))),
    }
}

/// Wrap a payload in a response with a single `tag == 0` record.
fn wrap_payload(payload: &[u8]) -> Vec<u8> {
    wrap_record(payload)
}

/// Wrap a `u32` as a response with a single `tag == 0` record.
fn wrap_integer(value: u32) -> Vec<u8> {
    wrap_record(&value.to_le_bytes())
}

fn wrap_record(data: &[u8]) -> Vec<u8> {
    // Response layout: [8..12] record count (LE), records at 12:
    // u16 tag, u16 length, data.
    let mut buf = Vec::with_capacity(12 + 4 + data.len());
    buf.extend_from_slice(&[0u8; 8]);
    buf.extend_from_slice(&1u32.to_le_bytes());
    buf.extend_from_slice(&0u16.to_le_bytes()); // tag
    buf.extend_from_slice(&(data.len() as u16).to_le_bytes());
    buf.extend_from_slice(data);
    buf
}

fn mux_io_error(path: &Path, error: std::io::Error) -> TransportError {
    match error.kind() {
        ErrorKind::NotFound | ErrorKind::Unsupported => {
            TransportError::Unsupported(format!("graphics MUX at {}", path.display()))
        }
        ErrorKind::PermissionDenied => TransportError::PermissionDenied,
        _ => TransportError::Io(format!("{}: {error}", path.display())),
    }
}

impl Transport for DriverTransport {
    fn read_mux_status(&self) -> TransportResult<MuxStatus> {
        let path = self.attr("mux_status");
        let text = std::fs::read_to_string(&path).map_err(|error| mux_io_error(&path, error))?;
        let invalid =
            || TransportError::MalformedResponse(format!("invalid {} reading", path.display()));
        let mut fields = text.split_whitespace();
        let mut read_byte = || {
            fields
                .next()
                .and_then(|field| field.parse::<u8>().ok())
                .ok_or_else(invalid)
        };
        let current_mode = read_byte()?;
        let supported_mask = read_byte()?;
        let requested_mode = read_byte()?;
        if !(1..=3).contains(&current_mode)
            || !(1..=0x07).contains(&supported_mask)
            || requested_mode > 3
            || fields.next().is_some()
        {
            return Err(invalid());
        }
        Ok(MuxStatus {
            current_mode,
            supported_mask,
            requested_mode,
        })
    }

    fn set_mux_mode(&self, mode: MuxMode) -> TransportResult<()> {
        let path = self.attr("mux_mode");
        let value = format!("{}\n", mode as u8);
        std::fs::OpenOptions::new()
            .write(true)
            .open(&path)
            .and_then(|mut file| file.write_all(value.as_bytes()))
            .map_err(|error| mux_io_error(&path, error))
    }

    fn supports_fan_periods(&self) -> bool {
        self.attr("fan_periods").is_file()
    }

    fn read_fan_periods(&self) -> TransportResult<[u16; 3]> {
        let text = self.read_attr("fan_periods")?;
        let mut fields = text.split_whitespace();
        let invalid = || TransportError::MalformedResponse("invalid fan_periods reading".into());
        let mut periods = [0; 3];
        for period in &mut periods {
            *period = fields
                .next()
                .and_then(|field| field.parse().ok())
                .ok_or_else(invalid)?;
        }
        if fields.next().is_some() {
            return Err(invalid());
        }
        Ok(periods)
    }

    fn read_capabilities(&self) -> TransportResult<clevo_proto::Capabilities> {
        // One sysfs read evaluates all five commands once, keeping the snapshot
        // together and avoiding five complete firmware scans.
        let text = self.read_attr("capabilities")?;
        let mut values = [0; 5];
        for (slot, command) in values
            .iter_mut()
            .zip(clevo_proto::command::GCMD_CAPABILITY_COMMANDS)
        {
            *slot = parse_gcmd_value(&text, command.get())?;
        }
        crate::capability::decode_gcmd_capabilities(values)
    }

    fn execute(&self, command: u32, payload: &[u8; PAYLOAD_BYTES]) -> TransportResult<Vec<u8>> {
        match command {
            12 => self.fan_status_reply(),
            13 => self.fan_curve_reply(),
            14 => self.write_fan_curve(payload),
            121 => self.main_command(payload),
            other
                if clevo_proto::command::GCMD_CAPABILITY_COMMANDS
                    .iter()
                    .any(|command| command.get() == other) =>
            {
                if payload.iter().any(|byte| *byte != 0) {
                    return Err(TransportError::Unsupported(
                        "GCMD capability reads require an empty payload".into(),
                    ));
                }
                self.capability_reply(other)
            }
            other => Err(TransportError::Unsupported(format!(
                "command {other} is not supported by the driver transport"
            ))),
        }
    }

    fn read_app_settings(&self, _page: u8, _offset: u16, _len: u16) -> TransportResult<Vec<u8>> {
        Err(TransportError::Unsupported(
            "the driver does not expose AppSettings".into(),
        ))
    }

    fn write_app_settings(&self, _page: u8, _offset: u16, _data: &[u8]) -> TransportResult<()> {
        Err(TransportError::Unsupported(
            "the driver does not expose AppSettings".into(),
        ))
    }

    fn kind(&self) -> TransportKind {
        TransportKind::Driver
    }

    fn writable(&self) -> bool {
        true
    }

    /// Read the driver's current `fan_mode` and `perf_mode` sysfs values.
    ///
    /// These reflect what the driver last wrote (or its load default), not the
    /// EC's power-on state, but they are the only observable mode on this
    /// backend and are far better than reporting nothing.
    fn current_modes(&self) -> TransportResult<(Option<u8>, Option<u8>)> {
        let fan = self
            .read_attr("fan_mode")
            .ok()
            .and_then(|name| fan_mode_value(&name));
        let perf = self
            .read_attr("perf_mode")
            .ok()
            .and_then(|name| perf_mode_value(&name));
        Ok((fan, perf))
    }

    fn read_ec_perf_reg(&self) -> TransportResult<Option<EcPerfReg>> {
        let path = self.platform.join("ec_perf_reg");
        match std::fs::read_to_string(&path) {
            Ok(text) => parse_ec_perf_reg_text(&text).map(Some).ok_or_else(|| {
                TransportError::Io(format!(
                    "malformed ec_perf_reg value in {}: {:?}",
                    path.display(),
                    text.trim()
                ))
            }),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) if err.kind() == std::io::ErrorKind::PermissionDenied => {
                Err(TransportError::PermissionDenied)
            }
            Err(err) => Err(TransportError::Io(format!("{}: {err}", path.display()))),
        }
    }
}

/// Map a driver `fan_mode` name to its `121/1` value.
fn fan_mode_value(name: &str) -> Option<u8> {
    match name {
        "auto" => Some(0),
        "max" => Some(1),
        "maxq" => Some(5),
        "custom" => Some(6),
        "quiet" => Some(8),
        _ => None,
    }
}

/// Map a driver `perf_mode` name to its `121/25` value.
fn perf_mode_value(name: &str) -> Option<u8> {
    match name {
        "quiet" => Some(0),
        "pwrsaving" => Some(1),
        "performance" => Some(2),
        "entertainment" => Some(3),
        "mode4" => Some(0x42),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clevo_proto::command::{
        CMD_FAN_CURVE_READ, CMD_FAN_STATUS, CMD_MAIN, SUB_FAN_MODE, SUB_POWER_MODE,
    };
    use clevo_proto::fan_curve::parse_curve;
    use clevo_proto::fan_status::parse_fan_status;
    use clevo_proto::message::{build_subcommand_payload, empty_payload};
    use clevo_proto::response::{response_first_record, response_integer};

    struct FakeSysfs {
        root: std::path::PathBuf,
    }

    impl FakeSysfs {
        fn new(tag: &str) -> Self {
            let root =
                std::env::temp_dir().join(format!("clevo-driver-{tag}-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&root);
            std::fs::create_dir_all(root.join("hwmon/hwmon0")).unwrap();
            std::fs::write(root.join("hwmon/hwmon0/fan1_input"), "3718\n").unwrap();
            std::fs::write(root.join("hwmon/hwmon0/fan2_input"), "1788\n").unwrap();
            std::fs::write(root.join("fan_mode"), "auto\n").unwrap();
            std::fs::write(root.join("perf_mode"), "unknown\n").unwrap();
            // A raw_status dump shaped like the driver's: len line + hex.
            let mut raw = [0u8; 42];
            raw[2..8].copy_from_slice(&[0x02, 0x44, 0x04, 0xb6, 0x08, 0x00]);
            raw[18] = 87; // CPU temp raw
            raw[21] = 35; // GPU1 temp, Celsius
            let hex: String = raw.iter().map(|b| format!("{b:02x}")).collect();
            std::fs::write(root.join("raw_status"), format!("len=42\n{hex}\n")).unwrap();
            std::fs::write(
                root.join("fan_curve"),
                "fan_count=2 kb_type=6\n\
                 cpu: 40,63 60,91 80,135 100,255\n\
                 gpu1: 40,63 60,91 80,135 99,255\n\
                 gpu2: 0,0 0,3 0,5 0,0\n",
            )
            .unwrap();
            Self { root }
        }

        fn transport(&self) -> DriverTransport {
            DriverTransport::with_platform_path(&self.root)
        }
    }

    impl Drop for FakeSysfs {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.root);
        }
    }

    #[test]
    fn rejects_unsupported_commands() {
        let fake = FakeSysfs::new("unsupported");
        let t = fake.transport();
        assert!(matches!(
            t.execute(99, &empty_payload()),
            Err(TransportError::Unsupported(_))
        ));
    }

    #[test]
    fn driver_discovers_gcmd_and_preserves_appsettings_as_unsupported() {
        let fake = FakeSysfs::new("capabilities");
        let text = "122=0x00900011\n96=0x00003004\n16=0x00000883\n60=0x00000001\n82=0x08000020\n";
        std::fs::write(fake.root.join("capabilities"), text).unwrap();
        let transport = fake.transport();
        let caps = transport.read_capabilities().unwrap();
        assert!(caps.power_modes.supports(2));
        assert_eq!(caps.gcmd.unwrap().extended_features, 0x3004);
        assert_eq!(
            response_integer(&transport.execute(96, &empty_payload()).unwrap()).unwrap(),
            0x3004
        );
        assert!(matches!(
            transport.read_app_settings(7, 0, 256),
            Err(TransportError::Unsupported(_))
        ));
        for bad in [
            text.replace("96=0x00003004\n", ""),
            text.replace("0x00003004", "0x80000002"),
            text.replace("0x00003004", "oops"),
            format!("{text}96=0x4\n"),
        ] {
            std::fs::write(fake.root.join("capabilities"), bad).unwrap();
            assert!(transport.read_capabilities().is_err());
        }
    }

    #[test]
    fn writes_curve_to_sysfs() {
        use clevo_proto::fan_curve::{encode_curve, FanCurve, FanPoint};

        let fake = FakeSysfs::new("curvewrite");
        let t = fake.transport();
        let point = |temp, duty_pct| FanPoint { temp, duty_pct };
        let curve = FanCurve {
            cpu: [point(40, 20), point(55, 40), point(75, 70), point(95, 100)],
            gpu1: [point(45, 25), point(60, 45), point(80, 75), point(99, 100)],
            gpu2: [point(0, 0); 4],
        };
        let payload = encode_curve(&curve).unwrap();
        let reply = t.execute(14, &payload).unwrap();
        assert_eq!(response_integer(&reply).unwrap(), 14);

        let written = std::fs::read_to_string(fake.root.join("fan_curve")).unwrap();
        // Points 2 and 3 are surfaced; the write carries raw duty bytes.
        assert!(written.contains("cpu: 0,0 55,"), "written: {written}");
        assert!(written.contains("75,"), "written: {written}");
        assert!(written.contains("gpu1: 0,0 60,"), "written: {written}");

        // Every line must be something the kernel's fan_curve_store accepts.
        // It requires a ':' in each line *before* it looks at the line's name,
        // so an `=`-separated line - like the read side's `fan_count=` - makes
        // the whole write fail with EINVAL. This went unnoticed because the
        // assertions above only checked that the wanted lines were present.
        for line in written.lines() {
            assert!(
                line.contains(':'),
                "line without a ':' would fail the kernel parse: {line:?}"
            );
            assert!(
                ["cpu:", "gpu1:", "gpu2:"]
                    .iter()
                    .any(|p| line.starts_with(p)),
                "unexpected line in a curve write: {line:?}"
            );
        }
    }

    #[test]
    fn curve_write_text_is_accepted_by_the_kernel_rules() {
        // A second, independent check of the exact defect that broke every
        // daemon-driven write: the seed/echo text must not carry the read
        // side's informational `fan_count=` line into the store path.
        let mut payload = [0u8; PAYLOAD_BYTES];
        // cpu and gpu1 populated, gpu2 absent.
        payload[2] = 55;
        payload[3] = 40;
        payload[4] = 75;
        payload[5] = 70;
        payload[6] = 60;
        payload[7] = 45;
        payload[8] = 80;
        payload[9] = 75;

        let text = decode_curve_for_driver(&payload).unwrap();
        assert!(!text.contains("fan_count"), "text: {text}");
        assert!(!text.contains("kb_type"), "text: {text}");
        assert!(text.contains("cpu: 0,0 55,40 75,70 0,0"), "text: {text}");
        assert!(text.contains("gpu2: 0,0 0,0 0,0 0,0"), "text: {text}");
    }

    #[test]
    fn curve_write_rejects_non_increasing_temperatures() {
        use clevo_proto::fan_curve::{encode_curve, FanCurve, FanPoint};

        let fake = FakeSysfs::new("curvebad");
        let t = fake.transport();
        let point = |temp, duty_pct| FanPoint { temp, duty_pct };
        // encode_curve validates, so build the payload by hand to reach the
        // driver's own guard.
        let mut payload = encode_curve(&FanCurve {
            cpu: [point(40, 20), point(55, 40), point(75, 70), point(95, 100)],
            gpu1: [point(45, 25), point(60, 45), point(80, 75), point(99, 100)],
            gpu2: [point(0, 0); 4],
        })
        .unwrap();
        // Force T3 <= T2 for the CPU channel.
        payload[4] = payload[2];
        assert!(matches!(
            t.execute(14, &payload).unwrap_err(),
            TransportError::MalformedResponse(_)
        ));
    }

    #[test]
    fn falls_back_when_raw_status_is_absent() {
        // An older module has no raw_status; the reply must still carry the
        // speeds, and report no temperatures rather than inventing any.
        let fake = FakeSysfs::new("noraw");
        std::fs::remove_file(fake.root.join("raw_status")).unwrap();
        let t = fake.transport();
        let reply = t.execute(CMD_FAN_STATUS.get(), &empty_payload()).unwrap();
        let status = parse_fan_status(response_first_record(&reply).unwrap()).unwrap();
        assert!(status.cpu_rpm() > 0);
        assert_eq!(status.cpu_temp_raw, 0);
        assert_eq!(status.cpu_temp_c(clevo_proto::TdpClass::Raw), None);
        assert_eq!(status.gpu1_temp_c, None);
    }

    #[test]
    fn reads_fan_status_without_hwmon_when_raw_status_exists() {
        let fake = FakeSysfs::new("status");
        std::fs::remove_dir_all(fake.root.join("hwmon")).unwrap();
        let t = fake.transport();
        assert!(t.writable());
        let reply = t.execute(CMD_FAN_STATUS.get(), &empty_payload()).unwrap();
        let status = parse_fan_status(response_first_record(&reply).unwrap()).unwrap();
        assert_eq!(status.cpu_period, 580);
        assert_eq!(status.gpu1_period, 1206);
        assert_eq!(status.gpu2_period, 2048);
        assert_eq!(status.cpu_temp_raw, 87);
        assert_eq!(status.cpu_temp_c(clevo_proto::TdpClass::Raw), Some(87));
        assert_eq!(status.gpu1_temp_c, Some(35));
    }

    #[test]
    fn reads_only_verified_periods_and_never_falls_back_to_full_status() {
        let fake = FakeSysfs::new("fan-periods");
        let transport = fake.transport();
        let path = fake.root.join("fan_periods");
        assert!(!transport.supports_fan_periods());
        assert!(matches!(
            transport.read_fan_periods(),
            Err(TransportError::Io(_))
        ));

        std::fs::write(&path, "1085 0 683\n").unwrap();
        assert!(transport.supports_fan_periods());
        assert_eq!(transport.read_fan_periods().unwrap(), [1085, 0, 683]);

        for invalid in ["1085 0", "0 1 2 3", "bad 0 0", "65536 0 0"] {
            std::fs::write(&path, invalid).unwrap();
            assert!(matches!(
                transport.read_fan_periods(),
                Err(TransportError::MalformedResponse(_))
            ));
        }
    }

    #[test]
    fn does_not_retry_through_hwmon_when_raw_status_is_invalid() {
        let fake = FakeSysfs::new("badstatus");
        let t = fake.transport();
        let invalid_hex = format!("len=25\n{}gg\n", "00".repeat(24));
        for raw in ["len=42\n00\n", &invalid_hex, "len=1\n00\n"] {
            std::fs::write(fake.root.join("raw_status"), raw).unwrap();
            assert!(matches!(
                t.execute(CMD_FAN_STATUS.get(), &empty_payload()),
                Err(TransportError::MalformedResponse(_))
            ));
        }
    }

    #[test]
    fn rpm_to_period_inverts_the_parser() {
        use clevo_proto::fan_status::period_raw_to_rpm;
        for rpm in [0u32, 1000, 2089, 3718, 6074] {
            let raw = rpm_to_period(rpm);
            if rpm == 0 {
                assert_eq!(period_raw_to_rpm(raw), 0);
            } else {
                // The 42-byte field is coarse; allow a small rounding error.
                let back = period_raw_to_rpm(raw) as i64;
                assert!(
                    (back - rpm as i64).abs() <= rpm as i64 / 50 + 2,
                    "rpm {rpm} -> period {raw} -> back {back}"
                );
            }
        }
    }
    #[test]
    fn reads_curve_from_sysfs() {
        let fake = FakeSysfs::new("curve");
        let t = fake.transport();
        let reply = t
            .execute(CMD_FAN_CURVE_READ.get(), &empty_payload())
            .unwrap();
        let info = parse_curve(response_first_record(&reply).unwrap()).unwrap();
        assert_eq!(info.fan_count, 2);
        assert_eq!(info.kb_type, 6);
        assert_eq!(info.curve.cpu[0].temp, 40);
        assert_eq!(info.curve.cpu[3].temp, 100);
        assert_eq!(info.curve.gpu1[3].temp, 99);
    }

    #[test]
    fn writes_fan_mode() {
        let fake = FakeSysfs::new("fanmode");
        let t = fake.transport();
        let payload = build_subcommand_payload(1, SUB_FAN_MODE); // max
        let reply = t.execute(CMD_MAIN.get(), &payload).unwrap();
        assert_eq!(response_integer(&reply).unwrap(), 121);
        assert_eq!(
            std::fs::read_to_string(fake.root.join("fan_mode"))
                .unwrap()
                .trim(),
            "max"
        );
    }

    #[test]
    fn writes_custom_fan_mode_and_reads_it_back() {
        let fake = FakeSysfs::new("custommode");
        let t = fake.transport();
        let payload = build_subcommand_payload(6, SUB_FAN_MODE); // custom
        let reply = t.execute(CMD_MAIN.get(), &payload).unwrap();
        assert_eq!(response_integer(&reply).unwrap(), 121);
        assert_eq!(
            std::fs::read_to_string(fake.root.join("fan_mode"))
                .unwrap()
                .trim(),
            "custom"
        );
        // The snapshot must report the same value the write used, not UNSET.
        assert_eq!(t.current_modes().unwrap().0, Some(6));
    }

    #[test]
    fn writes_perf_mode() {
        let fake = FakeSysfs::new("perfmode");
        let t = fake.transport();
        let payload = build_subcommand_payload(2, SUB_POWER_MODE); // performance
        t.execute(CMD_MAIN.get(), &payload).unwrap();
        assert_eq!(
            std::fs::read_to_string(fake.root.join("perf_mode"))
                .unwrap()
                .trim(),
            "performance"
        );
    }

    #[test]
    fn writes_and_reads_mode4_and_rejects_bare_4() {
        let fake = FakeSysfs::new("mode4");
        let t = fake.transport();
        let payload = build_subcommand_payload(0x42, SUB_POWER_MODE);
        t.execute(CMD_MAIN.get(), &payload).unwrap();
        assert_eq!(
            std::fs::read_to_string(fake.root.join("perf_mode"))
                .unwrap()
                .trim(),
            "mode4"
        );
        assert_eq!(t.current_modes().unwrap().1, Some(0x42));

        let bad = build_subcommand_payload(4, SUB_POWER_MODE);
        let err = t.execute(CMD_MAIN.get(), &bad).unwrap_err();
        assert!(matches!(err, TransportError::Unsupported(_)));
    }

    #[test]
    fn reads_and_decodes_ec_perf_reg_when_present() {
        let fake = FakeSysfs::new("ecperfreg");
        let t = fake.transport();
        assert_eq!(t.read_ec_perf_reg().unwrap(), None);

        std::fs::write(fake.root.join("ec_perf_reg"), "0x81 mode4\n").unwrap();
        assert_eq!(
            t.read_ec_perf_reg().unwrap(),
            Some(EcPerfReg {
                raw: 0x81,
                mode: Some(0x42),
            })
        );

        std::fs::write(fake.root.join("ec_perf_reg"), "0x94 performance\n").unwrap();
        assert_eq!(
            t.read_ec_perf_reg().unwrap(),
            Some(EcPerfReg {
                raw: 0x94,
                mode: Some(2),
            })
        );

        std::fs::write(fake.root.join("ec_perf_reg"), "0x00 unknown\n").unwrap();
        assert_eq!(
            t.read_ec_perf_reg().unwrap(),
            Some(EcPerfReg {
                raw: 0x00,
                mode: None,
            })
        );
    }

    #[test]
    fn rejects_unknown_mode_values() {
        let fake = FakeSysfs::new("badmode");
        let t = fake.transport();
        let payload = build_subcommand_payload(3, SUB_FAN_MODE); // silent: no driver name
        let err = t.execute(CMD_MAIN.get(), &payload).unwrap_err();
        assert!(matches!(err, TransportError::Unsupported(_)));
    }

    #[test]
    fn curve_write_is_now_supported() {
        use clevo_proto::fan_curve::{encode_curve, FanCurve, FanPoint};

        let fake = FakeSysfs::new("curveok");
        let t = fake.transport();
        let point = |temp, duty_pct| FanPoint { temp, duty_pct };
        let curve = FanCurve {
            cpu: [point(40, 20), point(55, 40), point(75, 70), point(95, 100)],
            gpu1: [point(45, 25), point(60, 45), point(80, 75), point(99, 100)],
            gpu2: [point(0, 0); 4],
        };
        let payload = encode_curve(&curve).unwrap();
        assert!(t.execute(14, &payload).is_ok());
    }

    #[test]
    fn reads_current_modes_from_sysfs() {
        let fake = FakeSysfs::new("modes");
        let t = fake.transport();
        // FakeSysfs writes fan_mode="auto" and perf_mode="unknown".
        let (fan, perf) = t.current_modes().unwrap();
        assert_eq!(fan, Some(0)); // auto
        assert_eq!(perf, None); // "unknown" is not a known mode
    }
}
