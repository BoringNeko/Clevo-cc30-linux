//! Daemon core: poll the hardware, cache state, apply writes.
//!
//! [`Service`] owns a [`Transport`] and a set of shared, lockable state. It is
//! intentionally free of D-Bus and async runtime types so the whole control
//! flow can be exercised in tests with a mock transport and a fixed clock.
//!
//! Write policy (mirrors the CLI):
//! * the target transport must report `writable()` before any write is sent;
//! * fan mode values are validated against the driver's accepted set;
//! * performance modes require a successful page 7 / GCMD capability read;
//!   unsupported modes and discovery failures are rejected before writing.

use std::path::PathBuf;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex};

use clevo_proto::command::{
    CMD_FAN_CURVE_READ, CMD_FAN_CURVE_WRITE, CMD_FAN_STATUS, CMD_MAIN, SUB_FAN_MODE, SUB_POWER_MODE,
};
use clevo_proto::fan_curve::{encode_curve, parse_curve, FanCurve, FanPoint};
use clevo_proto::fan_status::parse_fan_status;
use clevo_proto::message::{build_subcommand_payload, empty_payload, payload_from_slice};
use clevo_proto::response::response_first_record;
use clevo_proto::Capabilities;
use clevo_transport::{
    Color, Keyboard, KeyboardError, KeyboardMode, KeyboardSnapshot, KeyboardZone, MuxMode,
    MuxStatus, Transport, TransportError,
};

use crate::config;
use crate::state::{DaemonState, Freshness};

/// Accepted fan-mode aliases and their `121/1` values.
///
/// `custom` (6) is accepted but is only meaningful once a curve has been
/// written; the firmware selects "use the curve stored in the EC", and until
/// command `14` has run that curve is whatever the EC shipped with.
pub const FAN_MODES: &[(&str, u8)] = &[
    ("auto", 0),
    ("max", 1),
    ("custom", 6),
    ("maxq", 5),
    ("quiet", 8),
];

/// Accepted performance-mode names and their `121/25` values.
pub const PERF_MODES: &[(&str, u8)] = &[
    ("quiet", 0),
    ("pwrsaving", 1),
    ("performance", 2),
    ("entertainment", 3),
    ("mode4", clevo_proto::command::POWER_MODE_MODE4),
];

/// Resolve a fan-mode name to its `121/1` value.
pub fn fan_mode_value(name: &str) -> Option<u8> {
    FAN_MODES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// Resolve a `121/1` value back to its canonical name.
pub fn fan_mode_name(value: u8) -> Option<&'static str> {
    FAN_MODES.iter().find(|(_, v)| *v == value).map(|(n, _)| *n)
}

/// Resolve a performance-mode name to its `121/25` value.
pub fn perf_mode_value(name: &str) -> Option<u8> {
    PERF_MODES.iter().find(|(n, _)| *n == name).map(|(_, v)| *v)
}

/// Resolve a `121/25` value back to its canonical name.
pub fn perf_mode_name(value: u8) -> Option<&'static str> {
    PERF_MODES
        .iter()
        .find(|(_, v)| *v == value)
        .map(|(n, _)| *n)
}

/// Shared, mutable daemon state.
pub type Shared = Arc<Mutex<DaemonState>>;

/// A monotonic millisecond clock.
pub trait Clock: Send + Sync {
    /// Milliseconds since an arbitrary fixed point.
    fn now_ms(&self) -> u64;
}

/// Clock backed by [`std::time::Instant`] since process start.
#[derive(Debug)]
pub struct SystemClock {
    start: std::time::Instant,
}

impl Default for SystemClock {
    fn default() -> Self {
        Self {
            start: std::time::Instant::now(),
        }
    }
}

impl Clock for SystemClock {
    fn now_ms(&self) -> u64 {
        self.start.elapsed().as_millis() as u64
    }
}

/// The daemon core.
pub struct Service {
    transport: Box<dyn Transport>,
    power: Option<crate::power::Power>,
    perf_lock: Mutex<()>,
    charge_lock: Mutex<()>,
    persistence_lock: Mutex<()>,
    keyboard: Option<Box<dyn Keyboard>>,
    /// Keyboard type reported by the firmware's fan-curve capability record.
    /// This is separate from `keyboard`: the firmware can advertise RGB15
    /// even when Linux has no verified write transport for it.
    keyboard_firmware_type: std::sync::atomic::AtomicU8,
    state: Shared,
    clock: Box<dyn Clock>,
    fan_periods_only: bool,
    fan_poll_interval_ms: u64,
    fan_poll: Mutex<FanPoll>,
    /// Cached immutable firmware capabilities for `TransportKind::Driver`.
    driver_capabilities: Mutex<Option<Capabilities>>,
    /// Last applied fan mode, mirrored for persistence.
    last_fan_mode: AtomicU64,
    /// Last applied perf mode; `u64::MAX` means "unset".
    last_perf_mode: AtomicU64,
    /// Monotonic generation bumped on every performance-mode write or external transition.
    perf_mode_gen: AtomicU64,
    /// CPU TDP class used to convert the raw CPU temperature byte.
    tdp_class: clevo_proto::TdpClass,
    /// Where to persist user choices; `None` disables persistence.
    config_path: Option<PathBuf>,
    /// The config as last loaded/seeded, used as the merge base so a save does
    /// not drop fields this process never touched (`cpu_tdp_class`, ...).
    baseline: Mutex<config::Config>,
    /// True while `apply_saved` replays stored values, so those writes do not
    /// bounce straight back to disk on every startup.
    applying: std::sync::atomic::AtomicBool,
}

