/**
 * The list of games in Settings and a game's page (GamesSettings.tsx, GamePage.tsx), and the main
 * view's row in list mode: the gate on `HomeDto.places`, the caps, the captions, the names saved on
 * Enter and blur only, the game's id on every helper command that takes one, the refusals.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { afterAll, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { readFileSync } from "node:fs";
import { join } from "node:path";
import { translator } from "@afklink/i18n/pc";
import { createElement, type ReactElement, type ReactNode } from "react";
import { renderToStaticMarkup } from "react-dom/server";
import { HelperRow } from "../src/components/GameOnlySettings";
import { GamePage, NameInput, PLACE_NAME_MAX } from "../src/components/GamePage";
import {
  addGameCap,
  addWindowCap,
  GAME_WINDOWS_MAX,
  GAMES_MAX,
  GameName,
  GamesList,
  gameCaption,
  gameOnlySection,
  settle,
} from "../src/components/GamesSettings";
import { GamesMore } from "../src/components/HomeCard";
import { I18nProvider } from "../src/i18n";
import type { GameEntryDto, GameHelperDto, GameOnlyDto, HomeDto } from "../src/tauri";
import { chooseGameLaunch, setGameHelper } from "../src/tauri";

// The provider sets `document.documentElement.lang`; the server render has no document.
(globalThis as { document?: unknown }).document ??= { documentElement: {} };

const ru = translator("ru");
const en = translator("en");

/** Every command the window sends, through a stand-in for Tauri's bridge. */
const calls: { cmd: string; args: unknown }[] = [];
/** What the stand-in answers every command with. */
let state: GameOnlyDto;
const scope = globalThis as { window?: unknown };
const hadWindow = "window" in scope;
beforeAll(() => {
  scope.window = {
    __TAURI__: {
      core: {
        invoke: (cmd: string, args?: unknown) => {
          calls.push({ cmd, args });
          return Promise.resolve(state);
        },
      },
    },
  };
});
afterAll(() => {
  if (!hadWindow) scope.window = undefined;
});
beforeEach(() => {
  calls.length = 0;
  state = dto();
});

function helper(over: Partial<GameHelperDto> = {}): GameHelperDto {
  return {
    enabled: false,
    launch_exe: null,
    launch_name: null,
    installed: false,
    mismatch: null,
    outdated: false,
    found_launch: null,
    state: null,
    failed_launch: false,
    ...over,
  };
}

function game(n: number, over: Partial<GameEntryDto> = {}): GameEntryDto {
  return {
    id: `g${n}`,
    name: null,
    exe_path: `D:\\Games\\${n}\\game${n}.exe`,
    exe_name: `game${n}.exe`,
    rule: "none",
    windows: [{ id: `w${n}a`, name: null }],
    launch_exe: null,
    launch_name: null,
    found_launch: null,
    failed_launch: false,
    ...over,
  };
}

function dto(games: GameEntryDto[] = [game(1)], over: Partial<GameOnlyDto> = {}): GameOnlyDto {
  return { enabled: true, for_guests: false, game: null, helper: helper(), games, ...over };
}

const windows = (n: number) => Array.from({ length: n }, (_, i) => ({ id: `x${i}`, name: null }));

function html(node: ReactNode): string {
  return renderToStaticMarkup(createElement(I18nProvider, null, node));
}

const noop = () => {};

/** The `<button>` whose text or label holds `words`: its opening tag. */
function buttonWith(markup: string, words: string): string {
  const tags = markup.match(/<button[^>]*>(?:(?!<\/button>).)*<\/button>/g) ?? [];
  const found = tags.find((b) => b.includes(words));
  if (!found) throw new Error(`no button with «${words}»`);
  return found.slice(0, found.indexOf(">") + 1);
}

