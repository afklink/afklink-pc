/**
 * Another device's attempts in «Доступ» (TrustedDevices.tsx): which press sends
 * what — one press or the owner's second step — what each answer leaves on the row, and
 * the attempt's hint. Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, mock, test } from "bun:test";
import { translator } from "@afklink/i18n/pc";
import { createElement, type ReactNode } from "react";
import * as reactDom from "react-dom";
import { renderToStaticMarkup } from "react-dom/server";

import {
  type Asking,
  type AttemptNote,
  allowAfterSecondStep,
  allowGivesOwner,
  allowNoteKind,
  allowPress,
  allowWaiting,
  attemptAllowOffered,
  attemptDevice,
  attemptKeyShort,
  attemptNoteSaid,
  attemptSpan,
  commandFor,
  failurePlan,
  followList,
  homeAccessLine,
  listShutsEveryone,
  ModeDialog,
  modeBlocked,
  modeNeeds,
  modeUndecided,
  ownerMissingStep,
  questionAfter,
  questionHold,
  reviewAgain,
  reviewOf,
  wontConnect,
} from "../src/components/TrustedDevices";
import { I18nProvider } from "../src/i18n";
import {
  type TrustedAttemptDto,
  type TrustedDeviceDto,
  type TrustedDto,
  type TrustedError,
  trustedError,
} from "../src/tauri";

// The server render has no DOM for a dialog's portal: its content is rendered in place.
mock.module("react-dom", () => ({ ...reactDom, createPortal: (node: ReactNode) => node }));
// The provider sets `document.documentElement.lang`; the server render has no document.
(globalThis as { document?: unknown }).document ??= { documentElement: {} };

const ru = translator("ru");

const KEY = "B".repeat(43);
const NOW = new Date(2026, 10, 15, 12, 0).getTime();

const attempt: TrustedAttemptDto = {
  at: NOW - 30 * 60_000,
  kind: "browser",
  platform: "android",
  key_id: KEY,
  key_short: "BBBBBBBB",
  count: 3,
  first_at: NOW - 5 * 86_400_000,
  last_at: NOW - 30 * 60_000,
};

/** Person 5 with the attempt, as the agent says them: the second step. */
function list(
  o: { needs?: boolean; clean?: boolean; token?: string; role?: "owner" | "guest" } = {},
): TrustedDto {
  return {
    state: "ok",
    damage: null,
    trusted_mode: true,
    people: [
      {
        telegram_user_id: 5,
        first_name: "Мирон",
        username: null,
        devices: [],
        attempts: [attempt],
        role: o.role ?? "guest",
        needs_second_step: o.needs === true,
      },
    ],
    waiting: [],
    clean: o.clean ?? true,
    token: o.token ?? "1",
    full: false,
  };
}

const allow = (
  over: Partial<Extract<Asking, { kind: "allow" }>> = {},
): Extract<Asking, { kind: "allow" }> => ({
  kind: "allow",
  userId: 5,
  user: "Мирон",
  attempt,
  keyId: KEY,
  keyShort: "BBBBBBBB",
  owner: false,
  token: "1",
  spent: false,
  recognized: false,
  waits: null,
  ...over,
});

describe("«Разрешить» on an attempt", () => {
  test("a guest the agent asks nothing more of: one press, no step", () => {
    expect(allowPress(list(), 5)).toBe("send");
    const r = commandFor(allow(), list());
    expect("command" in r && r.command).toEqual({
      command: "attempt_allow",
      userId: 5,
      keyId: KEY,
      token: "1",
      secondStep: false,
      role: "guest",
    });
  });

  test("the owner's second step: the dialog, held until its box is ticked", () => {
    const l = list({ needs: true, role: "owner" });
    expect(allowPress(l, 5)).toBe("ask");
    expect("held" in commandFor(allow({ owner: true }), l)).toBe(true);
    const r = commandFor(allow({ owner: true, recognized: true }), l);
    expect("command" in r && r.command).toEqual({
      command: "attempt_allow",
      userId: 5,
      keyId: KEY,
      token: "1",
      secondStep: true,
      role: "owner",
    });
  });

  test("a session on now, none when pressed, or `session` answered: held", () => {
    expect("held" in commandFor(allow(), list({ clean: false }))).toBe(true);
    expect("held" in commandFor(allow({ token: null }), list())).toBe(true);
    expect("held" in commandFor(allow({ spent: true }), list())).toBe(true);
  });

  test("a session that came and went since the dialog opened: held, as «Подтвердить»", () => {
    // The window is clean again but its token moved: the agent would refuse the press (tainted),
    // so the dialog shows the held line and a disabled action, the same as «Подтвердить»'s.
    const moved = list({ token: "2" });
    expect("held" in commandFor(allow(), moved)).toBe(true);
    expect(questionHold(allow(), moved)).not.toBeNull();
    expect(questionHold(allow(), moved)).toBe(
      questionHold(
        {
          kind: "confirm",
          userId: 5,
          user: "Мирон",
          device: {} as TrustedDeviceDto,
          token: "1",
          spent: false,
        },
        moved,
      ),
    );
    // The same list as the dialog opened with: sent.
    expect("command" in commandFor(allow(), list())).toBe(true);
  });

  test("«Удалить попытки» is the removal at this PC", () => {
    expect(commandFor({ kind: "attempts", userId: 5, user: "Мирон" }, list())).toEqual({
      command: { command: "remove_person", userId: 5 },
      what: "remove_person #5 (attempts only)",
    });
  });
});

