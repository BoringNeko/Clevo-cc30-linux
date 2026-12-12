//! Backend commands exposed to the frontend.
//!
//! Read commands wrap [`DaemonClient`] directly. Write commands go through the
//! daemon too, which is where PolicyKit authorization happens: the UI never
//! decides whether a write is allowed, and a denial comes back as an error the
//! UI must display rather than swallow.
//!
//! These functions are shell-agnostic: the Tauri build registers them as
//! `#[tauri::command]`s, while the Electron build dispatches them by name over
//! the localhost bridge (see [`crate::serve`]). Only the window/tray lifecycle
//! at the bottom is Tauri-specific and lives behind the `tauri-shell` feature.

use crate::dbus::{DaemonClient, FanCurve, FanSnapshot, KeyboardState, MuxStatus};

fn client() -> Result<DaemonClient, String> {
    DaemonClient::system().map_err(|e| e.message)
}

/// Read standard battery and desktop profile information through the daemon.
pub fn get_power() -> Result<clevo_proto::power::PowerSnapshot, String> {
    client()?.power().map_err(|error| error.message)
}

/// Apply standard battery charging thresholds through the authorized daemon.
pub fn set_charge_thresholds(
    battery: String,
    start: Option<u8>,
    end: u8,
    enabled: Option<bool>,
) -> Result<clevo_proto::power::ChargeThresholds, String> {
    client()?
        .set_charge_window(&battery, start, end, enabled)
        .map_err(|error| error.message)
}

/// Return the daemon's cached snapshot without polling.
pub fn get_fan_snapshot() -> Result<FanSnapshot, String> {
    client()?.snapshot().map_err(|e| e.message)
}

/// Ask the daemon to poll the hardware once, then return the new snapshot.
pub fn poll_fan() -> Result<FanSnapshot, String> {
    let client = client()?;
    client.poll().map_err(|e| e.message)?;
    client.snapshot().map_err(|e| e.message)
}

/// Read host CPU/GPU utilisation and the latest daemon temperatures.
pub fn get_hardware_usage() -> Result<crate::usage::HardwareUsage, String> {
    crate::usage::read()
}

/// Return the parsed fan curve.
pub fn get_fan_curve() -> Result<FanCurve, String> {
    client()?.curve().map_err(|e| e.message)
}

/// Return the captured factory curve, or `None` when it was never captured.
pub fn get_factory_curve() -> Result<Option<FanCurve>, String> {
    client()?.factory_curve().map_err(|e| e.message)
}

/// Set the fan mode (`auto`/`max`/`maxq`/`quiet`); returns the applied value.
pub fn set_fan_mode(mode: String) -> Result<u8, String> {
    client()?.set_fan_mode(&mode).map_err(|e| e.message)
}

/// Set the performance mode (`quiet`/`pwrsaving`/`performance`/`entertainment`/`mode4`).
pub fn set_perf_mode(mode: String) -> Result<u8, String> {
    client()?.set_perf_mode(&mode).map_err(|e| e.message)
}

pub fn get_mux_status() -> Result<Option<MuxStatus>, String> {
    client()?.mux_status().map_err(|e| e.message)
}

pub fn set_mux_mode(mode: String) -> Result<(), String> {
    client()?.set_mux_mode(&mode).map_err(|e| e.message)
}

/// Write a custom fan curve and select the `custom` fan mode.
///
/// `curve` is the same shape [`get_fan_curve`] returns, so the UI can read the
/// current curve, let the user drag points, and send it straight back.
pub fn set_fan_curve(curve: crate::dbus::FanCurve) -> Result<(), String> {
    let json = curve_to_json(&curve);
    client()?.set_curve(&json).map_err(|e| e.message)
}

/// Read keyboard RGB capability and cached state.
pub fn get_keyboard() -> Result<KeyboardState, String> {
    client()?.keyboard().map_err(|e| e.message)
}

/// Set keyboard effect mode.
pub fn set_keyboard_mode(mode: String) -> Result<(), String> {
    client()?.set_keyboard_mode(&mode).map_err(|e| e.message)
}

/// Set keyboard brightness as a percentage in 0..=100.
pub fn set_keyboard_brightness(level: u8) -> Result<u8, String> {
    client()?
        .set_keyboard_brightness(level)
        .map_err(|e| e.message)
}

