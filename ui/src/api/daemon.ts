// Typed adapter over the backend commands exposed by `src-tauri`.
//
// The UI never talks to hardware or D-Bus directly: every call goes through a
// backend command, which in turn speaks `org.clevo.CC` to `clevod`. The same
// commands run under both shells — Tauri's IPC or Electron's HTTP bridge — so
// they are dispatched through `invokeBridge` rather than a Tauri-only `invoke`.

import { invokeBridge as invoke } from "./bridge";

/** Freshness of a cached reading, mirrored from the daemon. */
export type Freshness = "fresh" | "stale" | "unknown";

/** One fan channel as reported by the daemon. */
export interface FanReading {
  /** Speed in rpm. */
  rpm: number;
  /** Temperature in °C, or `null` when the EC reports none. */
  temp_c: number | null;
  /** Whether the channel exists on this machine. */
  available: boolean;
}

/** A four-point curve. */
export interface CurvePoint {
  temp: number;
  duty_pct: number;
}

/** The daemon's cached fan state. */
export interface FanSnapshot {
  cpu: FanReading;
  gpu1: FanReading;
  gpu2: FanReading;
  freshness: Freshness;
  fan_count: number;
  fan_mode: number;
  perf_mode: number;
  writable: boolean;
  /** Whether a custom fan curve can be written. */
  curve_writable: boolean;
}

/** Parsed fan curve. */
export interface FanCurve {
  fan_count: number;
  init_mode: number;
  kb_type: number;
  cpu: CurvePoint[];
  gpu1: CurvePoint[];
  gpu2: CurvePoint[];
}

/** Canonical names for `121/1` values; `255` means "unset". */
export const FAN_MODE_NAMES: Record<number, string> = {
  0: "auto",
  1: "max",
  5: "maxq",
  6: "custom",
  8: "quiet",
};

/**
 * The fan mode whose value selects the curve stored in the EC.
 *
 * The firmware calls this value 6 and the daemon/CLI name it `custom`; the UI
 * presents it as `customize`, because it is the mode the user picks to edit and
 * apply their own curve.
 */
export const CUSTOMIZE_FAN_MODE = 6;

/** Whether a fan mode is the one that uses the custom curve. */
export function isCustomizeMode(value: number): boolean {
  return value === CUSTOMIZE_FAN_MODE;
}

/** Numeric `121/25` value for EC Mode 4 / Boost (`0x42`). */
export const MODE4_PERF_MODE = 66;

/** Canonical names for `121/25` values; `255` means "unset". */
export const PERF_MODE_NAMES: Record<number, string> = {
  0: "quiet",
  1: "pwrsaving",
  2: "performance",
  3: "entertainment",
  [MODE4_PERF_MODE]: "mode4",
};

/**
 * Human-readable fan mode.
 *
 * `255` means the daemon has not written a mode this session; the firmware does
 * not report the current one, so it is shown as "unknown" rather than a guess.
 */
export function fanModeName(value: number): string {
  return FAN_MODE_NAMES[value] ?? (value === 255 ? "unknown (not set)" : `unknown (${value})`);
}

/** Human-readable performance mode wire name (see {@link fanModeName} for the 255 case). */
export function perfModeName(value: number): string {
  return PERF_MODE_NAMES[value] ?? (value === 255 ? "unknown (not set)" : `unknown (${value})`);
}

/** UI display label for a performance mode (`66` renders as `Boost`). */
export function perfModeLabel(value: number): string {
  const choice = PERF_MODE_CHOICES.find((c) => c.value === value);
  return choice ? choice.label : perfModeName(value);
}

/** Read the daemon's cached fan snapshot (does not poll). */
export async function getFanSnapshot(): Promise<FanSnapshot> {
  return invoke<FanSnapshot>("get_fan_snapshot");
}

/** Ask the daemon to poll the hardware once, then return the new snapshot. */
export async function pollFan(): Promise<FanSnapshot> {
  return invoke<FanSnapshot>("poll_fan");
}

export interface HardwareUsage {
  cpu_percent: number;
  cpu_temp_c: number | null;
  cpu_freq_mhz: number | null;
  gpu_percent: number | null;
  gpu_temp_c: number | null;
  gpu_freq_mhz: number | null;
  gpu_available: boolean;
  memory_percent: number;
  swap_percent: number;
  disks: Array<{ mount_point: string; percent: number }>;
}

export async function getHardwareUsage(): Promise<HardwareUsage> {
  return invoke<HardwareUsage>("get_hardware_usage");
}

/** Read the fan curve as parsed data. */
export async function getFanCurve(): Promise<FanCurve> {
  return invoke<FanCurve>("get_fan_curve");
}

/**
 * The curve the machine shipped with, captured by the daemon before any write.
 *
 * Returns `null` when the daemon never saw it — for example after a config
 * migrated from a schema that did not store it, or against a daemon too old to
 * expose it. Callers must show the default as unknown rather than substitute a
 * hardcoded table, which could differ from what this machine actually shipped.
 */
export async function getFactoryCurve(): Promise<FanCurve | null> {
  return invoke<FanCurve | null>("get_factory_curve");
}

/**
 * Write a custom fan curve and select the `custom` fan mode.
 *
 * The daemon validates the curve and authorizes the write through PolicyKit;
 * a denial or an unsupported request rejects with a message the UI must show.
 */
export async function setFanCurve(curve: FanCurve): Promise<void> {
  return invoke<void>("set_fan_curve", { curve });
}