describe("what an answer leaves on the row", () => {
  const note = (kind: AttemptNote["kind"], code?: AttemptNote["code"]): AttemptNote => ({
    userId: 5,
    keyId: KEY,
    device: { kind: "browser", platform: "android" },
    kind,
    ...(code ? { code } : {}),
  });

  test("one table: every answer to «Разрешить», its lines on the row", () => {
    const gone = ["app.trustedAttemptGone", "app.trustedAttemptAddDevice"];
    const tainted = ["app.trustedTaintNotTrusted", "app.trustedTaintNotTrustedAbout"];
    const cases = [
      // [answer, lines] — null: the question's own handling; []: no line, the list shows it.
      ["expired", gone],
      ["not_found", gone],
      ["tainted", tainted],
      ["session", tainted],
      ["key_other_person", ["app.trustedAttemptOtherPerson"]],
      ["write_failed", ["app.trustedSaveFailed"]],
      ["busy", ["app.trustedSaveFailed"]],
      ["refused", ["app.trustedSaveFailed"]],
      ["added", []],
      ["full", []],
      ["damaged", null],
      ["newer_version", null],
      ["slow", null],
    ] as const;
    for (const [answer, lines] of cases) {
      const kind = allowNoteKind(answer);
      if (lines === null) {
        expect(kind).toBeNull();
        continue;
      }
      if (lines.length === 0) {
        expect(kind).toBe("quiet");
        continue;
      }
      expect(kind !== null && kind !== "quiet").toBe(true);
      if (kind === null || kind === "quiet") continue;
      const said = attemptNoteSaid(ru, note(kind, kind === "failed" ? answer : undefined));
      expect(said.map((l) => l.text)).toEqual(lines.map((k) => ru(k)));
    }
  });
});

describe("an attempt's hint", () => {
  test("how many and from when to when; one day — only the latest", () => {
    expect(attemptSpan(ru, "ru", attempt, NOW)).toBe(
      `3 попытки · ${ru("app.trustedAttemptRange", { first: "10 ноября", last: "сегодня 11:30" })}`,
    );
    const once = { ...attempt, count: 1, first_at: attempt.last_at };
    expect(attemptSpan(ru, "ru", once, NOW)).toBe("1 попытка · сегодня 11:30");
  });
});

describe("a removal answered `damaged`", () => {
  test("the question closes with no line, and the list read again shows the damage", () => {
    expect(failurePlan("damaged")).toEqual({ question: "close", line: null, slow: false });
    // Nothing in the question says it went through: no line, no «Сохраняем изменение…».
    expect(failurePlan("newer_version").line).toBeNull();
    // Unlike a failure the owner can press again.
    expect(failurePlan("write_failed")).toEqual({
      question: "keep",
      line: "write_failed",
      slow: false,
    });
    expect(failurePlan("session").question).toBe("spend");
  });
});

