import { type KeyboardEvent, type MouseEvent, useEffect, useId, useRef, useState } from "react";

import { useT } from "../i18n";
import { cn } from "../lib/utils";
import {
  getHotkeys,
  type HotkeyAction,
  type HotkeyDto,
  type HotkeysDto,
  hotkeyCapture,
  type KeyComboDto,
  resetHotkey,
  type SetHotkeyError,
  setHotkey,
  setHotkeyError,
} from "../tauri";
import { Button } from "./ui/button";
import { Card, Row } from "./ui/card";

/**
 * The key button's least width, the same in both rows: their left edges line up from row to row
 * (as the pickers' do), and the button does not grow when it says «Нажми сочетание» — the longest
 * thing it shows (≈ 142 px in Russian) — so the label beside it keeps its width while a combination
 * is recorded. A longer combination («Ctrl+Alt+Shift+F12») widens it as it needs.
 */
const KEY = "min-w-36";

/**
 * How long the window waits for a combination: the app puts the registrations back by itself after
 * 60 s (`hotkey_capture`), and a capture left open past that would record the current combination
 * no more — pressing it would fire the action. So the window ends the capture at the same time.
 */
const CAPTURE_MS = 60_000;

/** The rows: the light action first. */
const ACTIONS: readonly HotkeyAction[] = ["end_session", "pause"];

/** Each row's label: the same words as the window's buttons it stands for. */
const ROW_LABEL = { end_session: "app.endSession", pause: "app.killSwitch" } as const;

/** Keys that only modify: pressed alone, the capture keeps waiting for the key itself. */
function isModifierOnly(e: KeyboardEvent): boolean {
  return /^(Control|Shift|Alt|Meta|OS)/.test(e.code) || /^(Control|Shift|Alt|Meta|OS)$/.test(e.key);
}

/** What the capture does with a keydown: wait, cancel, clear, or send this combination. */
type KeyOutcome =
  | { kind: "wait" }
  | { kind: "cancel" }
  | { kind: "clear" }
  | { kind: "send"; combo: KeyComboDto };

export function keyOutcome(e: KeyboardEvent): KeyOutcome {
  if (e.repeat || isModifierOnly(e)) return { kind: "wait" };
  if (e.key === "Escape") return { kind: "cancel" };
  // Plain Backspace clears; with Ctrl, Alt or Win it is a combination like any other.
  if (e.key === "Backspace" && !e.ctrlKey && !e.altKey && !e.metaKey) return { kind: "clear" };
  return {
    kind: "send",
    combo: { ctrl: e.ctrlKey, alt: e.altKey, shift: e.shiftKey, win: e.metaKey, code: e.code },
  };
}

/**
 * «Горячие клавиши» in Settings: the two system-wide combinations — «Прервать сеанс»
 * (Ctrl+Alt+Backspace) and «Приостановить доступ» (Ctrl+Alt+P) — that work in any program and while
 * the window is in the tray (`hotkeys.rs` registers them on its own thread). Under the heading, the
 * line that says so; then a `setting` row per action: its label left, the current combination right
 * on a button.
 *
 * Recording a new one: press the button — it says «Нажми сочетание», and under the row «Esc —
 * отмена, Backspace — убрать»; the app lifts its registrations meanwhile (`hotkey_capture`), so
 * pressing the current combination records it rather than firing it. Ctrl, Alt, Shift or Win alone
 * keep it waiting; Esc cancels (the old one stays); plain Backspace turns the hotkey off («Не
 * задано»); any other key is sent with the modifiers held. Rust decides whether it is good: a key
 * without Ctrl, Alt or Win (F1–F24 excepted) — «Добавь Ctrl, Alt или Win»; the other row's
 * combination — the duplicate line (`app.hotkeyDuplicate`, naming that row). A refusal stays on
 * the line under the row, red, and the
 * capture goes on, so the next try is one press away. A capture ends — and the registrations come
 * back — on success, Esc, focus leaving the button, Settings closing, or after 60 s.
 *
 * Under a row, in the window's tones: the capture's hint muted; a refusal, or a combination Windows
 * would not give («Сочетание уже используется»), red. Windows' word on a recorded combination comes
 * with the capture's end (`hotkey_capture(false)` answers the hotkeys as re-registered), so the
 * line shows — or goes — right after the save. «По умолчанию» refused because the other row holds
 * this one's default says so on the same line (`app.hotkeyDuplicate`), until anything changes.
 * «По умолчанию» (ghost, the quiet way back) sits at the right end of that line, under the key button, whenever the binding is not the
 * default one — off included — and not while a capture runs. It cannot share the row's first line:
 * at the window's 340 px minimum the label, the key button and it need ≈ 400 px of 266.
 * The line comes and goes under the button, so the button itself never moves under the pointer.
 *
 * Keyboard: the key button is one control; focus stays on it through a capture and after it, and on
 * it again after «По умолчанию» goes. Its accessible name is the row's label and what it shows
 * («Прервать сеанс Ctrl+Alt+Backspace»), described by the line under it. The window has no live-region
 * primitive yet (design-guard: no hand-made `aria-live`), so a refusal is heard as the button's
 * description, not announced the moment it appears.
 */
