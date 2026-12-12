//! The `org.clevo.CC` D-Bus interface.
//!
//! This is a thin, async wrapper over [`crate::service::Service`]. It performs
//! no policy of its own beyond the PolicyKit gate: the [`Service`] validates and
//! gates every write, so the bus layer stays boring and auditable.
//!
//! Interface layout:
//!
//! ```text
//! /org/clevo/CC
//!   properties: FanMode, PerfMode, Writable, FanFreshness, CpuRpm, GpuRpm,
//!               CpuTempRaw, GpuTempRaw, CpuDuty, GpuDuty, FanCount,
//!               KeyboardAvailable, KeyboardFirmwareType, KeyboardState
//!   methods:    SetFanMode(s) -> u8     (PolicyKit)
//!               SetPerfMode(s) -> u8    (PolicyKit)
//!               GetMuxStatus() -> yyy
//!               SetMuxMode(s)           (PolicyKit)
//!               SetKeyboardMode(s), SetKeyboardBrightness(y),
//!               SetKeyboardZone(s,yyy), SetKeyboardKey(yyyyy) (PolicyKit)
//!               GetCurve() -> s
//!               Poll()
//!   signals:    FanChanged(u, u)  Error(s)
//! ```
//!
//! The `interface` macro generates helper methods whose documentation the lint
//! cannot see, so `missing_docs` is relaxed for this module.
#![allow(missing_docs)]

use std::collections::HashMap;
use std::sync::{Arc, Mutex};

use zbus::interface;
use zbus::message::Header;
use zbus::object_server::SignalEmitter;

use crate::policy::{self, Authorizer, PolicyKitAuthorizer};
use crate::service::{Service, ServiceError};
use clevo_transport::Color;

/// D-Bus object implementation.
pub struct CcDaemon {
    service: Arc<Service>,
    authorizer: Arc<dyn Authorizer>,
    subjects: Mutex<HashMap<String, policy::Subject>>,
}

impl CcDaemon {
    /// Wrap a service with the default PolicyKit authorizer.
    pub fn new(service: Arc<Service>) -> Self {
        Self::with_authorizer(service, Arc::new(PolicyKitAuthorizer::default()))
    }

    /// Wrap a service with an explicit authorizer (used by tests).
    pub fn with_authorizer(service: Arc<Service>, authorizer: Arc<dyn Authorizer>) -> Self {
        Self {
            service,
            authorizer,
            subjects: Mutex::new(HashMap::new()),
        }
    }

    /// Access the wrapped service (used by tests).
    pub fn service(&self) -> &Arc<Service> {
        &self.service
    }

    /// Emit `FanChanged` from the current cached rpm.
    async fn emit_fan_changed(&self, emitter: &SignalEmitter<'_>) {
        let (cpu, gpu) = {
            let state = self.service.state();
            let state = state.lock().unwrap();
            (state.fan.cpu.rpm, state.fan.gpu1.rpm)
        };
        let _ = CcDaemon::fan_changed(emitter, cpu, gpu).await;
    }

    /// Enforce PolicyKit for a write action performed by the message sender.
    ///
    /// The sender's uid and pid are resolved through the bus daemon
    /// (`GetConnectionUnixUser` / `GetConnectionUnixProcessID`); the pid's start
    /// time is read from `/proc` so the `unix-process` subject is well formed.
    /// A missing sender (peer-to-peer connections, direct tests) is treated as
    /// root, so a root-only authorizer still exercises the interesting paths.
    async fn require(
        &self,
        sender: Option<&zbus::names::UniqueName<'_>>,
        emitter: &SignalEmitter<'_>,
        action: &str,
    ) -> zbus::fdo::Result<policy::Subject> {
        let (subject, newly_resolved) = match sender {
            Some(name) => {
                let cache_key = name.to_string();
                let cached = { self.subjects.lock().unwrap().get(&cache_key).cloned() };
                if let Some(subject) = cached {
                    (subject, false)
                } else {
                    let dbus = zbus::fdo::DBusProxy::new(emitter.connection()).await?;
                    let bus_name = zbus::names::BusName::from(name.clone());
                    let uid = dbus.get_connection_unix_user(bus_name.clone()).await?;
                    let pid = dbus.get_connection_unix_process_id(bus_name).await?;
                    let start_time = crate::policy::process_start_time(pid).unwrap_or(0);
                    let session_id =
                        crate::policy::session_for_pid(emitter.connection(), pid, uid).await;
                    let subject = policy::Subject {
                        pid,
                        start_time,
                        uid,
                        session_id,
                    };
                    let mut subjects = self.subjects.lock().unwrap();
                    if subjects.len() >= 64 {
                        subjects.clear();
                    }
                    subjects.insert(cache_key, subject.clone());
                    (subject, true)
                }
            }
            None => (policy::Subject::root(), true),
        };

        if newly_resolved {
            tracing::info!(
                action,
                pid = subject.pid,
                start_time = subject.start_time,
                session = ?subject.session_id,
                uid = subject.uid,
                "policy check"
            );
        }

        if self.authorizer.authorized(action, &subject).await {
            Ok(subject)
        } else {
            tracing::warn!(
                target: "clevod::audit",
                action,
                pid = subject.pid,
                uid = subject.uid,
                "policy check denied"
            );
            let message = format!(
                "not authorized for {action} (pid {}, uid {})",
                subject.pid, subject.uid
            );
            let _ = CcDaemon::error(emitter, &message).await;
            Err(zbus::fdo::Error::AccessDenied(message))
        }
    }
}

