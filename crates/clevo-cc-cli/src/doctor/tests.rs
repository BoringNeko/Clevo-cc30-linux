use super::*;
use clevo_transport::error::TransportResult;
use clevo_transport::{MockTransport, TransportError, PAYLOAD_BYTES};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Mutex;

static NEXT_TEMP: AtomicUsize = AtomicUsize::new(0);

struct Fixture(PathBuf);

impl Fixture {
    fn new() -> Self {
        let path = std::env::temp_dir().join(format!(
            "clevo-doctor-{}-{}",
            std::process::id(),
            NEXT_TEMP.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    fn put(&self, path: &str, contents: &str) {
        let path = self.0.join(path.trim_start_matches('/'));
        fs::create_dir_all(path.parent().unwrap()).unwrap();
        fs::write(path, contents).unwrap();
    }

    fn system(&self, choice: TransportChoice) -> System {
        System::new(self.0.clone(), choice)
    }
}

impl Drop for Fixture {
    fn drop(&mut self) {
        fs::remove_dir_all(&self.0).unwrap();
    }
}

fn check<'a>(report: &'a Report, id: &str) -> &'a Check {
    report
        .checks
        .iter()
        .find(|check| check.id == id)
        .unwrap_or_else(|| panic!("missing {id}"))
}

#[test]
fn optional_interfaces_are_skipped_and_rgb15_does_not_require_ite() {
    let fixture = Fixture::new();
    fixture.put("/sys/devices/platform/CLV0001:00/keyboard_rgb", "");
    fixture.put("/sys/class/power_supply/BAT0/type", "Battery\n");
    fixture.put("/sys/class/power_supply/BAT0/capacity", "83\n");
    fixture.put("/sys/class/power_supply/BAT0/status", "Discharging\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/etc/clevo-cc/clevod.toml"), &mut report);
    assert_eq!(report.summary().fail, 0);
    assert_eq!(check(&report, "keyboard.rgb15").status, Status::Pass);
    assert_eq!(check(&report, "keyboard.ite").status, Status::Skip);
    assert_eq!(check(&report, "acpi_call.interface").status, Status::Skip);
    assert_eq!(check(&report, "battery.BAT0.capacity").status, Status::Pass);
    assert_eq!(
        check(&report, "battery.BAT0.charge_control_end_threshold").status,
        Status::Skip
    );
    assert_eq!(check(&report, "platform_profile").status, Status::Skip);
    assert_eq!(check(&report, "power.flexicharger").status, Status::Skip);
    assert_eq!(check(&report, "driver.ec_perf_reg").status, Status::Skip);
    assert_eq!(check(&report, "driver.mux_status").status, Status::Skip);
    assert_eq!(check(&report, "dmi.support_tier").status, Status::Warn);
    assert_eq!(check(&report, "kernel.lockdown").status, Status::Skip);
    assert_eq!(check(&report, "hotkey.config").status, Status::Skip);
    assert_eq!(check(&report, "hotkey.evdev").status, Status::Skip);
    assert_eq!(check(&report, "hotkey.osd").status, Status::Skip);
    assert_eq!(check(&report, "config.schema").status, Status::Skip);
}