#[derive(Default)]
struct FanPoll {
    last_attempt: Option<(u64, Result<(), ServiceError>)>,
    probed_curve: bool,
}

/// Sentinel for "no mode applied yet" in the atomics above.
const UNSET: u64 = u64::MAX;
const UNKNOWN_KEYBOARD_TYPE: u8 = u8::MAX;

/// Outcome of a delayed post-replay performance-mode verification.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum RecheckOutcome {
    /// Cancelled because the mode changed after the replay.
    Cancelled,
    /// Hardware already matched the expected mode; no write was needed.
    Matched(u8),
    /// Re-applied the expected performance mode to guard against firmware override.
    Reapplied(u8),
}

/// A write request rejected by policy before reaching the hardware.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum ServiceError {
    /// The transport cannot write.
    NotWritable,
    /// The requested mode name is unknown.
    UnknownMode(String),
    /// The value is out of range or unsupported by this machine.
    Unsupported(String),
    /// The underlying transport failed.
    Transport(String),
    /// A response was malformed.
    Protocol(String),
    /// The keyboard RGB capability is absent or rejected a request.
    Keyboard(String),
}

impl std::fmt::Display for ServiceError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::NotWritable => write!(f, "transport is read-only"),
            Self::UnknownMode(m) => write!(f, "unknown mode {m:?}"),
            Self::Unsupported(m) => write!(f, "unsupported: {m}"),
            Self::Transport(m) => write!(f, "transport error: {m}"),
            Self::Protocol(m) => write!(f, "protocol error: {m}"),
            Self::Keyboard(m) => write!(f, "keyboard error: {m}"),
        }
    }
}

impl std::error::Error for ServiceError {}

impl From<TransportError> for ServiceError {
    fn from(value: TransportError) -> Self {
        match value {
            TransportError::PermissionDenied => Self::NotWritable,
            TransportError::Unsupported(m) => Self::Unsupported(m),
            other => Self::Transport(other.to_string()),
        }
    }
}

impl From<clevo_proto::ProtoError> for ServiceError {
    fn from(value: clevo_proto::ProtoError) -> Self {
        Self::Protocol(value.to_string())
    }
}

impl From<KeyboardError> for ServiceError {
    fn from(value: KeyboardError) -> Self {
        Self::Keyboard(value.to_string())
    }
}

impl Service {
    /// Create a service around `transport`.
    pub fn new(transport: Box<dyn Transport>) -> Self {
        let power = (transport.kind() != clevo_transport::TransportKind::Mock)
            .then(crate::power::Power::system);
        let fan_periods_only = transport.supports_fan_periods();
        Self {
            transport,
            power,
            perf_lock: Mutex::new(()),
            charge_lock: Mutex::new(()),
            persistence_lock: Mutex::new(()),
            keyboard: None,
            keyboard_firmware_type: std::sync::atomic::AtomicU8::new(UNKNOWN_KEYBOARD_TYPE),
            state: Arc::new(Mutex::new(DaemonState::default())),
            clock: Box::new(SystemClock::default()),
            fan_periods_only,
            fan_poll_interval_ms: 0,
            fan_poll: Mutex::new(FanPoll::default()),
            driver_capabilities: Mutex::new(None),
            last_fan_mode: AtomicU64::new(UNSET),
            last_perf_mode: AtomicU64::new(UNSET),
            perf_mode_gen: AtomicU64::new(0),
            // No conversion by default: correct on the reference machine and
            // the vendor's own behaviour for an unlisted CPU. Config overrides.
            tdp_class: clevo_proto::TdpClass::Raw,
            config_path: None,
            baseline: Mutex::new(config::Config::default()),
            applying: std::sync::atomic::AtomicBool::new(false),
        }
    }

    /// Replace Linux power access, primarily with isolated sysfs trees in tests.
    pub fn with_power(mut self, power: crate::power::Power) -> Self {
        self.power = Some(power);
        self
    }

    /// Read power state independently from EC/fan polling failures.
    pub fn power_snapshot(&self) -> crate::power::PowerSnapshot {
        self.power
            .as_ref()
            .map(|power| power.snapshot())
            .unwrap_or_default()
    }

    /// Read the graphics MUX state independently of fan polling.
    pub fn mux_status(&self) -> Result<MuxStatus, ServiceError> {
        Ok(self.transport.read_mux_status()?)
    }

    /// Submit a graphics MUX target for the next boot.
    pub fn set_mux_mode(&self, mode: &str) -> Result<(), ServiceError> {
        self.set_mux_mode_audited(mode, None, None)
    }

    /// Submit a graphics MUX target, emit an audit log, and track pending reboot verification.
    pub fn set_mux_mode_audited(
        &self,
        mode: &str,
        uid: Option<u32>,
        pid: Option<u32>,
    ) -> Result<(), ServiceError> {
        let target = match mode {
            "integrated" => MuxMode::Integrated,
            "discrete" => MuxMode::Discrete,
            "hybrid" => MuxMode::Hybrid,
            _ => return Err(ServiceError::UnknownMode(mode.into())),
        };
        if !self.transport.writable() {
            return Err(ServiceError::Unsupported(
                "graphics MUX requires the driver backend".into(),
            ));
        }
        let from_mode = self
            .transport
            .read_mux_status()
            .ok()
            .map_or(0, |status| status.current_mode);
        self.transport.set_mux_mode(target)?;
        let target_mode = target as u8;
        tracing::info!(
            target: "clevod::audit",
            action = "set_mux_mode",
            uid = ?uid,
            pid = ?pid,
            from_mode,
            target_mode,
            target_name = mode,
            "graphics MUX target submitted for next boot"
        );
        {
            let mut baseline = self.baseline.lock().unwrap();
            if from_mode != 0 && target_mode == from_mode {
                baseline.mux_pending = None;
            } else {
                baseline.mux_pending = Some(config::MuxPendingConfig {
                    from_mode,
                    target_mode,
                    submitted_at_unix: now_unix_secs(),
                });
            }
        }
        self.persist();
        Ok(())
    }

