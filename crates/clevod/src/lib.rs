//! `clevod` — the privileged Clevo control-center daemon.
//!
//! The daemon is the **only** long-lived process that talks to the hardware. It
//! polls the EC through a [`clevo_transport::Transport`], caches the last known
//! state with explicit freshness, persists user choices, and exposes everything
//! over the system D-Bus (`org.clevo.CC`). CLI and UI must go through D-Bus
//! rather than reaching the hardware directly.
//!
//! Module map:
//! * [`config`]  — versioned TOML persistence (pure + `load`/`save`).
//! * [`state`]   — cached state model with `fresh`/`stale`/`unknown`.
//! * [`service`] — poll/read/write control flow, transport-agnostic.
//! * [`dbus`]    — the `org.clevo.CC` interface (thin layer over [`service`]).
//!
//! Everything except [`dbus`] and the binary is unit tested without a bus.

#![forbid(unsafe_code)]
#![warn(missing_docs)]

pub mod config;
pub mod dbus;
pub mod policy;
pub mod power;
pub mod resume;
pub mod service;
pub mod state;

pub use service::{
    fan_mode_name, fan_mode_value, perf_mode_name, perf_mode_value, RecheckOutcome, Service,
};

/// The well-known D-Bus name the daemon claims.
pub const DBUS_NAME: &str = "org.clevo.CC";

/// Object path of the daemon's single managed object.
pub const DBUS_PATH: &str = "/org/clevo/CC";

/// D-Bus interface name.
pub const DBUS_INTERFACE: &str = "org.clevo.CC";

#[cfg(test)]
mod tests {
    use super::*;
    use clevo_proto::command::{
        CMD_FAN_CURVE_READ, CMD_FAN_CURVE_WRITE, CMD_FAN_STATUS, CMD_MAIN, SUB_FAN_MODE,
    };
    use clevo_proto::constants::PAYLOAD_LEN;
    use clevo_proto::fan_curve::{FanCurve, FanPoint};
    use clevo_transport::{
        AcpiKeyboard, Color, KeyboardMode, MockKeyboard, MockTransport, Transport, TransportError,
        TransportKind,
    };
    use std::sync::atomic::{AtomicU64, Ordering};
    use std::sync::{Arc, Mutex};

    fn mock(fixture: &str) -> Box<dyn clevo_transport::Transport> {
        Box::new(MockTransport::from_fixture_str(fixture).expect("fixture"))
    }

    const FIXTURE: &str = include_str!("../tests/fixtures/test.fixture");

    /// A recorded `(command, payload)` exchange.
    type RecordedCall = (u32, [u8; PAYLOAD_LEN]);

    #[derive(Clone, Default)]
    struct RecordingTransport {
        calls: Arc<Mutex<Vec<RecordedCall>>>,
        fan_periods: Option<Arc<Mutex<Option<[u16; 3]>>>>,
        fail_command: Option<u32>,
        replay: Option<MockTransport>,
    }

    impl RecordingTransport {
        fn calls(&self) -> Vec<RecordedCall> {
            self.calls.lock().unwrap().clone()
        }

        /// The recorded calls that actually change hardware state.
        ///
        /// The daemon also *reads* the curve to snapshot the factory table, and
        /// these tests are about write ordering: filtering to the two write
        /// commands keeps them asserting the thing they name.
        fn writes(&self) -> Vec<RecordedCall> {
            self.calls()
                .into_iter()
                .filter(|(command, _)| {
                    *command == CMD_FAN_CURVE_WRITE.get() || *command == CMD_MAIN.get()
                })
                .collect()
        }
    }

    impl Transport for RecordingTransport {
        fn supports_fan_periods(&self) -> bool {
            self.fan_periods.is_some()
        }

        fn read_fan_periods(&self) -> Result<[u16; 3], TransportError> {
            self.fan_periods
                .as_ref()
                .and_then(|periods| *periods.lock().unwrap())
                .ok_or_else(|| TransportError::Io("could not read fan periods".into()))
        }

        fn execute(
            &self,
            command: u32,
            payload: &[u8; PAYLOAD_LEN],
        ) -> Result<Vec<u8>, TransportError> {
            self.calls.lock().unwrap().push((command, *payload));
            if self.fail_command == Some(command) {
                return Err(TransportError::Io(format!("command {command} failed")));
            }
            self.replay
                .as_ref()
                .map_or_else(|| Ok(Vec::new()), |replay| replay.execute(command, payload))
        }

        fn read_app_settings(
            &self,
            page: u8,
            offset: u16,
            len: u16,
        ) -> Result<Vec<u8>, TransportError> {
            if page == 7 && offset == 0 && usize::from(len) == PAYLOAD_LEN {
                let mut page = vec![0; PAYLOAD_LEN];
                page[17] = 0x0f;
                return Ok(page);
            }
            Err(TransportError::Unsupported("test transport".into()))
        }

        fn write_app_settings(
            &self,
            _page: u8,
            _offset: u16,
            _data: &[u8],
        ) -> Result<(), TransportError> {
            Err(TransportError::Unsupported("test transport".into()))
        }