/// Serve `daemon` at [`crate::DBUS_PATH`] on `connection`.
///
/// Split out from the binary so tests can host the object on a private bus.
pub async fn serve(connection: &zbus::Connection, daemon: CcDaemon) -> zbus::Result<()> {
    connection
        .object_server()
        .at(crate::DBUS_PATH, daemon)
        .await
        .map(|_| ())
}

fn mux_error(error: ServiceError) -> zbus::fdo::Error {
    match error {
        ServiceError::Unsupported(message) => zbus::fdo::Error::NotSupported(message),
        ServiceError::UnknownMode(mode) => {
            zbus::fdo::Error::InvalidArgs(format!("unknown MUX mode {mode:?}"))
        }
        other => zbus::fdo::Error::Failed(other.to_string()),
    }
}

#[interface(name = "org.clevo.CC")]
impl CcDaemon {
    /// Read the boot mode, supported-mode bitmask and last submitted target (0 if unknown).
    #[zbus(out_args("current_mode", "supported_mask", "requested_mode"))]
    async fn get_mux_status(&self) -> zbus::fdo::Result<(u8, u8, u8)> {
        let service = Arc::clone(&self.service);
        let status = tokio::task::spawn_blocking(move || service.mux_status())
            .await
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?
            .map_err(mux_error)?;
        Ok((
            status.current_mode,
            status.supported_mask,
            status.requested_mode,
        ))
    }

