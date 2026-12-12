//! Desktop OSD notifications over XDG `org.freedesktop.Notifications`.
//!
//! Sends transient, in-place-replacing notifications directly over the user's
//! session D-Bus without spawning external helper binaries or drawing custom
//! windows. When no desktop session or notification daemon is available, calls
//! degrade cleanly to a non-fatal fallback result so hotkey actions never fail.

use std::collections::HashMap;
use std::time::{Duration, Instant};

use zbus::zvariant::Value;

/// Standard XDG Desktop Notifications well-known bus name.
pub const NOTIFICATIONS_BUS_NAME: &str = "org.freedesktop.Notifications";
/// Standard XDG Desktop Notifications object path.
pub const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
/// Standard XDG Desktop Notifications interface name.
pub const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";

const KDE_OSD_BUS_NAME: &str = "org.kde.plasmashell";
const KDE_OSD_PATH: &str = "/org/kde/osdService";
const KDE_OSD_INTERFACE: &str = "org.kde.osdService";

const OSD_APP_NAME: &str = "Clevo Control Center";
const OSD_SYNC_KEY: &str = "clevo-cc-osd";

/// Notification payload for an OSD popup.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct OsdMessage {
    /// Short title shown prominently in the OSD.
    pub summary: String,
    /// Optional detail line.
    pub body: String,
    /// Freedesktop icon name (for example `preferences-system-power`).
    pub icon: String,
    /// Auto-dismiss timeout in milliseconds (`0` = never, negative = server default).
    pub timeout_ms: i32,
}

impl OsdMessage {
    /// Construct an OSD notification with default timeout (`2000 ms`).
    pub fn new(
        summary: impl Into<String>,
        body: impl Into<String>,
        icon: impl Into<String>,
    ) -> Self {
        Self {
            summary: summary.into(),
            body: body.into(),
            icon: icon.into(),
            timeout_ms: 2_000,
        }
    }

    /// Override the notification display timeout in milliseconds.
    pub fn with_timeout_ms(mut self, timeout_ms: i32) -> Self {
        self.timeout_ms = timeout_ms;
        self
    }
}

/// Outcome of attempting to show an OSD notification.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OsdOutcome {
    /// Delivered to the desktop notification daemon with the returned ID.
    Delivered {
        /// Server-assigned notification ID (reused for in-place updates).
        id: u32,
    },
    /// Desktop notification service was unavailable; caller should log cleanly.
    Unavailable {
        /// Diagnostic reason for the graceful fallback.
        reason: String,
    },
}

/// Reusable XDG OSD client that replaces its previous notification in place.
#[derive(Debug)]
pub struct OsdClient {
    destination: String,
    replaces_id: u32,
    last_sent: Option<Instant>,
    timeout: Duration,
    connection: Option<zbus::blocking::Connection>,
}

impl Default for OsdClient {
    fn default() -> Self {
        Self::new()
    }
}

impl OsdClient {
    /// Create a client targeting the standard `org.freedesktop.Notifications` service.
    pub fn new() -> Self {
        Self::with_destination(NOTIFICATIONS_BUS_NAME)
    }

    /// Create a client targeting a custom bus name on the session bus (used by tests).
    pub fn with_destination(destination: impl Into<String>) -> Self {
        Self {
            destination: destination.into(),
            replaces_id: 0,
            last_sent: None,
            timeout: Duration::from_secs(2),
            connection: None,
        }
    }

    /// Return the last server-assigned notification ID (`0` if none delivered yet).
    pub fn last_id(&self) -> u32 {
        self.replaces_id
    }

    /// Send an OSD notification, degrading cleanly when no session notification service exists.
    pub fn notify(&mut self, message: &OsdMessage) -> OsdOutcome {
        let connection = match self.connection.clone() {
            Some(conn) => conn,
            None => match zbus::blocking::connection::Builder::session() {
                Ok(builder) => match builder.method_timeout(self.timeout).build() {
                    Ok(conn) => {
                        self.connection = Some(conn.clone());
                        conn
                    }
                    Err(error) => {
                        return OsdOutcome::Unavailable {
                            reason: format!("session D-Bus unavailable: {error}"),
                        };
                    }
                },
                Err(error) => {
                    return OsdOutcome::Unavailable {
                        reason: format!("session D-Bus unavailable: {error}"),
                    };
                }
            },
        };

        let outcome = self.notify_on(&connection, message);
        if matches!(outcome, OsdOutcome::Unavailable { .. }) {
            // Drop cached connection in case the session bus restarted.
            self.connection = None;
        }
        outcome
    }

