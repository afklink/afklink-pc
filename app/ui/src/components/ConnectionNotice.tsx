import type { TranslationKey } from "@afklink/i18n/pc";
import { CloudOff, TriangleAlert } from "lucide-react";
import { useEffect, useRef, useState } from "react";

import { useT } from "../i18n";
import { type Refusal, retryConnection, type StatusDto, type WayHint } from "../tauri";
import { Button } from "./ui/button";
import { Toast, type ToastSpec, ToastViewport } from "./ui/toast";

/**
 * What the window says when the backend refuses this agent, two or three words each (`REFUSAL_HINT`
 * goes under them) — in this toast and in the zone under the hero while the access list has not come
 * (`App`'s `BottomZone`).
 */
export const REFUSAL_TEXT: Record<Refusal, TranslationKey> = {
  replaced: "app.statusReplaced",
  outdated: "connection.outdated",
  // `device_blocked`: an admin blocked this PC (the invite-only beta). The viewer's words for it.
  blocked: "app.statusDeviceBlocked",
  fatal: "app.statusRefused",
};

/**
 * The small line under a refusal's words, in the toast and in the zone alike. Only `replaced` has
 * one: its two words do not say what is running, and closing that copy is the person's to do.
 */
export const REFUSAL_HINT: Partial<Record<Refusal, TranslationKey>> = {
  replaced: "app.statusReplacedAbout",
};

/** What keeps people out of this PC, and under it what to do about it. */
export const WAY_HINT_TEXT: Record<WayHint, { text: TranslationKey; hint: TranslationKey }> = {
  vpn: { text: "app.statusVpn", hint: "app.statusVpnAbout" },
  pc_network: { text: "app.statusPcNetwork", hint: "app.statusPcNetworkAbout" },
};

/** What the toast says: one thing at a time. */
export type Notice =
  | { says: "refusal"; refusal: Refusal }
  | { says: "offline" }
  | { says: "unsaved" }
  | { says: "way"; hint: WayHint };

type NoticeStatus = Pick<StatusDto, "refusal" | "offline" | "settings_unsaved" | "way_hint">;

/**
 * Which of them wins on the main view, or null: a refusal, settings not on the disk yet — the pause
 * is pressed here, and a missing link is said under the monitor as well — no link, then what keeps
 * people out. A refusal the zone is showing leaves no toast at all.
 */
export function noticeOf(
  { refusal, offline, settings_unsaved, way_hint }: NoticeStatus,
  refusalInZone: boolean,
): Notice | null {
  if (refusal !== null) return refusalInZone ? null : { says: "refusal", refusal };
  if (settings_unsaved) return { says: "unsaved" };
  if (offline) return { says: "offline" };
  return way_hint ? { says: "way", hint: way_hint } : null;
}

/** The line under the toast's words, or undefined. The hero makes room by it (`StatusHero`). */
export function noticeHint(
  status: NoticeStatus,
  refusalInZone: boolean,
): TranslationKey | undefined {
  const notice = noticeOf(status, refusalInZone);
  switch (notice?.says) {
    case "refusal":
      return REFUSAL_HINT[notice.refusal];
    case "unsaved":
      return "app.statusUnsavedAbout";
    case "way":
      return WAY_HINT_TEXT[notice.hint].hint;
    default:
      return undefined;
  }
}

/**
 * What a press here can do about a refusal, in this toast and in the zone alike: `retry` —
 * «Повторить» here, «Переподключиться» there; `update` — «Обновить», which only opens «Обновления» in
 * Settings (`outdated`: no retry brings back a build the server does not speak to); null — nothing
 * (`blocked`: only an admin lifts the block). The agent's slow retry runs all the same.
 */
export function refusalAction(refusal: Refusal): "retry" | "update" | null {
  switch (refusal) {
    case "outdated":
      return "update";
    case "blocked":
      return null;
    default:
      return "retry";
  }
}

/**
 * How long Retry stays dead after its command has answered: longer than a double click and than
 * the toast's exit animation (160 ms), short enough that a Retry that changed nothing is pressable
 * again at once.
 */