        fn kind(&self) -> TransportKind {
            TransportKind::Mock
        }

        fn writable(&self) -> bool {
            true
        }
    }

    fn curve() -> FanCurve {
        let point = |temp, duty_pct| FanPoint { temp, duty_pct };
        FanCurve {
            cpu: [point(40, 20), point(55, 40), point(75, 70), point(100, 100)],
            gpu1: [point(40, 20), point(55, 40), point(75, 70), point(100, 100)],
            gpu2: [point(0, 0); 4],
        }
    }

    #[test]
    fn mode_name_helpers_round_trip() {
        for name in ["auto", "max", "maxq", "quiet"] {
            let v = fan_mode_value(name).unwrap();
            assert_eq!(fan_mode_name(v), Some(name));
        }
        for name in [
            "quiet",
            "pwrsaving",
            "performance",
            "entertainment",
            "mode4",
        ] {
            let v = perf_mode_value(name).unwrap();
            assert_eq!(perf_mode_name(v), Some(name));
        }
        assert_eq!(perf_mode_value("mode4"), Some(0x42));
        assert_eq!(perf_mode_name(4), None);
    }

    struct GcmdTransport {
        mock: MockTransport,
        writes: Arc<Mutex<usize>>,
    }

    impl Transport for GcmdTransport {
        fn execute(
            &self,
            command: u32,
            payload: &[u8; PAYLOAD_LEN],
        ) -> Result<Vec<u8>, TransportError> {
            if command == CMD_MAIN.get() {
                *self.writes.lock().unwrap() += 1;
            }
            self.mock.execute(command, payload)
        }

        fn read_app_settings(
            &self,
            _page: u8,
            _offset: u16,
            _len: u16,
        ) -> Result<Vec<u8>, TransportError> {
            Err(TransportError::Unsupported("no AppSettings channel".into()))
        }

        fn write_app_settings(
            &self,
            _page: u8,
            _offset: u16,
            _data: &[u8],
        ) -> Result<(), TransportError> {
            Err(TransportError::Unsupported("no AppSettings channel".into()))
        }

        fn kind(&self) -> TransportKind {
            TransportKind::Mock
        }
        fn writable(&self) -> bool {
            true
        }
    }

