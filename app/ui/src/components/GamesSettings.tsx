import type { TranslationKey } from "@afklink/i18n/pc";
import { ChevronRight, Plus } from "lucide-react";
import { type ReactNode, useCallback, useEffect, useId, useRef, useState } from "react";
import { useLanguage, useT } from "../i18n";
import { cn } from "../lib/utils";
import { wholeScreenCaption } from "../lib/whole-screen";
import {
  addGame,
  type BindingDto,
  type GameEntryDto,
  type GameHelperDto,
  type GameOnlyDto,
  getGameOnly,
  type StatusDto,
  setGameOnly,
} from "../tauri";
import { GameOnlySettings, helperStatus } from "./GameOnlySettings";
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
export function gameOnlySection(
  { home, ...people }: Pick<StatusDto, "home" | "bindings" | "bindings_known">,
  onOpenGame: (open: GamePageOpen) => void,
  onOpenWholeScreen: () => void,
) {
  return home.places === undefined ? (
    <GameOnlySettings home={home} />
  ) : (
    <GamesSettings people={people} onOpenGame={onOpenGame} onOpenWholeScreen={onOpenWholeScreen} />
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
 * The section's state, `null` before the first answer. Read again when who has access changes
 * (accounts and roles, not every status poll): someone who left and came back is off the list of who
 * sees the whole screen. A read's answer counts only while nothing newer has come: a later read
 * begun, or a command's answer put through the returned setter.
 */
export function useGameOnly(bindings: BindingDto[]) {
  const [dto, setDto] = useState<GameOnlyDto | null>(null);
  const latest = useRef(0);
  const answered = useCallback((next: GameOnlyDto) => {
    latest.current += 1;
    setDto(next);
  }, []);
  const access = bindings.map((b) => `${b.telegram_user_id}:${b.role}`).join();
  // biome-ignore lint/correctness/useExhaustiveDependencies: `access` is what re-reads it
  useEffect(() => {
    latest.current += 1;
    const read = latest.current;
    getGameOnly().then(
      (next) => {
        if (read === latest.current) {
          setDto(next);
          return;
        }
        // biome-ignore lint/suspicious/noConsole: once per late read
        console.debug(`[games] read ${read} dropped: ${latest.current} is newer`);
      },
      (e: unknown) => console.warn(`[ipc] get_game_only failed: ${String(e)}`),
    );
  }, [access]);
  return [dto, answered] as const;
}

/**
 * The games list: each row shows a name (`GameName`) and caption (`gameCaption`) and opens its
 * page; «Добавить игру» (the window picker), disabled at a cap with the cap's line under it. Under
 * them, as in the single-game section, the mode's switch in the list's words and «Кто видит весь
 * экран», which opens the page of the people. Read when Settings opens, nothing under the heading
 * before that answers; every change's answer replaces the state.
 */
function GamesSettings({
  people,
  onOpenGame,
  onOpenWholeScreen,
}: {
  people: Pick<StatusDto, "bindings" | "bindings_known">;
  onOpenGame: (open: GamePageOpen) => void;
  onOpenWholeScreen: () => void;
}) {
  const t = useT();
  const { locale } = useLanguage();
  const titleId = useId();
  const switchId = useId();
  const aboutId = useId();
  const [dto, setDto] = useGameOnly(people.bindings);
  const [picking, setPicking] = useState(false);

  const answer = (next: GameOnlyDto, listedAt: number | null) => {
    setDto(next);
    if (listedAt === null) return;
    // biome-ignore lint/suspicious/noConsole: once per refusal, with where it leads
    console.debug(`[games] the program is game ${listedAt + 1}'s already: its page opens`);
    onOpenGame({ at: listedAt, dto: next });
  };

  const games = dto?.games ?? [];
  const enabled = dto?.enabled ?? false;
  const cap = addGameCap(games);
  const whoSees = dto && wholeScreenCaption(t, locale, dto, people);

  return (
    <section aria-labelledby={titleId}>
      <h2 id={titleId} className="mb-2 px-1 text-body font-semibold text-muted">
        {t("app.gameOnlyTitle")}
      </h2>
      {dto === null ? null : (
        // `overflow-hidden`: the last row's hover tint keeps the plate's corners.
        <Card className="overflow-hidden">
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
          <OpeningRow
            // Indented under the mode's switch, as its dependent option.
            className="ml-4"
            label={t("app.wholeScreenTitle")}
            name={t("app.wholeScreenTitle")}
            caption={whoSees ? { text: whoSees, tone: "text-muted" } : null}
            disabled={!enabled || !people.bindings_known}
            onOpen={onOpenWholeScreen}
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

/**
 * A row that opens a page: a name, its caption, an arrow — a game's, and «Кто видит весь экран».
 * Disabled, it stays in place with the arrow and the name in the disabled ink, its caption saying
 * why.
 */
function OpeningRow({
  className,
  label,
  name,
  caption,
  disabled = false,
  onOpen,
}: {
  className?: string;
  /** The name in words. */
  label: string;
  /** The name as shown. */
  name: ReactNode;
  caption: { text: string; tone: string } | null;
  disabled?: boolean;
  onOpen: () => void;
}) {
  const captionId = useId();
  return (
    <Row density="flush" className={className}>
      <button
        type="button"
        aria-label={label}
        aria-describedby={caption ? captionId : undefined}
        title={label}
        disabled={disabled}
        className="group/open flex w-full cursor-pointer items-center justify-between gap-3 px-4 py-3 text-left transition-colors enabled:hover:bg-white/4 focus-visible:-outline-offset-2 disabled:cursor-default"
        onClick={onOpen}
      >
        <span className="min-w-0">
          <span className="block truncate text-body text-ink group-disabled/open:text-disabled">
            {name}
          </span>
          {caption ? (
            <span id={captionId} className={cn("mt-0.5 block truncate text-hint", caption.tone)}>
              {caption.text}
            </span>
          ) : null}
        </span>
        <span className="shrink-0 p-2 text-muted group-disabled/open:text-disabled">
          <ChevronRight size={16} aria-hidden="true" />
        </span>
      </button>
    </Row>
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
  const games = dto.games ?? [];
  return (
    <>
      <Row density="option">
        <p className="text-body text-ink">{t("app.gamesTitle")}</p>
        {dto.enabled && games.length === 0 ? (
          <p className="mt-0.5 text-hint text-danger">{t("app.gameOnlyNoGame")}</p>
        ) : null}
      </Row>
      {games.map((game, at) => (
        <OpeningRow
          key={game.id}
          label={game.name ?? game.exe_name}
          name={<GameName game={game} />}
          caption={gameCaption(t, dto.helper, game)}
          onOpen={() => onOpenGame({ at, dto })}
        />
      ))}
    </>
  );
}