describe("the review before the mode goes on", () => {
  const view = (owners: number[]) => ({
    names: new Map([
      [5, "Мирон"],
      [8, "Дима"],
      [9, "Вера"],
    ]),
    bound: [5, 8, 9],
    owners,
  });
  const withOwner = (): TrustedDto => {
    const l = list();
    const [p] = l.people;
    if (p === undefined) throw new Error("no person");
    const device = {
      kind: "telegram" as const,
      platform: "iphone",
      key_id: "D".repeat(43),
      key_short: "DDDDDDDD",
      role: "owner" as const,
      source: "pairing" as const,
      by: null,
      by_key_id: null,
      unconfirmed: false,
      dependents: 0,
      added_at: NOW - 86_400_000,
      last_used_at: null,
      in_session: false,
    };
    return {
      ...l,
      people: [p, { telegram_user_id: 8, first_name: "Дима", username: null, devices: [device] }],
    };
  };

  test("every owner device under «Владелец», attempts apart", () => {
    const r = reviewOf(withOwner(), view([8]));
    expect(r.owner.map((p) => p.id)).toEqual([8]);
    expect(r.guests).toEqual([]);
    expect(r.attempts.map((p) => p.id)).toEqual([5]);
  });

  test("the owner's attempts under «Владелец», with or without a device, never among the others", () => {
    const r = reviewOf(withOwner(), view([5, 8]));
    expect(r.owner.map((p) => [p.id, p.devices.length, p.attempts.length])).toEqual([
      [5, 0, 1],
      [8, 1, 0],
    ]);
    expect(r.attempts).toEqual([]);
    expect(reviewOf(list({ role: "owner" }), view([])).owner.map((p) => p.id)).toEqual([5]);
  });

  test("what the owner has not decided on comes first: his attempts, then unconfirmed devices", () => {
    const base = withOwner().people[1];
    const known = base?.devices[0];
    if (base === undefined || known === undefined) throw new Error("no owner device");
    const waiting = { ...known, key_id: "W".repeat(43), key_short: "WWWWWWWW", unconfirmed: true };
    const people = [
      { ...base, telegram_user_id: 7 },
      { ...base, devices: [known, waiting] },
      ...withOwner().people.slice(0, 1),
    ];
    const r = reviewOf({ ...withOwner(), people }, view([5, 7, 8]));
    expect(r.owner.map((p) => p.id)).toEqual([5, 8, 7]);
    expect(r.owner[1]?.devices.map((d) => d.key_short)).toEqual(["WWWWWWWW", known.key_short]);
    // The list itself keeps its order, and so do the guests.
    expect(people[1]?.devices[0]).toBe(known);
    const guest = reviewOf({ ...withOwner(), people }, view([])).guests.find((p) => p.id === 8);
    expect(guest?.devices[0]).toBe(known);
  });

  test("the owner by the role of their keys too, and nothing from a damaged list", () => {
    const l = withOwner();
    const byKeys = {
      ...l,
      people: l.people.map((p) =>
        p.telegram_user_id === 8 ? { ...p, role: "owner" as const } : p,
      ),
    };
    expect(reviewOf(byKeys, view([])).owner.map((p) => p.id)).toEqual([8]);
    expect(reviewOf(withOwner(), view([])).guests.map((p) => p.id)).toEqual([8]);
    expect(reviewOf({ ...withOwner(), state: "damaged" }, view([8])).owner).toEqual([]);
  });
});

describe("whether a damaged list lets nobody in", () => {
  test("only with the mode on, and not before the list has been read", () => {
    expect(listShutsEveryone({ ...list(), state: "damaged" })).toBe(true);
    expect(listShutsEveryone({ ...list(), state: "damaged", trusted_mode: false })).toBe(false);
    expect(listShutsEveryone(list())).toBe(false);
    expect(listShutsEveryone(null)).toBe(false);
  });
});

describe("the home «Доступ» line", () => {
  test("amber while the list is damaged and the mode is on (or unknown: on)", () => {
    expect(homeAccessLine(ru, { ...list(), state: "damaged" })).toEqual({
      text: ru("app.trustedHomeUnreadable"),
      attention: true,
    });
    expect(homeAccessLine(ru, { ...list(), state: "damaged", trusted_mode: false }).attention).toBe(
      false,
    );
    expect(homeAccessLine(ru, list())).toEqual({ text: ru("app.trustedHomeOn"), attention: false });
  });
});

describe("what «Разрешить» gives: the core's role only", () => {
  test("an owner by the binding with no key here: the core says the owner's role, the promise shows", () => {
    const l = list({ needs: true, role: "owner" });
    expect(allowGivesOwner(l, 5)).toBe(true);
    expect(allowPress(l, 5)).toBe("ask");
    // The press names the role the dialog showed.
    const r = commandFor(allow({ owner: true, recognized: true }), l);
    expect("command" in r && r.command.command === "attempt_allow" && r.command.role).toBe("owner");
  });

  test("a working owner key here: the owner line and «Это моё устройство»", () => {
    expect(allowGivesOwner(list({ needs: true, role: "owner" }), 5)).toBe(true);
    expect(allowGivesOwner(null, 5)).toBe(false);
    expect(allowGivesOwner(list({ role: "owner" }), 6)).toBe(false);
    // An `owner` refusal stays the generic failure on the row.
    expect(allowNoteKind("owner")).toBe("failed");
  });
});