describe("the gate: `HomeDto.places`", () => {
  const home = {
    game: "on",
    game_name: "game1.exe",
    game_for_guests: false,
  } as unknown as HomeDto;

  test("absent: today's single-game section, none of the list", () => {
    const out = html(gameOnlySection(home, noop));
    expect(out).toContain(en("app.gameOnlyToggle"));
    expect(out).toContain(en("app.gameHelperToggle"));
    expect(out).not.toContain(en("app.gamesTitle"));
    expect(out).not.toContain(en("app.gamesToggle"));
  });

  test("present: the list's section, none of today's rows", () => {
    const out = html(gameOnlySection({ ...home, places: { more_games: 0 } }, noop));
    expect(out).toContain(en("app.gameOnlyTitle"));
    expect(out).not.toContain(en("app.gameOnlyToggle"));
    expect(out).not.toContain(en("app.gameOnlyNone"));
  });

  test("today's section and main row import no list command and send no game", () => {
    const root = join(import.meta.dir, "../src/components");
    for (const file of ["GameOnlySettings.tsx", "HomeCard.tsx"]) {
      const source = readFileSync(join(root, file), "utf8");
      expect(source).not.toMatch(/\b(addGame|editGame)\b/);
      // Each helper call there carries one argument at most: no game id.
      for (const m of source.matchAll(/setGameHelper\(([^)]*)\)/g)) expect(m[1]).not.toContain(",");
      expect(source).not.toMatch(/chooseGameLaunch\([^)]/);
    }
  });

  test("the commands without a game are what they always were", async () => {
    await setGameHelper(true);
    await chooseGameLaunch();
    expect(calls).toEqual([
      { cmd: "set_game_helper", args: { enabled: true } },
      { cmd: "choose_game_launch", args: undefined },
    ]);
  });
});

describe("the caps", () => {
  test("the words carry the agent's numbers", () => {
    for (const t of [ru, en]) {
      expect(t("app.gamesCapGames")).toContain(String(GAMES_MAX));
      expect(t("app.gamesCapWindows")).toContain(String(GAME_WINDOWS_MAX));
    }
  });

  test("games first, then windows; a window only by the windows'", () => {
    expect(addGameCap([game(1), game(2), game(3)])).toBeNull();
    expect(addGameCap([game(1), game(2), game(3), game(4)])).toBe("app.gamesCapGames");
    expect(addGameCap([game(1, { windows: windows(12) })])).toBe("app.gamesCapWindows");
    expect(addWindowCap([game(1, { windows: windows(11) })])).toBeNull();
    expect(addWindowCap([game(1, { windows: windows(11) }), game(2)])).toBe("app.gamesCapWindows");
  });
});

describe("a game's caption in the list (`gameCaption`)", () => {
  const launching = (over: Partial<GameEntryDto> = {}) =>
    game(1, { rule: "launch", launch_exe: "D:\\g\\run.exe", launch_name: "run.exe", ...over });

  test("its rule off: none; on and fine: «Запускается сама»", () => {
    expect(gameCaption(ru, helper(), game(1))).toBeNull();
    expect(gameCaption(ru, helper({ installed: true }), launching())).toEqual({
      text: ru("app.gamesRuleLaunch"),
      tone: "text-muted",
    });
  });

  test("the helper's first waiting line, amber; «Игра не запускается», red", () => {
    expect(gameCaption(ru, helper({ mismatch: "game" }), launching())).toEqual({
      text: ru("app.gameHelperConfirmNeeded"),
      tone: "text-attention",
    });
    expect(gameCaption(ru, helper(), launching({ launch_exe: null }))?.text).toBe(
      ru("app.gameHelperNoLaunch"),
    );
    expect(gameCaption(ru, helper({ outdated: true }), launching())?.text).toBe(
      ru("app.gameHelperUpdate"),
    );
    expect(gameCaption(ru, helper(), launching({ failed_launch: true }))).toEqual({
      text: ru("app.gameHelperGaveUp"),
      tone: "text-danger",
    });
  });

  test("another game's learned launcher or failure is not this one's", () => {
    const h = helper({ found_launch: "D:\\x.exe", failed_launch: true });
    expect(gameCaption(ru, h, launching())?.text).toBe(ru("app.gamesRuleLaunch"));
  });
});