/// Set one logical keyboard zone.
pub fn set_keyboard_zone(zone: String, color: [u8; 3]) -> Result<(), String> {
    client()?
        .set_keyboard_zone(&zone, color)
        .map_err(|e| e.message)
}

/// Set one key in the verified 6x20 layout.
pub fn set_keyboard_key(row: u8, col: u8, color: [u8; 3]) -> Result<(), String> {
    client()?
        .set_keyboard_key(row, col, color)
        .map_err(|e| e.message)
}

/// Serialize a curve back into the daemon's JSON wire shape.
///
/// Duty goes out as the percentage the daemon expects; `clevo-proto` converts
/// it to the EC's raw value on the way down.
///
/// `pub` so the round-trip (read a curve, write it back unchanged) can be
/// tested against a real daemon: `SetCurve` rejects anything above 100%, which
/// is exactly what a second conversion here would produce.
pub fn curve_to_json(curve: &crate::dbus::FanCurve) -> String {
    let points = |points: &[crate::dbus::CurvePoint]| {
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

/// Read the launch-time compatibility preferences.
pub fn get_launch_prefs() -> crate::prefs::LaunchPrefs {
    crate::prefs::load_launch_prefs()
}

/// Persist the launch-time compatibility preferences.
///
/// Under Tauri they take effect the next time the app is started through
/// `scripts/run-ui.sh`. Under Electron the shell reads the same file before it
/// creates the window, so a restart applies them there too.
pub fn set_launch_prefs(prefs: crate::prefs::LaunchPrefs) -> Result<(), String> {
    crate::prefs::save_launch_prefs(&prefs)
}

pub fn get_autostart() -> Result<bool, String> {
    crate::autostart::get()
}

pub fn set_autostart(enabled: bool) -> Result<bool, String> {
    crate::autostart::set(enabled)
}

pub fn get_hotkeys() -> Result<crate::hotkeys::HotkeySnapshot, String> {
    crate::hotkeys::get_snapshot()
}

pub fn save_hotkeys(
    request: crate::hotkeys::HotkeySaveRequest,
) -> Result<crate::hotkeys::HotkeySnapshot, String> {
    crate::hotkeys::save_settings(request)
}

pub fn reset_hotkeys() -> Result<crate::hotkeys::HotkeySnapshot, String> {
    crate::hotkeys::reset_defaults()
}

pub fn trigger_hotkey_action(action: String) -> Result<String, String> {
    crate::hotkeys::trigger_action(&action)
}

pub fn set_hotkey_recording(recording: bool) -> Result<(), String> {
    crate::hotkeys::set_recording(recording)
}

pub fn rescan_hotkey_devices() -> Result<crate::hotkeys::HotkeySnapshot, String> {
    crate::hotkeys::rescan_devices()
}

// --- Wallpaper and logo persistence -----------------------------------------

use base64::Engine;

/// Save the wallpaper from a base64 payload; returns its data URL.
pub fn save_wallpaper(
    data_base64: String,
    ext: String,
) -> Result<crate::assets::SavedImage, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("invalid base64: {e}"))?;
    crate::assets::save_wallpaper(&bytes, &ext)
}

/// Load the saved wallpaper as a data URL, if any.
pub fn load_wallpaper() -> Option<String> {
    crate::assets::load_wallpaper()
}

/// Remove the saved wallpaper.
pub fn clear_wallpaper() -> bool {
    crate::assets::clear_wallpaper()
}

/// Save a custom logo from a base64 payload; returns its data URL.
pub fn save_logo(data_base64: String, ext: String) -> Result<crate::assets::SavedImage, String> {
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(data_base64.as_bytes())
        .map_err(|e| format!("invalid base64: {e}"))?;
    crate::assets::save_logo(&bytes, &ext)
}

/// Load the saved custom logo as a data URL, if any.
pub fn load_logo() -> Option<String> {
    crate::assets::load_logo()
}

/// Remove the saved custom logo.
pub fn clear_logo() -> bool {
    crate::assets::clear_logo()
}

/// Read an arbitrary image path as a data URL (used for the bundled default logo).
pub fn read_image_path(path: String) -> Option<String> {
    crate::assets::read_path_as_data_url(&path)
}

