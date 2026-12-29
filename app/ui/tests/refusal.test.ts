/**
 * What the window offers beside a refusal, in the connection toast (`ConnectionNotice`) and in the
 * zone under the hero, which goes by the same `refusalAction`.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, test } from "bun:test";
import { translator } from "@afklink/i18n/pc";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import {
  ConnectionNotice,
  noticeHint,
  noticeOf,
  REFUSAL_TEXT,
  refusalAction,
  UnsavedNotice,
  WAY_HINT_TEXT,
} from "../src/components/ConnectionNotice";
import { I18nProvider } from "../src/i18n";
import type { Refusal, WayHint } from "../src/tauri";

const en = translator("en");

function notice(
  refusal: Refusal | null,
  over: {
    offline?: boolean;
    inZone?: boolean;
    unsaved?: boolean;
    fullDrive?: string;
    wayHint?: WayHint;
  } = {},
) {
  return renderToStaticMarkup(
    createElement(
      I18nProvider,
      null,
      createElement(ConnectionNotice, {
        offline: over.offline ?? refusal !== null,
        refusal,
        unsaved: over.unsaved ?? false,
        fullDrive: over.fullDrive ?? null,
        wayHint: over.wayHint ?? null,
        refusalInZone: over.inZone ?? false,
        onRetried() {},
        onUpdate() {},
      }),
    ),
  ).replaceAll("&#x27;", "'");
}

describe("the press beside a refusal", () => {
  test("a retry where it can help, the update where only that does, nothing for a block", () => {
    const retry = en("common.retry");
    const cases = [
      ["replaced", "retry", retry],
      ["fatal", "retry", retry],
      ["outdated", "update", en("app.outdatedUpdate")],
      ["blocked", null, null],
    ] as const;
    for (const [refusal, action, label] of cases) {
      expect(refusalAction(refusal)).toBe(action);
      const html = notice(refusal);
      expect(html).toContain(en(REFUSAL_TEXT[refusal]));
      expect(html.match(/<button/g)?.length ?? 0).toBe(label === null ? 0 : 1);
      if (label !== null) expect(html).toContain(label);
    }
  });

  test("only another copy running has a line under its words", () => {
    const about = en("app.statusReplacedAbout");
    expect(notice("replaced")).toContain(about);
    for (const refusal of ["fatal", "outdated", "blocked"] as const) {
      expect(notice(refusal)).not.toContain("text-hint");
    }
    expect(notice(null, { offline: true })).not.toContain("text-hint");
  });

  test("no toast while the zone says the refusal", () => {
    expect(notice("outdated", { inZone: true })).not.toContain("<button");
  });

  test("the retry button is its word alone, as the update's is", () => {
    for (const refusal of ["replaced", "fatal", "outdated"] as const) {
      const button = notice(refusal).match(/<button.*?<\/button>/)?.[0] ?? "";
      expect(button).not.toBe("");
      expect(button).not.toContain("<svg");
    }
  });

  test("the hero is told of a hint only while the toast shows one", () => {
    for (const refusal of ["replaced", "fatal", "outdated", "blocked", null] as const) {
      for (const inZone of [false, true]) {
        const told = noticeHint({ refusal, offline: true }, inZone) !== undefined;
        expect(told).toBe(refusal === "replaced" && !inZone);
        expect(notice(refusal, { offline: true, inZone }).includes("text-hint")).toBe(told);
      }
    }
  });
});

describe("why nobody can reach this PC", () => {
  test("said with what to do and no press, after a refusal and after no link", () => {
    for (const wayHint of ["vpn", "pc_network"] as const) {
      const { text, hint } = WAY_HINT_TEXT[wayHint];
      const html = notice(null, { wayHint });
      expect(html).toContain(en(text));
      expect(html).toContain(en(hint));
      expect(html).toContain("text-muted");
      expect(html).not.toContain("<button");
      expect(noticeHint({ refusal: null, offline: false, way_hint: wayHint }, false)).toBe(hint);

      const offline = notice(null, { offline: true, wayHint });
      expect(offline).toContain(en("app.statusDisconnected"));
      expect(offline).not.toContain(en(text));
      expect(
        noticeHint({ refusal: null, offline: true, way_hint: wayHint }, false),
      ).toBeUndefined();

      for (const inZone of [false, true]) {
        for (const refusal of ["replaced", "fatal"] as const) {
          expect(notice(refusal, { inZone, wayHint })).not.toContain(en(text));
          const told = noticeHint({ refusal, offline: true, way_hint: wayHint }, inZone);
          expect(told).not.toBe(hint);
        }
      }
    }
    expect(noticeHint({ refusal: null, offline: false }, false)).toBeUndefined();
  });
});

describe("settings that are not on the disk yet", () => {
  const title = en("app.statusUnsaved");
  const about = en("app.statusUnsavedAbout");

  test("a refusal comes first, no link and what keeps people out come after", () => {
    const all = { offline: true, settings_unsaved: true, way_hint: "vpn" } as const;
    expect(noticeOf({ ...all, refusal: "fatal" }, false)).toEqual({
      says: "refusal",
      refusal: "fatal",
    });
    expect(noticeOf({ ...all, refusal: "fatal" }, true)).toBeNull();
    expect(noticeOf({ ...all, refusal: null }, false)).toEqual({ says: "unsaved" });
    const saved = { ...all, refusal: null, settings_unsaved: false };
    expect(noticeOf(saved, false)).toEqual({ says: "offline" });
    expect(noticeOf({ ...saved, offline: false }, false)).toEqual({ says: "way", hint: "vpn" });
    expect(noticeOf({ refusal: null, offline: false }, false)).toBeNull();
  });

  test("the main view says it with the line under it and no press, and the hero is told", () => {
    const html = notice(null, { unsaved: true, wayHint: "vpn" });
    expect(html).toContain(title);
    expect(html).toContain(about);
    expect(html).not.toContain(en(WAY_HINT_TEXT.vpn.text));
    expect(html).not.toContain("<button");
    const status = { refusal: null, offline: false, settings_unsaved: true };
    expect(noticeHint(status, false)).toBe("app.statusUnsavedAbout");
    expect(noticeHint({ ...status, offline: true }, false)).toBe("app.statusUnsavedAbout");
    expect(notice(null, { offline: true, unsaved: true })).toContain(title);
    expect(notice("fatal", { unsaved: true })).not.toContain(title);
  });

  test("a full drive: the line under it says what to do, and names the drive", () => {
    const html = notice(null, { unsaved: true, fullDrive: "D:" });
    expect(html).toContain(title);
    expect(html).toContain("Free up space on drive D:");
    expect(html).not.toContain(about);
    expect(notice(null, { fullDrive: "D:" })).not.toContain("D:");
  });

  test("a screen behind it shows the same toast, and only the empty live region without one", () => {
    const screen = (unsaved: boolean, fullDrive: string | null = null) =>
      renderToStaticMarkup(
        createElement(I18nProvider, null, createElement(UnsavedNotice, { unsaved, fullDrive })),
      );
    const toast = (html: string) => html.slice(html.indexOf(">") + 1);
    expect(toast(screen(true))).toBe(toast(notice(null, { unsaved: true })));
    expect(toast(screen(true, "D:"))).toBe(toast(notice(null, { unsaved: true, fullDrive: "D:" })));
    expect(toast(screen(false))).toBe("</div>");
    expect(screen(false)).toContain('role="status"');
  });
});
