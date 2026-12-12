import { describe, expect, it } from "vitest";
import { captureKeyChord, formatChordDisplay } from "./hotkeys";

describe("captureKeyChord", () => {
  it("records Windows-aligned chords including numpad and Escape with modifiers", () => {
    expect(
      captureKeyChord({
        code: "Digit1",
        ctrlKey: false,
        altKey: true,
        shiftKey: false,
        metaKey: true,
      }),
    ).toEqual({ kind: "chord", chord: "Alt+Super+1" });

    expect(
      captureKeyChord({
        code: "Escape",
        ctrlKey: false,
        altKey: true,
        shiftKey: false,
        metaKey: true,
      }),
    ).toEqual({ kind: "chord", chord: "Alt+Super+Esc" });

    expect(
      captureKeyChord({
        code: "NumpadMultiply",
        ctrlKey: false,
        altKey: true,
        shiftKey: false,
        metaKey: true,
      }),
    ).toEqual({ kind: "chord", chord: "Alt+Super+KPAsterisk" });

    expect(
      captureKeyChord({
        code: "NumpadAdd",
        ctrlKey: false,
        altKey: true,
        shiftKey: false,
        metaKey: true,
      }),
    ).toEqual({ kind: "chord", chord: "Alt+Super+KPPlus" });
  });

  it("cancels on bare Escape and shows live preview for modifiers only", () => {
    expect(
      captureKeyChord({
        code: "Escape",
        ctrlKey: false,
        altKey: false,
        shiftKey: false,
        metaKey: false,
      }),
    ).toEqual({ kind: "cancel" });

    expect(
      captureKeyChord({
        code: "MetaLeft",
        ctrlKey: false,
        altKey: true,
        shiftKey: false,
        metaKey: true,
      }),
    ).toEqual({ kind: "modifier-only", preview: "Alt + Super + …" });
  });

  it("formats stored chords into readable labels", () => {
    expect(formatChordDisplay("Alt+Super+1")).toBe("Super + Alt + 1");
    expect(formatChordDisplay("Alt+Super+KPAsterisk")).toBe("Super + Alt + 小键盘 *");
    expect(formatChordDisplay("Ctrl+Shift+F12")).toBe("Ctrl + Shift + F12");
  });
});
