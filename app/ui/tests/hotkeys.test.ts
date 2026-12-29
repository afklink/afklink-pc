/**
 * Settings → «Горячие клавиши»: what a key pressed while recording does.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, test } from "bun:test";
import type { KeyboardEvent } from "react";

import { keyOutcome } from "../src/components/HotkeysSettings";

function press(over: Partial<KeyboardEvent>): KeyboardEvent {
  return {
    key: "Backspace",
    code: "Backspace",
    ctrlKey: false,
    altKey: false,
    shiftKey: false,
    metaKey: false,
    repeat: false,
    ...over,
  } as KeyboardEvent;
}

describe("recording a combination", () => {
  test("plain Backspace clears", () => {
    expect(keyOutcome(press({}))).toEqual({ kind: "clear" });
  });

  test("the defaults are combinations, P by its place whatever it types", () => {
    for (const [key, code] of [
      ["Backspace", "Backspace"],
      ["p", "KeyP"],
      ["з", "KeyP"],
      ["ö", "KeyP"],
    ]) {
      expect(keyOutcome(press({ key, code, ctrlKey: true, altKey: true }))).toEqual({
        kind: "send",
        combo: { ctrl: true, alt: true, shift: false, win: false, code },
      });
    }
  });

  test("the modifiers alone keep it waiting", () => {
    for (const code of ["ControlLeft", "AltLeft", "AltRight", "ShiftLeft"]) {
      const key = code.replace(/Left|Right/, "");
      expect(keyOutcome(press({ key, code }))).toEqual({ kind: "wait" });
    }
  });
});
