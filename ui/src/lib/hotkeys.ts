/** Metadata describing a hotkey action in the UI. */
export interface HotkeyActionMeta {
  id: string;
  label: string;
  description: string;
  windowsHint?: string;
  writesHardware: boolean;
}

/** Ordered catalog of supported actions shown in the "热键" page. */
export const HOTKEY_ACTIONS: readonly HotkeyActionMeta[] = [
  {
    id: "toggle-fan-max",
    label: "切换最大风扇",
    description: "在全速与上次风扇模式间一键切换",
    windowsHint: "Windows: Fn + 1",
    writesHardware: true,
  },
  {
    id: "cycle-perf",
    label: "循环性能模式",
    description: "在固件支持的标准模式间循环（永不自动切入增强）",
    windowsHint: "Windows: Fn + 3",
    writesHardware: true,
  },
  {
    id: "open-ui",
    label: "打开控制中心",
    description: "唤起或聚焦控制中心主窗口（托盘常驻时可用）",
    windowsHint: "Windows: Fn + Esc",
    writesHardware: false,
  },
  {
    id: "toggle-kbd-backlight",
    label: "开关键盘背光",
    description: "切换 RGB 键盘背光开关状态",
    windowsHint: "Windows: Fn + 小键盘 *",
    writesHardware: true,
  },
  {
    id: "kbd-brightness-up",
    label: "提高键盘亮度",
    description: "每次增加 25% 键盘背光亮度",
    windowsHint: "Windows: Fn + 小键盘 +",
    writesHardware: true,
  },
  {
    id: "kbd-brightness-down",
    label: "降低键盘亮度",
    description: "每次降低 25% 键盘背光亮度",
    windowsHint: "Windows: Fn + 小键盘 -",
    writesHardware: true,
  },
  {
    id: "show-status",
    label: "显示状态速览",
    description: "只读弹出当前性能/风扇模式与转速温度 OSD",
    windowsHint: "OSD 速览",
    writesHardware: false,
  },
  {
    id: "cycle-fan",
    label: "循环风扇模式",
    description: "按 自动 → 安静 → Max-Q → 全速 循环切换",
    writesHardware: true,
  },
  {
    id: "set-perf:quiet",
    label: "切到静音模式",
    description: "直接设置性能模式为静音",
    writesHardware: true,
  },
  {
    id: "set-perf:pwrsaving",
    label: "切到节能模式",
    description: "直接设置性能模式为节能",
    writesHardware: true,
  },
  {
    id: "set-perf:entertainment",
    label: "切到娱乐 / 均衡模式",
    description: "直接设置性能模式为娱乐",
    writesHardware: true,
  },
  {
    id: "set-perf:performance",
    label: "切到性能模式",
    description: "直接设置性能模式为性能",
    writesHardware: true,
  },
  {
    id: "set-perf:mode4",
    label: "切到增强模式（Mode 4）",
    description: "仅限 230 W+ 电源与已配置散热环境显式使用",
    writesHardware: true,
  },
  {
    id: "set-fan:auto",
    label: "风扇设为自动",
    description: "将风扇模式设为自动",
    writesHardware: true,
  },
  {
    id: "set-fan:max",
    label: "风扇设为全速",
    description: "将风扇模式设为全速",
    writesHardware: true,
  },
  {
    id: "set-fan:custom",
    label: "风扇设为自定义曲线",
    description: "启用已写入的自定义四段风扇曲线",
    writesHardware: true,
  },
];

export function actionMeta(action: string): HotkeyActionMeta {
  return (
    HOTKEY_ACTIONS.find((entry) => entry.id === action) ?? {
      id: action,
      label: action,
      description: "自定义热键动作",
      writesHardware: true,
    }
  );
}

const MODIFIER_CODES = new Set([
  "ControlLeft",
  "ControlRight",
  "AltLeft",
  "AltRight",
  "ShiftLeft",
  "ShiftRight",
  "MetaLeft",
  "MetaRight",
]);

