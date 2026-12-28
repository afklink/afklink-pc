import type { TranslationKey } from "@afklink/i18n/pc";
import { useEffect, useRef, useState } from "react";

import { useT } from "../i18n";
import type { StatusDto, TrustedDto } from "../tauri";
import { accessResetQuestion, onPairingWindowClosed, resetAccess } from "../tauri";
import { Question } from "./TrustedDevices";
import { Button } from "./ui/button";
import { Card } from "./ui/card";

/** Tell Rust that no question is on screen: this window takes the sessions' input again. */
export function closeResetQuestion(why: string): void {
  // biome-ignore lint/suspicious/noConsole: once per question, and once per page load
  console.debug(`[access] reset question closed: ${why}`);
  accessResetQuestion(false).catch((e) => console.warn(`[ipc] question not closed: ${String(e)}`));
}

/** `opening`: Rust has not said yes, nothing is drawn; `sending`: pressed, Rust has not answered. */
type Phase = "idle" | "opening" | "asking" | "sending" | "refused";

/**
 * The question before the reset, drawn only once Rust has said yes: from then on no session's input
 * reaches this window, and what was queued before is dropped. Every end but the press tells Rust;
 * a press and a refusal leave it closed there already.
 */
export function useResetQuestion(onChanged: () => void) {
  const [phase, setPhase] = useState<Phase>("idle");
  /** The phase as the next press or answer finds it, before a render. */
  const now = useRef<Phase>("idle");
  const to = (next: Phase, why: string) => {
    // biome-ignore lint/suspicious/noConsole: once per step of the question
    console.debug(`[access] reset question: ${now.current} → ${next} (${why})`);
    now.current = next;
    setPhase(next);
  };
  const refused = (e: unknown) => {
    console.warn(`[ipc] access reset refused while ${now.current}: ${String(e)}`);
    to("refused", "Rust said no");
  };
  const open = () => {
    if (now.current !== "idle" && now.current !== "refused") return;
    to("opening", "pressed");
    // A yes after the question was given up draws nothing: Rust was told already.
    accessResetQuestion(true).then(() => now.current === "opening" && to("asking", "yes"), refused);
  };
  const onCancel = (why: string) => {
    if (now.current !== "opening" && now.current !== "asking") return;
    to("idle", why);
    closeResetQuestion(why);
  };
  const onConfirm = () => {
    if (now.current !== "asking") return;
    to("sending", "«Сбросить»");
    resetAccess()
      .then(() => to("idle", "Rust took it"), refused)
      .finally(onChanged);
  };
  // biome-ignore lint/correctness/useExhaustiveDependencies: the wait is the drawn question's alone
  useEffect(() => {
    if (phase !== "asking") return;
    const timer = setTimeout(() => onCancel("no answer in 2 minutes"), 120_000);
    return () => clearTimeout(timer);
  }, [phase]);
  // biome-ignore lint/correctness/useExhaustiveDependencies: for the block's life
  useEffect(() => {
    // A failure to follow the event is said by `App`, which follows it too.
    const off = onPairingWindowClosed(() => onCancel("the window was closed")).catch(() => null);
    return () => {
      onCancel("the block is gone");
      void off.then((unlisten) => unlisten?.());
    };
  }, []);
  const ask = { sending: phase === "sending", failure: null, locked: false, onCancel, onConfirm };
  return { phase, open, ask: phase === "asking" || phase === "sending" ? ask : null };
}

/** The line under the button and its colour, or null. */
export function resetNote(status: StatusDto, refused: boolean): [TranslationKey, string] | null {
  if (status.access_reset === "busy") return ["app.accessResetBusy", "text-muted"];
  if (!status.connected) return ["app.statusDisconnected", "text-muted"];
  if (refused || status.access_reset === "failed") return ["app.accessResetFailed", "text-danger"];
  return status.access_reset === "half" ? ["app.accessResetHalf", "text-attention"] : null;
}

/**
 * «Сбросить доступ к этому ПК»: the last block of «Доступ», a plate of its own under «Начать
 * привязку». How a reset goes is the status's word (`access_reset`), never the press's.
 */
export function AccessReset(props: {
  status: StatusDto;
  trusted: TrustedDto | null;
  onChanged: () => void;
}) {
  const t = useT();
  const { phase, open, ask } = useResetQuestion(props.onChanged);
  const note = resetNote(props.status, phase === "refused");
  const held = !props.status.connected || props.status.access_reset === "busy";
  const owner = props.status.bindings.some((b) => b.role === "owner");
  return (
    <Card className="mt-6 shrink-0 px-4 py-3.5">
      <p className="text-body text-ink">{t("app.accessResetLabel")}</p>
      <p className="mt-0.5 mb-3 text-balance text-hint text-muted">{t("app.accessResetAbout")}</p>
      <Button size="sm" variant="danger" aria-haspopup="dialog" disabled={held} onClick={open}>
        {t("app.accessResetButton")}
      </Button>
      {note ? <p className={`mt-2 text-balance text-hint ${note[1]}`}>{t(note[0])}</p> : null}
      {ask ? (
        <Question
          title={t("app.accessResetTitle")}
          lines={[
            t(owner ? "app.accessResetNote" : "app.accessResetNoteNoOwner"),
            ...(props.trusted?.parties?.length ? [t("app.accessResetParty")] : []),
            t("app.accessResetKeeps"),
            ...(owner ? [t("app.accessResetOwnerNote")] : []),
          ]}
          action={t("app.accessResetAction")}
          actionVariant="destructive"
          hold={props.status.connected ? null : t("app.statusDisconnected")}
          {...ask}
        />
      ) : null}
    </Card>
  );
}
