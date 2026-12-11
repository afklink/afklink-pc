import { Plus, X } from "lucide-react";
import { type ComponentProps, useId, useState } from "react";
import { useT } from "../i18n";
import {
  applyFoundLaunch,
  chooseGameLaunch,
  editGame,
  type GameEdit,
  type GameOnlyDto,
  setGameHelper,
  updateGameHelper,
} from "../tauri";
import { type HelperChange, type HelperError, HelperRow } from "./GameOnlySettings";
import { WindowPicker } from "./GamePicker";
import { addWindowCap, type GamePageOpen, helperOf, settle } from "./GamesSettings";
import { Button } from "./ui/button";
import { Card, Row } from "./ui/card";
import { Input, Label } from "./ui/input";
import { MiddleEllipsis } from "./ui/middle-ellipsis";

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
 * A game's page, behind Settings: its program («Выбрать», the window picker), its name, its windows
 * — each name edited in place, a remove control each, «Добавить окно» — then
 * «Запускать игру автоматически» with this game's helper lines, and «Убрать игру». The game is the
 * one at `open.at`: a change of its program may give it a fresh id, never another position. Every
 * command's answer comes back as `onOpen` at this position (`settle`: a refusal reads the state
 * again, and `in_list:<id>` opens that game's page). While a helper change runs (Windows' prompt may wait for minutes) its lines say
 * «Ждём Windows…», and the page's buttons wait; the names stay editable.
 */
export function GamePage({
  open,
  onOpen,
  onClose,
}: {
  open: GamePageOpen;
  onOpen: (open: GamePageOpen) => void;
  onClose: () => void;
}) {
  const t = useT();
  const nameId = useId();
  const [picking, setPicking] = useState(false);
  const [change, setChange] = useState<HelperChange | null>(null);
  const [error, setError] = useState<HelperError>(null);
  const { at, dto } = open;
  const games = dto.games ?? [];
  const game = games[at];
  const busy = change !== null;

  if (game === undefined) return null;

  const answer = (next: GameOnlyDto, listedAt: number | null) =>
    onOpen({ at: listedAt ?? at, dto: next });
  const edit = (e: GameEdit) => void settle(`edit_game(${e.kind})`, editGame(game.id, e), answer);
  // A helper change: its lines say «Ждём Windows…» and its controls wait until it answers.
  const runHelper = (what: string, call: () => Promise<GameOnlyDto>, switchTo: boolean | null) => {
    setChange({ switchTo });
    setError(null);
    const done = call().catch((e: unknown) => {
      setError(String(e) === "not_found" ? "not_found" : "failed");
      throw e;
    });
    void settle(`${what} for game ${at + 1}`, done, answer).finally(() => setChange(null));
  };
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
          <Button size="sm" disabled={busy} onClick={() => setPicking(true)}>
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
        <HelperRow
          about={t("app.gameRuleAbout")}
          helper={helperOf(dto.helper, game)}
          hasGame
          change={change}
          error={error}
          // The rule and the launch exe are this game's (without an id Rust acts on game 1);
          // «Обновить» and «Заменить» are the PC's one helper, their commands take no game.
          onToggle={(on) =>
            runHelper(`set_game_helper(${on})`, () => setGameHelper(on, game.id), on)
          }
          onConfirm={() =>
            runHelper("set_game_helper(true)", () => setGameHelper(true, game.id), null)
          }
          onChoose={() => runHelper("choose_game_launch", () => chooseGameLaunch(game.id), null)}
          onUpdate={() => runHelper("update_game_helper", updateGameHelper, null)}
          onApply={() => runHelper("apply_found_launch", applyFoundLaunch, null)}
        />
      </Card>
      <Button
        variant="destructive"
        size="sm"
        className="self-start"
        disabled={games.length <= 1 || busy}
        onClick={() =>
          void settle(
            "edit_game(remove)",
            editGame(game.id, { kind: "remove" }).then((next) => {
              onClose();
              return next;
            }),
            answer,
          )
        }
      >
        {t("app.gameRemove")}
      </Button>
      {picking ? (
        <WindowPicker
          onPick={(w) => {
            setPicking(false);
            edit({ kind: "program", exe_path: w.exe_path, window_class: w.window_class });
          }}
          onClose={() => setPicking(false)}
        />
      ) : null}
    </div>
  );
}