describe("an open question follows the list", () => {
  const device = {
    kind: "browser" as const,
    platform: "android",
    key_id: "C".repeat(43),
    key_short: "CCCCCCCC",
    role: "guest" as const,
    source: "pairing" as const,
    by: null,
    by_key_id: null,
    unconfirmed: true,
    dependents: 0,
    added_at: NOW - 86_400_000,
    last_used_at: null,
    in_session: false,
  };
  const confirm: Asking = {
    kind: "confirm",
    userId: 5,
    user: "Мирон",
    device,
    token: "1",
    spent: false,
  };

  test("a confirm question has nothing to follow: the very same question", () => {
    expect(followList(confirm, list({ needs: true }))).toBe(confirm);
  });

  test("another role under a ticked allow (an owner came or went): the role the list gives, unticked", () => {
    const ticked = allow({ owner: true, recognized: true });
    const demoted = followList(ticked, list({ needs: false, role: "guest" }));
    expect(demoted.kind === "allow" && !demoted.owner && !demoted.recognized).toBe(true);
    const promoted = followList(allow({ recognized: true }), list({ needs: true, role: "owner" }));
    expect(promoted.kind === "allow" && promoted.owner && !promoted.recognized).toBe(true);
    // The same role: the very same question.
    expect(followList(ticked, list({ needs: true, role: "owner" }))).toBe(ticked);
  });

  test("the same role: the very same question, its box kept", () => {
    const l = list({ needs: true, role: "owner" });
    const a = allow({ owner: true, recognized: true });
    expect(followList(a, l)).toBe(a);
    const mode: Asking = { kind: "mode", on: true, token: "1", spent: false };
    expect(followList(mode, l)).toBe(mode);
  });
});

describe("a one press answered `second_step`", () => {
  test("the box cleared, the list read again, nothing sent again", () => {
    // `run` reads the list again after every command; the plan itself sends nothing.
    expect(failurePlan("second_step")).toEqual({ question: "untick", line: null, slow: false });
    // `role`: the agent gives another role now — the same: unticked, the list read again.
    expect(failurePlan("role")).toEqual({ question: "untick", line: null, slow: false });
    const ticked = allow({ owner: true, recognized: true });
    const after = questionAfter(ticked, failurePlan("second_step"));
    expect(after).toEqual({ ...ticked, recognized: false });
    expect(questionAfter(ticked, failurePlan("session"))).toEqual({ ...ticked, spent: true });
    expect(questionAfter(ticked, failurePlan("damaged"))).toBeNull();
  });

  test("the dialog opens unticked and held until the next list, then takes its role", () => {
    const old = list();
    const a = allowAfterSecondStep(allow({ recognized: true }), old);
    expect(a.recognized).toBe(false);
    expect(allowWaiting(a, old)).toBe(true);
    // Held on the list the press was refused against, even with the box ticked.
    expect("held" in commandFor({ ...a, recognized: true }, old)).toBe(true);
    expect(followList(a, old)).toBe(a);
    // The list read again: the owner the agent asked about, still unticked, the wait over.
    const fresh = list({ needs: true, role: "owner" });
    const next = followList(a, fresh);
    expect(next.kind === "allow" && next.waits === null).toBe(true);
    if (next.kind !== "allow") return;
    expect(allowWaiting(next, fresh)).toBe(false);
    expect(next.owner).toBe(true);
    expect(next.recognized).toBe(false);
    expect("held" in commandFor(next, fresh)).toBe(true);
    const sent = commandFor({ ...next, recognized: true }, fresh);
    expect("command" in sent && sent.command.command === "attempt_allow" && sent.command.role).toBe(
      "owner",
    );
  });

  test("answered `role`: held until the next list, then the role it gives", () => {
    const old = list({ needs: true, role: "owner" });
    const a = allowAfterSecondStep(allow({ owner: true, recognized: true }), old);
    expect(allowWaiting(a, old)).toBe(true);
    const fresh = list({ needs: false, role: "guest" });
    const next = followList(a, fresh);
    expect(next.kind === "allow" && next.waits === null && !next.owner).toBe(true);
    if (next.kind !== "allow") return;
    const sent = commandFor(next, fresh);
    expect("command" in sent && sent.command.command === "attempt_allow" && sent.command.role).toBe(
      "guest",
    );
  });
});

