import type { TranslationKey } from "@afklink/i18n/pc";
import { Plus, X } from "lucide-react";
import { type ComponentProps, useId, useRef, useState } from "react";
import { useT } from "../i18n";
import {
  applyFoundLaunch,
  chooseGameLaunch,
  editGame,
  type GameEdit,
  type GameEntryDto,
  type GameOnlyDto,
  type GameRule,
  type GameWindowDto,
  pickGameLauncher,
  setGameRule,
  updateGameHelper,
} from "../tauri";
import {
  type HelperActions,
  type HelperError,
  type HelperLine,
  HelperLines,
  HelperNote,
  helperStatus,
} from "./GameOnlySettings";
import { WindowPicker } from "./GamePicker";
import { addWindowCap, type GamePageOpen, helperOf, settle } from "./GamesSettings";
import { Button } from "./ui/button";
import { Card, Row } from "./ui/card";
import { Dialog } from "./ui/dialog";
import { Input, Label } from "./ui/input";
import { MiddleEllipsis } from "./ui/middle-ellipsis";
import { Select } from "./ui/select";

/** `PLACE_LIMITS.nameMax` in `@afklink/protocol`: UTF-16 code units, as `maxLength` counts. */
export const PLACE_NAME_MAX = 20;

/**
 * A name edited in place: saved when the field loses focus — Enter leaves it — never per keystroke;
 * Escape puts the saved one back. The field holds what is typed (no state of its own): the caller
 * keys it on the saved name, so a saved change shows what Rust kept (trimmed; blank is none, the
 * placeholder).
 */
export function NameInput({
  stored,
  onCommit,
  ...props
}: Omit<ComponentProps<"input">, "defaultValue" | "onBlur" | "onKeyDown" | "onChange"> & {
  /** The saved name; null: none (the placeholder shows). */
  stored: string | null;
  onCommit: (name: string) => void;
}) {
  const saved = stored ?? "";
  return (
    <Input
      autoComplete="off"
      spellCheck={false}
      maxLength={PLACE_NAME_MAX}
      {...props}
      defaultValue={saved}
      onBlur={(e) => {
        // Blank is no name (Rust trims): the field shows the placeholder again.
        if (e.currentTarget.value.trim() === "") e.currentTarget.value = "";
        if (e.currentTarget.value !== saved) onCommit(e.currentTarget.value);
      }}
      onKeyDown={(e) => {
        if (e.key === "Enter") e.currentTarget.blur();
        else if (e.key === "Escape") e.currentTarget.value = saved;
      }}
    />
  );
}

/**
 * Which picker is open: the game's program, or its launcher's window — `refusal`: why the window
 * picked last was refused, in the hint's place.
 */
type Picking = { launcher: false } | { launcher: true; refusal: TranslationKey | null };

/** The picker's words for a launcher window Rust refused (`pickGameLauncher`). */
const PICK_REFUSALS: Record<string, TranslationKey> = {
  launcher_game: "app.launcherPickGame",
  launcher_system: "app.launcherPickSystem",
};

/**
 * The lines under «Если окно закрыто», by the game's rule, and the red ones under them: the
 * helper's (`helperStatus`) with the launch exe's file line, or the launcher's and its warning;
 * nothing for «Ничего не делать». A change in flight is one line, «Ждём Windows…»; the last
 * change's failure goes under all.
 */
function ruleLines(
  t: ReturnType<typeof useT>,
  dto: GameOnlyDto,
  game: GameEntryDto,
  busy: boolean,
  error: HelperError,
  actions: HelperActions,
): { lines: HelperLine[]; errors: string[]; note?: string } {
  const failure =
    error === "not_found"
      ? t("app.gameHelperNotFound")
      : error === "failed"
        ? t("app.gameHelperFailed")
        : null;
  const failed = failure === null ? [] : [failure];
  if (busy) {
    return {
      lines: [{ key: "waiting", text: t("app.gameHelperWaiting"), tone: "muted" }],
      errors: failed,
    };
  }
  if (game.rule === "none") return { lines: [], errors: failed };
  const status = helperStatus(t, helperOf(dto.helper, game), true, actions, game.rule);
  const errors = [...(status.gaveUp ? [t("app.gameHelperGaveUp")] : []), ...failed];
  return game.rule === "launcher"
    ? { lines: status.lines, errors, note: t("app.launcherWarning") }
    : { lines: status.lines, errors };
}