    /// Reconcile a persisted `mux_pending` target against the current boot's MUX status.
    ///
    /// Clears `mux_pending` once the target takes effect, keeps it if a reboot
    /// has not happened yet, and returns a warning if a reboot completed without
    /// applying the requested target.
    pub fn reconcile_mux_pending(&self) -> Option<String> {
        let pending = self.baseline.lock().unwrap().mux_pending?;
        match self.transport.read_mux_status() {
            Ok(status) if status.current_mode == pending.target_mode => {
                tracing::info!(
                    target: "clevod::audit",
                    from_mode = pending.from_mode,
                    target_mode = pending.target_mode,
                    "graphics MUX transition confirmed after boot"
                );
                self.baseline.lock().unwrap().mux_pending = None;
                self.persist();
                None
            }
            Ok(status) if status.requested_mode == pending.target_mode => {
                tracing::info!(
                    target: "clevod::audit",
                    current_mode = status.current_mode,
                    target_mode = pending.target_mode,
                    "graphics MUX transition still pending reboot"
                );
                None
            }
            Ok(status) => {
                tracing::warn!(
                    target: "clevod::audit",
                    from_mode = pending.from_mode,
                    expected_mode = pending.target_mode,
                    actual_mode = status.current_mode,
                    "graphics MUX target did not take effect after reboot"
                );
                Some(format!(
                    "mux_pending: requested mode {} did not take effect after reboot (booted into mode {})",
                    pending.target_mode, status.current_mode
                ))
            }
            Err(err) => {
                tracing::warn!(
                    target: "clevod::audit",
                    %err,
                    "could not verify pending graphics MUX transition"
                );
                Some(format!("mux_pending: could not verify MUX status: {err}"))
            }
        }
    }

    /// Apply standard charge thresholds and persist only verified readback.
    pub fn set_charge_thresholds(
        &self,
        battery: &str,
        start: Option<u8>,
        end: u8,
    ) -> Result<crate::power::ChargeThresholds, ServiceError> {
        self.set_charge_window(battery, start, end, None)
    }

    /// Apply a native enable state as part of the same charge-window transaction.
    pub fn set_charge_window(
        &self,
        battery: &str,
        start: Option<u8>,
        end: u8,
        enabled: Option<bool>,
    ) -> Result<crate::power::ChargeThresholds, ServiceError> {
        let _guard = self.charge_lock.lock().unwrap();
        let power = self.power.as_ref().ok_or_else(|| {
            ServiceError::Unsupported("battery control disabled for this backend".into())
        })?;
        let requested = crate::power::ChargeThresholds {
            enabled,
            start,
            end,
        };
        crate::power::validate_thresholds(requested).map_err(ServiceError::Protocol)?;
        let applied = power
            .set_thresholds(battery, requested)
            .map_err(|error| match error {
                crate::power::PowerError::Unsupported(message) => {
                    ServiceError::Unsupported(message)
                }
                crate::power::PowerError::Invalid(message) => ServiceError::Protocol(message),
                crate::power::PowerError::Io(message) => ServiceError::Transport(message),
            })?;
        self.baseline
            .lock()
            .unwrap()
            .charge_thresholds
            .insert(battery.into(), applied);
        self.persist();
        Ok(applied)
    }

    /// Attach an optionally discovered keyboard RGB backend.
    pub fn with_keyboard(mut self, keyboard: Option<Box<dyn Keyboard>>) -> Self {
        self.keyboard = keyboard;
        self
    }

    /// Persist user choices to `path` on every successful write.
    ///
    /// The daemon owns persistence (design decision D9): the EC forgets
    /// everything on reboot, so without this a saved curve and the mode that
    /// selects it would both be lost. Pass `None` to disable persistence
    /// (tests, `--mock`).
    pub fn with_config_path(mut self, path: Option<PathBuf>) -> Self {
        self.config_path = path;
        self
    }

    /// Seed the merge base from the config that was just loaded.
    ///
    /// Every save merges the live modes into this value, so fields the daemon
    /// does not manage (`cpu_tdp_class`, `apply_on_start`, ...) survive.
    pub fn set_baseline(&self, config: &config::Config) {
        *self.baseline.lock().unwrap() = config.clone();
    }

    /// Replace the clock (used by tests).
    pub fn with_clock(mut self, clock: Box<dyn Clock>) -> Self {
        self.clock = clock;
        self
    }

    /// A handle to the shared state.
    pub fn state(&self) -> Shared {
        Arc::clone(&self.state)
    }

    /// The CPU TDP class used to convert the raw CPU temperature.
    ///
    /// Starts as the COLORFUL P15 23's class and can be overridden with
    /// [`Self::set_tdp_class`] (typically from the loaded config).
    pub fn tdp_class(&self) -> clevo_proto::TdpClass {
        self.tdp_class
    }

    /// Override the CPU TDP class used for temperature conversion.
    pub fn set_tdp_class(&mut self, tdp: clevo_proto::TdpClass) {
        self.tdp_class = tdp;
    }

    /// Whether the transport can write.
    pub fn writable(&self) -> bool {
        self.transport.writable()
    }

    /// The transport kind.
    pub fn kind(&self) -> clevo_transport::TransportKind {
        self.transport.kind()
    }