export function HotkeysSettings() {
  const t = useT();
  const titleId = useId();
  const [hotkeys, setHotkeys] = useState<HotkeysDto | null>(null);
  /** The row recording a combination, if any: one at a time. */
  const [capturing, setCapturing] = useState<HotkeyAction | null>(null);

  useEffect(() => {
    let cancelled = false;
    getHotkeys()
      .then((dto) => {
        if (cancelled) return;
        setHotkeys(dto);
        // biome-ignore lint/suspicious/noConsole: once per opening of Settings
        console.debug(
          `[hotkeys] read: end_session ${describe(dto.end_session)}, pause ${describe(dto.pause)}`,
        );
      })
      .catch((e: unknown) => console.warn(`[ipc] get_hotkeys failed: ${String(e)}`));
    return () => {
      cancelled = true;
    };
  }, []);

  useCaptureSync(capturing !== null, setHotkeys);

  return (
    <section aria-labelledby={titleId}>
      <h2 id={titleId} className="mb-2 px-1 text-body font-semibold text-muted">
        {t("app.sectionHotkeys")}
      </h2>
      <Card>
        {/* What sets these apart from a window's shortcuts, right under the heading it continues. */}
        <Row density="option">
          <p className="text-balance text-hint text-muted">{t("app.hotkeysAbout")}</p>
        </Row>
        {ACTIONS.map((action) => (
          <HotkeyRow
            key={action}
            action={action}
            hotkey={hotkeys?.[action] ?? null}
            capturing={capturing === action}
            // Only this row's own capture ends with its "off": a late answer of a row that has
            // already let go does not end the other row's.
            onCapture={(on) =>
              setCapturing((current) => (on ? action : current === action ? null : current))
            }
            onChanged={setHotkeys}
          />
        ))}
      </Card>
    </section>
  );
}

/** A row's state for the log: whether it is set and registered, never the keys themselves. */
function describe(h: HotkeyDto): string {
  return `${h.state}${h.is_default ? ", default" : ", changed"}`;
}

/**
 * Tell the app when a capture starts and ends — only when that changes, one call at a time and in
 * order: moving from one row's capture to the other's is "off" then "on", and two calls racing
 * could land the other way round and leave the registrations lifted. Off again on the way out of
 * Settings.
 */
function useCaptureSync(active: boolean, onAnswer: (dto: HotkeysDto) => void) {
  const queue = useRef<Promise<void>>(Promise.resolve());
  const sent = useRef(false);
  const answer = useRef(onAnswer);
  answer.current = onAnswer;
  const send = useRef((on: boolean, why: string) => {
    if (sent.current === on) return;
    sent.current = on;
    // biome-ignore lint/suspicious/noConsole: once per capture start and end
    console.debug(`[hotkeys] capture ${on ? "on" : "off"} (${why}): hotkey_capture(${on})`);
    queue.current = queue.current.then(() =>
      hotkeyCapture(on).then(
        (dto) => {
          // "Off" answers what Windows took back: after `set_hotkey`'s answer, so it wins — a
          // recorded combination Windows refused shows «Сочетание уже используется» now.
          if (dto === null) return;
          // biome-ignore lint/suspicious/noConsole: once per capture start and end
          console.debug(
            `[hotkeys] capture ${on ? "on" : "off"} answered: end_session ${describe(dto.end_session)}, pause ${describe(dto.pause)}`,
          );
          answer.current(dto);
        },
        (e: unknown) => console.warn(`[ipc] hotkey_capture(${on}) failed: ${String(e)}`),
      ),
    );
  }).current;

  useEffect(() => {
    send(active, active ? "a row records" : "no row records");
  }, [active, send]);

  // Settings closed (or the window reloaded) mid-capture: the registrations come back.
  useEffect(() => () => send(false, "settings closed"), [send]);
}