/**
 * Effect modes the daemon can accept for the keyboard backlight.
 *
 * This is the union across backends; an individual controller advertises the
 * subset it can actually drive through `KeyboardState.modes`.
 */
export const KEYBOARD_MODES = [
  "off",
  "static",
] as const;
export type KeyboardMode = (typeof KEYBOARD_MODES)[number];

/**
 * Logical keyboard zones.
 *
 * Only machines whose controller exposes independent zones use anything other
 * than `all`; the daemon maps the others onto the single physical channel and
 * the UI hides zones it cannot address.
 */
export const KEYBOARD_ZONES = ["all", "left", "middle", "right"] as const;
export type KeyboardZone = (typeof KEYBOARD_ZONES)[number];

/** Highest brightness the daemon accepts, as a percentage. */
export const KEYBOARD_BRIGHTNESS_MAX = 100;

/** Keyboard RGB state returned by clevod. */
export interface KeyboardState {
  available: boolean;
  writable: boolean;
  firmware_kb_type?: number;
  backend?: string;
  reason?: string;
  vendor_id?: number;
  product_id?: number;
  mode: KeyboardMode;
  /** Effects this controller can actually drive; absent when unavailable. */
  modes?: KeyboardMode[];
  brightness: number;
  keys: number[][][];
}

/** Read keyboard RGB capability and cached state. */
export async function getKeyboard(): Promise<KeyboardState> {
  return invoke<KeyboardState>("get_keyboard");
}

/** Set keyboard lighting mode. */
export async function setKeyboardMode(mode: KeyboardMode): Promise<void> {
  return invoke<void>("set_keyboard_mode", { mode });
}

/** Set keyboard brightness as a percentage in 0..=100. */
export async function setKeyboardBrightness(level: number): Promise<number> {
  return invoke<number>("set_keyboard_brightness", { level });
}

/** Apply one color to a logical keyboard zone. */
export async function setKeyboardZone(zone: KeyboardZone, color: [number, number, number]): Promise<void> {
  return invoke<void>("set_keyboard_zone", { zone, color });
}

/** Apply one color to a key in the verified 6x20 layout. */
export async function setKeyboardKey(
  row: number,
  col: number,
  color: [number, number, number],
): Promise<void> {
  return invoke<void>("set_keyboard_key", { row, col, color });
}

/**
 * Fan modes the UI offers, in display order.
 *
 * `label` is what the button shows; `mode` is the name the daemon accepts for a
 * write. They differ only for the curve mode, which the firmware and the daemon
 * call `custom` but the UI presents as `customize`.
 */
export const FAN_MODE_CHOICES: Array<{
  value: number;
  label: string;
  mode: string;
}> = [
  { value: 0, label: "auto", mode: "auto" },
  { value: 8, label: "quiet", mode: "quiet" },
  { value: 5, label: "maxq", mode: "maxq" },
  { value: 1, label: "max", mode: "max" },
  { value: CUSTOMIZE_FAN_MODE, label: "customize", mode: "custom" },
];

/** Performance modes the UI offers, in display order. */
export const PERF_MODE_CHOICES: Array<{
  value: number;
  label: string;
  mode: string;
}> = [
  { value: 0, label: "quiet", mode: "quiet" },
  { value: 1, label: "pwrsaving", mode: "pwrsaving" },
  { value: 2, label: "performance", mode: "performance" },
  { value: 3, label: "entertainment", mode: "entertainment" },
  { value: MODE4_PERF_MODE, label: "Boost", mode: "mode4" },
];

/**
 * Set the fan mode through the daemon.
 *
 * Authorization is decided by PolicyKit inside the daemon; a denial or an
 * unsupported mode rejects with a message that the UI must show.
 */
export async function setFanMode(mode: string): Promise<number> {
  return invoke<number>("set_fan_mode", { mode });
}

/** Set the performance mode through the daemon (PolicyKit-gated). */
export async function setPerfMode(mode: string): Promise<number> {
  return invoke<number>("set_perf_mode", { mode });
}

export type MuxMode = "discrete" | "hybrid";

export interface MuxStatus {
  current_mode: number;
  /** Bit 0 corresponds to firmware mode 1. */
  supported_mask: number;
  /** Last submitted mode since driver bind, or 0 if unknown. */
  requested_mode: number;
}

export async function getMuxStatus(): Promise<MuxStatus | null> {
  return invoke<MuxStatus | null>("get_mux_status");
}

export async function setMuxMode(mode: MuxMode): Promise<void> {
  return invoke<void>("set_mux_mode", { mode });
}

// --- App lifecycle ----------------------------------------------------------

/**
 * Hide the window, leaving the app running in the tray.
 *
 * This is what the title bar's close button does: the control center keeps the
 * tray's fan and performance controls available, so closing the window is not
 * the same as quitting.
 */
export async function hideMainWindow(): Promise<void> {
  // Electron owns its window, so go through the shell bridge (which destroys
  // the window, releasing the renderer). Tauri's window is managed by the Rust
  // side, so there it stays a backend command.
  const { isElectron, windowBridge } = await import("./bridge");
  if (isElectron()) {
    const bridge = await windowBridge();
    if (bridge) return bridge.hide();
    return;
  }
  return invoke<void>("hide_main_window");
}

/** Quit the app entirely (window and tray icon). */
export async function quitApp(): Promise<void> {
  const { quitBridge } = await import("./bridge");
  return quitBridge();
}