    /// Return the keyboard snapshot when a compatible controller was found.
    pub fn keyboard_snapshot(&self) -> Option<KeyboardSnapshot> {
        self.keyboard.as_ref().map(|keyboard| keyboard.snapshot())
    }

    /// Record the keyboard type reported by the firmware, when available.
    pub fn set_keyboard_firmware_type(&self, keyboard_type: Option<u8>) {
        self.keyboard_firmware_type.store(
            keyboard_type.unwrap_or(UNKNOWN_KEYBOARD_TYPE),
            Ordering::Relaxed,
        );
    }

    /// Return the firmware keyboard type (`6` is RGB15Color).
    pub fn keyboard_firmware_type(&self) -> Option<u8> {
        match self.keyboard_firmware_type.load(Ordering::Relaxed) {
            UNKNOWN_KEYBOARD_TYPE => None,
            value => Some(value),
        }
    }

    fn keyboard(&self) -> Result<&dyn Keyboard, ServiceError> {
        self.keyboard.as_deref().ok_or_else(|| {
            ServiceError::Unsupported("no compatible keyboard RGB controller".into())
        })
    }

    /// Set a keyboard lighting mode.
    pub fn set_keyboard_mode(&self, mode: &str) -> Result<(), ServiceError> {
        let mode = KeyboardMode::parse(mode)
            .ok_or_else(|| ServiceError::UnknownMode(format!("keyboard mode {mode:?}")))?;
        let keyboard = self.keyboard()?;
        // Refuse modes this backend cannot drive instead of letting the
        // hardware layer reject them with a less specific message.
        if !keyboard.snapshot().info.modes.contains(&mode) {
            return Err(ServiceError::Unsupported(format!(
                "keyboard mode {mode:?} is not available on this controller"
            )));
        }
        keyboard.set_mode(mode)?;
        self.persist();
        Ok(())
    }

    /// Set keyboard brightness as a percentage in `0..=100`.
    pub fn set_keyboard_brightness(&self, percent: u8) -> Result<u8, ServiceError> {
        self.keyboard()?.set_brightness(percent)?;
        self.persist();
        Ok(percent)
    }

    /// Apply a color to a logical keyboard zone.
    pub fn set_keyboard_zone(&self, zone: &str, color: Color) -> Result<(), ServiceError> {
        let zone = KeyboardZone::parse(zone)
            .ok_or_else(|| ServiceError::Unsupported(format!("unknown keyboard zone {zone:?}")))?;
        self.keyboard()?.set_zone(zone, color)?;
        self.persist();
        Ok(())
    }

    /// Apply a color to one key in the verified 6x20 layout.
    pub fn set_keyboard_key(&self, row: u8, col: u8, color: Color) -> Result<(), ServiceError> {
        self.keyboard()?.set_per_key(row, col, color)?;
        self.persist();
        Ok(())
    }

    /// Whether fan polls use direct rotation periods rather than command 12.
    pub fn uses_fan_periods(&self) -> bool {
        self.fan_periods_only
    }

    /// Share a minimum sampling interval across background and D-Bus requests.
    pub fn with_fan_poll_interval_ms(mut self, interval_ms: u64) -> Self {
        self.fan_poll_interval_ms = interval_ms;
        self
    }

    /// Read the cache's freshness without sampling the hardware.
    pub fn fan_freshness(&self) -> Freshness {
        let state = self.state.lock().unwrap();
        if state.fan.freshness == Freshness::Fresh
            && state.fan_sampled_at_ms.is_some_and(|sampled_at| {
                self.clock.now_ms().saturating_sub(sampled_at)
                    >= self.fan_poll_interval_ms.max(2000).saturating_mul(2)
            })
        {
            Freshness::Stale
        } else {
            state.fan.freshness
        }
    }

    /// Poll fan telemetry, reusing the last result during cooldown.
    ///
    /// Fan topology comes from the cached curve. If no curve was read on
    /// startup, probe it at most once here, not on every telemetry sample.
    pub fn poll_fan(&self) -> Result<(), ServiceError> {
        let mut poll = self.fan_poll.lock().unwrap();
        if let Some((last_attempt, result)) = &poll.last_attempt {
            if self.clock.now_ms().saturating_sub(*last_attempt) < self.fan_poll_interval_ms {
                return result.clone();
            }
        }
        self.sync_modes();

        let status = self.read_status();
        if status.is_ok() && !poll.probed_curve {
            poll.probed_curve = true;
            let missing_curve = self.state.lock().unwrap().curve.is_none();
            if missing_curve {
                let _ = self.read_curve();
            }
        }
        let now = self.clock.now_ms();
        let result = match status {
            Ok(status) => {
                let mut guard = self.state.lock().unwrap();
                let fan_count = guard.curve.map_or(0, |info| info.fan_count);
                guard.apply_status(&status, fan_count, self.tdp_class());
                guard.fan_sampled_at_ms = Some(now);
                Ok(())
            }
            Err(err) => {
                let mut guard = self.state.lock().unwrap();
                guard.mark_fan_stale();
                Err(err)
            }
        };
        poll.last_attempt = Some((now, result.clone()));
        result
    }

    fn read_status(&self) -> Result<clevo_proto::FanStatus, ServiceError> {
        if self.fan_periods_only {
            let [cpu_period, gpu1_period, gpu2_period] = self.transport.read_fan_periods()?;
            return Ok(clevo_proto::FanStatus {
                cpu_period,
                gpu1_period,
                gpu2_period,
                cpu_temp_raw: 0,
                gpu1_temp_c: None,
                gpu2_temp_c: None,
            });
        }
        let raw = self
            .transport
            .execute(CMD_FAN_STATUS.get(), &empty_payload())?;
        let payload = response_first_record(&raw)?;
        Ok(parse_fan_status(payload)?)
    }