describe("the loaded games list", () => {
  test("the heading has no subtitle and the empty enabled list keeps its warning", () => {
    const out = html(createElement(GamesList, { dto: dto([]), onOpenGame: noop }));
    expect(out).toContain(en("app.gamesTitle"));
    expect(out).not.toContain(en("app.gamesAbout"));
    expect(out).toContain(en("app.gameOnlyNoGame"));
  });

  test("each game is one native button with its caption and decorative arrow", () => {
    const d = dto(
      [
        game(1, { name: "First" }),
        game(2, { name: "Second", rule: "launch", launch_exe: "run.exe" }),
      ],
      { helper: helper({ installed: true }) },
    );
    const out = html(createElement(GamesList, { dto: d, onOpenGame: noop }));
    const buttons = out.match(/<button[^>]*>.*?<\/button>/g) ?? [];
    expect(buttons).toHaveLength(2);
    expect(buttons[1]).toContain('type="button"');
    expect(buttons[1]).toContain('aria-label="Second"');
    expect(buttons[1]).toContain("Second");
    expect(buttons[1]).toContain(en("app.gamesRuleLaunch"));
    expect(buttons[0]).not.toContain("aria-describedby=");
    const descriptionId = buttons[1].match(/aria-describedby="([^"]+)"/)?.[1];
    expect(descriptionId).toBeDefined();
    const caption = buttons[1].match(/<span id="[^"]+"[^>]*>[^<]*<\/span>/)?.[0];
    expect(caption).toContain(`id="${descriptionId}"`);
    expect(caption).toContain(en("app.gamesRuleLaunch"));
    expect(buttons[1]).toContain('aria-hidden="true"');
    expect(buttons[1]).not.toContain("tabindex=");

    const opened: unknown[] = [];
    let tree: ReactElement | null = null;
    function Holder() {
      tree = GamesList({ dto: d, onOpenGame: (open) => opened.push(open) });
      return null;
    }
    html(createElement(Holder));
    const rows = (tree! as ReactElement<{ children: [unknown, ReactElement[]] }>).props.children[1];
    const button = find(rows[1], "button");
    expect(button).not.toBeNull();
    expect(button!.props.onKeyDown).toBeUndefined();
    (button!.props.onClick as () => void)();
    expect(opened).toEqual([{ at: 1, dto: d }]);
  });
});

describe("refusals (`settle`)", () => {
  test("the answer replaces the state, no game listed", async () => {
    const got: [GameOnlyDto, number | null][] = [];
    await settle("x", Promise.resolve(dto()), (d, at) => got.push([d, at]));
    expect(got).toEqual([[dto(), null]]);
    expect(calls).toEqual([]);
  });

  test("`refused`: the state read again; `in_list:<id>`: read again with that game's position", async () => {
    state = dto([game(1), game(2), game(3)]);
    const got: (number | null)[] = [];
    await settle("x", Promise.reject("refused"), (_, at) => got.push(at));
    await settle("x", Promise.reject("in_list:g3"), (_, at) => got.push(at));
    await settle("x", Promise.reject("in_list:gone"), (_, at) => got.push(at));
    expect(got).toEqual([null, 2, null]);
    expect(calls.map((c) => c.cmd)).toEqual(["get_game_only", "get_game_only", "get_game_only"]);
  });
});