/**
 * A game's page, behind Settings: its program («Выбрать», the window picker), its name, its windows
 * — each name edited in place, a remove control each, «Добавить окно» — then «Если окно закрыто»
 * (`RuleRow`) with this game's lines, and «Убрать игру» — the only game as well: the page closes
 * back to Settings, which then shows the list with no game. The game is the one at `open.at`: a
 * change of its program may give it a fresh id, never another position. Every command's answer
 * comes back as `onOpen` at this position (`settle`: a refusal reads the state again, and
 * `in_list:<id>` opens that game's page).
 *
 * The removal is a helper change too: when no other game needs the helper, it goes with the game,
 * behind Windows' prompt; declined, a game whose rule needs the helper stays listed and its page
 * open. While a helper change runs (the prompt may wait for minutes) its lines say «Ждём Windows…»,
 * and the page's buttons wait, the way back too (`onBusy`): its late answer is this page's; the
 * names stay editable. The page's edits and helper changes go one at a time, each once the edits
 * before it answered, so they reach the config in the owner's order.
 *
 * A rule that needs what the game lacks asks for it first: «Запускать игру» without a launch exe
 * opens the Open dialog, «Открывать лаунчер» without a launcher the window picker as «Окно
 * лаунчера» (titled windows only); the choice saves the rule, a cancel leaves the saved one. What a
 * guest can do in a launcher (`app.launcherWarning`) stands there before the choice; the game's own
 * window and Windows' own are refused there with why in the hint's place; a store's
 * client asks first («Показывать гостям магазин?»: «Отмена», then «Показывать»).
 */