    /// Read and cache the fan curve.
    pub fn read_curve(&self) -> Result<clevo_proto::FanCurveInfo, ServiceError> {
        let info = self.read_curve_uncached()?;
        self.state.lock().unwrap().curve = Some(info);
        Ok(info)
    }

    /// Read the fan curve without updating the cached "latest EC curve".
    ///
    /// Used by the factory-curve snapshot, which reads the EC before a write:
    /// caching that value would leave the `FanCurve` property showing the
    /// pre-write table, which is exactly the stale read-back the property
    /// deliberately avoids.
    fn read_curve_uncached(&self) -> Result<clevo_proto::FanCurveInfo, ServiceError> {
        let raw = self
            .transport
            .execute(CMD_FAN_CURVE_READ.get(), &empty_payload())?;
        let payload = response_first_record(&raw)?;
        Ok(parse_curve(payload)?)
    }

    /// The curve the firmware shipped with, if it was captured.
    ///
    /// `None` until [`Self::capture_factory_curve`] has run, which is why the
    /// UI must treat a missing default as "unknown" rather than assume one.
    pub fn factory_curve(&self) -> Option<FanCurve> {
        self.baseline
            .lock()
            .unwrap()
            .factory_curve
            .map(config::FanCurveWire::to_curve)
    }

    /// Snapshot the EC's current curve as the factory default, when it is one.
    ///
    /// The firmware has no command that restores the shipped curve, and the EC
    /// forgets whatever was written on power loss (see `docs/hardware-notes.md`
    /// §13.3). So the shipped table is recoverable at every cold boot, from the
    /// moment the daemon starts until its replay writes the saved curve.
    ///
    /// Capturing naively at startup would be wrong on a warm restart: the EC
    /// then still holds the *user's* curve, which must not be recorded as the
    /// default. The two are told apart by comparing what the EC reports against
    /// the saved curve - if they agree on everything command `14` controls, the
    /// EC is holding the daemon's own write and the shipped table is not
    /// available this boot; if they differ, the EC forgot it and what it shows
    /// is the shipped table.
    ///
    /// The comparison is [`FanCurve::same_writable_state`], not equality: a
    /// written curve never reads back identical (T1/T4 stay with the EC, and an
    /// absent channel is left alone), so equality would misread every warm
    /// restart as a cold boot.
    ///
    /// A no-op once captured, and best-effort: a failed read leaves the default
    /// unknown, which the UI reports honestly rather than guessing.
    pub fn capture_factory_curve(&self) {
        // Cheap check first: once captured, later curve writes must not re-read.
        if self.baseline.lock().unwrap().factory_curve.is_some() {
            return;
        }
        let saved = self
            .baseline
            .lock()
            .unwrap()
            .fan_curve
            .map(|wire| wire.to_curve());
        let Ok(info) = self.read_curve_uncached() else {
            return;
        };

        let mut baseline = self.baseline.lock().unwrap();
        // Re-check under the lock: a concurrent call may have captured it.
        if baseline.factory_curve.is_some() {
            return;
        }
        if saved.is_some_and(|saved| saved.same_writable_state(&info.curve)) {
            // The EC holds the curve the daemon saved, so this is not a cold
            // boot and the shipped table is gone.
            return;
        }
        baseline.factory_curve = Some(config::FanCurveWire::from_curve(&info.curve));
        drop(baseline);
        self.persist();
    }

    /// Write a custom fan curve (command `14`) and switch to the `custom` mode.
    ///
    /// The curve is fully validated (strictly increasing temperatures, duty
    /// `0..=100`) before anything is sent, and the hardware is only touched
    /// when the transport reports `writable()`. Selecting `custom` afterwards is
    /// what makes the firmware actually use the new table; without it the EC
    /// keeps interpolating from its auto curve.
    pub fn set_curve(&self, curve: &FanCurve) -> Result<(), ServiceError> {
        if !self.transport.writable() {
            return Err(ServiceError::NotWritable);
        }
        // Capture the shipped curve before the first write overwrites it: after
        // this command the EC no longer holds the factory table, and there is no
        // command that restores it.
        self.capture_factory_curve();
        let payload = encode_curve(curve)?;
        self.transport
            .execute(CMD_FAN_CURVE_WRITE.get(), &payload_from_slice(&payload)?)?;
        // Only select `custom` once the write itself succeeded: it is the mode
        // that makes the firmware use the table just written.
        const CUSTOM: u8 = 6;
        self.apply(SUB_FAN_MODE, CUSTOM)?;
        {
            let mut state = self.state.lock().unwrap();
            state.fan_mode = Some(CUSTOM);
            state.saved_curve = Some(*curve);
        }
        self.last_fan_mode
            .store(u64::from(CUSTOM), Ordering::SeqCst);
        self.persist();
        Ok(())
    }

    /// Write a custom fan curve from the daemon's JSON wire format.
    ///
    /// The JSON uses the same shape `GetCurve` emits, i.e. four `[temp, duty]`
    /// pairs per fan. Anything malformed is rejected before the hardware is
    /// touched.
    pub fn set_curve_json(&self, json: &str) -> Result<(), ServiceError> {
        let curve = curve_from_json(json)?;
        self.set_curve(&curve)
    }