describe("a name edited in place (`NameInput`)", () => {
  type Field = ReactElement<{
    defaultValue: string;
    maxLength: number;
    onChange?: unknown;
    onBlur: (e: unknown) => void;
    onKeyDown: (e: unknown) => void;
  }>;
  const field = (name: string | null, onCommit: (n: string) => void) =>
    NameInput({ stored: name, onCommit }) as Field;
  const target = (value: string) => {
    const el = { value, blurred: 0, blur: () => el.blurred++ };
    return el;
  };

  test("no keystroke sends anything: the field has no change handler", () => {
    const f = field("Lineage", noop);
    expect(f.props.onChange).toBeUndefined();
    expect(f.props.defaultValue).toBe("Lineage");
    expect(f.props.maxLength).toBe(PLACE_NAME_MAX);
  });

  test("Enter leaves the field; leaving it saves a changed name once", () => {
    const sent: string[] = [];
    const f = field("Lineage", (n) => sent.push(n));
    const el = target("Lineage 2");
    f.props.onKeyDown({ key: "Enter", currentTarget: el });
    expect(el.blurred).toBe(1);
    expect(sent).toEqual([]);
    f.props.onBlur({ currentTarget: el });
    expect(sent).toEqual(["Lineage 2"]);
  });

  test("unchanged: nothing; emptied: sent blank (Rust makes it none); Escape: the saved name back", () => {
    const sent: string[] = [];
    const f = field("Lineage", (n) => sent.push(n));
    f.props.onBlur({ currentTarget: target("Lineage") });
    f.props.onBlur({ currentTarget: target("   ") });
    const el = target("typo");
    f.props.onKeyDown({ key: "Escape", currentTarget: el });
    expect(el.value).toBe("Lineage");
    f.props.onBlur({ currentTarget: el });
    expect(sent).toEqual([""]);
  });

  test("left blank where there was no name: the placeholder again, nothing sent", () => {
    const sent: string[] = [];
    const el = target("   ");
    field(null, (n) => sent.push(n)).props.onBlur({ currentTarget: el });
    expect(el.value).toBe("");
    expect(sent).toEqual([]);
  });

  test("the limit is the viewer's", () => {
    const source = readFileSync(
      join(import.meta.dir, "../../../contract/packages/protocol/src/places.ts"),
      "utf8",
    );
    expect(source).toContain(`nameMax: ${PLACE_NAME_MAX},`);
  });
});

describe("a game's page (`GamePage`)", () => {
  const page = (d: GameOnlyDto, at = 0) =>
    html(createElement(GamePage, { open: { at, dto: d }, onOpen: noop, onClose: noop }));

  test("the only window and the only game: their removes disabled", () => {
    const out = page(dto());
    expect(
      buttonWith(out, en("app.gameWindowRemove", { name: en("app.gameWindowDefault", { n: 1 }) })),
    ).toContain('disabled=""');
    expect(buttonWith(out, en("app.gameRemove"))).toContain('disabled=""');
  });

  test("several windows and games: each window removable, the game too; names as placeholders", () => {
    const out = page(
      dto([
        game(1, {
          windows: [
            { id: "a", name: "Main" },
            { id: "b", name: null },
          ],
        }),
        game(2),
      ]),
    );
    expect(buttonWith(out, en("app.gameWindowRemove", { name: "Main" }))).not.toContain(
      'disabled=""',
    );
    expect(
      buttonWith(out, en("app.gameWindowRemove", { name: en("app.gameWindowDefault", { n: 2 }) })),
    ).not.toContain('disabled=""');
    expect(buttonWith(out, en("app.gameRemove"))).not.toContain('disabled=""');
    expect(out).toContain('value="Main"');
    expect(out).toContain(`placeholder="${en("app.gameWindowDefault", { n: 2 })}"`);
    expect(out).toContain(`placeholder="${en("app.gameNameDefault", { n: 1 })}"`);
  });

  test("at the windows' cap: «Добавить окно» disabled with its line", () => {
    const out = page(dto([game(1, { windows: windows(12) }), game(2)]));
    expect(buttonWith(out, en("app.gameWindowAdd"))).toContain('disabled=""');
    expect(out).toContain(en("app.gamesCapWindows"));
  });

  test("the page is the game at its position: a program change's fresh id follows", () => {
    const before = dto([game(1), game(2)]);
    const after = dto([game(1), game(9, { exe_name: "other.exe" })]);
    expect(page(before, 1)).toContain("Games\\2\\game2.exe");
    expect(page(after, 1)).toContain("Games\\9\\game9.exe");
  });

  test("its rule's line is the list's words, not the single game's", () => {
    const out = page(dto());
    expect(out).toContain(en("app.gameRuleAbout"));
    expect(out).not.toContain(en("app.gameHelperAbout"));
  });
});

