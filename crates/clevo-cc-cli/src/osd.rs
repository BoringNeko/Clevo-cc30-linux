//! Desktop OSD notifications over XDG `org.freedesktop.Notifications`.
//!
//! Sends transient, in-place-replacing notifications directly over the user's
//! session D-Bus without spawning external helper binaries or drawing custom
//! windows. When no desktop session or notification daemon is available, calls
//! degrade cleanly to a non-fatal fallback result so hotkey actions never fail.

use std::collections::HashMap;
use std::time::Duration;

use zbus::zvariant::Value;

/// Standard XDG Desktop Notifications well-known bus name.
pub const NOTIFICATIONS_BUS_NAME: &str = "org.freedesktop.Notifications";
/// Standard XDG Desktop Notifications object path.
pub const NOTIFICATIONS_PATH: &str = "/org/freedesktop/Notifications";
/// Standard XDG Desktop Notifications interface name.
pub const NOTIFICATIONS_INTERFACE: &str = "org.freedesktop.Notifications";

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
    timeout: Duration,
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
            timeout: Duration::from_secs(2),
        }
    }

    /// Return the last server-assigned notification ID (`0` if none delivered yet).
    pub fn last_id(&self) -> u32 {
        self.replaces_id
    }

    /// Send an OSD notification, degrading cleanly when no session notification service exists.
    pub fn notify(&mut self, message: &OsdMessage) -> OsdOutcome {
        let connection = match zbus::blocking::connection::Builder::session() {
            Ok(builder) => match builder.method_timeout(self.timeout).build() {
                Ok(conn) => conn,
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
        };

        self.notify_on(&connection, message)
    }

    /// Send an OSD notification on an existing D-Bus connection.
    pub fn notify_on(
        &mut self,
        connection: &zbus::blocking::Connection,
        message: &OsdMessage,
    ) -> OsdOutcome {
        let proxy = match zbus::blocking::Proxy::new(
            connection,
            self.destination.as_str(),
            NOTIFICATIONS_PATH,
            NOTIFICATIONS_INTERFACE,
        ) {
            Ok(proxy) => proxy,
            Err(error) => {
                return OsdOutcome::Unavailable {
                    reason: format!("notification proxy failed: {error}"),
                };
            }
        };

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
                self.replaces_id,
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
                OsdOutcome::Delivered { id }
            }
            Err(error) => OsdOutcome::Unavailable {
                reason: format!("malformed notification reply: {error}"),
            },
        }
    }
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
