/**
 * A paused PC in the window: the line under «На паузе», when «Приостановить доступ?» warns the
 * owner about their own session, the journal's entry on pause, and the update that waits.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, test } from "bun:test";
import { translator } from "@afklink/i18n/pc";

import { cutsOwnSession } from "../src/components/KillBar";
import { pausedLine } from "../src/components/StatusHero";
import { statusLine } from "../src/components/UpdatesSettings";
import { eventLabel, isTrustedKind, journalRowParts, namesNobody } from "../src/lib/journal";
import type { BindingDto, JournalEntryDto, SessionDto, UpdateStatusDto } from "../src/tauri";

const ru = translator("ru");
const en = translator("en");

const OWNER = 1;
const GUEST = 2;

function session(over: Partial<SessionDto> = {}): SessionDto {
  return {
    session_id: "s1",
    telegram_user_id: OWNER,
    username: null,
    display_name: "Вера",
    connected: true,
    owner_device: true,
    device: { kind: "telegram", platform: "iphone" },
    ...over,
  };
}

describe("the line under «На паузе»", () => {
  test("nobody on: whom the pause lets in", () => {
    expect(pausedLine(ru, false, []).text).toBe(ru("app.heroPausedSub"));
    expect(pausedLine(ru, true, []).text).toBe(ru("app.heroPausedSubOwner"));
  });

  test("the owner's own device on: its name, whatever is left of the list", () => {
    expect(pausedLine(ru, true, [session()]).text).toBe("Твой сеанс · Telegram на iPhone");
    expect(pausedLine(en, false, [session()]).text).toBe("Your session · Telegram on iPhone");
  });

  test("the one whose video is up is named first", () => {
    const connecting = session({
      session_id: "s0",
      connected: false,
      device: { kind: "browser", platform: "mac" },
    });
    expect(pausedLine(ru, true, [connecting, session()]).text).toContain("iPhone");
    expect(pausedLine(ru, true, [connecting]).text).toContain("Mac");
  });

  test("a session that is not the owner's by its key is never «Твой сеанс»", () => {
    const unsigned = session({ owner_device: false, device: null });
    const guest = session({ telegram_user_id: GUEST, owner_device: false });
    expect(pausedLine(ru, false, [unsigned, guest]).text).toBe(ru("app.heroPausedSub"));
  });
});

describe("«Приостановить доступ?» warns about the owner's own session", () => {
  const bindings: BindingDto[] = [
    {
      telegram_user_id: OWNER,
      username: null,
      first_name: "Вера",
      role: "owner",
      owner_request: null,
    },
    {
      telegram_user_id: GUEST,
      username: null,
      first_name: "Дима",
      role: "guest",
      owner_request: null,
    },
  ];

  test("by the key, or by the bindings for an unsigned session", () => {
    expect(cutsOwnSession([session()], [])).toBe(true);
    const unsigned = session({ owner_device: false, device: null });
    expect(cutsOwnSession([unsigned], bindings)).toBe(true);
    expect(cutsOwnSession([unsigned], [])).toBe(false);
  });

  test("the owner's session signed by a key not confirmed yet", () => {
    const unconfirmed = session({ owner_device: false });
    expect(cutsOwnSession([unconfirmed], bindings)).toBe(true);
    expect(cutsOwnSession([unconfirmed], [])).toBe(false);
  });

  test("not for a guest, a guest's key, or with nobody on", () => {
    expect(cutsOwnSession([], bindings)).toBe(false);
    const guest = session({ telegram_user_id: GUEST, owner_device: false });
    expect(cutsOwnSession([guest, { ...guest, device: null }], bindings)).toBe(false);
  });
});

test("the journal's entry on pause names the person and the event", () => {
  const entry: JournalEntryDto = {
    id: "e1",
    kind: "paused_entry",
    telegram_user_id: OWNER,
    name: "Вера",
    at_ms: 1_790_000_000_000,
    live: false,
    duration: null,
    device: null,
    ending: null,
    game_only: false,
    weak: false,
    logs: false,
    trusted_device: { kind: "telegram", platform: "iphone", source: "pairing" },
  };
  expect(eventLabel(ru, "paused_entry")).toBe("Подключение во время паузы");
  expect(isTrustedKind("paused_entry")).toBe(true);
  expect(namesNobody("paused_entry")).toBe(false);
  expect(journalRowParts(ru, "ru", entry, 0)).toEqual({
    before: "",
    name: "Вера",
    after: " · Подключение во время паузы",
  });
});

test("an update that waits for the pause says so, any other wait stays «позже»", () => {
  const dto: UpdateStatusDto = {
    version: "0.1.0",
    unavailable: null,
    auto: true,
    state: "after_pause",
    latest: "0.1.1",
    action: null,
    busy: false,
    progress: null,
    checked_at_ms: null,
    updated: false,
    seq: 1,
  };
  expect(statusLine(ru, "ru", dto, 0)?.text).toBe(ru("app.updateAfterPause"));
  expect(statusLine(ru, "ru", { ...dto, state: "later" }, 0)?.text).toBe(ru("app.updateLater"));
});
