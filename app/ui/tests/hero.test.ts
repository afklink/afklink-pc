/**
 * The hero while nobody can be let in: a trusted devices list that could not be read with the mode
 * on (`listShutsEveryone`), and what outranks it; and the room it makes for a toast with a hint.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, test } from "bun:test";
import { translator } from "@afklink/i18n/pc";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { StatusHero } from "../src/components/StatusHero";
import { I18nProvider } from "../src/i18n";
import type { SessionDto } from "../src/tauri";

const en = translator("en");

describe("the hero with an unreadable list", () => {
  test("nobody can connect; no link, a pause and people on outrank it", () => {
    const session: SessionDto = {
      session_id: "s1",
      telegram_user_id: 5,
      username: null,
      display_name: "Vera",
      connected: true,
      owner_device: false,
      device: null,
    };
    const hero = (over: { offline?: boolean; paused?: boolean; sessions?: SessionDto[] }) =>
      renderToStaticMarkup(
        createElement(
          I18nProvider,
          null,
          createElement(StatusHero, {
            sessions: over.sessions ?? [],
            paused: over.paused ?? false,
            pauseOpenToOwner: false,
            offline: over.offline ?? false,
            refusal: null,
            listShut: true,
            deviceName: "PC-1",
            liveFor: null,
          }),
        ),
      );
    const unavailable = en("app.heroUnavailable");
    expect(hero({})).toContain(unavailable);
    expect(hero({ offline: true })).toContain(en("app.heroOffline"));
    expect(hero({ offline: true })).not.toContain(unavailable);
    expect(hero({ paused: true })).not.toContain(unavailable);
    expect(hero({ sessions: [session] })).not.toContain(unavailable);
    expect(hero({ sessions: [{ ...session, connected: false }] })).not.toContain(unavailable);
  });
});

describe("the room for the connection toast", () => {
  test("only for a toast with a line under its words, paused or not", () => {
    const hero = (over: { noticeHint?: boolean; paused?: boolean }) =>
      renderToStaticMarkup(
        createElement(
          I18nProvider,
          null,
          createElement(StatusHero, {
            sessions: [],
            paused: false,
            pauseOpenToOwner: false,
            offline: true,
            refusal: "replaced",
            listShut: false,
            deviceName: "PC-1",
            liveFor: null,
            ...over,
          }),
        ),
      );
    for (const paused of [false, true]) {
      expect(hero({ paused, noticeHint: true })).toContain("data-hint-room");
      expect(hero({ paused, noticeHint: false })).not.toContain("data-hint-room");
      expect(hero({ paused })).not.toContain("data-hint-room");
    }
  });
});
