import { describe, expect, it, vi, beforeEach } from "vitest";
import { fireEvent, render, screen, waitFor } from "@testing-library/react";
import userEvent from "@testing-library/user-event";
import { FALLBACK_PALETTE } from "../lib/color";
import { HotkeysPage } from "./HotkeysPage";
import type { HotkeySnapshot } from "../api/hotkeys";

const mocks = vi.hoisted(() => ({
  getHotkeys: vi.fn(),
  saveHotkeys: vi.fn(),
  resetHotkeys: vi.fn(),
  triggerHotkeyAction: vi.fn(),
  setHotkeyRecording: vi.fn(),
  rescanHotkeyDevices: vi.fn(),
}));

vi.mock("../api/hotkeys", () => mocks);

function makeSnapshot(patch: Partial<HotkeySnapshot> = {}): HotkeySnapshot {
  return {
    enabled: true,
    osd: true,
    debounce_ms: 250,
    osd_timeout_ms: 2000,
    config_path: "/home/user/.config/clevo-cc/hotkeys.toml",
    bindings: [
      { key: "Alt+Super+1", action: "toggle-fan-max" },
      { key: "Alt+Super+3", action: "cycle-perf" },
      { key: "Alt+Super+Esc", action: "open-ui" },
    ],
    listener_active: true,
    readable_devices: [{ name: "AT Translated Set 2 keyboard", path: "/dev/input/event4", readable: true }],
    unreadable_count: 0,
    total_devices: 1,
    permission_hint: null,
    last_event: null,
    ...patch,
  };
}

describe("HotkeysPage", () => {
  beforeEach(() => {
    vi.clearAllMocks();
    mocks.setHotkeyRecording.mockResolvedValue(undefined);
    mocks.getHotkeys.mockResolvedValue(makeSnapshot());
  });

  it("renders Windows-aligned bindings and lets users record a physical key chord in-place", async () => {
    const user = userEvent.setup();
    const updated = makeSnapshot({
      bindings: [
        { key: "Ctrl+Alt+F9", action: "toggle-fan-max" },
        { key: "Alt+Super+3", action: "cycle-perf" },
        { key: "Alt+Super+Esc", action: "open-ui" },
      ],
    });
    mocks.saveHotkeys.mockResolvedValue(updated);

    render(<HotkeysPage palette={FALLBACK_PALETTE} />);

    expect(await screen.findByText("切换最大风扇")).toBeTruthy();
    expect(screen.getByText("Windows: Fn + 1")).toBeTruthy();
    expect(screen.getByText("Windows: Fn + 3")).toBeTruthy();

    const recordBtn = screen.getByRole("button", { name: "录制 切换最大风扇 快捷键" });
    await user.click(recordBtn);
    expect(mocks.setHotkeyRecording).toHaveBeenCalledWith(true);

    fireEvent.keyDown(window, { code: "F9", ctrlKey: true, altKey: true });

    await waitFor(() => {
      expect(mocks.saveHotkeys).toHaveBeenCalledWith(
        expect.objectContaining({
          bindings: expect.arrayContaining([{ key: "Ctrl+Alt+F9", action: "toggle-fan-max" }]),
        }),
      );
    });
    expect(mocks.setHotkeyRecording).toHaveBeenCalledWith(false);
    expect(await screen.findByText("Ctrl + Alt + F9")).toBeTruthy();
  });

  it("surfaces input-group permission hint when no evdev device is readable", async () => {
    mocks.getHotkeys.mockResolvedValue(
      makeSnapshot({
        listener_active: false,
        readable_devices: [],
        unreadable_count: 2,
        total_devices: 2,
        permission_hint: '当前用户无权读取 /dev/input/event*，请执行一次 `sudo usermod -aG input "$USER"`',
      }),
    );

    render(<HotkeysPage palette={FALLBACK_PALETTE} />);
    expect(await screen.findByText(/待授予输入设备读权限/)).toBeTruthy();
    expect(screen.getByText(/usermod -aG input/)).toBeTruthy();
  });

  it("triggers a hotkey action when clicking the test button", async () => {
    const user = userEvent.setup();
    mocks.triggerHotkeyAction.mockResolvedValue("性能模式已切换为 性能");

    render(<HotkeysPage palette={FALLBACK_PALETTE} />);
    await screen.findByText("循环性能模式");

    await user.click(screen.getByRole("button", { name: "测试 循环性能模式" }));
    await waitFor(() => {
      expect(mocks.triggerHotkeyAction).toHaveBeenCalledWith("cycle-perf");
    });
    expect(await screen.findByText("性能模式已切换为 性能")).toBeTruthy();
  });
});
