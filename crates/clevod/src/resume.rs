//! Suspend/resume replay and delayed post-replay performance-mode verification.
//!
//! The EC can drop performance mode (e.g. Mode 4 -> standard performance) or
//! custom fan tables across S3 / S0ix suspend, and firmware/boot services can
//! overwrite early-boot performance writes shortly after startup. This module:
//!
//! 1. Subscribes to `org.freedesktop.login1.Manager::PrepareForSleep` on the
//!    system D-Bus and replays the active session's settings shortly after
//!    resume (`active == false`).
//! 2. Schedules a one-shot delayed verification (`PERF_RECHECK_DELAY`) after
//!    startup and resume replays that cancels automatically if the user changes
//!    the performance mode in the meantime.

use std::sync::Arc;
use std::time::Duration;

use futures_util::{Stream, StreamExt};
use tokio::task::JoinHandle;
use tracing::{debug, info, warn};

use crate::service::{RecheckOutcome, Service};

/// Wait time after `PrepareForSleep(false)` before replaying hardware state.
pub const RESUME_REPLAY_DELAY: Duration = Duration::from_secs(2);

/// Delay after startup/resume replay before re-verifying `perf_mode`.
pub const PERF_RECHECK_DELAY: Duration = Duration::from_secs(15);

/// Sleep for `delay`, then re-verify/re-apply `perf_mode` if still unchanged.
pub async fn schedule_perf_recheck(
    service: Arc<Service>,
    expected_mode: u8,
    expected_gen: u64,
    delay: Duration,
) -> Option<RecheckOutcome> {
    tokio::time::sleep(delay).await;
    match tokio::task::spawn_blocking(move || {
        service.recheck_perf_mode(expected_mode, expected_gen)
    })
    .await
    {
        Ok(Ok(outcome)) => {
            match outcome {
                RecheckOutcome::Cancelled => {
                    debug!(
                        expected_mode,
                        "delayed perf_mode recheck cancelled after mode change"
                    );
                }
                RecheckOutcome::Matched(mode) => {
                    info!(mode, "delayed perf_mode recheck confirmed EC state");
                }
                RecheckOutcome::Reapplied(mode) => {
                    info!(mode, "delayed perf_mode recheck re-applied mode");
                }
            }
            Some(outcome)
        }
        Ok(Err(err)) => {
            warn!(expected_mode, "delayed perf_mode recheck failed: {err}");
            None
        }
        Err(err) => {
            warn!(
                expected_mode,
                "delayed perf_mode recheck task failed: {err}"
            );
            None
        }
    }
}

/// Drive resume replay and delayed recheck from a stream of `PrepareForSleep` booleans.
///
/// `true` means the system is entering sleep (any pending post-resume task is
/// cancelled); `false` means the system has resumed.
pub async fn drive_sleep_events<S>(
    service: Arc<Service>,
    mut events: S,
    replay_delay: Duration,
    recheck_delay: Duration,
) where
    S: Stream<Item = bool> + Unpin,
{
    let mut pending_resume: Option<JoinHandle<()>> = None;

    while let Some(entering_sleep) = events.next().await {
        if entering_sleep {
            debug!("login1 PrepareForSleep(true): cancelling pending resume tasks");
            if let Some(handle) = pending_resume.take() {
                handle.abort();
            }
            continue;
        }

        info!(
            delay_ms = replay_delay.as_millis() as u64,
            "login1 PrepareForSleep(false): scheduling post-resume replay"
        );
        if let Some(handle) = pending_resume.take() {
            handle.abort();
        }

        let svc = Arc::clone(&service);
        let handle = tokio::spawn(async move {
            tokio::time::sleep(replay_delay).await;
            let replay_svc = Arc::clone(&svc);
            let failures =
                match tokio::task::spawn_blocking(move || replay_svc.replay_current()).await {
                    Ok(failures) => failures,
                    Err(err) => {
                        warn!("post-resume replay task failed: {err}");
                        return;
                    }
                };
            for failure in failures {
                warn!("could not re-apply setting after resume: {failure}");
            }
            if let Some((mode, gen)) = svc.perf_mode_recheck_token() {
                let _ = schedule_perf_recheck(svc, mode, gen, recheck_delay).await;
            }
        });
        pending_resume = Some(handle);
    }

    if let Some(handle) = pending_resume {
        let _ = handle.await;
    }
}