export function GamePage({
  open,
  onOpen,
  onClose,
  onBusy,
}: {
  open: GamePageOpen;
  onOpen: (open: GamePageOpen) => void;
  onClose: () => void;
  /** A helper change starts (`true`) or has answered (`false`): the way back waits meanwhile. */
  onBusy?: (busy: boolean) => void;
}) {
  const t = useT();
  const nameId = useId();
  const [picking, setPicking] = useState<Picking | null>(null);
  // A rule change in flight: the rule the select shows meanwhile.
  const [change, setChange] = useState<GameRule | null>(null);
  const [store, setStore] = useState<GameWindowDto | null>(null);
  const [error, setError] = useState<HelperError>(null);
  const edits = useRef<Promise<void>>(Promise.resolve());
  const { at, dto } = open;
  const games = dto.games ?? [];
  const game = games[at];
  const busy = change !== null;

  if (game === undefined) return null;

  const answer = (next: GameOnlyDto, listedAt: number | null) =>
    onOpen({ at: listedAt ?? at, dto: next });
  const edit = (e: GameEdit) => {
    const id = game.id;
    edits.current = edits.current
      .then(() => settle(`edit_game(${e.kind})`, editGame(id, e), answer))
      .catch((err: unknown) => {
        // biome-ignore lint/suspicious/noConsole: once per failed edit; the next one still goes
        console.debug(`[games] edit_game(${e.kind}) failed: ${String(err)}`);
      });
  };
  // A helper change: its lines say «Ждём Windows…» and its controls wait until it answers. A
  // refusal the page answers itself (`own`: true) is not a failure.
  const runHelper = (
    what: string,
    call: () => Promise<GameOnlyDto>,
    ruleTo: GameRule,
    own: (code: string) => boolean = () => false,
  ) => {
    setChange(ruleTo);
    setError(null);
    onBusy?.(true);
    // Behind the page's edits still in flight: a removal never overtakes a program change.
    const done = edits.current.then(call).catch((e: unknown) => {
      const code = String(e);
      if (!own(code) && !code.startsWith("in_list:") && code !== "refused") {
        setError(code === "not_found" ? "not_found" : "failed");
      }
      throw e;
    });
    void settle(`${what} for game ${at + 1}`, done, answer).finally(() => {
      setChange(null);
      onBusy?.(false);
    });
  };
  const pickLauncherWindow = () => setPicking({ launcher: true, refusal: null });
  // The window picked as the launcher: the game's own — the picker again with why; a store —
  // asked first.
  const pickLauncher = (w: GameWindowDto, confirmed: boolean) => {
    setPicking(null);
    setStore(null);
    runHelper(
      `pick_game_launcher(confirmed: ${confirmed})`,
      () => pickGameLauncher(game.id, w, confirmed),
      "launcher",
      (code) => {
        if (code === "launcher_store") setStore(w);
        else if (PICK_REFUSALS[code]) setPicking({ launcher: true, refusal: PICK_REFUSALS[code] });
        else return false;
        return true;
      },
    );
  };
  const chooseLaunch = () =>
    runHelper("choose_game_launch", () => chooseGameLaunch(game.id), "launch");
  const rule = change ?? game.rule;
  const chooseRule = (next: GameRule) => {
    if (next === rule) return;
    const asks =
      next === "launcher" && game.launcher === null
        ? "the window picker"
        : next === "launch" && game.launch_exe === null
          ? "the Open dialog"
          : null;
    // biome-ignore lint/suspicious/noConsole: once per choice, with what it does
    console.debug(
      `[games] game ${at + 1}: «Если окно закрыто» → ${next}${asks ? `: ${asks} first` : ""}`,
    );
    if (asks === "the window picker") pickLauncherWindow();
    else if (asks === "the Open dialog") chooseLaunch();
    else runHelper(`set_game_rule(${next})`, () => setGameRule(next, game.id), next);
  };
  const { lines, errors, note } = ruleLines(t, dto, game, busy, error, {
    confirm: () =>
      runHelper(`set_game_rule(${game.rule})`, () => setGameRule(game.rule, game.id), game.rule),
    choose: game.rule === "launcher" ? pickLauncherWindow : chooseLaunch,
    update: () => runHelper("update_game_helper", updateGameHelper, game.rule),
    apply: () => runHelper("apply_found_launch", applyFoundLaunch, game.rule),
  });
  const cap = addWindowCap(games);
  const only = game.windows.length <= 1;

  return (
    <div className="flex animate-fade-in flex-col gap-6 pb-2">
      <Card>
        <Row density="option" className="flex items-center justify-between gap-3">
          <div className="min-w-0">
            <p className="text-body text-ink">{t("app.gameOnlyGame")}</p>
            <p className="mt-0.5 truncate text-hint text-muted" translate="no">
              <MiddleEllipsis
                text={game.exe_name}
                title={game.exe_path}
                logAs="the game's exe on its page"
              />
            </p>
          </div>
          <Button size="sm" disabled={busy} onClick={() => setPicking({ launcher: false })}>
            {t("app.gameOnlyChoose")}
          </Button>
        </Row>
        <Row density="option">
          <Label htmlFor={nameId}>{t("app.gameName")}</Label>
          <NameInput
            key={`${game.id}:${game.name ?? ""}`}
            id={nameId}
            className="mt-2"
            stored={game.name}
            placeholder={t("app.gameNameDefault", { n: at + 1 })}
            onCommit={(name) => edit({ kind: "name", name })}
          />
        </Row>
        <Row density="option">
          <p className="text-body text-ink">{t("app.gameWindows")}</p>
          <p className="mt-0.5 text-balance text-hint text-muted">{t("app.gameWindowsAbout")}</p>
        </Row>
        {game.windows.map((w, i) => {
          const shown = t("app.gameWindowDefault", { n: i + 1 });
          const remove = t("app.gameWindowRemove", { name: w.name ?? shown });
          return (
            <Row key={`${w.id}:${w.name ?? ""}`} density="setting">
              <NameInput
                aria-label={shown}
                className="min-w-0"
                stored={w.name}
                placeholder={shown}
                onCommit={(name) => edit({ kind: "name_window", window: w.id, name })}
              />
              <Button
                variant="ghost"
                size="icon"
                aria-label={remove}
                title={remove}
                disabled={only || busy}
                onClick={() => edit({ kind: "remove_window", window: w.id })}
              >
                <X aria-hidden="true" />
              </Button>
            </Row>
          );
        })}
        <Row density="option">
          <Button
            variant="ghost"
            size="sm"
            disabled={cap !== null || busy}
            onClick={() => edit({ kind: "add_window" })}
          >
            <Plus aria-hidden="true" />
            {t("app.gameWindowAdd")}
          </Button>
          {cap ? <p className="mt-1 text-hint text-muted">{t(cap)}</p> : null}
        </Row>
        <RuleRow
          rule={rule}
          busy={busy}
          lines={lines}
          errors={errors}
          note={note}
          onChange={chooseRule}
        />
      </Card>
      <Button
        variant="destructive"
        size="sm"
        className="self-start"
        disabled={busy}
        onClick={() =>
          runHelper(
            "edit_game(remove)",
            () =>
              editGame(game.id, { kind: "remove" }).then((next) => {
                if (!next.games?.some((g) => g.id === game.id)) onClose();
                return next;
              }),
            game.rule,
          )
        }
      >
        {t("app.gameRemove")}
      </Button>
      {picking?.launcher === false ? (
        <WindowPicker
          onPick={(w) => {
            setPicking(null);
            edit({ kind: "program", exe_path: w.exe_path, window_class: w.window_class });
          }}
          onClose={() => setPicking(null)}
        />
      ) : null}
      {picking?.launcher === true ? (
        <WindowPicker
          title={t("app.launcherPickerTitle")}
          hint={t("app.launcherPickerHint")}
          refusal={picking.refusal === null ? null : t(picking.refusal)}
          note={<HelperNote text={t("app.launcherWarning")} />}
          titled
          onPick={(w) => pickLauncher(w, false)}
          onClose={() => setPicking(null)}
        />
      ) : null}
      {store ? (
        <StoreQuestion
          onConfirm={() => pickLauncher(store, true)}
          onCancel={() => setStore(null)}
        />
      ) : null}
    </div>
  );
}