/** Why a row's line is red: a refused combination (this capture), or Windows' refusal. */
type Refusal = SetHotkeyError | "in_use";

/**
 * The red line's reason: while recording, this capture's refusal only; otherwise a refused «По
 * умолчанию», else Windows' refusal of the stored combination.
 */
function rowRefusal(
  capturing: boolean,
  refused: SetHotkeyError | null,
  resetRefused: SetHotkeyError | null,
  hotkey: HotkeyDto | null,
): Refusal | null {
  if (capturing) return refused;
  return resetRefused ?? (hotkey?.state === "in_use" ? "in_use" : null);
}

/** The red line's words; `duplicate` names the other row by its label, word for word. */
function refusalText(
  t: ReturnType<typeof useT>,
  action: HotkeyAction,
  r: Refusal | null,
): string | null {
  switch (r) {
    case null:
      return null;
    case "in_use":
      return t("app.hotkeyInUse");
    case "duplicate":
      return t("app.hotkeyDuplicate", {
        action: t(ROW_LABEL[action === "end_session" ? "pause" : "end_session"]),
      });
    // `unknown_key`: a key with no Windows virtual key — to the owner, the same advice.
    case "needs_modifier":
    case "unknown_key":
      return t("app.hotkeyNeedsModifier");
  }
}