    /// Read page 7 capabilities, falling back to the verified GCMD queries.
    ///
    /// For the kernel-driver backend, firmware capability bits are static for
    /// the boot; caching the first successful read avoids five ACPI `_DSM`
    /// queries on every performance-mode switch.
    pub fn read_capabilities(&self) -> Result<Capabilities, ServiceError> {
        if self.transport.kind() == clevo_transport::TransportKind::Driver {
            if let Some(cached) = *self.driver_capabilities.lock().unwrap() {
                return Ok(cached);
            }
            let caps = self.transport.read_capabilities()?;
            *self.driver_capabilities.lock().unwrap() = Some(caps);
            return Ok(caps);
        }
        Ok(self.transport.read_capabilities()?)
    }

    /// Set the fan mode by name (`auto`/`max`/`maxq`/`quiet`).
    pub fn set_fan_mode(&self, name: &str) -> Result<u8, ServiceError> {
        let value = fan_mode_value(name).ok_or_else(|| ServiceError::UnknownMode(name.into()))?;
        self.apply(SUB_FAN_MODE, value)?;
        self.last_fan_mode.store(u64::from(value), Ordering::SeqCst);
        self.state.lock().unwrap().fan_mode = Some(value);
        self.persist();
        Ok(value)
    }

    /// Set the performance mode by name.
    pub fn set_perf_mode(&self, name: &str) -> Result<u8, ServiceError> {
        let _guard = self.perf_lock.lock().unwrap();
        let value = perf_mode_value(name).ok_or_else(|| ServiceError::UnknownMode(name.into()))?;
        let caps = self.read_capabilities()?;
        if !caps.power_modes.supports(value) {
            return Err(ServiceError::Unsupported(format!(
                "performance mode {name:?} is not advertised by this machine"
            )));
        }
        self.apply(SUB_POWER_MODE, value)?;
        self.last_perf_mode
            .store(u64::from(value), Ordering::SeqCst);
        self.perf_mode_gen.fetch_add(1, Ordering::SeqCst);
        self.state.lock().unwrap().perf_mode = Some(value);
        self.persist();
        Ok(value)
    }

    /// Return `(perf_mode, generation)` for scheduling a delayed post-replay recheck.
    pub fn perf_mode_recheck_token(&self) -> Option<(u8, u64)> {
        let _guard = self.perf_lock.lock().unwrap();
        let last = self.last_perf_mode.load(Ordering::SeqCst);
        if last == UNSET {
            None
        } else {
            Some((last as u8, self.perf_mode_gen.load(Ordering::SeqCst)))
        }
    }

    /// Re-verify and, if needed, re-apply a previously replayed performance mode.
    ///
    /// Cancels automatically if the user or an external platform-profile write
    /// changed the mode since `expected_gen` was recorded.
    pub fn recheck_perf_mode(
        &self,
        expected_mode: u8,
        expected_gen: u64,
    ) -> Result<RecheckOutcome, ServiceError> {
        let _guard = self.perf_lock.lock().unwrap();
        if !self.transport.writable() {
            return Err(ServiceError::NotWritable);
        }
        if self.perf_mode_gen.load(Ordering::SeqCst) != expected_gen
            || self.last_perf_mode.load(Ordering::SeqCst) != u64::from(expected_mode)
        {
            return Ok(RecheckOutcome::Cancelled);
        }
        if let Ok((_, Some(live_perf))) = self.transport.current_modes() {
            if live_perf != expected_mode {
                return Ok(RecheckOutcome::Cancelled);
            }
        }
        if let Ok(Some(ec)) = self.transport.read_ec_perf_reg() {
            if ec.mode == Some(expected_mode) {
                return Ok(RecheckOutcome::Matched(expected_mode));
            }
        }
        let caps = self.read_capabilities()?;
        if !caps.power_modes.supports(expected_mode) {
            return Err(ServiceError::Unsupported(format!(
                "performance mode {expected_mode} is not advertised by this machine"
            )));
        }
        self.apply(SUB_POWER_MODE, expected_mode)?;
        Ok(RecheckOutcome::Reapplied(expected_mode))
    }

    /// Adopt externally applied modes and persist transitions without hardware writes.
    pub fn sync_modes(&self) {
        let _guard = self.perf_lock.lock().unwrap();
        if let Ok((fan, perf)) = self.transport.current_modes() {
            {
                let mut state = self.state.lock().unwrap();
                if fan.is_some() {
                    state.fan_mode = fan;
                }
                if perf.is_some() {
                    state.perf_mode = perf;
                }
            }
            if let Some(perf) = perf.filter(|value| perf_mode_name(*value).is_some()) {
                let old = self.last_perf_mode.swap(u64::from(perf), Ordering::SeqCst);
                if old != u64::from(perf) {
                    self.perf_mode_gen.fetch_add(1, Ordering::SeqCst);
                    if old != UNSET || self.baseline.lock().unwrap().perf_mode != Some(perf) {
                        self.persist();
                    }
                }
            }
        }
    }

    /// Send a `CMD_MAIN` sub-command write through the transport.
    fn apply(&self, sub: u8, value: u8) -> Result<(), ServiceError> {
        if !self.transport.writable() {
            return Err(ServiceError::NotWritable);
        }
        let payload = build_subcommand_payload(u32::from(value), sub);
        self.transport.execute(CMD_MAIN.get(), &payload)?;
        Ok(())
    }