    /// Send an OSD notification on an existing D-Bus connection.
    pub fn notify_on(
        &mut self,
        connection: &zbus::blocking::Connection,
        message: &OsdMessage,
    ) -> OsdOutcome {
        // Prefer KDE Plasma's native centered OSD overlay on production calls
        // targeting the standard notification bus name.
        if self.destination == NOTIFICATIONS_BUS_NAME && try_kde_osd(connection, message) {
            return OsdOutcome::Delivered { id: 0 };
        }

        let proxy: zbus::blocking::Proxy<'_> =
            match zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(connection)
                .destination(self.destination.as_str())
                .and_then(|b| b.path(NOTIFICATIONS_PATH))
                .and_then(|b| b.interface(NOTIFICATIONS_INTERFACE))
                .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
                .and_then(|b| b.build())
            {
                Ok(proxy) => proxy,
                Err(error) => {
                    return OsdOutcome::Unavailable {
                        reason: format!("notification proxy failed: {error}"),
                    };
                }
            };

        let now = Instant::now();
        let replaces_id =
            effective_replaces_id(self.replaces_id, self.last_sent, now, message.timeout_ms);

        let actions: Vec<&str> = Vec::new();
        let mut hints: HashMap<&str, Value<'_>> = HashMap::new();
        hints.insert("transient", Value::Bool(true));
        hints.insert("category", Value::Str("device".into()));
        hints.insert("urgency", Value::U8(1));
        hints.insert(
            "x-canonical-private-synchronous",
            Value::Str(OSD_SYNC_KEY.into()),
        );

        let reply = match proxy.call_method(
            "Notify",
            &(
                OSD_APP_NAME,
                replaces_id,
                message.icon.as_str(),
                message.summary.as_str(),
                message.body.as_str(),
                actions,
                hints,
                message.timeout_ms,
            ),
        ) {
            Ok(reply) => reply,
            Err(error) => {
                return OsdOutcome::Unavailable {
                    reason: format!("notification service unreachable: {error}"),
                };
            }
        };

        match reply.body().deserialize::<u32>() {
            Ok(id) => {
                self.replaces_id = id;
                self.last_sent = Some(Instant::now());
                OsdOutcome::Delivered { id }
            }
            Err(error) => OsdOutcome::Unavailable {
                reason: format!("malformed notification reply: {error}"),
            },
        }
    }
}

/// Only reuse `replaces_id` while the previous notification is still likely
/// visible on screen. On KDE Plasma (bug #513275), passing an expired
/// `replaces_id` silently fails to display a new popup.
fn effective_replaces_id(
    replaces_id: u32,
    last_sent: Option<Instant>,
    now: Instant,
    timeout_ms: i32,
) -> u32 {
    if replaces_id == 0 {
        return 0;
    }
    let Some(sent_at) = last_sent else {
        return 0;
    };
    let window = if timeout_ms > 0 {
        Duration::from_millis((timeout_ms as u64).saturating_sub(300))
    } else {
        Duration::from_millis(1_500)
    };
    if !window.is_zero() && now.duration_since(sent_at) < window {
        replaces_id
    } else {
        0
    }
}

fn try_kde_osd(connection: &zbus::blocking::Connection, message: &OsdMessage) -> bool {
    let Ok(proxy) = zbus::blocking::proxy::Builder::<zbus::blocking::Proxy<'_>>::new(connection)
        .destination(KDE_OSD_BUS_NAME)
        .and_then(|b| b.path(KDE_OSD_PATH))
        .and_then(|b| b.interface(KDE_OSD_INTERFACE))
        .map(|b| b.cache_properties(zbus::proxy::CacheProperties::No))
        .and_then(|b| b.build())
    else {
        return false;
    };
    let text = if message.body.is_empty() {
        message.summary.clone()
    } else {
        format!("{}: {}", message.summary, message.body.replace('\n', " · "))
    };
    proxy
        .call_method("showText", &(message.icon.as_str(), text.as_str()))
        .is_ok()
}

/// Check without activating any service whether `org.freedesktop.Notifications`
/// currently has an owner on the user's session bus.
pub fn probe_notification_daemon() -> Result<Option<String>, String> {
    let connection = zbus::blocking::connection::Builder::session()
        .map_err(|error| error.to_string())?
        .method_timeout(Duration::from_secs(2))
        .build()
        .map_err(|error| error.to_string())?;
    let proxy =
        zbus::blocking::fdo::DBusProxy::new(&connection).map_err(|error| error.to_string())?;
    let name: zbus::names::BusName<'_> = NOTIFICATIONS_BUS_NAME
        .try_into()
        .map_err(|error: zbus::names::Error| error.to_string())?;
    if !proxy
        .name_has_owner(name.clone())
        .map_err(|error| error.to_string())?
    {
        return Ok(None);
    }
    let owner = proxy
        .get_name_owner(name)
        .map_err(|error| error.to_string())?;
    Ok(Some(owner.to_string()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn replaces_id_resets_after_timeout_window() {
        let t0 = Instant::now();
        assert_eq!(
            effective_replaces_id(42, Some(t0), t0 + Duration::from_millis(600), 2000),
            42
        );
        assert_eq!(
            effective_replaces_id(42, Some(t0), t0 + Duration::from_millis(1750), 2000),
            0
        );
        assert_eq!(
            effective_replaces_id(42, Some(t0), t0 + Duration::from_millis(2000), 0),
            0
        );
    }
}