function HotkeyRow({
  action,
  hotkey,
  capturing,
  onCapture,
  onChanged,
}: {
  action: HotkeyAction;
  /** Null until `get_hotkeys` answers: the button stands empty and disabled, in its place. */
  hotkey: HotkeyDto | null;
  capturing: boolean;
  onCapture: (on: boolean) => void;
  onChanged: (dto: HotkeysDto) => void;
}) {
  const t = useT();
  const labelId = useId();
  const buttonId = useId();
  const lineId = useId();
  const keyRef = useRef<HTMLButtonElement>(null);
  /** `set_hotkey` in flight: keys are dropped until it answers. */
  const [sending, setSending] = useState(false);
  /** `reset_hotkey` in flight: a second press is dropped. */
  const [resetting, setResetting] = useState(false);
  /** This capture's refusal, shown until the next try or the capture's end. */
  const [refused, setRefused] = useState<SetHotkeyError | null>(null);
  /** «По умолчанию» refused (`duplicate`: the other row holds the default), until anything changes. */
  const [resetRefused, setResetRefused] = useState<SetHotkeyError | null>(null);

  // Any new answer about the hotkeys — this row's or the other's — makes that refusal stale.
  // biome-ignore lint/correctness/useExhaustiveDependencies: cleared by a change of `hotkey` itself
  useEffect(() => setResetRefused(null), [hotkey]);

  const end = (why: string) => {
    if (!capturing) return;
    setRefused(null);
    onCapture(false);
    // biome-ignore lint/suspicious/noConsole: once per capture
    console.debug(`[hotkeys] ${action}: capture ended (${why})`);
  };

  // The app restores its registrations after 60 s by itself; the window stops waiting then too.
  // biome-ignore lint/correctness/useExhaustiveDependencies: restarted only by the capture itself
  useEffect(() => {
    if (!capturing) return;
    const timer = window.setTimeout(
      () => end(`no combination within ${CAPTURE_MS} ms`),
      CAPTURE_MS,
    );
    return () => window.clearTimeout(timer);
  }, [capturing]);

  const apply = (combo: KeyComboDto | null) => {
    setSending(true);
    const what = combo === null ? "clear (Backspace)" : "a combination";
    setHotkey(action, combo)
      .then(
        (dto) => {
          onChanged(dto);
          // biome-ignore lint/suspicious/noConsole: once per recorded combination
          console.debug(`[hotkeys] ${action}: ${what} saved → ${describe(dto[action])}`);
          end(combo === null ? "cleared" : "recorded");
        },
        (e: unknown) => {
          const code = setHotkeyError(e);
          if (code === null) {
            // Not a refusal of the combination: the call itself failed. Stop waiting; Rust's log
            // has the rest.
            console.warn(`[ipc] set_hotkey(${action}, ${what}) failed: ${String(e)}`);
            end("set_hotkey failed");
            return;
          }
          // biome-ignore lint/suspicious/noConsole: once per refused combination
          console.debug(`[hotkeys] ${action}: ${what} refused (${code}); still waiting`);
          setRefused(code);
        },
      )
      .finally(() => setSending(false));
  };

  const onKeyDown = (e: KeyboardEvent<HTMLButtonElement>) => {
    if (!capturing) return;
    // The capture owns every key: none activates the button (Enter, Space), moves focus (Tab) or
    // reaches anything around it.
    e.preventDefault();
    e.stopPropagation();
    if (sending) return;
    const outcome = keyOutcome(e);
    switch (outcome.kind) {
      case "wait":
        return;
      case "cancel":
        end("Escape: the old combination stays");
        return;
      case "clear":
        apply(null);
        return;
      case "send":
        apply(outcome.combo);
        return;
    }
  };

  const onClick = (e: MouseEvent<HTMLButtonElement>) => {
    if (!capturing) {
      setRefused(null);
      setResetRefused(null);
      onCapture(true);
      // biome-ignore lint/suspicious/noConsole: once per capture
      console.debug(
        `[hotkeys] ${action}: capture started (was ${hotkey ? describe(hotkey) : "?"})`,
      );
      return;
    }
    // A click from the keyboard (detail 0) is a key the capture already took; a second click
    // with the mouse is a way out, like Esc.
    if (e.detail !== 0) end("the button clicked again");
  };

  const reset = () => {
    if (resetting) return;
    setResetting(true);
    // biome-ignore lint/suspicious/noConsole: once per press
    console.debug(`[hotkeys] ${action}: «По умолчанию» pressed`);
    resetHotkey(action)
      .then(
        (dto) => {
          onChanged(dto);
          // biome-ignore lint/suspicious/noConsole: once per reset
          console.debug(`[hotkeys] ${action}: reset saved → ${describe(dto[action])}`);
          // «По умолчанию» goes with a default binding: focus to the key button, not the page.
          window.requestAnimationFrame(() => keyRef.current?.focus());
        },
        (e: unknown) => {
          const code = setHotkeyError(e);
          if (code === null) {
            console.warn(`[ipc] reset_hotkey(${action}) failed: ${String(e)}`);
            return;
          }
          // `duplicate`: the other row holds this one's default — said on the red line.
          // biome-ignore lint/suspicious/noConsole: once per refused reset
          console.debug(`[hotkeys] ${action}: reset refused (${code})`);
          setResetRefused(code);
        },
      )
      .finally(() => setResetting(false));
  };

  const refusal = rowRefusal(capturing, refused, resetRefused, hotkey);
  const line =
    capturing && refusal === null ? t("app.hotkeyCaptureHint") : refusalText(t, action, refusal);
  const showReset = hotkey !== null && !hotkey.is_default && !capturing;

  // The red line, said once each time it appears or changes, with why.
  const saidRefusal = useRef<Refusal | null>(null);
  useEffect(() => {
    if (saidRefusal.current === refusal) return;
    saidRefusal.current = refusal;
    // biome-ignore lint/suspicious/noConsole: once per line shown
    if (refusal !== null) console.debug(`[hotkeys] ${action}: red line under the row (${refusal})`);
  }, [refusal, action]);

  return (
    <Row density="setting" className="flex-col items-stretch justify-center gap-1">
      <div className="flex items-center justify-between gap-3">
        <p id={labelId} className="min-w-0 text-body text-ink">
          {t(ROW_LABEL[action])}
        </p>
        <Button
          ref={keyRef}
          id={buttonId}
          size="sm"
          className={cn(KEY, "shrink-0")}
          aria-labelledby={`${labelId} ${buttonId}`}
          aria-describedby={line !== null ? lineId : undefined}
          disabled={hotkey === null}
          aria-disabled={sending || undefined}
          onClick={onClick}
          onKeyDown={onKeyDown}
          onBlur={() => end("focus left the button")}
        >
          {hotkey === null
            ? null
            : capturing
              ? t("app.hotkeyCapture")
              : (hotkey.label ?? t("app.hotkeyNone"))}
        </Button>
      </div>
      {line !== null || showReset ? (
        <div className="flex items-center gap-2">
          <p
            id={lineId}
            className={cn(
              "min-w-0 flex-1 text-hint",
              refusal !== null ? "text-danger" : "text-muted",
            )}
          >
            {line}
          </p>
          {showReset ? (
            <Button
              variant="ghost"
              size="sm"
              className="shrink-0"
              aria-disabled={resetting || undefined}
              onClick={reset}
            >
              {t("app.hotkeyReset")}
            </Button>
          ) : null}
        </div>
      ) : null}
    </Row>
  );
}