function logDropped(rule: string) {
  // biome-ignore lint/suspicious/noConsole: once per dropped choice
  console.debug(`[games] «Если окно закрыто» → ${rule} dropped: a change is still running`);
}

/**
 * «Если окно закрыто»: the label, the kit's select of the three rules under it, «Когда на него
 * переключаются» under that, then the lines of the rule shown (`ruleLines`). The select waits while
 * a change runs (its choice dropped, said in the log).
 */
export function RuleRow({
  rule,
  busy,
  lines,
  errors,
  note,
  onChange,
}: {
  rule: GameRule;
  busy: boolean;
  lines: HelperLine[];
  errors: string[];
  note?: string | undefined;
  onChange: (rule: GameRule) => void;
}) {
  const t = useT();
  const selectId = useId();
  const labelId = useId();
  const lineId = useId();
  const options: { value: GameRule; label: string }[] = [
    { value: "none", label: t("app.gameRuleNone") },
    { value: "launch", label: t("app.gameRuleLaunch") },
    { value: "launcher", label: t("app.gameRuleLauncher") },
  ];
  return (
    <Row density="option">
      <Label id={labelId} htmlFor={selectId}>
        {t("app.gameRule")}
      </Label>
      <Select
        id={selectId}
        labelId={labelId}
        label={t("app.gameRule")}
        value={rule}
        options={options}
        className="mt-2"
        // The kit's select has no disabled state: a choice while a change runs is dropped.
        onChange={(v) => (busy ? logDropped(v) : onChange(v as GameRule))}
      />
      <p className="mt-1 text-balance text-hint text-muted">{t("app.gameRuleAbout")}</p>
      <HelperLines lines={lines} errors={errors} busy={busy} lineId={lineId} note={note} />
    </Row>
  );
}

/**
 * «Показывать гостям магазин?»: a store's client picked as the launcher. «Отмена» first, then
 * «Показывать» (ui-rules §6), the red one: the guest gets the owner's account there.
 */
function StoreQuestion({ onConfirm, onCancel }: { onConfirm: () => void; onCancel: () => void }) {
  const t = useT();
  const cancelRef = useRef<HTMLButtonElement>(null);
  return (
    <Dialog
      title={t("app.launcherStoreTitle")}
      titleWraps
      onClose={onCancel}
      initialFocus={cancelRef}
      footer={
        <div className="flex gap-2">
          <Button ref={cancelRef} className="flex-1" onClick={onCancel}>
            {t("common.cancel")}
          </Button>
          <Button variant="destructive" className="flex-1" onClick={onConfirm}>
            {t("app.launcherStoreConfirm")}
          </Button>
        </div>
      }
    >
      <p className="text-body text-muted">{t("app.launcherStoreBody")}</p>
    </Dialog>
  );
}