    /// Re-apply persisted modes on startup (design decision D9).
    ///
    /// Failures are non-fatal and reported to the caller for logging.
    pub fn apply_saved(&self, config: &config::Config) -> Vec<String> {
        // The loaded file becomes the merge base for later saves, so replaying
        // (and any write that follows) preserves fields we do not manage.
        self.set_baseline(config);

        // Capture the shipped curve before the replay can overwrite it. On a
        // fresh boot the EC holds it; once a curve has been written there is no
        // command that brings it back. This is a no-op once captured, and when a
        // user curve is already stored (whose EC contents are not the factory
        // table). Suppression during replay does not apply here, because
        // `capture_factory_curve` runs before `applying` is set.
        self.capture_factory_curve();

        let mut startup_warnings = Vec::new();
        if let Some(warning) = self.reconcile_mux_pending() {
            startup_warnings.push(warning);
        }

        if !config.apply_on_start {
            return startup_warnings;
        }

        // Replaying stored values must not immediately rewrite the file it was
        // read from; persistence is for user actions, not startup.
        self.applying.store(true, Ordering::SeqCst);
        let mut failures = self.replay_saved(config);
        self.applying.store(false, Ordering::SeqCst);
        startup_warnings.append(&mut failures);
        startup_warnings
    }

    /// Re-apply the active session's configuration after system resume.
    ///
    /// Uses the same write ordering as startup replay while suppressing disk
    /// writes. When `apply_on_start` is disabled, only settings explicitly
    /// applied during this session are replayed.
    pub fn replay_current(&self) -> Vec<String> {
        let mut config = self.to_config();
        if !config.apply_on_start {
            if self.last_fan_mode.load(Ordering::SeqCst) == UNSET {
                config.fan_mode = None;
            }
            if self.last_perf_mode.load(Ordering::SeqCst) == UNSET {
                config.perf_mode = None;
            }
            if self.state.lock().unwrap().saved_curve.is_none() {
                config.fan_curve = None;
            }
            config.charge_thresholds.clear();
            config.keyboard = None;
        }
        self.applying.store(true, Ordering::SeqCst);
        let failures = self.replay_saved(&config);
        self.applying.store(false, Ordering::SeqCst);
        failures
    }

    /// The actual replay, with persistence suppressed by the caller.
    fn replay_saved(&self, config: &config::Config) -> Vec<String> {
        let mut failures = Vec::new();

        for (battery, thresholds) in &config.charge_thresholds {
            if let Err(error) = self.set_charge_window(
                battery,
                thresholds.start,
                thresholds.end,
                thresholds.enabled,
            ) {
                failures.push(format!("charge_thresholds {battery}: {error}"));
            }
        }

        // A persisted curve is only written when it is meant to be active:
        // `custom` (or no saved mode, where applying the curve implies
        // `custom`). Normal modes must not rewrite the EC curve on startup.
        let mut curve_applied = false;
        let mut curve_invalid = false;
        if self.transport.writable() {
            if let Some(wire) = config.fan_curve {
                let curve = wire.to_curve();
                if let Err(err) = encode_curve(&curve) {
                    curve_invalid = true;
                    failures.push(format!("fan_curve: {err}"));
                } else {
                    self.state.lock().unwrap().saved_curve = Some(curve);
                    let mode_uses_curve = config.fan_mode.is_none() || config.fan_mode == Some(6);
                    if mode_uses_curve {
                        match self.set_curve(&curve) {
                            Ok(()) => curve_applied = true,
                            Err(err) => failures.push(format!("fan_curve: {err}")),
                        }
                    }
                }
            }

            if let Some(value) = config.fan_mode {
                match fan_mode_name(value) {
                    Some(name) => {
                        if value == 6 && config.fan_curve.is_some() {
                            // `set_curve` performs command 14 followed by the
                            // custom-mode write. Never select custom after a
                            // failed or invalid curve restore.
                            if curve_applied {
                                // Already applied by set_curve.
                            } else if curve_invalid {
                                failures.push(
                                    "fan_mode 6: skipped because the saved curve is invalid"
                                        .to_string(),
                                );
                            } else {
                                failures.push(
                                "fan_mode 6: skipped because the saved curve could not be written"
                                    .to_string(),
                            );
                            }
                        } else if let Err(e) = self.set_fan_mode(name) {
                            failures.push(format!("fan_mode {value}: {e}"));
                        }
                    }
                    None => failures.push(format!("fan_mode {value}: no such mode")),
                }
            }
            if let Some(value) = config.perf_mode {
                match perf_mode_name(value) {
                    Some(name) => {
                        if let Err(e) = self.set_perf_mode(name) {
                            failures.push(format!("perf_mode {value}: {e}"));
                        }
                    }
                    None => failures.push(format!("perf_mode {value}: no such mode")),
                }
            }
        }

        if let (Some(keyboard), Some(saved)) = (self.keyboard.as_ref(), config.keyboard.as_ref()) {
            // A legacy config can contain a mode that is no longer supported.
            // Fall back to static so saved colors remain usable and startup
            // does not fail just because an old mode name was persisted.
            let restore_mode = |keyboard: &dyn Keyboard| -> Result<(), ServiceError> {
                let mode = KeyboardMode::parse(&saved.mode).unwrap_or(KeyboardMode::Static);
                let supported = keyboard.snapshot().info.modes;
                let mode = if supported.contains(&mode) {
                    mode
                } else {
                    KeyboardMode::Static
                };
                self.set_keyboard_mode(mode.as_str())
            };

            if keyboard.snapshot().info.backend == "acpi-dchu" {
                // This machine's RGB15 path has one physical channel. Restore
                // one representative persisted color; replaying left/middle/
                // right in sequence would make the last color overwrite the
                // entire keyboard. Restore colors and brightness before the
                // mode so the static channel is configured in one pass.
                if let Some(key) = saved.keys.first() {
                    if let Err(err) = keyboard.set_zone(KeyboardZone::All, key.color.into()) {
                        failures.push(format!("keyboard zone All: {err}"));
                    }
                }

                if let Err(err) = keyboard.set_brightness(saved.brightness) {
                    failures.push(format!("keyboard brightness: {err}"));
                }
                if let Err(err) = restore_mode(keyboard.as_ref()) {
                    failures.push(format!("keyboard mode: {err}"));
                }
            } else {
                if let Err(err) = restore_mode(keyboard.as_ref()) {
                    failures.push(format!("keyboard mode: {err}"));
                }
                if let Err(err) = keyboard.set_brightness(saved.brightness) {
                    failures.push(format!("keyboard brightness: {err}"));
                }
                for key in &saved.keys {
                    if let Err(err) = keyboard.set_per_key(key.row, key.col, key.color.into()) {
                        failures.push(format!("keyboard key ({},{}): {err}", key.row, key.col));
                    }
                }
            }
        }
        failures
    }