/// Subscribe to systemd-logind `PrepareForSleep` on `connection` and replay on resume.
pub async fn watch_login1_sleep(connection: zbus::Connection, service: Arc<Service>) {
    let proxy = match zbus::Proxy::new(
        &connection,
        "org.freedesktop.login1",
        "/org/freedesktop/login1",
        "org.freedesktop.login1.Manager",
    )
    .await
    {
        Ok(proxy) => proxy,
        Err(err) => {
            warn!("could not connect to org.freedesktop.login1 for resume replay: {err}");
            return;
        }
    };

    let stream = match proxy.receive_signal("PrepareForSleep").await {
        Ok(stream) => stream,
        Err(err) => {
            warn!("could not subscribe to PrepareForSleep signal: {err}");
            return;
        }
    };

    info!("subscribed to org.freedesktop.login1 PrepareForSleep for resume replay");
    let events = stream.filter_map(|msg| async move {
        match msg.body().deserialize::<bool>() {
            Ok(active) => Some(active),
            Err(err) => {
                warn!("malformed PrepareForSleep signal payload: {err}");
                None
            }
        }
    });
    tokio::pin!(events);
    drive_sleep_events(service, events, RESUME_REPLAY_DELAY, PERF_RECHECK_DELAY).await;
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::Mutex;

    use clevo_proto::command::{CMD_MAIN, POWER_MODE_MODE4, SUB_POWER_MODE};
    use clevo_proto::constants::PAYLOAD_LEN;
    use clevo_transport::{
        decode_ec_perf_reg, EcPerfReg, MockTransport, Transport, TransportError, TransportKind,
    };
    use tokio::sync::{mpsc, Notify};

    use crate::config::Config;

    const FIXTURE: &str = include_str!("../tests/fixtures/test.fixture");

    type RecordedCall = (u32, [u8; PAYLOAD_LEN]);

    #[derive(Clone)]
    struct TestTransport {
        calls: Arc<Mutex<Vec<RecordedCall>>>,
        live_perf: Arc<Mutex<Option<u8>>>,
        ec_perf_raw: Arc<Mutex<Option<u8>>>,
        write_notify: Arc<Notify>,
        replay: MockTransport,
    }

    impl TestTransport {
        fn new() -> Self {
            Self {
                calls: Arc::new(Mutex::new(Vec::new())),
                live_perf: Arc::new(Mutex::new(None)),
                ec_perf_raw: Arc::new(Mutex::new(None)),
                write_notify: Arc::new(Notify::new()),
                replay: MockTransport::from_fixture_str(FIXTURE).expect("fixture"),
            }
        }

        fn perf_writes(&self) -> Vec<u8> {
            self.calls
                .lock()
                .unwrap()
                .iter()
                .filter(|(cmd, payload)| *cmd == CMD_MAIN.get() && payload[3] == SUB_POWER_MODE)
                .map(|(_, payload)| payload[0])
                .collect()
        }

        async fn wait_for_perf_writes(&self, count: usize) {
            loop {
                let notified = self.write_notify.notified();
                if self.perf_writes().len() >= count {
                    return;
                }
                notified.await;
            }
        }
    }

    impl Transport for TestTransport {
        fn kind(&self) -> TransportKind {
            TransportKind::Driver
        }

        fn writable(&self) -> bool {
            true
        }

        fn execute(
            &self,
            command: u32,
            payload: &[u8; PAYLOAD_LEN],
        ) -> Result<Vec<u8>, TransportError> {
            self.calls.lock().unwrap().push((command, *payload));
            if command == CMD_MAIN.get() && payload[3] == SUB_POWER_MODE {
                *self.live_perf.lock().unwrap() = Some(payload[0]);
                self.write_notify.notify_waiters();
                return Ok(Vec::new());
            }
            self.replay.execute(command, payload)
        }

        fn current_modes(&self) -> Result<(Option<u8>, Option<u8>), TransportError> {
            Ok((None, *self.live_perf.lock().unwrap()))
        }

        fn read_ec_perf_reg(&self) -> Result<Option<EcPerfReg>, TransportError> {
            Ok(self.ec_perf_raw.lock().unwrap().map(|raw| EcPerfReg {
                raw,
                mode: decode_ec_perf_reg(raw),
            }))
        }

        fn read_app_settings(
            &self,
            page: u8,
            offset: u16,
            length: u16,
        ) -> Result<Vec<u8>, TransportError> {
            self.replay.read_app_settings(page, offset, length)
        }

        fn write_app_settings(
            &self,
            page: u8,
            offset: u16,
            data: &[u8],
        ) -> Result<(), TransportError> {
            self.replay.write_app_settings(page, offset, data)
        }
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_recheck_reapplies_after_15s_when_unchanged() {
        let transport = TestTransport::new();
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(2),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        assert_eq!(transport.perf_writes(), vec![2]);

        let (mode, gen) = service.perf_mode_recheck_token().expect("token");
        let task = tokio::spawn(schedule_perf_recheck(
            Arc::clone(&service),
            mode,
            gen,
            PERF_RECHECK_DELAY,
        ));

        tokio::time::advance(Duration::from_secs(14)).await;
        tokio::task::yield_now().await;
        assert_eq!(transport.perf_writes(), vec![2]);

        tokio::time::advance(Duration::from_secs(1)).await;
        let outcome = task.await.expect("join");
        assert_eq!(outcome, Some(RecheckOutcome::Reapplied(2)));
        assert_eq!(transport.perf_writes(), vec![2, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_recheck_cancels_when_user_changes_mode() {
        let transport = TestTransport::new();
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(2),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        let (mode, gen) = service.perf_mode_recheck_token().expect("token");

        let task = tokio::spawn(schedule_perf_recheck(
            Arc::clone(&service),
            mode,
            gen,
            PERF_RECHECK_DELAY,
        ));

        tokio::time::advance(Duration::from_secs(5)).await;
        assert_eq!(service.set_perf_mode("quiet").unwrap(), 0);

        tokio::time::advance(Duration::from_secs(15)).await;
        let outcome = task.await.expect("join");
        assert_eq!(outcome, Some(RecheckOutcome::Cancelled));
        assert_eq!(transport.perf_writes(), vec![2, 0]);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_recheck_cancels_when_external_sysfs_mode_changed() {
        let transport = TestTransport::new();
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(2),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        let (mode, gen) = service.perf_mode_recheck_token().expect("token");

        let task = tokio::spawn(schedule_perf_recheck(
            Arc::clone(&service),
            mode,
            gen,
            PERF_RECHECK_DELAY,
        ));

        tokio::time::advance(Duration::from_secs(10)).await;
        // Simulate KDE changing platform_profile directly before sync_modes polls.
        *transport.live_perf.lock().unwrap() = Some(3);

        tokio::time::advance(Duration::from_secs(6)).await;
        let outcome = task.await.expect("join");
        assert_eq!(outcome, Some(RecheckOutcome::Cancelled));
        assert_eq!(transport.perf_writes(), vec![2]);
    }

    #[tokio::test(start_paused = true)]
    async fn resume_event_replays_after_delay_and_then_rechecks() {
        let transport = TestTransport::new();
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(2),
            fan_mode: Some(0),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        assert_eq!(transport.perf_writes(), vec![2]);

        let (tx, mut rx) = mpsc::unbounded_channel();
        let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
        let driver = tokio::spawn(drive_sleep_events(
            Arc::clone(&service),
            stream,
            RESUME_REPLAY_DELAY,
            PERF_RECHECK_DELAY,
        ));

        tx.send(true).unwrap();
        tx.send(false).unwrap();
        drop(tx);

        // Before 2s resume delay elapses, replay has not fired yet.
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        assert_eq!(transport.perf_writes(), vec![2]);

        // After 2s, resume replay runs (second write).
        tokio::time::advance(Duration::from_secs(2)).await;
        transport.wait_for_perf_writes(2).await;
        assert_eq!(transport.perf_writes(), vec![2, 2]);

        // After +15s, post-resume recheck runs (third write).
        tokio::time::advance(Duration::from_secs(15)).await;
        driver.await.expect("driver join");
        assert_eq!(transport.perf_writes(), vec![2, 2, 2]);
    }

    #[tokio::test(start_paused = true)]
    async fn sleep_event_cancels_pending_resume_replay() {
        let transport = TestTransport::new();
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(2),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());

        let (tx, mut rx) = mpsc::unbounded_channel();
        let stream = futures_util::stream::poll_fn(move |cx| rx.poll_recv(cx));
        let driver = tokio::spawn(drive_sleep_events(
            Arc::clone(&service),
            stream,
            RESUME_REPLAY_DELAY,
            PERF_RECHECK_DELAY,
        ));

        tx.send(false).unwrap();
        tokio::time::advance(Duration::from_secs(1)).await;
        tokio::task::yield_now().await;
        tx.send(true).unwrap();
        drop(tx);

        tokio::time::advance(Duration::from_secs(20)).await;
        driver.await.expect("driver join");
        assert_eq!(transport.perf_writes(), vec![2]);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_recheck_skips_write_when_ec_perf_reg_matches_mode4() {
        let transport = TestTransport::new();
        *transport.ec_perf_raw.lock().unwrap() = Some(0x81);
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(POWER_MODE_MODE4),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        assert_eq!(transport.perf_writes(), vec![POWER_MODE_MODE4]);

        let (mode, gen) = service.perf_mode_recheck_token().expect("token");
        let task = tokio::spawn(schedule_perf_recheck(
            Arc::clone(&service),
            mode,
            gen,
            PERF_RECHECK_DELAY,
        ));

        tokio::time::advance(Duration::from_secs(15)).await;
        assert_eq!(
            task.await.expect("join"),
            Some(RecheckOutcome::Matched(POWER_MODE_MODE4))
        );
        assert_eq!(transport.perf_writes(), vec![POWER_MODE_MODE4]);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_recheck_reapplies_when_ec_perf_reg_drifts_from_mode4() {
        let transport = TestTransport::new();
        *transport.ec_perf_raw.lock().unwrap() = Some(0x81);
        let service = Arc::new(Service::new(Box::new(transport.clone())));

        let cfg = Config {
            perf_mode: Some(POWER_MODE_MODE4),
            apply_on_start: true,
            ..Config::default()
        };
        assert!(service.apply_saved(&cfg).is_empty());
        let (mode, gen) = service.perf_mode_recheck_token().expect("token");

        let task = tokio::spawn(schedule_perf_recheck(
            Arc::clone(&service),
            mode,
            gen,
            PERF_RECHECK_DELAY,
        ));

        // Simulate EC resetting silently back to standard performance (0x84)
        // while driver sysfs still caches mode4.
        tokio::time::advance(Duration::from_secs(5)).await;
        *transport.ec_perf_raw.lock().unwrap() = Some(0x84);

        tokio::time::advance(Duration::from_secs(10)).await;
        assert_eq!(
            task.await.expect("join"),
            Some(RecheckOutcome::Reapplied(POWER_MODE_MODE4))
        );
        assert_eq!(
            transport.perf_writes(),
            vec![POWER_MODE_MODE4, POWER_MODE_MODE4]
        );
    }
}