    #[test]
    fn perf_mode_gcmd_validation_precedes_writes_and_persistence() {
        let fixture = include_str!("../../../fixtures/gcmd.fixture");
        for (tag, text, success) in [
            ("supported", fixture.to_string(), true),
            ("no-gate", fixture.replace("04300000", "00300000"), false),
            ("no-app", fixture.replace("83080000", "82080000"), false),
            ("rejected", fixture.replace("04300000", "02000080"), false),
            (
                "missing",
                fixture
                    .lines()
                    .filter(|line| !line.starts_with("exec 60 "))
                    .collect::<Vec<_>>()
                    .join("\n"),
                false,
            ),
        ] {
            let writes = Arc::new(Mutex::new(0));
            let transport = GcmdTransport {
                mock: MockTransport::from_fixture_str(&text).unwrap(),
                writes: writes.clone(),
            };
            let path = temp_config(&format!("gcmd-{tag}"));
            let service = Service::new(Box::new(transport)).with_config_path(Some(path.clone()));
            assert_eq!(
                service.set_perf_mode("performance").is_ok(),
                success,
                "{tag}"
            );
            assert_eq!(*writes.lock().unwrap(), usize::from(success), "{tag}");
            assert_eq!(service.to_config().perf_mode, success.then_some(2), "{tag}");
            assert_eq!(path.exists(), success, "{tag}");
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn unknown_modes_are_rejected() {
        assert!(fan_mode_value("bogus").is_none());
        assert!(perf_mode_value("bogus").is_none());
    }

    #[test]
    fn service_applies_and_records_modes() {
        let service = Service::new(mock(FIXTURE));
        assert_eq!(service.set_fan_mode("max").unwrap(), 1);
        assert_eq!(service.set_perf_mode("performance").unwrap(), 2);
        let cfg = service.to_config();
        assert_eq!(cfg.fan_mode, Some(1));
        assert_eq!(cfg.perf_mode, Some(2));
    }

    #[test]
    fn keyboard_writes_are_cached_and_persistable() {
        let service =
            Service::new(mock(FIXTURE)).with_keyboard(Some(Box::new(MockKeyboard::new())));
        let red = Color { r: 255, g: 0, b: 0 };
        service.set_keyboard_mode("static").unwrap();
        service.set_keyboard_brightness(80).unwrap();
        service.set_keyboard_zone("left", red).unwrap();
        service.set_keyboard_key(5, 19, red).unwrap();

        let saved = service.to_config().keyboard.expect("keyboard config");
        assert_eq!(saved.mode, "static");
        assert_eq!(saved.brightness, 80);
        assert!(saved.keys.iter().any(|key| key.row == 5 && key.col == 19));

        let snapshot = service.keyboard_snapshot().unwrap();
        assert_eq!(snapshot.mode, KeyboardMode::Static);
        assert_eq!(snapshot.keys[0][0], red);
        assert_eq!(snapshot.keys[5][19], red);
    }

    #[test]
    fn acpi_service_offers_and_applies_static_and_off() {
        let path = std::env::temp_dir().join(format!(
            "clevo-daemon-keyboard-modes-{}",
            std::process::id()
        ));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "").unwrap();
        let keyboard = AcpiKeyboard::with_path(&path);
        let service = Service::new(mock(FIXTURE)).with_keyboard(Some(Box::new(keyboard)));

        let snapshot = service.keyboard_snapshot().unwrap();
        assert_eq!(
            snapshot.info.modes,
            [KeyboardMode::Off, KeyboardMode::Static]
        );

        service.set_keyboard_mode("static").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mode static\n");
        assert_eq!(
            service.keyboard_snapshot().unwrap().mode,
            KeyboardMode::Static
        );

        // Removed modes are no longer accepted by the public mode parser.
        assert!(matches!(
            service.set_keyboard_mode("wave"),
            Err(service::ServiceError::UnknownMode(_))
        ));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn static_mode_keeps_base_color_and_persists_it() {
        let path =
            std::env::temp_dir().join(format!("clevo-daemon-static-mode-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "").unwrap();
        let service = Service::new(mock(FIXTURE))
            .with_keyboard(Some(Box::new(AcpiKeyboard::with_path(&path))));
        let red = Color { r: 255, g: 0, b: 0 };
        service.set_keyboard_zone("all", red).unwrap();
        service.set_keyboard_mode("static").unwrap();
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mode static\n");
        let snapshot = service.keyboard_snapshot().unwrap();
        assert_eq!(snapshot.mode, KeyboardMode::Static);
        assert_eq!(snapshot.keys[0][0], red);
        let saved = service.to_config().keyboard.unwrap();
        assert_eq!(saved.mode, "static");
        assert_eq!(saved.keys[0].color, config::KeyboardColorWire::from(red));
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn saved_legacy_mode_degrades_to_static() {
        // A legacy mode must not make every start fail: it falls back to
        // static, keeping the saved color.
        let path =
            std::env::temp_dir().join(format!("clevo-daemon-fallback-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "").unwrap();
        let keyboard = AcpiKeyboard::with_path(&path);
        let service = Service::new(mock(FIXTURE)).with_keyboard(Some(Box::new(keyboard)));
        let mut config = config::Config::default();
        config.keyboard = Some(config::KeyboardConfig {
            mode: "wave".into(),
            brightness: 80,
            keys: vec![config::KeyboardKeyWire {
                row: 0,
                col: 0,
                color: config::KeyboardColorWire { r: 255, g: 0, b: 0 },
            }],
        });

        let failures = service.apply_saved(&config);
        assert!(failures.is_empty(), "unexpected failures: {failures:?}");
        assert_eq!(
            service.keyboard_snapshot().unwrap().mode,
            KeyboardMode::Static
        );
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn unknown_keyboard_mode_is_rejected() {
        let service =
            Service::new(mock(FIXTURE)).with_keyboard(Some(Box::new(MockKeyboard::new())));
        assert!(matches!(
            service.set_keyboard_mode("unknown-effect"),
            Err(service::ServiceError::UnknownMode(_))
        ));
    }

    #[test]
    fn supported_modes_are_advertised_per_backend() {
        // Mock reports the same mode names but never touches real hardware.
        let service =
            Service::new(mock(FIXTURE)).with_keyboard(Some(Box::new(MockKeyboard::new())));
        let modes = service.keyboard_snapshot().unwrap().info.modes;
        assert!(modes.contains(&KeyboardMode::Off));
        assert!(modes.contains(&KeyboardMode::Static));
        assert_eq!(modes.len(), 2);
    }

    #[test]
    fn rgb15_keyboard_restore_writes_one_physical_zone() {
        let path = std::env::temp_dir().join(format!("clevo-daemon-rgb15-{}", std::process::id()));
        let _ = std::fs::remove_file(&path);
        std::fs::write(&path, "").unwrap();
        let keyboard = AcpiKeyboard::with_path(&path);
        let service = Service::new(mock(FIXTURE)).with_keyboard(Some(Box::new(keyboard)));
        let mut config = config::Config::default();
        config.keyboard = Some(config::KeyboardConfig {
            // `wave` is no longer offered on this backend, so the restore must
            // fall back to static rather than error (see the dedicated test).
            mode: "wave".into(),
            brightness: 60,
            keys: vec![
                config::KeyboardKeyWire {
                    row: 0,
                    col: 2,
                    color: config::KeyboardColorWire { r: 255, g: 0, b: 0 },
                },
                config::KeyboardKeyWire {
                    row: 0,
                    col: 8,
                    color: config::KeyboardColorWire { r: 0, g: 255, b: 0 },
                },
                config::KeyboardKeyWire {
                    row: 0,
                    col: 19,
                    color: config::KeyboardColorWire { r: 0, g: 0, b: 255 },
                },
            ],
        });

        assert!(service.apply_saved(&config).is_empty());
        let snapshot = service.keyboard_snapshot().unwrap();
        assert_eq!(snapshot.mode, KeyboardMode::Static);
        assert_eq!(snapshot.brightness, 60);
        assert_eq!(snapshot.keys[0][2], Color { r: 255, g: 0, b: 0 });
        assert_eq!(snapshot.keys[0][8], Color { r: 255, g: 0, b: 0 });
        assert_eq!(snapshot.keys[0][19], Color { r: 255, g: 0, b: 0 });
        assert_eq!(std::fs::read_to_string(&path).unwrap(), "mode static\n");
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn service_polls_and_caches_fan_state() {
        let service = Service::new(mock(FIXTURE));
        service.poll_fan().unwrap();
        let state = service.state();
        let state = state.lock().unwrap();
        assert_eq!(state.fan.freshness, state::Freshness::Fresh);
        assert_eq!(state.fan.cpu.rpm, 4667);
        assert!(!state.fan.gpu2.available);
    }

    struct TestClock(Arc<AtomicU64>);

    impl service::Clock for TestClock {
        fn now_ms(&self) -> u64 {
            self.0.load(Ordering::Relaxed)
        }
    }

    #[test]
    fn fan_polls_share_a_cooldown_and_reuse_curve_metadata() {
        let transport = RecordingTransport {
            replay: Some(MockTransport::from_fixture_str(FIXTURE).unwrap()),
            ..RecordingTransport::default()
        };
        let now = Arc::new(AtomicU64::new(0));
        let service = Service::new(Box::new(transport.clone()))
            .with_clock(Box::new(TestClock(now.clone())))
            .with_fan_poll_interval_ms(60_000);
        service.read_curve().unwrap();
        assert_eq!(service.fan_freshness(), state::Freshness::Unknown);

        std::thread::scope(|scope| {
            let first = scope.spawn(|| service.poll_fan());
            let second = scope.spawn(|| service.poll_fan());
            first.join().unwrap().unwrap();
            second.join().unwrap().unwrap();
        });
        now.store(59_999, Ordering::Relaxed);
        service.poll_fan().unwrap();
        assert_eq!(transport.calls().len(), 2);
        assert_eq!(service.fan_freshness(), state::Freshness::Fresh);

        now.store(60_000, Ordering::Relaxed);
        service.poll_fan().unwrap();
        assert_eq!(
            transport
                .calls()
                .into_iter()
                .map(|(command, _)| command)
                .collect::<Vec<_>>(),
            [
                CMD_FAN_CURVE_READ.get(),
                CMD_FAN_STATUS.get(),
                CMD_FAN_STATUS.get()
            ]
        );
        assert!(!service.state().lock().unwrap().fan.gpu2.available);
        now.store(180_000, Ordering::Relaxed);
        assert_eq!(service.fan_freshness(), state::Freshness::Stale);
        assert_eq!(transport.calls().len(), 3);
    }

    #[test]
    fn failed_fan_polls_are_also_rate_limited() {
        let transport = RecordingTransport {
            fail_command: Some(CMD_FAN_STATUS.get()),
            ..RecordingTransport::default()
        };
        let service = Service::new(Box::new(transport.clone())).with_fan_poll_interval_ms(60_000);
        let failure = service.poll_fan().unwrap_err();
        assert_eq!(service.poll_fan().unwrap_err(), failure);
        assert_eq!(service.fan_freshness(), state::Freshness::Unknown);
        assert_eq!(transport.calls().len(), 1);
    }

    #[test]
    fn direct_period_polls_never_retry_through_full_status() {
        let periods = Arc::new(Mutex::new(Some([1085, 0, 0])));
        let transport = RecordingTransport {
            fan_periods: Some(periods.clone()),
            replay: Some(MockTransport::from_fixture_str(FIXTURE).unwrap()),
            ..RecordingTransport::default()
        };
        let now = Arc::new(AtomicU64::new(0));
        let service = Service::new(Box::new(transport.clone()))
            .with_clock(Box::new(TestClock(now.clone())))
            .with_fan_poll_interval_ms(2_000);
        assert!(service.uses_fan_periods());
        service.poll_fan().unwrap();
        let state = service.state();
        assert_eq!(state.lock().unwrap().fan.cpu.rpm, 1987);
        assert_eq!(state.lock().unwrap().fan.cpu.temp_c, None);

        *periods.lock().unwrap() = None;
        now.store(1_999, Ordering::Relaxed);
        service.poll_fan().unwrap();
        now.store(2_000, Ordering::Relaxed);
        assert!(service.poll_fan().is_err());
        assert_eq!(service.fan_freshness(), state::Freshness::Stale);
        assert_eq!(state.lock().unwrap().fan.cpu.rpm, 1987);

        *periods.lock().unwrap() = Some([1083, 683, 0]);
        now.store(4_000, Ordering::Relaxed);
        service.poll_fan().unwrap();
        assert_eq!(service.fan_freshness(), state::Freshness::Fresh);
        assert_eq!(state.lock().unwrap().fan.cpu.rpm, 1991);
        assert_eq!(state.lock().unwrap().fan.gpu1.rpm, 3157);
        assert_eq!(
            transport.calls(),
            [(CMD_FAN_CURVE_READ.get(), [0; PAYLOAD_LEN])]
        );
    }

    #[test]
    fn service_rejects_unknown_mode_before_io() {
        let service = Service::new(mock(FIXTURE));
        assert!(matches!(
            service.set_fan_mode("nope"),
            Err(service::ServiceError::UnknownMode(_))
        ));
    }

    #[test]
    fn saved_modes_are_reapplied() {
        let service = Service::new(mock(FIXTURE));
        let cfg = config::Config {
            fan_mode: Some(8),
            perf_mode: Some(0),
            ..config::Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        assert_eq!(service.state().lock().unwrap().fan_mode, Some(8));
        assert_eq!(service.state().lock().unwrap().perf_mode, Some(0));
    }

    #[test]
    fn saved_curve_round_trips_through_config() {
        let transport = RecordingTransport::default();
        let service = Service::new(Box::new(transport.clone()));
        let expected = curve();

        service.set_curve(&expected).unwrap();

        let config = service.to_config();
        assert_eq!(config.schema_version, config::SCHEMA_VERSION);
        assert_eq!(config.fan_mode, Some(6));
        assert_eq!(config.fan_curve.map(|wire| wire.to_curve()), Some(expected));
    }

    #[test]
    fn saved_curve_is_written_before_custom_mode() {
        let transport = RecordingTransport::default();
        let service = Service::new(Box::new(transport.clone()));
        let config = config::Config {
            fan_mode: Some(6),
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            ..config::Config::default()
        };

        assert!(service.apply_saved(&config).is_empty());
        let calls = transport.writes();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, CMD_FAN_CURVE_WRITE.get());
        assert_eq!(calls[1].0, CMD_MAIN.get());
        assert_eq!(calls[1].1[3], SUB_FAN_MODE);
        assert_eq!(calls[1].1[0], 6);
    }

    #[test]
    fn saved_curve_is_not_rewritten_for_a_normal_fan_mode() {
        let transport = RecordingTransport::default();
        let service = Service::new(Box::new(transport.clone()));
        let config = config::Config {
            fan_mode: Some(8),
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            ..config::Config::default()
        };

        assert!(service.apply_saved(&config).is_empty());
        let calls = transport.writes();
        assert_eq!(calls.len(), 1);
        assert_eq!(calls[0].0, CMD_MAIN.get());
        assert_eq!(calls[0].1[3], SUB_FAN_MODE);
        assert_eq!(calls[0].1[0], 8);
        assert_eq!(service.state().lock().unwrap().saved_curve, Some(curve()));
    }

    #[test]
    fn curve_only_restore_selects_custom_mode() {
        let transport = RecordingTransport::default();
        let service = Service::new(Box::new(transport.clone()));
        let config = config::Config {
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            ..config::Config::default()
        };

        assert!(service.apply_saved(&config).is_empty());
        let calls = transport.writes();
        assert_eq!(calls.len(), 2);
        assert_eq!(calls[0].0, CMD_FAN_CURVE_WRITE.get());
        assert_eq!(calls[1].0, CMD_MAIN.get());
        assert_eq!(calls[1].1[0], 6);
    }

    #[test]
    fn failed_curve_restore_does_not_select_custom_mode() {
        let transport = RecordingTransport {
            fail_command: Some(CMD_FAN_CURVE_WRITE.get()),
            ..RecordingTransport::default()
        };
        let service = Service::new(Box::new(transport.clone()));
        let config = config::Config {
            fan_mode: Some(6),
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            ..config::Config::default()
        };

        let failures = service.apply_saved(&config);
        assert_eq!(
            transport.writes().len(),
            1,
            "no custom-mode write after a failed curve"
        );
        assert!(failures.iter().any(|failure| failure.contains("fan_curve")));
        assert_eq!(service.state().lock().unwrap().fan_mode, None);
    }

    #[test]
    fn curve_json_is_well_formed() {
        let service = Service::new(mock(FIXTURE));
        let info = service.read_curve().unwrap();
        let json = dbus::curve_to_json(&info);
        assert!(json.starts_with("{\"fan_count\":2"));
        assert!(json.contains("\"cpu\":[[40,25],[60,36],[80,53],[100,100]]"));
    }

    /// A temp config path under a unique directory (no external crate needed).
    fn temp_config(tag: &str) -> std::path::PathBuf {
        std::env::temp_dir()
            .join(format!(
                "clevod-persist-{tag}-{}-{:?}",
                std::process::id(),
                std::thread::current().id()
            ))
            .join("clevod.toml")
    }

    #[test]
    fn a_successful_curve_write_is_persisted() {
        let transport = RecordingTransport::default();
        let path = temp_config("curve");
        let service =
            Service::new(Box::new(transport.clone())).with_config_path(Some(path.clone()));

        service.set_curve(&curve()).unwrap();

        let saved = config::load(&path).expect("saved config");
        assert_eq!(saved.schema_version, config::SCHEMA_VERSION);
        assert_eq!(saved.fan_mode, Some(6));
        assert_eq!(saved.fan_curve.map(|wire| wire.to_curve()), Some(curve()));

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_failed_curve_write_is_not_persisted() {
        let transport = RecordingTransport {
            fail_command: Some(CMD_FAN_CURVE_WRITE.get()),
            ..RecordingTransport::default()
        };
        let path = temp_config("curve-fail");
        let service =
            Service::new(Box::new(transport.clone())).with_config_path(Some(path.clone()));

        assert!(service.set_curve(&curve()).is_err());
        assert!(!path.exists(), "a rejected write must not touch the file");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn fan_and_perf_mode_writes_are_persisted() {
        let transport = RecordingTransport::default();
        let path = temp_config("modes");
        let service =
            Service::new(Box::new(transport.clone())).with_config_path(Some(path.clone()));

        service.set_fan_mode("max").unwrap();
        service.set_perf_mode("performance").unwrap();

        let saved = config::load(&path).expect("saved config");
        assert_eq!(saved.fan_mode, Some(1));
        assert_eq!(saved.perf_mode, Some(2));

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn persistence_preserves_fields_the_daemon_does_not_manage() {
        let transport = RecordingTransport::default();
        let path = temp_config("preserve");
        let service =
            Service::new(Box::new(transport.clone())).with_config_path(Some(path.clone()));

        // A file the user hand-edited with a TDP class and apply_on_start.
        let original = config::Config {
            cpu_tdp_class: Some("47W".to_string()),
            apply_on_start: false,
            ..config::Config::default()
        };
        config::save(&path, &original).unwrap();

        service.apply_saved(&original);
        service.set_fan_mode("quiet").unwrap();

        let saved = config::load(&path).expect("saved config");
        assert_eq!(saved.fan_mode, Some(8));
        assert_eq!(saved.cpu_tdp_class.as_deref(), Some("47W"));
        assert!(!saved.apply_on_start);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn replaying_saved_settings_does_not_rewrite_the_file() {
        let transport = RecordingTransport::default();
        let path = temp_config("replay");
        let service =
            Service::new(Box::new(transport.clone())).with_config_path(Some(path.clone()));

        let cfg = config::Config {
            fan_mode: Some(6),
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            ..config::Config::default()
        };
        config::save(&path, &cfg).unwrap();
        let before = std::fs::read_to_string(&path).unwrap();

        assert!(service.apply_saved(&cfg).is_empty());

        let after = std::fs::read_to_string(&path).unwrap();
        assert_eq!(before, after, "startup replay must not rewrite the file");

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_service_without_a_path_never_writes() {
        // The default (mock / CLI) service has no config path: writes must
        // succeed without touching the filesystem.
        let transport = RecordingTransport::default();
        let service = Service::new(Box::new(transport.clone()));
        assert!(service.set_fan_mode("max").is_ok());
        assert_eq!(service.to_config().fan_mode, Some(1));
    }

    #[test]
    fn factory_curve_is_unknown_until_captured() {
        let service = Service::new(mock(FIXTURE));
        assert!(service.factory_curve().is_none());
    }

    #[test]
    fn capture_records_the_ec_curve_and_persists_it() {
        let path = temp_config("factory");
        let service = Service::new(mock(FIXTURE)).with_config_path(Some(path.clone()));

        service.capture_factory_curve();

        let expected = service.read_curve().unwrap().curve;
        assert_eq!(service.factory_curve(), Some(expected));
        let saved = config::load(&path).unwrap();
        assert_eq!(
            saved.factory_curve.map(|wire| wire.to_curve()),
            Some(expected),
            "the snapshot must survive a restart"
        );

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn capture_is_a_no_op_once_recorded() {
        let path = temp_config("factory-once");
        let service = Service::new(mock(FIXTURE)).with_config_path(Some(path.clone()));

        service.capture_factory_curve();
        let first = service.factory_curve();
        // A second call must not re-read (or overwrite) the stored snapshot.
        service.capture_factory_curve();
        assert_eq!(service.factory_curve(), first);

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn capture_does_not_mislabel_a_migrated_user_curve_as_factory() {
        // A warm restart: the EC still holds the curve the daemon last saved, so
        // what it reports is the user's table, not the shipped one. Capturing it
        // would put a user curve behind 还原默认, which must not happen.
        let path = temp_config("factory-migrated");
        let service = Service::new(mock(FIXTURE)).with_config_path(Some(path.clone()));
        // The exact curve the fixture EC reports, as if the daemon had written it.
        let ec_curve = service.read_curve().unwrap().curve;
        let cfg = config::Config {
            fan_curve: Some(config::FanCurveWire::from_curve(&ec_curve)),
            ..config::Config::default()
        };

        service.apply_saved(&cfg);

        assert!(
            service.factory_curve().is_none(),
            "the EC's saved user curve must not be recorded as the factory default"
        );

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn capture_records_the_shipped_curve_after_a_cold_boot() {
        // A cold boot: the EC forgot the saved curve and reports the shipped
        // table, which differs from what was saved. That difference is the
        // signal that the shipped curve is available to capture.
        let path = temp_config("factory-cold");
        let service = Service::new(mock(FIXTURE)).with_config_path(Some(path.clone()));
        let cfg = config::Config {
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            ..config::Config::default()
        };

        service.apply_saved(&cfg);

        let expected = service.read_curve().unwrap().curve;
        assert_eq!(service.factory_curve(), Some(expected));
        assert_ne!(
            service.factory_curve(),
            Some(curve()),
            "the saved user curve must not be captured as the default"
        );

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn a_curve_write_captures_the_factory_curve_first() {
        // On a fresh service the EC still holds the shipped curve; writing a
        // custom one must snapshot it before overwriting.
        let path = temp_config("factory-write");
        let service = Service::new(mock(FIXTURE)).with_config_path(Some(path.clone()));

        service.set_curve(&curve()).unwrap();

        let expected = service.read_curve().unwrap().curve;
        assert_eq!(service.factory_curve(), Some(expected));
        // And it is not the curve we just wrote.
        assert_ne!(service.factory_curve(), Some(curve()));

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn mode4_gcmd_validation_and_persistence() {
        let fixture = include_str!("../../../fixtures/gcmd.fixture");
        for (tag, text, success) in [
            ("supported", fixture.to_string(), true),
            ("no-gate", fixture.replace("04300000", "00300000"), false),
            ("no-app", fixture.replace("83080000", "82080000"), false),
        ] {
            let writes = Arc::new(Mutex::new(0));
            let transport = GcmdTransport {
                mock: MockTransport::from_fixture_str(&text).unwrap(),
                writes: writes.clone(),
            };
            let path = temp_config(&format!("mode4-gcmd-{tag}"));
            let service = Service::new(Box::new(transport)).with_config_path(Some(path.clone()));
            assert_eq!(
                service.set_perf_mode("mode4").ok(),
                success.then_some(0x42),
                "{tag}"
            );
            assert_eq!(*writes.lock().unwrap(), usize::from(success), "{tag}");
            assert_eq!(
                service.to_config().perf_mode,
                success.then_some(0x42),
                "{tag}"
            );
            if success {
                let reloaded = config::load(&path).unwrap();
                assert_eq!(reloaded.perf_mode, Some(0x42));
            }
            let _ = std::fs::remove_dir_all(path.parent().unwrap());
        }
    }

    #[test]
    fn external_performance_switch_exits_mode4_and_persists_2() {
        struct LiveModeTransport {
            mock: MockTransport,
            live_perf: Arc<Mutex<Option<u8>>>,
        }
        impl Transport for LiveModeTransport {
            fn execute(
                &self,
                command: u32,
                payload: &[u8; PAYLOAD_LEN],
            ) -> Result<Vec<u8>, TransportError> {
                if command == CMD_MAIN.get() && payload[3] == clevo_proto::command::SUB_POWER_MODE {
                    *self.live_perf.lock().unwrap() = Some(payload[0]);
                    return Ok(Vec::new());
                }
                self.mock.execute(command, payload)
            }
            fn read_app_settings(
                &self,
                page: u8,
                offset: u16,
                len: u16,
            ) -> Result<Vec<u8>, TransportError> {
                self.mock.read_app_settings(page, offset, len)
            }
            fn write_app_settings(
                &self,
                page: u8,
                offset: u16,
                data: &[u8],
            ) -> Result<(), TransportError> {
                self.mock.write_app_settings(page, offset, data)
            }
            fn current_modes(&self) -> Result<(Option<u8>, Option<u8>), TransportError> {
                Ok((None, *self.live_perf.lock().unwrap()))
            }
            fn kind(&self) -> TransportKind {
                TransportKind::Driver
            }
            fn writable(&self) -> bool {
                true
            }
        }

        let live_perf = Arc::new(Mutex::new(Some(0x42)));
        let transport = LiveModeTransport {
            mock: MockTransport::from_fixture_str(FIXTURE).unwrap(),
            live_perf: Arc::clone(&live_perf),
        };
        let path = temp_config("mode4-exit-by-desktop");
        let service = Service::new(Box::new(transport)).with_config_path(Some(path.clone()));
        assert_eq!(service.set_perf_mode("mode4").unwrap(), 0x42);
        assert_eq!(config::load(&path).unwrap().perf_mode, Some(0x42));

        // Desktop platform_profile = performance writes 2 directly to the driver.
        *live_perf.lock().unwrap() = Some(2);
        service.sync_modes();
        assert_eq!(service.to_config().perf_mode, Some(2));
        assert_eq!(config::load(&path).unwrap().perf_mode, Some(2));

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }

    #[test]
    fn mode4_replay_preserves_option_a_write_order() {
        let transport = RecordingTransport {
            replay: Some(MockTransport::from_fixture_str(FIXTURE).unwrap()),
            ..RecordingTransport::default()
        };
        let service = Service::new(Box::new(transport.clone()));
        let cfg = config::Config {
            fan_curve: Some(config::FanCurveWire::from_curve(&curve())),
            fan_mode: Some(6),
            perf_mode: Some(0x42),
            apply_on_start: true,
            ..config::Config::default()
        };

        assert!(service.apply_saved(&cfg).is_empty());
        let writes = transport.writes();
        assert_eq!(writes.len(), 3);
        assert_eq!(writes[0].0, CMD_FAN_CURVE_WRITE.get());
        assert_eq!(writes[1].0, CMD_MAIN.get());
        assert_eq!(writes[1].1[3], SUB_FAN_MODE);
        assert_eq!(writes[1].1[0], 6);
        assert_eq!(writes[2].0, CMD_MAIN.get());
        assert_eq!(writes[2].1[3], clevo_proto::command::SUB_POWER_MODE);
        assert_eq!(writes[2].1[0], 0x42);
    }

    #[test]
    fn mux_pending_persists_cancels_and_reconciles_after_boot() {
        struct MuxMockTransport {
            status: Arc<Mutex<clevo_transport::MuxStatus>>,
        }
        impl Transport for MuxMockTransport {
            fn execute(&self, _: u32, _: &[u8; PAYLOAD_LEN]) -> Result<Vec<u8>, TransportError> {
                Ok(Vec::new())
            }
            fn read_mux_status(&self) -> Result<clevo_transport::MuxStatus, TransportError> {
                Ok(*self.status.lock().unwrap())
            }
            fn set_mux_mode(&self, mode: clevo_transport::MuxMode) -> Result<(), TransportError> {
                self.status.lock().unwrap().requested_mode = mode as u8;
                Ok(())
            }
            fn read_app_settings(&self, _: u8, _: u16, _: u16) -> Result<Vec<u8>, TransportError> {
                Err(TransportError::Unsupported("mock".into()))
            }
            fn write_app_settings(&self, _: u8, _: u16, _: &[u8]) -> Result<(), TransportError> {
                Err(TransportError::Unsupported("mock".into()))
            }
            fn kind(&self) -> TransportKind {
                TransportKind::Driver
            }
            fn writable(&self) -> bool {
                true
            }
        }

        let status = Arc::new(Mutex::new(clevo_transport::MuxStatus {
            current_mode: 3,
            supported_mask: 0x06,
            requested_mode: 0,
        }));
        let path = temp_config("mux-audit");
        let service = Service::new(Box::new(MuxMockTransport {
            status: Arc::clone(&status),
        }))
        .with_config_path(Some(path.clone()));

        // Submitting discrete persists mux_pending (3 -> 2).
        service
            .set_mux_mode_audited("discrete", Some(1000), Some(4242))
            .unwrap();
        let saved = config::load(&path).unwrap();
        let pending = saved.mux_pending.expect("mux_pending persisted");
        assert_eq!(pending.from_mode, 3);
        assert_eq!(pending.target_mode, 2);

        // Same-boot daemon restart sees requested_mode == target_mode and keeps pending.
        let restarted = Service::new(Box::new(MuxMockTransport {
            status: Arc::clone(&status),
        }))
        .with_config_path(Some(path.clone()));
        assert!(restarted.apply_saved(&saved).is_empty());
        assert_eq!(
            config::load(&path)
                .unwrap()
                .mux_pending
                .map(|p| p.target_mode),
            Some(2)
        );

        // Failed reboot (requested_mode reset to 0, still booted into hybrid 3) warns.
        *status.lock().unwrap() = clevo_transport::MuxStatus {
            current_mode: 3,
            supported_mask: 0x06,
            requested_mode: 0,
        };
        let warnings = restarted.apply_saved(&saved);
        assert!(warnings.iter().any(|w| w.contains("mux_pending")));

        // Confirmed reboot (booted into discrete 2) clears mux_pending on disk.
        *status.lock().unwrap() = clevo_transport::MuxStatus {
            current_mode: 2,
            supported_mask: 0x06,
            requested_mode: 0,
        };
        assert!(restarted.apply_saved(&saved).is_empty());
        assert!(config::load(&path).unwrap().mux_pending.is_none());

        // Submitting target == current clears an existing pending transition before reboot.
        restarted.set_mux_mode("hybrid").unwrap();
        assert_eq!(
            config::load(&path)
                .unwrap()
                .mux_pending
                .map(|p| p.target_mode),
            Some(3)
        );
        restarted.set_mux_mode("discrete").unwrap();
        assert!(config::load(&path).unwrap().mux_pending.is_none());

        let _ = std::fs::remove_dir_all(path.parent().unwrap());
    }
}