const CODE_TO_TOKEN: Record<string, string> = {
  Escape: "Esc",
  Enter: "Enter",
  Space: "Space",
  Tab: "Tab",
  Backspace: "Backspace",
  Minus: "Minus",
  Equal: "Equal",
  BracketLeft: "LeftBrace",
  BracketRight: "RightBrace",
  Backslash: "Backslash",
  Semicolon: "Semicolon",
  Quote: "Apostrophe",
  Backquote: "Grave",
  Comma: "Comma",
  Period: "Dot",
  Slash: "Slash",
  Insert: "Insert",
  Delete: "Delete",
  Home: "Home",
  End: "End",
  PageUp: "PageUp",
  PageDown: "PageDown",
  ArrowUp: "Up",
  ArrowDown: "Down",
  ArrowLeft: "Left",
  ArrowRight: "Right",
  PrintScreen: "PrintScreen",
  NumpadMultiply: "KPAsterisk",
  NumpadAdd: "KPPlus",
  NumpadSubtract: "KPMinus",
  NumpadDivide: "KPSlash",
  NumpadDecimal: "KPDot",
  NumpadEnter: "KPEnter",
  Numpad0: "KP0",
  Numpad1: "KP1",
  Numpad2: "KP2",
  Numpad3: "KP3",
  Numpad4: "KP4",
  Numpad5: "KP5",
  Numpad6: "KP6",
  Numpad7: "KP7",
  Numpad8: "KP8",
  Numpad9: "KP9",
  AudioVolumeMute: "KEY_MUTE",
  AudioVolumeDown: "KEY_VOLUMEDOWN",
  AudioVolumeUp: "KEY_VOLUMEUP",
  MediaPlayPause: "KEY_PLAYPAUSE",
  LaunchApp1: "KEY_PROG1",
  LaunchApp2: "KEY_PROG2",
};

export type CapturedKeyResult =
  | { kind: "cancel" }
  | { kind: "modifier-only"; preview: string }
  | { kind: "chord"; chord: string }
  | { kind: "unsupported"; code: string };

/** Minimal keyboard-event slice needed for recording (easy to unit-test). */
export interface KeyEventLike {
  code: string;
  ctrlKey: boolean;
  altKey: boolean;
  shiftKey: boolean;
  metaKey: boolean;
}

function mapKeyCode(code: string): string | null {
  if (CODE_TO_TOKEN[code]) return CODE_TO_TOKEN[code];
  if (/^Key[A-Z]$/.test(code)) return code.slice(3);
  if (/^Digit[0-9]$/.test(code)) return code.slice(5);
  if (/^F([1-9]|1[0-9]|2[0-4])$/.test(code)) return code;
  return null;
}

/**
 * Convert a DOM keydown event into a canonical `hotkeys.toml` chord string.
 *
 * - Bare `Escape` cancels recording.
 * - `Escape` combined with modifiers (e.g. `Super+Alt+Esc`) records normally.
 * - Modifier-only presses return a live preview string while waiting for the trigger key.
 */
export function captureKeyChord(event: KeyEventLike): CapturedKeyResult {
  const mods: string[] = [];
  if (event.ctrlKey) mods.push("Ctrl");
  if (event.altKey) mods.push("Alt");
  if (event.shiftKey) mods.push("Shift");
  if (event.metaKey) mods.push("Super");

  if (event.code === "Escape" && mods.length === 0) {
    return { kind: "cancel" };
  }

  if (MODIFIER_CODES.has(event.code)) {
    const label = mods.map(displayToken).join(" + ");
    return { kind: "modifier-only", preview: label ? `${label} + …` : "请按下组合键…" };
  }

  const trigger = mapKeyCode(event.code);
  if (!trigger) {
    return { kind: "unsupported", code: event.code };
  }

  const parts = [...mods, trigger];
  return { kind: "chord", chord: parts.join("+") };
}

function displayToken(token: string): string {
  switch (token.toUpperCase()) {
    case "SUPER":
    case "META":
    case "WIN":
      return "Super";
    case "CTRL":
    case "CONTROL":
      return "Ctrl";
    case "ALT":
      return "Alt";
    case "SHIFT":
      return "Shift";
    case "ESC":
    case "ESCAPE":
      return "Esc";
    case "KPASTERISK":
      return "小键盘 *";
    case "KPPLUS":
      return "小键盘 +";
    case "KPMINUS":
      return "小键盘 -";
    case "KPSLASH":
      return "小键盘 /";
    case "KPDOT":
      return "小键盘 .";
    case "KPENTER":
      return "小键盘 Enter";
    case "PRINTSCREEN":
    case "SYSRQ":
      return "PrtSc";
    case "KEY_PROG1":
      return "Prog1";
    case "KEY_PROG2":
      return "Prog2";
    case "KEY_KBDILLUMTOGGLE":
      return "背光开关";
    default:
      if (/^KP[0-9]$/.test(token.toUpperCase())) {
        return `小键盘 ${token.slice(2)}`;
      }
      return token.replace(/^KEY_/i, "");
  }
}

/** Render a stored chord string (`Alt+Super+KPAsterisk`) as a friendly badge label. */
export function formatChordDisplay(chord: string): string {
  const tokens = chord
    .split("+")
    .map((part) => part.trim())
    .filter(Boolean);
  const rank = (token: string): number => {
    switch (token.toUpperCase()) {
      case "SUPER":
      case "META":
      case "WIN":
        return 0;
      case "CTRL":
      case "CONTROL":
        return 1;
      case "ALT":
        return 2;
      case "SHIFT":
        return 3;
      default:
        return 4;
    }
  };
  return [...tokens]
    .sort((a, b) => rank(a) - rank(b))
    .map(displayToken)
    .join(" + ");
}