    /// Build the config representing the current in-memory modes.
    ///
    /// Starts from the loaded baseline so fields this process never manages
    /// (`cpu_tdp_class`, `apply_on_start`) are preserved, then overlays the
    /// live modes. Only fields the daemon actually set are overwritten: a mode
    /// that was never written this session (the `UNSET` sentinel) keeps the
    /// value from the baseline rather than being cleared.
    pub fn to_config(&self) -> config::Config {
        let mut config = self.baseline.lock().unwrap().clone();

        let fan = self.last_fan_mode.load(Ordering::SeqCst);
        if fan != UNSET {
            config.fan_mode = Some(fan as u8);
        }

        let perf = self.last_perf_mode.load(Ordering::SeqCst);
        if perf != UNSET {
            config.perf_mode = Some(perf as u8);
        }

        let curve = self.state.lock().unwrap().saved_curve;
        if curve.is_some() {
            config.fan_curve = curve.as_ref().map(config::FanCurveWire::from_curve);
        }

        if let Some(snapshot) = self.keyboard_snapshot() {
            config.keyboard = Some(config::KeyboardConfig::from_snapshot(&snapshot));
        }

        config
    }

    /// Persist the current configuration, if a path is configured.
    ///
    /// Failures are logged, not propagated: persistence must never turn a
    /// successful hardware write into an error. Called after each successful
    /// write, and suppressed during startup replay so reading the file does not
    /// immediately rewrite it.
    fn persist(&self) {
        if self.applying.load(Ordering::SeqCst) {
            return;
        }
        let Some(path) = self.config_path.as_deref() else {
            return;
        };
        let _guard = self.persistence_lock.lock().unwrap();
        let config = self.to_config();
        if let Err(err) = config::save(path, &config) {
            tracing::warn!(
                path = %path.display(),
                %err,
                "could not persist configuration"
            );
        }
    }
}

impl DaemonState {
    /// Freshness of the cached fan readings (convenience for consumers).
    pub fn fan_freshness(&self) -> Freshness {
        self.fan.freshness
    }
}

/// Parse the daemon's curve JSON into a [`FanCurve`].
///
/// Accepted shape (exactly what `GetCurve` emits), where each fan carries four
/// `[temp, duty_pct]` pairs:
///
/// ```json
/// {"cpu":[[40,25],[60,36],[80,53],[100,100]],
///  "gpu1":[[40,25],[60,36],[80,53],[99,100]],
///  "gpu2":[[0,0],[0,0],[0,0],[0,0]]}
/// ```
///
/// `fan_count`, `init_mode` and `kb_type` are accepted and ignored so a curve
/// round-tripped from `GetCurve` can be edited in place and sent back. Parsing
/// is deliberately strict: a wrong number of points or an out-of-range value is
/// an error rather than a silently truncated curve.
pub fn curve_from_json(json: &str) -> Result<FanCurve, ServiceError> {
    let value: serde_json::Value = serde_json::from_str(json)
        .map_err(|e| ServiceError::Protocol(format!("curve json: {e}")))?;

    fn fan(value: &serde_json::Value, name: &str) -> Result<[FanPoint; 4], ServiceError> {
        let array = value
            .get(name)
            .and_then(|v| v.as_array())
            .ok_or_else(|| ServiceError::Protocol(format!("curve json: missing array {name:?}")))?;
        if array.len() != 4 {
            return Err(ServiceError::Protocol(format!(
                "curve json: {name} must have exactly 4 points, got {}",
                array.len()
            )));
        }
        let mut points = [FanPoint {
            temp: 0,
            duty_pct: 0,
        }; 4];
        for (i, entry) in array.iter().enumerate() {
            let pair = entry.as_array().ok_or_else(|| {
                ServiceError::Protocol(format!("curve json: {name}[{i}] is not an array"))
            })?;
            if pair.len() != 2 {
                return Err(ServiceError::Protocol(format!(
                    "curve json: {name}[{i}] must be [temp, duty]"
                )));
            }
            let temp = pair[0].as_u64().ok_or_else(|| {
                ServiceError::Protocol(format!("curve json: {name}[{i}].temp is not an integer"))
            })?;
            let duty = pair[1].as_u64().ok_or_else(|| {
                ServiceError::Protocol(format!("curve json: {name}[{i}].duty is not an integer"))
            })?;
            if temp > 255 {
                return Err(ServiceError::Protocol(format!(
                    "curve json: {name}[{i}].temp {temp} out of range"
                )));
            }
            if duty > 100 {
                return Err(ServiceError::Protocol(format!(
                    "curve json: {name}[{i}].duty {duty}% out of range"
                )));
            }
            points[i] = FanPoint {
                temp: temp as u8,
                duty_pct: duty as u8,
            };
        }
        Ok(points)
    }

    Ok(FanCurve {
        cpu: fan(&value, "cpu")?,
        gpu1: fan(&value, "gpu1")?,
        gpu2: fan(&value, "gpu2")?,
    })
}

fn now_unix_secs() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |duration| duration.as_secs())
}