describe("the review again after a row's question asked from it", () => {
  test("a clean window: the review with the list's token", () => {
    expect(reviewAgain(list({ token: "7" }))).toEqual({
      kind: "mode",
      on: true,
      token: "7",
      spent: false,
    });
    expect(reviewAgain(list({ clean: false }))).toEqual({
      kind: "mode",
      on: true,
      token: null,
      spent: false,
    });
  });

  test("nothing over a damaged or unread list", () => {
    expect(reviewAgain({ ...list(), state: "damaged" })).toBeNull();
    expect(reviewAgain(null)).toBeNull();
  });
});

describe("an attempt's key on its row", () => {
  test("the agent's first 8, else cut from the key id, none without either", () => {
    expect(attemptKeyShort(attempt)).toBe("BBBBBBBB");
    expect(attemptKeyShort({ ...attempt, key_short: undefined, key_id: "E".repeat(43) })).toBe(
      "EEEEEEEE",
    );
    expect(attemptKeyShort({ at: NOW })).toBeNull();
    expect(ru("app.trustedConfirmKey", { key: "BBBBBBBB" })).toContain("BBBBBBBB");
  });
});

describe("the switch, as the agent reads the owner's own device", () => {
  test("offered when ready, on already, or an older agent; otherwise what to do", () => {
    expect(modeNeeds({ ...list(), trusted_mode: false, owner_device: "ready" })).toBeNull();
    expect(modeNeeds({ ...list(), trusted_mode: false })).toBeNull();
    expect(modeNeeds({ ...list(), trusted_mode: false, owner_device: "needs_device" })).toBe(
      "app.trustedOnNeedOwnDevice",
    );
    expect(modeNeeds({ ...list(), trusted_mode: false, owner_device: "needs_confirm" })).toBe(
      "app.trustedOnConfirmOwnDevice",
    );
    // Turning it off is never held.
    expect(modeNeeds({ ...list(), trusted_mode: true, owner_device: "needs_device" })).toBeNull();
  });

  test("the enable dialog's step under «Включить нельзя», by the agent's reading", () => {
    expect(ownerMissingStep({ ...list(), owner_device: "needs_confirm" })).toBe(
      "app.trustedOnConfirmOwnDeviceShort",
    );
    expect(ownerMissingStep({ ...list(), owner_device: "needs_device" })).toBe(
      "app.trustedOnNeedOwnDeviceShort",
    );
    expect(ownerMissingStep(null)).toBe("app.trustedOnNeedOwnDeviceShort");
  });

  test("the question names the owner without a device with the others who will not connect", () => {
    const view = {
      names: new Map([
        [5, "Мирон"],
        [8, "Дима"],
        [9, "Вера"],
      ]),
      bound: [5, 8, 9],
      owners: [8],
    };
    expect(wontConnect(list(), view).missing).toEqual(["Мирон", "Дима", "Вера"]);
    expect(wontConnect({ ...list(), state: "damaged" }, view).missing).toEqual([]);
  });

  test("«Включить» waits only while no confirmed owner device is here, whoever has none", () => {
    const off = (owner_device: "ready" | "needs_device" | "needs_confirm"): TrustedDto => ({
      ...list(),
      trusted_mode: false,
      owner_device,
    });
    expect(modeBlocked(off("ready"))).toBe(false);
    expect(modeBlocked(off("needs_device"))).toBe(true);
    expect(modeBlocked(off("needs_confirm"))).toBe(true);
    expect(modeBlocked(null)).toBe(false);
  });
});