// --- Window / app lifecycle -------------------------------------------------

static CLOSE_BEHAVIOR_QUIT: std::sync::atomic::AtomicBool =
    std::sync::atomic::AtomicBool::new(false);

/// Whether closing the main window should quit the whole application instead of
/// hiding it to the system tray.
pub fn should_quit_on_close() -> bool {
    CLOSE_BEHAVIOR_QUIT.load(std::sync::atomic::Ordering::Relaxed)
}

/// Configure whether closing the main window hides to the tray (`"tray"`) or
/// quits the entire application (`"quit"`).
pub fn set_close_behavior(behavior: String) -> Result<(), String> {
    match behavior.as_str() {
        "tray" => {
            CLOSE_BEHAVIOR_QUIT.store(false, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
        "quit" => {
            CLOSE_BEHAVIOR_QUIT.store(true, std::sync::atomic::Ordering::Relaxed);
            Ok(())
        }
        other => Err(format!(
            "unsupported close behavior {other:?}; expected \"tray\" or \"quit\""
        )),
    }
}

// Tauri-only window helpers. In the Electron build the shell owns the window
// and tray, and the renderer calls the shell directly for these (see
// `ui/electron/main.cjs`), so the backend has nothing to expose.

/// Show and focus the main control-center window.
#[cfg(feature = "tauri-shell")]
pub fn show_main_window(app: tauri::AppHandle) -> Result<(), String> {
    crate::tray::show_main_window(&app)
}

/// Hide the main window to the tray, keeping the process alive.
#[cfg(feature = "tauri-shell")]
pub fn hide_main_window(app: tauri::AppHandle) -> Result<(), String> {
    crate::tray::hide_main_window(&app)
}

/// Quit the whole application (tray and main window).
#[cfg(feature = "tauri-shell")]
pub fn quit_app(app: tauri::AppHandle) {
    app.exit(0);
}

// --- Tauri command wrappers -------------------------------------------------
//
// The `#[tauri::command]` macro generates an extra layer that captures
// `AppHandle`s; keeping it in its own block leaves the plain functions above
// callable from the Electron bridge unchanged.

/// The Tauri command surface, re-exporting the shell-agnostic functions.
#[cfg(feature = "tauri-shell")]
pub mod tauri_commands {
    use super::*;

    #[tauri::command]
    pub fn get_power() -> Result<clevo_proto::power::PowerSnapshot, String> {
        super::get_power()
    }

    #[tauri::command]
    pub fn set_charge_thresholds(
        battery: String,
        start: Option<u8>,
        end: u8,
        enabled: Option<bool>,
    ) -> Result<clevo_proto::power::ChargeThresholds, String> {
        super::set_charge_thresholds(battery, start, end, enabled)
    }

    #[tauri::command]
    pub fn get_fan_snapshot() -> Result<FanSnapshot, String> {
        super::get_fan_snapshot()
    }

    #[tauri::command]
    pub fn poll_fan() -> Result<FanSnapshot, String> {
        super::poll_fan()
    }

    #[tauri::command]
    pub fn get_hardware_usage() -> Result<crate::usage::HardwareUsage, String> {
        super::get_hardware_usage()
    }

    #[tauri::command]
    pub fn get_fan_curve() -> Result<FanCurve, String> {
        super::get_fan_curve()
    }

    #[tauri::command]
    pub fn get_factory_curve() -> Result<Option<FanCurve>, String> {
        super::get_factory_curve()
    }

    #[tauri::command]
    pub fn set_fan_mode(mode: String) -> Result<u8, String> {
        super::set_fan_mode(mode)
    }

    #[tauri::command]
    pub fn set_perf_mode(mode: String) -> Result<u8, String> {
        super::set_perf_mode(mode)
    }

    #[tauri::command]
    pub async fn get_mux_status() -> Result<Option<MuxStatus>, String> {
        tauri::async_runtime::spawn_blocking(super::get_mux_status)
            .await
            .map_err(|e| e.to_string())?
    }

    #[tauri::command]
    pub async fn set_mux_mode(mode: String) -> Result<(), String> {
        tauri::async_runtime::spawn_blocking(move || super::set_mux_mode(mode))
            .await
            .map_err(|e| e.to_string())?
    }

    #[tauri::command]
    pub fn set_fan_curve(curve: FanCurve) -> Result<(), String> {
        super::set_fan_curve(curve)
    }

    #[tauri::command]
    pub fn get_keyboard() -> Result<KeyboardState, String> {
        super::get_keyboard()
    }

    #[tauri::command]
    pub fn set_keyboard_mode(mode: String) -> Result<(), String> {
        super::set_keyboard_mode(mode)
    }

    #[tauri::command]
    pub fn set_keyboard_brightness(level: u8) -> Result<u8, String> {
        super::set_keyboard_brightness(level)
    }

    #[tauri::command]
    pub fn set_keyboard_zone(zone: String, color: [u8; 3]) -> Result<(), String> {
        super::set_keyboard_zone(zone, color)
    }

    #[tauri::command]
    pub fn set_keyboard_key(row: u8, col: u8, color: [u8; 3]) -> Result<(), String> {
        super::set_keyboard_key(row, col, color)
    }

    #[tauri::command]
    pub fn get_launch_prefs() -> crate::prefs::LaunchPrefs {
        super::get_launch_prefs()
    }

    #[tauri::command]
    pub fn set_launch_prefs(prefs: crate::prefs::LaunchPrefs) -> Result<(), String> {
        super::set_launch_prefs(prefs)
    }

    #[tauri::command]
    pub fn get_autostart() -> Result<bool, String> {
        super::get_autostart()
    }

    #[tauri::command]
    pub fn set_autostart(enabled: bool) -> Result<bool, String> {
        super::set_autostart(enabled)
    }

    #[tauri::command]
    pub fn get_hotkeys() -> Result<crate::hotkeys::HotkeySnapshot, String> {
        super::get_hotkeys()
    }

    #[tauri::command]
    pub fn save_hotkeys(
        request: crate::hotkeys::HotkeySaveRequest,
    ) -> Result<crate::hotkeys::HotkeySnapshot, String> {
        super::save_hotkeys(request)
    }

    #[tauri::command]
    pub fn reset_hotkeys() -> Result<crate::hotkeys::HotkeySnapshot, String> {
        super::reset_hotkeys()
    }

    #[tauri::command]
    pub fn trigger_hotkey_action(action: String) -> Result<String, String> {
        super::trigger_hotkey_action(action)
    }

    #[tauri::command]
    pub fn set_hotkey_recording(recording: bool) -> Result<(), String> {
        super::set_hotkey_recording(recording)
    }

    #[tauri::command]
    pub fn rescan_hotkey_devices() -> Result<crate::hotkeys::HotkeySnapshot, String> {
        super::rescan_hotkey_devices()
    }

    #[tauri::command]
    pub fn save_wallpaper(
        data_base64: String,
        ext: String,
    ) -> Result<crate::assets::SavedImage, String> {
        super::save_wallpaper(data_base64, ext)
    }

    #[tauri::command]
    pub fn load_wallpaper() -> Option<String> {
        super::load_wallpaper()
    }

    #[tauri::command]
    pub fn clear_wallpaper() -> bool {
        super::clear_wallpaper()
    }

    #[tauri::command]
    pub fn save_logo(
        data_base64: String,
        ext: String,
    ) -> Result<crate::assets::SavedImage, String> {
        super::save_logo(data_base64, ext)
    }

    #[tauri::command]
    pub fn load_logo() -> Option<String> {
        super::load_logo()
    }

    #[tauri::command]
    pub fn clear_logo() -> bool {
        super::clear_logo()
    }

    #[tauri::command]
    pub fn read_image_path(path: String) -> Option<String> {
        super::read_image_path(path)
    }

    #[tauri::command]
    pub fn set_close_behavior(behavior: String) -> Result<(), String> {
        super::set_close_behavior(behavior)
    }

    #[tauri::command]
    pub fn show_main_window(app: tauri::AppHandle) -> Result<(), String> {
        super::show_main_window(app)
    }

    #[tauri::command]
    pub fn hide_main_window(app: tauri::AppHandle) -> Result<(), String> {
        super::hide_main_window(app)
    }

    #[tauri::command]
    pub fn quit_app(app: tauri::AppHandle) {
        super::quit_app(app)
    }
}
