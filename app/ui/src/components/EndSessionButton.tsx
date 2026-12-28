import { ScreenShareOff } from "lucide-react";
import { type RefObject, useEffect, useRef, useState } from "react";

import { useT } from "../i18n";
import { endSessions } from "../tauri";
import { Button } from "./ui/button";

/**
 * «Прервать сеанс» in the hero, under the status line (who is in control, their handle, for how
 * long) — the action on the people that line names. Mounted by the main view only while someone is
 * connected or connecting — on a paused PC too, where it is the owner's own device: ended here, that
 * device cannot come back until «Возобновить».
 *
 * The sessions end and the way in stays open: the guest may connect again, the viewer reads «Сеанс
 * прерван владельцем». A normal action, so the kit's `secondary`, not the kill switch's danger
 * escalation; `sm`, the kit's size for an action that is not a dialog's or the window's main one.
 * No confirmation: nothing is closed and the guest can come back, while a question would slow the
 * one press it is for. A press while `end_sessions` is in flight is dropped; either way the status
 * is re-read, so the button goes with the sessions, or stays if they did not end.
 *
 * When it goes with focus on it (removing a focused element sends focus to the page, with no blur),
 * focus moves to `focusAfter` — the footer's kill switch, which then still stands in its place.
 */
export function EndSessionButton({
  onChanged,
  focusAfter,
}: {
  /** Re-read the status now, rather than at the next poll. */
  onChanged: () => void;
  focusAfter: RefObject<HTMLButtonElement | null>;
}) {
  const t = useT();
  /** `end_sessions` in flight: a second press is dropped. */
  const [ending, setEnding] = useState(false);
  const focused = useRef(false);

  useEffect(
    () => () => {
      if (!focused.current) return;
      focused.current = false;
      // After the frame that removed it: the footer's button is in place by then.
      window.requestAnimationFrame(() => focusAfter.current?.focus());
      // biome-ignore lint/suspicious/noConsole: once per end of sessions, with where focus went
      console.debug("[hero] «Прервать сеанс» gone with focus on it: focus to the kill switch");
    },
    [focusAfter],
  );

  const press = () => {
    if (ending) {
      // biome-ignore lint/suspicious/noConsole: once per dropped press
      console.debug("[hero] «Прервать сеанс» pressed while end_sessions is in flight: dropped");
      return;
    }
    setEnding(true);
    // biome-ignore lint/suspicious/noConsole: once per press
    console.debug("[hero] «Прервать сеанс» pressed: end_sessions");
    // Rust logs the command itself when it arrives.
    endSessions()
      .catch((e: unknown) => console.warn(`[ipc] end_sessions failed: ${String(e)}`))
      .finally(() => {
        setEnding(false);
        onChanged();
      });
  };

  return (
    <Button
      size="sm"
      aria-disabled={ending || undefined}
      onFocus={() => {
        focused.current = true;
      }}
      onBlur={() => {
        focused.current = false;
      }}
      onClick={press}
    >
      <ScreenShareOff aria-hidden="true" />
      {t("app.endSession")}
    </Button>
  );
}