const PRESS_HOLD_MS = 500;

/**
 * The connection toast: nothing while connected, "no connection" once the agent has been
 * reconnecting for a while, and — while the backend refuses this agent — why, with Retry, or with
 * «Обновить» for `outdated`, which only an update fixes (nothing for `blocked`: only an admin lifts
 * the block, and the agent's slow retry finds that by itself — `refusalAction`). Each
 * stays for as long as its condition lasts and leaves when it ends; none times out, since each is
 * still true while shown. Server trouble only: the kill switch's pause is not a condition of the
 * link but a mode the owner chose, and lives where it was chosen — the footer turns into
 * «Возобновить» and the hero says «На паузе» (`KillBar`, `StatusHero`).
 *
 * "A while" is Rust's call (`StatusDto.offline`: three seconds down without a break, counted from
 * the launch too), the same that turns the hero's «Готов к подключению» into «Нет связи» and the
 * tray's with it — so the toast and the caption change on one poll, and neither flickers at a
 * launch or a reconnect. A refusal is not delayed: it will not clear on its own.
 *
 * Retry is the only way back after `replaced` short of restarting the app: the agent does not
 * retry by itself then, or two agents with one identity would take the connection from each other
 * forever. After any other refusal it retries every 15 minutes, and Retry connects now. The code and
 * the backend's detail are in the log only, as are the agent's connects and disconnects.
 *
 * A refusal while who has access is not known at all (no list from the server this run, no cached
 * one, not a new device) is said by the zone under the hero instead — why, and «Переподключиться»
 * where it helps (`App`'s `BottomZone`, Rust's zone `refused`) — so the toast stands down then
 * (`refusalInZone`), rather than say it twice with two buttons (the owner's call). Once the list is
 * known, from wherever, the zone shows it, and a refusal is the toast's again.
 *
 * Without a refusal: settings that are not on the disk yet (`StatusDto.settings_unsaved`), before
 * «Нет связи»; with the link up, why nobody could reach this PC (`StatusDto.way_hint`). Each of the
 * two has a line under it and no press. The agent takes them back.
 *
 * The screens behind the main view, where settings are changed, show the unsaved one alone, whatever
 * the link is (`UnsavedNotice`).
 */