    /// Submit a graphics MUX target. The firmware applies it at reboot.
    async fn set_mux_mode(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        mode: &str,
    ) -> zbus::fdo::Result<()> {
        let subject = self
            .require(header.sender(), &emitter, policy::ACTION_MUX_MODE)
            .await?;
        let service = Arc::clone(&self.service);
        let mode = mode.to_owned();
        tokio::task::spawn_blocking(move || {
            service.set_mux_mode_audited(&mode, Some(subject.uid), Some(subject.pid))
        })
        .await
        .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))?
        .map_err(mux_error)
    }

    /// Return battery and desktop power-profile information independently of EC polling.
    async fn get_power(&self) -> zbus::fdo::Result<String> {
        serde_json::to_string(&self.service.power_snapshot())
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    /// Set and verify battery thresholds. 255 preserves the start threshold.
    async fn set_charge_thresholds(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        battery: &str,
        start: u8,
        end: u8,
    ) -> zbus::fdo::Result<String> {
        self.require(header.sender(), &emitter, policy::ACTION_CHARGE_THRESHOLDS)
            .await?;
        let thresholds = self
            .service
            .set_charge_thresholds(battery, (start != 255).then_some(start), end)
            .map_err(|error| match error {
                crate::service::ServiceError::Unsupported(message) => {
                    zbus::fdo::Error::NotSupported(message)
                }
                crate::service::ServiceError::Protocol(message) => {
                    zbus::fdo::Error::InvalidArgs(message)
                }
                other => zbus::fdo::Error::Failed(other.to_string()),
            })?;
        serde_json::to_string(&thresholds)
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    /// Atomically change FlexiCharger enable state and its charge window.
    async fn set_charge_window(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        battery: &str,
        start: u8,
        end: u8,
        enabled: bool,
    ) -> zbus::fdo::Result<String> {
        self.require(header.sender(), &emitter, policy::ACTION_CHARGE_THRESHOLDS)
            .await?;
        let thresholds = self
            .service
            .set_charge_window(battery, (start != 255).then_some(start), end, Some(enabled))
            .map_err(|error| match error {
                crate::service::ServiceError::Unsupported(message) => {
                    zbus::fdo::Error::NotSupported(message)
                }
                crate::service::ServiceError::Protocol(message) => {
                    zbus::fdo::Error::InvalidArgs(message)
                }
                other => zbus::fdo::Error::Failed(other.to_string()),
            })?;
        serde_json::to_string(&thresholds)
            .map_err(|error| zbus::fdo::Error::Failed(error.to_string()))
    }

    /// Return capabilities as JSON, including their source and raw GCMD values.
    async fn get_capabilities(&self) -> zbus::fdo::Result<String> {
        let caps = self
            .service
            .read_capabilities()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        serde_json::to_string(&caps).map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Emitted after a successful poll with the current CPU and GPU1 rpm.
    #[zbus(signal)]
    async fn fan_changed(
        emitter: &SignalEmitter<'_>,
        cpu_rpm: u32,
        gpu_rpm: u32,
    ) -> zbus::Result<()>;

    /// Emitted when the daemon fails to read the hardware.
    #[zbus(signal)]
    async fn error(emitter: &SignalEmitter<'_>, message: &str) -> zbus::Result<()>;

    /// Set the fan mode; returns the numeric `121/1` value applied.
    async fn set_fan_mode(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        mode: &str,
    ) -> zbus::fdo::Result<u8> {
        self.require(header.sender(), &emitter, policy::ACTION_FAN_MODE)
            .await?;
        match self.service.set_fan_mode(mode) {
            Ok(value) => {
                self.emit_fan_changed(&emitter).await;
                Ok(value)
            }
            Err(e) => {
                let message = e.to_string();
                let _ = CcDaemon::error(&emitter, &message).await;
                Err(zbus::fdo::Error::Failed(message))
            }
        }
    }

    /// Set the performance mode; returns the numeric `121/25` value applied.
    async fn set_perf_mode(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        mode: &str,
    ) -> zbus::fdo::Result<u8> {
        self.require(header.sender(), &emitter, policy::ACTION_PERF_MODE)
            .await?;
        self.service
            .set_perf_mode(mode)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Refresh the cached fan state when the sampling interval permits.
    async fn poll(
        &self,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
    ) -> zbus::fdo::Result<()> {
        let service = Arc::clone(&self.service);
        let result = tokio::task::spawn_blocking(move || service.poll_fan())
            .await
            .map_err(|err| zbus::fdo::Error::Failed(err.to_string()))?;
        match result {
            Ok(()) => {
                self.emit_fan_changed(&emitter).await;
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                let _ = CcDaemon::error(&emitter, &message).await;
                Err(zbus::fdo::Error::Failed(message))
            }
        }
    }

    /// Read the fan curve and return it as a compact JSON string.
    async fn get_curve(&self) -> zbus::fdo::Result<String> {
        let info = self
            .service
            .read_curve()
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))?;
        Ok(curve_to_json(&info))
    }

    /// Write a custom fan curve (`14`) and select the `custom` fan mode.
    ///
    /// `curve` is the same JSON shape `GetCurve` returns. The daemon validates
    /// it fully before touching the hardware and then switches the fan mode to
    /// `custom` so the new curve takes effect; without that second step the
    /// firmware would keep using the auto curve.
    ///
    /// PolicyKit-gated: writing a curve programs the EC and is an
    /// administrator action.
    async fn set_curve(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        curve: &str,
    ) -> zbus::fdo::Result<()> {
        self.require(header.sender(), &emitter, policy::ACTION_FAN_CURVE)
            .await?;
        match self.service.set_curve_json(curve) {
            Ok(()) => {
                self.emit_fan_changed(&emitter).await;
                Ok(())
            }
            Err(e) => {
                let message = e.to_string();
                let _ = CcDaemon::error(&emitter, &message).await;
                Err(zbus::fdo::Error::Failed(message))
            }
        }
    }

    /// Set a verified keyboard mode.
    async fn set_keyboard_mode(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        mode: &str,
    ) -> zbus::fdo::Result<()> {
        self.require(header.sender(), &emitter, policy::ACTION_KEYBOARD)
            .await?;
        self.service
            .set_keyboard_mode(mode)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Set keyboard brightness as a percentage in `0..=100`.
    async fn set_keyboard_brightness(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        percent: u8,
    ) -> zbus::fdo::Result<u8> {
        self.require(header.sender(), &emitter, policy::ACTION_KEYBOARD)
            .await?;
        self.service
            .set_keyboard_brightness(percent)
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Apply one color to a logical keyboard zone.
    async fn set_keyboard_zone(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        zone: &str,
        red: u8,
        green: u8,
        blue: u8,
    ) -> zbus::fdo::Result<()> {
        self.require(header.sender(), &emitter, policy::ACTION_KEYBOARD)
            .await?;
        self.service
            .set_keyboard_zone(
                zone,
                Color {
                    r: red,
                    g: green,
                    b: blue,
                },
            )
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Apply one color to a key in the verified 6x20 layout.
    #[allow(clippy::too_many_arguments)]
    async fn set_keyboard_key(
        &self,
        #[zbus(header)] header: Header<'_>,
        #[zbus(signal_context)] emitter: SignalEmitter<'_>,
        row: u8,
        col: u8,
        red: u8,
        green: u8,
        blue: u8,
    ) -> zbus::fdo::Result<()> {
        self.require(header.sender(), &emitter, policy::ACTION_KEYBOARD)
            .await?;
        self.service
            .set_keyboard_key(
                row,
                col,
                Color {
                    r: red,
                    g: green,
                    b: blue,
                },
            )
            .map_err(|e| zbus::fdo::Error::Failed(e.to_string()))
    }

    /// Return keyboard capability and cached state as JSON.
    async fn get_keyboard(&self) -> zbus::fdo::Result<String> {
        Ok(keyboard_to_json(
            self.service.keyboard_snapshot(),
            self.service.keyboard_firmware_type(),
        ))
    }

    /// Current fan mode value (`121/1`), or `255` if never set this session.
    #[zbus(property)]
    fn fan_mode(&self) -> u8 {
        self.service.state().lock().unwrap().fan_mode.unwrap_or(255)
    }

    /// Current performance mode value (`121/25`), or `255` if never set.
    #[zbus(property)]
    fn perf_mode(&self) -> u8 {
        self.service
            .state()
            .lock()
            .unwrap()
            .perf_mode
            .unwrap_or(255)
    }

    /// Whether the daemon can perform hardware writes.
    #[zbus(property)]
    fn writable(&self) -> bool {
        self.service.writable()
    }

    /// Freshness of the cached fan readings: `fresh`, `stale` or `unknown`.
    #[zbus(property)]
    fn fan_freshness(&self) -> String {
        freshness_str(self.service.fan_freshness())
    }

    /// CPU fan speed in rpm.
    #[zbus(property)]
    fn cpu_rpm(&self) -> u32 {
        self.service.state().lock().unwrap().fan.cpu.rpm
    }

    /// GPU1 fan speed in rpm.
    #[zbus(property)]
    fn gpu_rpm(&self) -> u32 {
        self.service.state().lock().unwrap().fan.gpu1.rpm
    }

    /// CPU temperature in degrees Celsius (`0` = the EC reports none).
    ///
    /// The value has already been converted with the configured TDP curve.
    #[zbus(property)]
    fn cpu_temp_c(&self) -> u8 {
        self.service
            .state()
            .lock()
            .unwrap()
            .fan
            .cpu
            .temp_c
            .unwrap_or(0)
    }

    /// GPU1 temperature in degrees Celsius (`0` = the EC reports none).
    #[zbus(property)]
    fn gpu_temp_c(&self) -> u8 {
        self.service
            .state()
            .lock()
            .unwrap()
            .fan
            .gpu1
            .temp_c
            .unwrap_or(0)
    }

    /// Number of fans reported by the firmware (`0` = unknown).
    #[zbus(property)]
    fn fan_count(&self) -> u8 {
        self.service
            .state()
            .lock()
            .unwrap()
            .curve
            .map(|c| c.fan_count)
            .unwrap_or(0)
    }

    /// The cached fan curve as a compact JSON string (`""` when never read).
    #[zbus(property)]
    fn fan_curve(&self) -> String {
        self.service
            .state()
            .lock()
            .unwrap()
            .curve
            .as_ref()
            .map(curve_to_json)
            .unwrap_or_default()
    }

    /// Whether the transport can write a custom fan curve (`14`).
    #[zbus(property)]
    fn curve_writable(&self) -> bool {
        self.service.writable()
    }

    /// The captured factory curve as JSON, or `""` when it was never captured.
    ///
    /// This is what "restore default" loads. It is empty when the daemon has
    /// never seen the EC's shipped curve (for example a config migrated from an
    /// older schema after a user curve was already written); the UI must then
    /// report the default as unknown rather than invent one.
    #[zbus(property)]
    fn factory_curve(&self) -> String {
        self.service
            .factory_curve()
            .map(|curve| fan_curve_to_json(&curve))
            .unwrap_or_default()
    }

    /// Whether a supported keyboard RGB backend was discovered.
    #[zbus(property)]
    fn keyboard_available(&self) -> bool {
        self.service.keyboard_snapshot().is_some()
    }

    /// Keyboard type reported by firmware (`255` means unknown).
    #[zbus(property)]
    fn keyboard_firmware_type(&self) -> u8 {
        self.service.keyboard_firmware_type().unwrap_or(255)
    }

    /// Keyboard state as JSON. An unavailable device is represented explicitly.
    #[zbus(property)]
    fn keyboard_state(&self) -> String {
        keyboard_to_json(
            self.service.keyboard_snapshot(),
            self.service.keyboard_firmware_type(),
        )
    }
}

fn freshness_str(freshness: crate::state::Freshness) -> String {
    use crate::state::Freshness;
    match freshness {
        Freshness::Fresh => "fresh",
        Freshness::Stale => "stale",
        Freshness::Unknown => "unknown",
    }
    .to_string()
}

/// Render a [`clevo_proto::FanCurveInfo`] as JSON.
pub fn curve_to_json(info: &clevo_proto::FanCurveInfo) -> String {
    let points = |curve: &[clevo_proto::FanPoint; 4]| {
        curve
            .iter()
            .map(|p| format!("[{},{}]", p.temp, p.duty_pct))
            .collect::<Vec<_>>()
            .join(",")
    };
    format!(
        "{{\"fan_count\":{},\"init_mode\":{},\"kb_type\":{},\"cpu\":[{}],\"gpu1\":[{}],\"gpu2\":[{}]}}",
        info.fan_count,
        info.init_mode,
        info.kb_type,
        points(&info.curve.cpu),
        points(&info.curve.gpu1),
        points(&info.curve.gpu2),
    )
}

/// Render a bare [`clevo_proto::FanCurve`] as JSON (the three point arrays,
/// without machine metadata).
///
/// Used for the captured factory curve, which is stored without `fan_count` /
/// `kb_type`; the UI's parser fills those in from the live curve.
pub fn fan_curve_to_json(curve: &clevo_proto::FanCurve) -> String {
    let points = |points: &[clevo_proto::FanPoint; 4]| {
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
        points(&curve.gpu2),
    )
}

fn keyboard_to_json(
    snapshot: Option<clevo_transport::KeyboardSnapshot>,
    firmware_type: Option<u8>,
) -> String {
    let Some(snapshot) = snapshot else {
        let reason = if firmware_type.is_some() {
            "firmware capability is advertised, but no verified Linux keyboard write transport was found"
        } else {
            "no verified Linux keyboard write transport was found"
        };
        return serde_json::json!({
            "available": false,
            "writable": false,
            "firmware_kb_type": firmware_type,
            "backend": "none",
            "reason": reason,
            "mode": "off",
            "brightness": 0,
            "keys": [],
        })
        .to_string();
    };
    let keys = snapshot
        .keys
        .iter()
        .map(|row| {
            row.iter()
                .map(|color| serde_json::json!([color.r, color.g, color.b]))
                .collect::<Vec<_>>()
        })
        .collect::<Vec<_>>();
    let modes = snapshot
        .info
        .modes
        .iter()
        .map(|mode| mode.as_str())
        .collect::<Vec<_>>();
    serde_json::json!({
        "available": true,
        "writable": snapshot.writable,
        "firmware_kb_type": firmware_type,
        "backend": snapshot.info.backend,
        "reason": null,
        "vendor_id": snapshot.info.vendor_id,
        "product_id": snapshot.info.product_id,
        "mode": snapshot.mode.as_str(),
        "modes": modes,
        "brightness": snapshot.brightness,
        "keys": keys,
    })
    .to_string()
}

#[cfg(test)]
mod tests {
    use super::*;
    use clevo_transport::{Keyboard, MockKeyboard};

    fn snapshot() -> clevo_transport::KeyboardSnapshot {
        MockKeyboard::new().snapshot()
    }

    #[test]
    fn keyboard_json_reports_the_backend_mode_list() {
        let json = keyboard_to_json(Some(snapshot()), Some(6));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["available"], true);
        assert_eq!(value["backend"], "mock");
        // The UI reads this list to decide which mode buttons to render.
        let modes = value["modes"].as_array().expect("modes array");
        let names: Vec<_> = modes.iter().map(|m| m.as_str().unwrap()).collect();
        assert_eq!(names, ["off", "static"]);
    }

    #[test]
    fn unavailable_keyboard_json_is_explicit() {
        let json = keyboard_to_json(None, Some(6));
        let value: serde_json::Value = serde_json::from_str(&json).unwrap();
        assert_eq!(value["available"], false);
        assert_eq!(value["writable"], false);
        assert_eq!(value["backend"], "none");
        assert!(value["reason"].as_str().unwrap().contains("no verified"));
    }
}