describe("the enable dialog while an own device is undecided", () => {
  const undecided = (over: Partial<TrustedDto> = {}): TrustedDto => ({
    ...list({ role: "owner" }),
    trusted_mode: false,
    owner_device: "needs_decision",
    ...over,
  });
  const dialog = (
    trusted: TrustedDto,
    over: { hold?: string; failure?: TrustedError; locked?: boolean } = {},
  ) =>
    renderToStaticMarkup(
      createElement(
        I18nProvider,
        null,
        createElement(ModeDialog, {
          on: true,
          trusted,
          view: { names: new Map(), bound: [], unbinds: new Map(), bindings: [], owners: [] },
          hold: over.hold ?? null,
          review: {
            notes: [],
            busy: false,
            full: trusted.full,
            onConfirm() {},
            onRemove() {},
            onAllow() {},
            onHide() {},
            onRemoveAttempts() {},
          },
          sending: false,
          failure: over.failure ?? null,
          locked: over.locked ?? false,
          onCancel() {},
          onConfirm() {},
        }),
      ),
    );
  const en = translator("en");
  const count = (html: string, key: Parameters<typeof en>[0]) =>
    html.split(en(key).replaceAll("'", "&#x27;")).length - 1;
  const waits = (html: string) => /<button[^>]*aria-disabled="true"[^>]*>Turn on</.test(html);

  test("the switch stays offered, its action waits with the reason", () => {
    expect(modeNeeds(undecided())).toBeNull();
    expect(modeBlocked(undecided())).toBe(false);
    expect(modeUndecided(undecided())).toBe(true);
    expect(modeUndecided(undecided({ owner_device: "ready" }))).toBe(false);
    expect(modeUndecided(undecided({ trusted_mode: true }))).toBe(false);
    expect(modeUndecided(null)).toBe(false);
    const html = dialog(undecided());
    expect(count(html, "app.trustedOnDecideOwn")).toBe(1);
    expect(waits(html)).toBe(true);
    // Its own false reason is not said.
    expect(count(html, "app.trustedOnOwnerMissing")).toBe(0);
    const ready = dialog(undecided({ owner_device: "ready" }));
    expect(count(ready, "app.trustedOnDecideOwn")).toBe(0);
    expect(waits(ready)).toBe(false);
  });

  test("the attempt stands under «Владелец» alone, with what «Скрыть» means and one explanation", () => {
    const html = dialog(undecided());
    expect(count(html, "app.trustedOnAttempts")).toBe(0);
    expect(count(html, "app.trustedOnHideOwn")).toBe(1);
    expect(count(html, "app.trustedAttemptAbout")).toBe(1);
    const guest = { ...list().people[0], telegram_user_id: 9 } as TrustedDto["people"][number];
    const both = dialog(undecided({ people: [...undecided().people, guest] }));
    expect(count(both, "app.trustedOnAttempts")).toBe(1);
    expect(count(both, "app.trustedAttemptAbout")).toBe(1);
    const others = dialog(undecided({ people: [guest], owner_device: "ready" }));
    expect(count(others, "app.trustedOnHideOwn")).toBe(0);
  });

  test("his attempt and what «Скрыть» means stand over his devices", () => {
    const device: TrustedDeviceDto = {
      key_id: "D".repeat(43),
      key_short: "DDDDDDDD",
      kind: "telegram",
      platform: "iphone",
      role: "owner",
      source: "pairing",
      by: null,
      by_key_id: null,
      unconfirmed: false,
      dependents: 0,
      added_at: NOW,
      last_used_at: null,
      in_session: false,
    };
    const people = undecided().people.map((p) => ({ ...p, devices: [device] }));
    const html = dialog(undecided({ people }));
    const order = [en("app.trustedAttemptHide"), en("app.trustedOnHideOwn"), "DDDDDDDD"];
    const at = order.map((s) => html.indexOf(s.replaceAll("'", "&#x27;")));
    expect(at.every((i) => i >= 0)).toBe(true);
    expect(at).toEqual([...at].sort((a, b) => a - b));
  });

  test("over a full list «Скрыть» still answers", () => {
    const html = dialog(undecided({ full: true }));
    expect(html).toContain(`>${en("app.trustedAttemptHide")}<`);
    expect(html).not.toContain(`>${en("app.trustedAttemptAllow")}<`);
  });

  test("a session's line wins; the agent's own refusal says the same reason in amber", () => {
    const busy = en("app.trustedBusySession");
    const held = dialog(undecided(), { hold: busy });
    expect(held).toContain(busy);
    expect(count(held, "app.trustedOnDecideOwn")).toBe(0);
    expect(trustedError("own_device_undecided")).toBe("own_device_undecided");
    const refused = dialog(undecided(), { failure: "own_device_undecided" });
    expect(count(refused, "app.trustedOnDecideOwn")).toBe(1);
    expect(refused).toMatch(/role="status" class="[^"]*text-attention/);
  });
});

describe("an attempt's «Разрешить» over a full list", () => {
  test("is not offered while the list is full, nor for another person's device", () => {
    expect(attemptAllowOffered(undefined, false)).toBe(true);
    expect(attemptAllowOffered(undefined, true)).toBe(false);
    const other: AttemptNote = {
      userId: 5,
      keyId: KEY,
      device: attemptDevice(attempt),
      kind: "other_person",
    };
    expect(attemptAllowOffered(other, false)).toBe(false);
  });
});