export function ConnectionNotice({
  offline,
  refusal,
  unsaved,
  fullDrive,
  wayHint,
  refusalInZone,
  onRetried,
  onUpdate,
  className,
}: {
  /** The link has been down long enough to say so (`StatusDto.offline`). */
  offline: boolean;
  refusal: Refusal | null;
  /** A changed setting is only in memory (`StatusDto.settings_unsaved`). */
  unsaved: boolean;
  /** The drive that has no room for it (`StatusDto.settings_full_drive`). */
  fullDrive: string | null;
  /** Why nobody could reach this PC (`StatusDto.way_hint`). */
  wayHint: WayHint | null;
  /** The zone under the hero is showing this refusal: no toast for it. */
  refusalInZone: boolean;
  /** Re-read the status after Retry rather than waiting for the next poll. */
  onRetried: () => void;
  /** «Обновить»: Settings at «Обновления». */
  onUpdate: () => void;
  /** Where the toast sits (`ToastViewport`). */
  className?: string | undefined;
}) {
  const t = useT();
  const standDown = refusal !== null && refusalInZone;
  // Said once each time the toast stands down, with why.
  const stoodDown = useRef(false);
  useEffect(() => {
    if (standDown && !stoodDown.current) {
      // biome-ignore lint/suspicious/noConsole: once per stand-down, the reason for a missing toast
      console.info(
        `[status] connection toast hidden: the zone under the hero shows the refusal (${refusal}) — who has access is not known yet`,
      );
    }
    stoodDown.current = standDown;
  }, [standDown, refusal]);
  // Retry in flight: a second press is dropped rather than sent twice. A ref, not state, for the
  // guard itself: a leaving toast keeps showing the action it was built with, and that button's
  // handler would read a stale `pending`.
  const inFlight = useRef(false);
  const [pending, setPending] = useState(false);

  const retry = () => {
    if (inFlight.current) return;
    inFlight.current = true;
    setPending(true);
    // Either way the status is re-read, so the toast shows what is actually in effect. A failure
    // (no bridge in `vite dev`, a broken IPC contract) leaves the toast as it is; Rust logs the
    // command itself when it arrives.
    retryConnection()
      .catch((e: unknown) => console.warn(`[ipc] retry_connection failed: ${String(e)}`))
      .finally(() => {
        onRetried();
        // Held a moment past the answer: the toast leaves only once the re-read status is in, and
        // its exit animation keeps the button under the cursor, where the second press of a double
        // click would send the command again.
        window.setTimeout(() => {
          inFlight.current = false;
          setPending(false);
        }, PRESS_HOLD_MS);
      });
  };

  // Amber belongs to the pairing request's countdown alone: a link that is down is an Ash mark (it
  // heals by itself), a refusal a Cut one (it waits for the owner).
  const notice = noticeOf(
    { refusal, offline, settings_unsaved: unsaved, way_hint: wayHint },
    refusalInZone,
  );
  let toast: ToastSpec | null = null;
  if (notice?.says === "refusal") {
    const action = refusalAction(notice.refusal);
    const hint = REFUSAL_HINT[notice.refusal];
    toast = {
      id: notice.refusal,
      icon: <TriangleAlert className="text-danger" />,
      text: t(REFUSAL_TEXT[notice.refusal]),
      hint: hint && t(hint),
      // Words alone on the buttons: with an icon in «Повторить» the refusal's own words are cut in
      // the 340 px window. «Обновить» for `outdated`: the server does not speak this build's
      // protocol, and only an update brings it back (the agent still tries every 15 minutes, for a
      // server rollback). No button for `blocked`: an admin blocked this PC, and a retry cannot
      // help — the agent's own every 15 minutes sees the block lifted.
      action:
        action === "retry" ? (
          <Button size="sm" aria-disabled={pending || undefined} onClick={retry}>
            {t("common.retry")}
          </Button>
        ) : action === "update" ? (
          <Button size="sm" onClick={onUpdate}>
            {t("app.outdatedUpdate")}
          </Button>
        ) : undefined,
    };
  } else if (notice?.says === "offline") {
    toast = {
      id: "offline",
      icon: <CloudOff className="text-muted" />,
      text: t("app.statusDisconnected"),
    };
  } else if (notice?.says === "unsaved") {
    toast = unsavedToast(t, fullDrive);
  } else if (notice?.says === "way") {
    toast = {
      id: notice.hint,
      icon: <TriangleAlert className="text-muted" />,
      text: t(WAY_HINT_TEXT[notice.hint].text),
      hint: t(WAY_HINT_TEXT[notice.hint].hint),
    };
  }

  return (
    <ToastViewport className={className}>
      <Toast toast={toast} />
    </ToastViewport>
  );
}

/**
 * Settings not on the disk yet, on the main view and on the screens behind it alike. Under it what to
 * do when that is known for certain, a full drive; otherwise what a restart would cost.
 */
function unsavedToast(t: ReturnType<typeof useT>, fullDrive: string | null): ToastSpec {
  return {
    id: "unsaved",
    icon: <TriangleAlert className="text-muted" />,
    text: t("app.statusUnsaved"),
    hint: fullDrive
      ? t("app.statusUnsavedFull", { drive: fullDrive })
      : t("app.statusUnsavedAbout"),
  };
}

/**
 * That toast on a screen behind the main view: a row between the top row and the scrolling content,
 * as wide as the content, and no room at all while there is nothing to say.
 */
export function UnsavedNotice({
  unsaved,
  fullDrive,
}: {
  unsaved: boolean;
  fullDrive: string | null;
}) {
  const t = useT();
  return (
    <ToastViewport className="shrink-0 px-5 not-empty:pb-3">
      <Toast toast={unsaved ? unsavedToast(t, fullDrive) : null} />
    </ToastViewport>
  );
}