/** The element tree a page returns (rendered once inside a holder, which owns its hooks). */
function pageTree(d: GameOnlyDto, at = 0): ReactElement {
  let tree: ReactElement | null = null;
  function Holder() {
    tree = GamePage({ open: { at, dto: d }, onOpen: noop, onClose: noop }) as ReactElement;
    return null;
  }
  html(createElement(Holder));
  return tree!;
}

/** The first element of `type` in a tree of elements. */
function find(node: ReactNode, type: unknown): ReactElement<Record<string, unknown>> | null {
  if (Array.isArray(node)) {
    for (const n of node) {
      const hit = find(n, type);
      if (hit) return hit;
    }
    return null;
  }
  if (node === null || typeof node !== "object" || !("props" in node)) return null;
  const el = node as ReactElement<Record<string, unknown>>;
  return el.type === type ? el : find(el.props.children as ReactNode, type);
}

describe("the page's helper commands (the bridge's calls from `HelperRow`'s handlers)", () => {
  const row = () => {
    const r = find(pageTree(dto([game(1), game(2)]), 1), HelperRow);
    if (!r) throw new Error("no HelperRow");
    return r.props as Record<string, (on?: boolean) => void>;
  };

  test("the switch, «Разрешить», «Выбрать» and «Изменить» carry the game's id", () => {
    row().onToggle(true);
    row().onToggle(false);
    row().onConfirm();
    row().onChoose();
    expect(calls).toEqual([
      { cmd: "set_game_helper", args: { enabled: true, game: "g2" } },
      { cmd: "set_game_helper", args: { enabled: false, game: "g2" } },
      { cmd: "set_game_helper", args: { enabled: true, game: "g2" } },
      { cmd: "choose_game_launch", args: { game: "g2" } },
    ]);
  });

  test("«Обновить» and «Заменить» are the PC's one helper: no game", () => {
    row().onUpdate();
    row().onApply();
    expect(calls).toEqual([
      { cmd: "update_game_helper", args: undefined },
      { cmd: "apply_found_launch", args: undefined },
    ]);
  });
});

describe("the main view's row in list mode (`GamesMore`)", () => {
  test("«{name} и ещё N»: the name in the cut part, the rest whole after it", () => {
    const out = html(createElement(GamesMore, { name: "TheElderScrollsOnline.exe", n: 2 }));
    const words = en("app.homeGamesMore", { name: "", n: 2 });
    expect(out).toContain("text-ellipsis");
    expect(out).toContain(`<span class="shrink-0 whitespace-pre">${words}</span>`);
    expect(out.indexOf("TheElder")).toBeLessThan(out.indexOf(words));
  });

  test("the title is word for word the switch's", () => {
    for (const t of [ru, en]) expect(t("app.homeGamesTitle")).toBe(t("app.gamesToggle"));
  });

  test("a game's name: the owner's, else its program's cut in the middle — never «Игра N»", () => {
    expect(html(createElement(GameName, { game: game(1, { name: "Lineage 2" }) }))).toBe(
      "Lineage 2",
    );
    const out = html(createElement(GameName, { game: game(2) }));
    expect(out).toContain("text-ellipsis");
    expect(out).toContain('title="D:\\Games\\2\\game2.exe"');
    expect(out).not.toContain(en("app.gameNameDefault", { n: 2 }));
  });
});
