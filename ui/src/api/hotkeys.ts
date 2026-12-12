import { invokeBridge } from "./bridge";

export interface HotkeyBinding {
  key: string;
  action: string;
}

export interface InputDeviceSummary {
  name: string;
  path: string;
  readable: boolean;
}

export interface HotkeySnapshot {
  enabled: boolean;
  osd: boolean;
  debounce_ms: number;
  osd_timeout_ms: number;
  config_path: string;
  bindings: HotkeyBinding[];
  listener_active: boolean;
  readable_devices: InputDeviceSummary[];
  unreadable_count: number;
  total_devices: number;
  permission_hint: string | null;
  last_event: string | null;
}

export interface HotkeySaveRequest {
  enabled: boolean;
  osd: boolean;
  debounce_ms: number;
  osd_timeout_ms: number;
  bindings: HotkeyBinding[];
}

export async function getHotkeys(): Promise<HotkeySnapshot> {
  return invokeBridge<HotkeySnapshot>("get_hotkeys");
}

export async function saveHotkeys(request: HotkeySaveRequest): Promise<HotkeySnapshot> {
  return invokeBridge<HotkeySnapshot>("save_hotkeys", { request });
}

export async function resetHotkeys(): Promise<HotkeySnapshot> {
  return invokeBridge<HotkeySnapshot>("reset_hotkeys");
}

export async function triggerHotkeyAction(action: string): Promise<string> {
  return invokeBridge<string>("trigger_hotkey_action", { action });
}

export async function setHotkeyRecording(recording: boolean): Promise<void> {
  await invokeBridge("set_hotkey_recording", { recording });
}

export async function rescanHotkeyDevices(): Promise<HotkeySnapshot> {
  return invokeBridge<HotkeySnapshot>("rescan_hotkey_devices");
}