#[test]
fn doctor_checks_hotkey_config_and_evdev_readability() {
    let fixture = Fixture::new();
    fixture.put(
        "/etc/clevo-cc/hotkeys.toml",
        &crate::hotkey::config::default_template(),
    );
    fixture.put(
        "/proc/bus/input/devices",
        "N: Name=\"AT Translated Set 2 keyboard\"\nH: Handlers=sysrq kbd event4\nB: KEY=1\n",
    );
    fixture.put("/dev/input/event4", "");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    assert_eq!(check(&report, "hotkey.config").status, Status::Pass);
    assert_eq!(check(&report, "hotkey.evdev").status, Status::Pass);
    assert!(check(&report, "hotkey.evdev")
        .detail
        .contains("AT Translated Set 2 keyboard"));

    // Invalid hotkeys.toml reports Fail clearly.
    fixture.put("/etc/clevo-cc/hotkeys.toml", "schema_version = 999\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    assert_eq!(check(&report, "hotkey.config").status, Status::Fail);
}

#[test]
fn doctor_classifies_dmi_support_tiers() {
    // Verified Tier A chassis.
    let verified = Fixture::new();
    verified.put("/sys/class/dmi/id/sys_vendor", "COLORFUL\n");
    verified.put("/sys/class/dmi/id/product_name", "P15 23\n");
    verified.put("/sys/class/dmi/id/board_name", "P15 23\n");
    verified.put("/sys/class/dmi/id/bios_version", "1.07.09COLO1\n");
    let mut report = Report::new("Dbus");
    verified
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let tier = check(&report, "dmi.support_tier");
    assert_eq!(tier.status, Status::Pass);
    assert!(tier.detail.contains("tier=A (verified)"));
    assert!(tier.detail.contains("COLORFUL P15 23"));
    assert!(tier.detail.contains("bios=1.07.09COLO1"));
    assert!(tier.suggestion.is_none());

    // Unverified Clevo chassis -> Tier C warning with porting checklist guidance.
    let unknown = Fixture::new();
    unknown.put("/sys/class/dmi/id/sys_vendor", "HASEE\n");
    unknown.put("/sys/class/dmi/id/product_name", "Z8-DA7NP\n");
    unknown.put("/sys/class/dmi/id/board_name", "NP5x_NP7x_PNP\n");
    unknown.put("/sys/class/dmi/id/bios_version", "1.07.02THS1\n");
    let mut report = Report::new("Dbus");
    unknown
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let tier = check(&report, "dmi.support_tier");
    assert_eq!(tier.status, Status::Warn);
    assert!(tier.detail.contains("tier=C (unverified model)"));
    assert!(tier.detail.contains("sys_vendor=HASEE"));
    assert!(tier.detail.contains("bios=1.07.02THS1"));
    assert!(tier.suggestion.as_deref().is_some_and(
        |s| s.contains("docs/porting-checklist.md") && s.contains("scripts/verify-acpi.sh")
    ));

    // Incomplete DMI -> Tier C warning rather than false Tier A match.
    let partial = Fixture::new();
    partial.put("/sys/class/dmi/id/sys_vendor", "COLORFUL\n");
    partial.put("/sys/class/dmi/id/product_name", "P15 23\n");
    let mut report = Report::new("Dbus");
    partial
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let tier = check(&report, "dmi.support_tier");
    assert_eq!(tier.status, Status::Warn);
    assert!(tier.detail.contains("tier=C (incomplete DMI)"));

    // Missing DMI -> unknown warning.
    let missing = Fixture::new();
    let mut report = Report::new("Dbus");
    missing
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let tier = check(&report, "dmi.support_tier");
    assert_eq!(tier.status, Status::Warn);
    assert!(tier.detail.contains("tier=unknown"));
}

#[test]
fn doctor_reports_mux_status_and_write_unlock_state() {
    let fixture = Fixture::new();
    fixture.put("/sys/devices/platform/CLV0001:00/mux_status", "3 6 0\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let status = check(&report, "driver.mux_status");
    assert_eq!(status.status, Status::Pass);
    assert!(status.detail.contains("current=hybrid (3)"));
    assert!(status.detail.contains("supported=0x06 [discrete, hybrid]"));
    assert!(status.detail.contains("requested=none (0)"));
    let mode = check(&report, "driver.mux_mode");
    assert_eq!(mode.status, Status::Skip);
    assert!(mode
        .suggestion
        .as_deref()
        .is_some_and(|s| s.contains("force_mux=1")));

    fixture.put("/sys/devices/platform/CLV0001:00/mux_status", "3 6 2\n");
    fixture.put("/sys/devices/platform/CLV0001:00/mux_mode", "");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let status = check(&report, "driver.mux_status");
    assert_eq!(status.status, Status::Pass);
    assert!(status.detail.contains("requested=discrete (2)"));
    assert_eq!(check(&report, "driver.mux_mode").status, Status::Pass);

    fixture.put("/sys/devices/platform/CLV0001:00/mux_status", "9 0 0\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    assert_eq!(check(&report, "driver.mux_status").status, Status::Warn);
}

#[test]
fn doctor_checks_persisted_mux_pending_against_live_mux_status() {
    let fixture = Fixture::new();
    fixture.put(
        "/etc/clevo-cc/clevod.toml",
        "schema_version = 8\n[mux_pending]\nfrom_mode = 3\ntarget_mode = 2\nsubmitted_at_unix = 1797100000\n",
    );
    // Same boot awaiting reboot -> Pass.
    fixture.put("/sys/devices/platform/CLV0001:00/mux_status", "3 6 2\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/etc/clevo-cc/clevod.toml"), &mut report);
    assert_eq!(check(&report, "driver.mux_pending").status, Status::Pass);
    assert!(check(&report, "driver.mux_pending")
        .detail
        .contains("awaiting reboot"));

    // Rebooted without applying -> Warn.
    fixture.put("/sys/devices/platform/CLV0001:00/mux_status", "3 6 0\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/etc/clevo-cc/clevod.toml"), &mut report);
    assert_eq!(check(&report, "driver.mux_pending").status, Status::Warn);
    assert!(check(&report, "driver.mux_pending")
        .detail
        .contains("did not take effect"));

    // Rebooted into target -> Pass.
    fixture.put("/sys/devices/platform/CLV0001:00/mux_status", "2 6 0\n");
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/etc/clevo-cc/clevod.toml"), &mut report);
    assert_eq!(check(&report, "driver.mux_pending").status, Status::Pass);
}

#[test]
fn doctor_reports_native_flexicharger_and_battery_binding() {
    let fixture = Fixture::new();
    fixture.put("/sys/class/power_supply/BAT0/type", "Battery\n");
    fixture.put(
        "/sys/class/power_supply/BAT0/device/firmware_node/path",
        "\\_SB_.BAT0\n",
    );
    fixture.put(
        "/sys/devices/platform/CLV0001:00/flexicharger",
        "battery=\\_SB_.BAT0\nenabled=1\nstart=40\nend=80\nstart_values=40 50 60 70 80 95\nend_values=60 70 80 90 100\n",
    );
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let fc = check(&report, "power.flexicharger");
    assert_eq!(fc.status, Status::Pass);
    assert!(fc.detail.contains("matched: BAT0"));
    assert!(fc.detail.contains("enabled=true"));
    assert!(fc.detail.contains("window=40-80%"));

    // Unmatched ACPI battery path warns instead of silently claiming Pass.
    fixture.put(
        "/sys/class/power_supply/BAT0/device/firmware_node/path",
        "\\_SB_.BAT1\n",
    );
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let fc = check(&report, "power.flexicharger");
    assert_eq!(fc.status, Status::Warn);
    assert!(fc.detail.contains("no matching power_supply battery"));

    // Malformed flexicharger text warns clearly.
    fixture.put(
        "/sys/devices/platform/CLV0001:00/flexicharger",
        "battery=\\_SB_.BAT0\nenabled=1\nstart=90\nend=80\nstart_values=40 90\nend_values=80 100\n",
    );
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    assert_eq!(check(&report, "power.flexicharger").status, Status::Warn);
}

#[test]
fn doctor_enumerates_class_platform_profile_and_falls_back_to_legacy() {
    let fixture = Fixture::new();
    fixture.put(
        "/sys/class/platform-profile/platform-profile-0/name",
        "acpi-tad\n",
    );
    fixture.put(
        "/sys/class/platform-profile/platform-profile-0/profile",
        "balanced\n",
    );
    fixture.put(
        "/sys/class/platform-profile/platform-profile-1/name",
        "clevo-cc\n",
    );
    fixture.put(
        "/sys/class/platform-profile/platform-profile-1/profile",
        "performance\n",
    );
    fixture.put(
        "/sys/class/platform-profile/platform-profile-1/choices",
        "low-power quiet balanced performance\n",
    );
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let providers = check(&report, "platform_profile.providers");
    assert_eq!(providers.status, Status::Pass);
    assert!(providers.detail.contains("clevo-cc at platform-profile-1"));
    assert!(providers.detail.contains("platform-profile-0=acpi-tad"));
    let profile = check(&report, "platform_profile");
    assert_eq!(profile.status, Status::Pass);
    assert!(profile.detail.contains("platform-profile-1/profile"));
    assert!(profile.detail.contains("performance"));
    let choices = check(&report, "platform_profile_choices");
    assert_eq!(choices.status, Status::Pass);
    assert!(choices
        .detail
        .contains("low-power quiet balanced performance"));

    // Non-clevo provider only: warns on providers and falls back to legacy check.
    let other = Fixture::new();
    other.put(
        "/sys/class/platform-profile/platform-profile-0/name",
        "acpi-tad\n",
    );
    other.put("/sys/firmware/acpi/platform_profile", "balanced\n");
    other.put(
        "/sys/firmware/acpi/platform_profile_choices",
        "low-power balanced performance\n",
    );
    let mut report = Report::new("Dbus");
    other
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let providers = check(&report, "platform_profile.providers");
    assert_eq!(providers.status, Status::Warn);
    assert!(providers.detail.contains("no clevo-cc provider"));
    assert_eq!(check(&report, "platform_profile").status, Status::Pass);

    // Legacy-only kernel with platform_profile_available=1.
    let legacy = Fixture::new();
    legacy.put(
        "/sys/devices/platform/CLV0001:00/platform_profile_available",
        "1\n",
    );
    legacy.put("/sys/firmware/acpi/platform_profile", "quiet\n");
    legacy.put(
        "/sys/firmware/acpi/platform_profile_choices",
        "low-power quiet balanced performance\n",
    );
    let mut report = Report::new("Dbus");
    legacy
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let profile = check(&report, "platform_profile");
    assert_eq!(profile.status, Status::Pass);
    assert!(profile.detail.contains("driver=clevo-cc"));
    assert!(profile.detail.contains("quiet"));
}

#[test]
fn doctor_reports_ec_mode4_state_from_ec_perf_reg() {
    let fixture = Fixture::new();
    fixture.put(
        "/sys/devices/platform/CLV0001:00/ec_perf_reg",
        "0x81 mode4\n",
    );
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let mode4 = check(&report, "driver.ec_perf_reg");
    assert_eq!(mode4.status, Status::Pass);
    assert!(mode4.detail.contains("raw=0x81"));
    assert!(mode4.detail.contains("EC Mode 4 active"));

    fixture.put(
        "/sys/devices/platform/CLV0001:00/ec_perf_reg",
        "0x84 performance\n",
    );
    let mut report = Report::new("Dbus");
    fixture
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let perf = check(&report, "driver.ec_perf_reg");
    assert_eq!(perf.status, Status::Pass);
    assert!(perf.detail.contains("raw=0x84"));
    assert!(perf.detail.contains("EC Mode 4 inactive"));
}

#[test]
fn missing_driver_keeps_later_configuration_and_power_checks() {
    let fixture = Fixture::new();
    fixture.put("/etc/clevo-cc/clevod.toml", "perf_mode = 2\n");
    let mut report = Report::new("Driver");
    fixture
        .system(TransportChoice::Driver)
        .collect(Path::new("/etc/clevo-cc/clevod.toml"), &mut report);
    assert!(report.summary().fail > 0);
    assert_eq!(check(&report, "driver.binding").status, Status::Fail);
    assert_eq!(check(&report, "driver.fans").status, Status::Fail);
    assert_eq!(check(&report, "battery").status, Status::Skip);
    assert_eq!(check(&report, "config.schema").status, Status::Pass);
}

#[test]
fn kernel_configuration_distinguishes_disabled_from_unknown() {
    let fixture = Fixture::new();
    fixture.put("/proc/sys/kernel/osrelease", "test-kernel\n");
    for (text, status) in [
        (None, Status::Warn),
        (Some("# CONFIG_ACPI is not set\n"), Status::Fail),
        (Some("CONFIG_ACPI=y\n"), Status::Pass),
    ] {
        if let Some(text) = text {
            fixture.put("/boot/config-test-kernel", text);
        }
        let mut report = Report::new("Driver");
        fixture.system(TransportChoice::Driver).kernel(&mut report);
        assert_eq!(check(&report, "kernel.acpi").status, status);
    }
}

#[test]
fn acpi_status_accepts_decimal_and_hex_but_rejects_disabled_device() {
    let fixture = Fixture::new();
    for (text, fail) in [
        ("15\n", false),
        ("0x0f\n", false),
        ("0\n", true),
        ("malformed\n", true),
    ] {
        fixture.put("/sys/bus/acpi/devices/CLV0001:00/status", text);
        let mut report = Report::new("Driver");
        fixture
            .system(TransportChoice::Driver)
            .collect(Path::new("/missing.toml"), &mut report);
        assert_eq!(
            report
                .checks
                .iter()
                .any(|check| check.id == "acpi.device_status" && check.status == Status::Fail),
            fail
        );
    }
}

#[test]
fn config_parser_handles_legacy_invalid_and_newer_schemas_without_writes() {
    let fixture = Fixture::new();
    let cases = [
        (
            "schema_version = 1\nperf_mode = 2\n".to_string(),
            Status::Pass,
        ),
        ("perf_mode = \"wrong type\"\n".to_string(), Status::Fail),
        ("invalid = [\n".to_string(), Status::Fail),
        (
            format!("schema_version = {}\n", clevod::config::SCHEMA_VERSION + 1),
            Status::Fail,
        ),
    ];
    for (text, expected) in cases {
        fixture.put("/etc/clevo-cc/clevod.toml", &text);
        let mut report = Report::new("Dbus");
        fixture
            .system(TransportChoice::Dbus)
            .installation(Path::new("/etc/clevo-cc/clevod.toml"), &mut report);
        assert_eq!(check(&report, "config.schema").status, expected);
        assert_eq!(
            fs::read_to_string(fixture.0.join("etc/clevo-cc/clevod.toml")).unwrap(),
            text
        );
        assert!(!fixture.0.join("etc/clevo-cc/clevod.toml.tmp").exists());
    }
}

#[test]
fn active_group_membership_uses_process_credentials_not_group_member_list() {
    let fixture = Fixture::new();
    fixture.put("/etc/group", "clevo-cc:x:987:user\n");
    for (groups, expected) in [("1000", Status::Skip), ("1000 987", Status::Pass)] {
        fixture.put("/proc/self/status", &format!("Name:\tprivate\nUid:\t1000 1000 1000 1000\nGid:\t1000 1000 1000 1000\nGroups:\t{groups}\n"));
        let mut report = Report::new("Driver");
        fixture
            .system(TransportChoice::Driver)
            .installation(Path::new("/missing.toml"), &mut report);
        assert_eq!(check(&report, "permissions.group").status, expected);
        assert!(!check(&report, "permissions.identity")
            .detail
            .contains("private"));
    }
}

#[test]
fn hidraw_probe_matches_vendor_product_without_opening_the_device() {
    let fixture = Fixture::new();
    fixture.put(
        "/sys/class/hidraw/hidraw7/device/uevent",
        "HID_ID=0003:0000048D:00008910\n",
    );
    fixture.put(
        "/sys/class/hidraw/hidraw8/device/uevent",
        "HID_ID=0003:0000048D:00008911\n",
    );
    fixture.put("/dev/hidraw7", "unchanged");
    let mut report = Report::new("Driver");
    fixture
        .system(TransportChoice::Driver)
        .keyboard(&mut report);
    assert_eq!(check(&report, "keyboard.ite").status, Status::Pass);
    assert_eq!(
        report
            .checks
            .iter()
            .filter(|check| check.id == "keyboard.ite")
            .count(),
        1
    );
    assert_eq!(
        fs::read_to_string(fixture.0.join("dev/hidraw7")).unwrap(),
        "unchanged"
    );
}

struct QueryOnly {
    inner: MockTransport,
    queries: Mutex<Vec<u32>>,
}

impl Transport for QueryOnly {
    fn execute(&self, command: u32, payload: &[u8; PAYLOAD_BYTES]) -> TransportResult<Vec<u8>> {
        assert!(matches!(command, 12 | 13 | 122 | 96 | 16 | 60 | 82));
        self.queries.lock().unwrap().push(command);
        if command == 12 {
            Err(TransportError::Io("injected firmware error".into()))
        } else {
            self.inner.execute(command, payload)
        }
    }

    fn read_app_settings(&self, _: u8, _: u16, _: u16) -> TransportResult<Vec<u8>> {
        Err(TransportError::Unsupported("AppSettings skipped".into()))
    }

    fn write_app_settings(&self, _: u8, _: u16, _: &[u8]) -> TransportResult<()> {
        panic!("doctor attempted a write")
    }

    fn kind(&self) -> TransportKind {
        TransportKind::Driver
    }
}

#[test]
fn failed_hardware_query_does_not_hide_gcmd_and_never_uses_write_commands() {
    let transport = QueryOnly {
        inner: MockTransport::from_fixture_str(include_str!("../../../../fixtures/gcmd.fixture"))
            .unwrap(),
        queries: Mutex::new(Vec::new()),
    };
    let mut report = Report::new("Driver");
    probe_transport(&transport, &mut report);
    assert_eq!(check(&report, "hardware.fan_status").status, Status::Fail);
    assert_eq!(check(&report, "hardware.capabilities").status, Status::Pass);
    assert!(check(&report, "hardware.capabilities")
        .detail
        .contains("GCMD"));
    assert_eq!(
        *transport.queries.lock().unwrap(),
        [12, 13, 122, 96, 16, 60, 82]
    );
}

#[test]
fn json_is_complete_and_exit_status_depends_on_failures_only() {
    let mut report = Report::new("Driver");
    report.add("optional", Status::Skip, "unsupported", "");
    report.add("warning", Status::Warn, "permissions", "check permissions");
    let mut out = Vec::new();
    assert!(report.write(true, &mut out).unwrap());
    report.add("broken", Status::Fail, "firmware error", "read logs");
    out.clear();
    assert!(!report.write(true, &mut out).unwrap());
    let value: serde_json::Value = serde_json::from_slice(&out).unwrap();
    assert_eq!(value["report_version"], 1);
    assert_eq!(value["changes_made"], false);
    assert_eq!(value["summary"]["fail"], 1);
    assert_eq!(value["checks"][2]["suggestion"], "read logs");
}

#[test]
fn doctor_reports_kernel_lockdown_and_mok_guidance() {
    // Lockdown disabled -> Pass.
    let unlocked = Fixture::new();
    unlocked.put(
        "/sys/kernel/security/lockdown",
        "[none] integrity confidentiality\n",
    );
    let mut report = Report::new("Dbus");
    unlocked
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let lockdown = check(&report, "kernel.lockdown");
    assert_eq!(lockdown.status, Status::Pass);
    assert!(lockdown.detail.contains("none"));
    assert!(lockdown.suggestion.is_none());

    // Lockdown integrity + clevo_cc absent -> Warn with MOK guidance.
    let locked = Fixture::new();
    locked.put(
        "/sys/kernel/security/lockdown",
        "none [integrity] confidentiality\n",
    );
    locked.put("/var/lib/dkms/mok.pub", "fake-der");
    let mut report = Report::new("Dbus");
    locked
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let lockdown = check(&report, "kernel.lockdown");
    assert_eq!(lockdown.status, Status::Warn);
    assert!(lockdown.detail.contains("integrity"));
    assert!(lockdown.detail.contains("Key was rejected by service"));
    assert!(lockdown
        .suggestion
        .as_deref()
        .is_some_and(|s| s.contains("mokutil --import /var/lib/dkms/mok.pub")));

    // Ubuntu/Pop!_OS shim-signed MOK fallback path when /var/lib/dkms/mok.pub is absent.
    let ubuntu_locked = Fixture::new();
    ubuntu_locked.put(
        "/sys/kernel/security/lockdown",
        "none integrity [confidentiality]\n",
    );
    ubuntu_locked.put("/var/lib/shim-signed/mok/MOK.der", "fake-der");
    let mut report = Report::new("Dbus");
    ubuntu_locked
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let lockdown = check(&report, "kernel.lockdown");
    assert_eq!(lockdown.status, Status::Warn);
    assert!(lockdown
        .suggestion
        .as_deref()
        .is_some_and(|s| s.contains("mokutil --import /var/lib/shim-signed/mok/MOK.der")));

    // Lockdown active + clevo_cc already loaded (MOK enrolled) -> Pass without nagging.
    let enrolled = Fixture::new();
    enrolled.put(
        "/sys/kernel/security/lockdown",
        "none [integrity] confidentiality\n",
    );
    fs::create_dir_all(enrolled.0.join("sys/module/clevo_cc")).unwrap();
    let mut report = Report::new("Dbus");
    enrolled
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    let lockdown = check(&report, "kernel.lockdown");
    assert_eq!(lockdown.status, Status::Pass);
    assert!(lockdown.detail.contains("clevo_cc is loaded"));
    assert!(lockdown.suggestion.is_none());

    // Malformed lockdown text -> Warn.
    let malformed = Fixture::new();
    malformed.put("/sys/kernel/security/lockdown", "unexpected\n");
    let mut report = Report::new("Dbus");
    malformed
        .system(TransportChoice::Dbus)
        .collect(Path::new("/missing.toml"), &mut report);
    assert_eq!(check(&report, "kernel.lockdown").status, Status::Warn);
}
