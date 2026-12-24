import type { TranslationKey } from "@afklink/i18n/pc";
import { ChevronRight, Plus } from "lucide-react";
import { useEffect, useId, useState } from "react";
import { useT } from "../i18n";
import { cn } from "../lib/utils";
import {
  addGame,
  type GameEntryDto,
  type GameHelperDto,
  type GameOnlyDto,
  getGameOnly,
  type HomeDto,
  setGameOnly,
  setGameOnlyForGuests,
} from "../tauri";
import { ForGuestsRow, GameOnlySettings, helperStatus } from "./GameOnlySettings";
import { WindowPicker } from "./GamePicker";
import { Button } from "./ui/button";
import { Card, Row } from "./ui/card";
import { Label } from "./ui/input";
import { MiddleEllipsis } from "./ui/middle-ellipsis";
import { Switch } from "./ui/switch";

/** `GAMES_MAX` in `afklink_core::config`; «Не больше 4 игр» carries it. */
export const GAMES_MAX = 4;

/** `GAME_WINDOWS_MAX` in `afklink_core::config`; «Не больше 12 окон на все игры» carries it. */
export const GAME_WINDOWS_MAX = 12;

/** The list's game the window opens a page for: its position, and the list as last answered. */
export interface GamePageOpen {
  at: number;
  dto: GameOnlyDto;
}

/**
 * Settings → «Только игра»: the list of games where places are served (`HomeDto.places`, the build's
 * switch), else today's single-game section, untouched — its commands, none of the list's. A plain
 * function, not a component: without `places` the tree is today's, nothing new mounted.
 */
export function gameOnlySection(home: HomeDto, onOpenGame: (open: GamePageOpen) => void) {
  return home.places === undefined ? (
    <GameOnlySettings home={home} />
  ) : (
    <GamesSettings onOpenGame={onOpenGame} />
  );
}

const windowCount = (games: GameEntryDto[]) => games.reduce((n, g) => n + g.windows.length, 0);

/** Why «Добавить игру» is disabled — the games' cap, else the windows' (a game brings one) — or null. */
export function addGameCap(games: GameEntryDto[]): TranslationKey | null {
  if (games.length >= GAMES_MAX) return "app.gamesCapGames";
  return windowCount(games) >= GAME_WINDOWS_MAX ? "app.gamesCapWindows" : null;
}

/** Why «Добавить окно» is disabled — the windows' cap — or null. */
export function addWindowCap(games: GameEntryDto[]): TranslationKey | null {
  return windowCount(games) >= GAME_WINDOWS_MAX ? "app.gamesCapWindows" : null;
}

/**
 * A game as the window names it: the owner's name, else its program's (the exe's file name, cut in
 * the middle) — two unnamed games stay told apart. «Игра N» is what a guest sees: the placeholder of
 * «Название» on the page.
 */
export function GameName({ game }: { game: GameEntryDto }) {
  return (
    game.name ?? (
      <MiddleEllipsis text={game.exe_name} title={game.exe_path} logAs="a game of the list" />
    )
  );
}

/**
 * The helper as one game of the list reads it: the PC-wide part as it is (installed, `mismatch`,
 * `outdated`), the switch this game's rule, the launch exe, the learned launcher and the
 * failed-launch mark this game's own — so `helperStatus` and `HelperRow` read it unchanged. Under
 * «Открывать лаунчер» its file is the launcher's program, with nothing learned and no failed
 * launch: the helper opens the launcher, the person starts the game.
 */
export function helperOf(helper: GameHelperDto, game: GameEntryDto): GameHelperDto {
  if (game.rule === "launcher") {
    return {
      ...helper,
      enabled: true,
      launch_exe: game.launcher?.path ?? null,
      launch_name: game.launcher?.name ?? null,
      found_launch: null,
      failed_launch: false,
    };
  }
  return {
    ...helper,
    enabled: game.rule === "launch",
    launch_exe: game.launch_exe,
    launch_name: game.launch_name,
    found_launch: game.found_launch,
    failed_launch: game.failed_launch,
  };
}

const NO_ACTIONS = { confirm: () => {}, choose: () => {}, update: () => {}, apply: () => {} };

/**
 * The line under a game's name in the list, with its tone's class: none with its rule `none`;
 * with «Запускать игру» or «Открывать лаунчер», the helper's first line that waits for the owner
 * (amber, as on the page), else «Игра не запускается» (red), else «Запускается сама» /
 * «Открывается лаунчер». A change in flight and its failure are the page's.
 */
export function gameCaption(
  t: ReturnType<typeof useT>,
  helper: GameHelperDto,
  game: GameEntryDto,
): { text: string; tone: string } | null {
  if (game.rule === "none") return null;
  const status = helperStatus(t, helperOf(helper, game), true, NO_ACTIONS, game.rule);
  const first = status.lines[0];
  if (first?.tone === "attention") return { text: first.text, tone: "text-attention" };
  if (status.gaveUp) return { text: t("app.gameHelperGaveUp"), tone: "text-danger" };
  return {
    text: t(game.rule === "launch" ? "app.gamesRuleLaunch" : "app.gamesRuleLauncher"),
    tone: "text-muted",
  };
}

/**
 * Every list command: its answer replaces the state (`onDto`). A refusal — Rust refuses and logs
 * why; the window holds no rule of its own — reads the state again; `in_list:<id>` (the program is
 * that game's already) also gives that game's position, for its page.
 */
export function settle(
  what: string,
  call: Promise<GameOnlyDto>,
  onDto: (dto: GameOnlyDto, listedAt: number | null) => void,
): Promise<void> {
  return call.then(
    (dto) => onDto(dto, null),
    (e: unknown) => {
      const code = String(e);
      const listed = code.startsWith("in_list:") ? code.slice("in_list:".length) : null;
      console.warn(`[games] ${what} refused (${code}): the list read again`);
      return getGameOnly().then(
        (dto) => {
          const at = dto.games?.findIndex((g) => g.id === listed) ?? -1;
          onDto(dto, at >= 0 ? at : null);
        },
        (e2: unknown) => console.warn(`[ipc] get_game_only failed: ${String(e2)}`),
      );
    },
  );
}

/**
 * The games list: each row shows a name (`GameName`) and caption (`gameCaption`) and opens
 * its page; «Добавить игру» (the window picker), disabled at a
 * cap with the cap's line under it. Under them, as in the single-game section, the mode's switch in
 * the list's words and «Только для гостей». Read when Settings opens, nothing under the heading
 * before that answers; every change's answer replaces the state.
 */
function GamesSettings({ onOpenGame }: { onOpenGame: (open: GamePageOpen) => void }) {
  const t = useT();
  const titleId = useId();
  const switchId = useId();
  const aboutId = useId();
  const [dto, setDto] = useState<GameOnlyDto | null>(null);
  const [picking, setPicking] = useState(false);

  useEffect(() => {
    getGameOnly().then(setDto, (e: unknown) =>
      console.warn(`[ipc] get_game_only failed: ${String(e)}`),
    );
  }, []);

  const answer = (next: GameOnlyDto, listedAt: number | null) => {
    setDto(next);
    if (listedAt === null) return;
    // biome-ignore lint/suspicious/noConsole: once per refusal, with where it leads
    console.debug(`[games] the program is game ${listedAt + 1}'s already: its page opens`);
    onOpenGame({ at: listedAt, dto: next });
  };

  const games = dto?.games ?? [];
  const enabled = dto?.enabled ?? false;
  const forGuests = dto?.for_guests ?? false;
  const cap = addGameCap(games);

  return (
    <section aria-labelledby={titleId}>
      <h2 id={titleId} className="mb-2 px-1 text-body font-semibold text-muted">
        {t("app.gameOnlyTitle")}
      </h2>
      {dto === null ? null : (
        <Card>
          <GamesList dto={dto} onOpenGame={onOpenGame} />
          <Row density="option">
            <Button
              variant="ghost"
              size="sm"
              disabled={cap !== null}
              onClick={() => setPicking(true)}
            >
              <Plus aria-hidden="true" />
              {t("app.gamesAdd")}
            </Button>
            {cap ? <p className="mt-1 text-hint text-muted">{t(cap)}</p> : null}
          </Row>
          <Row density="option" className="flex items-center justify-between gap-3">
            <div className="min-w-0">
              <Label htmlFor={switchId} className="cursor-pointer">
                {t("app.gamesToggle")}
              </Label>
              <p id={aboutId} className="mt-0.5 text-balance text-hint text-muted">
                {t("app.gamesToggleAbout")}
              </p>
            </div>
            <Switch
              id={switchId}
              aria-describedby={aboutId}
              checked={enabled}
              // Off, it waits for a game; on, it can always be turned off.
              disabled={!enabled && games.length === 0}
              onCheckedChange={(on) => void settle(`set_game_only(${on})`, setGameOnly(on), answer)}
            />
          </Row>
          <ForGuestsRow
            on={forGuests}
            disabled={!forGuests && !enabled}
            onToggle={(on) =>
              void settle(`set_game_only_for_guests(${on})`, setGameOnlyForGuests(on), answer)
            }
          />
        </Card>
      )}
      {picking ? (
        <WindowPicker
          onPick={(w) => {
            setPicking(false);
            void settle("add_game", addGame(w.exe_path, w.window_class), answer);
          }}
          onClose={() => setPicking(false)}
        />
      ) : null}
    </section>
  );
}

export function GamesList({
  dto,
  onOpenGame,
}: {
  dto: GameOnlyDto;
  onOpenGame: (open: GamePageOpen) => void;
}) {
  const t = useT();
  const captionId = useId();
  const games = dto.games ?? [];
  return (
    <>
      <Row density="option">
        <p className="text-body text-ink">{t("app.gamesTitle")}</p>
        {dto.enabled && games.length === 0 ? (
          <p className="mt-0.5 text-hint text-danger">{t("app.gameOnlyNoGame")}</p>
        ) : null}
      </Row>
      {games.map((game, at) => {
        const caption = gameCaption(t, dto.helper, game);
        return (
          <Row key={game.id} density="flush">
            <button
              type="button"
              aria-label={game.name ?? game.exe_name}
              aria-describedby={caption ? `${captionId}-${at}` : undefined}
              title={game.name ?? game.exe_name}
              className="flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-3 text-left transition-colors hover:bg-white/4 focus-visible:-outline-offset-2"
              onClick={() => onOpenGame({ at, dto })}
            >
              <span className="min-w-0">
                <span className="block truncate text-body text-ink">
                  <GameName game={game} />
                </span>
                {caption ? (
                  <span
                    id={`${captionId}-${at}`}
                    className={cn("mt-0.5 block truncate text-hint", caption.tone)}
                  >
                    {caption.text}
                  </span>
                ) : null}
              </span>
              <span className="shrink-0 p-2 text-muted">
                <ChevronRight size={16} aria-hidden="true" />
              </span>
            </button>
          </Row>
        );
      })}
    </>
  );
}
