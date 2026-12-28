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
import { readGamePage, Screen } from "../src/App";
import { GamePage, NameInput, PLACE_NAME_MAX, RuleRow } from "../src/components/GamePage";
import { isGameExe, launcherWindows, WindowPicker } from "../src/components/GamePicker";
import {
  addGameCap,
  addWindowCap,
  GAME_WINDOWS_MAX,
  GAMES_MAX,
  GameName,
  type GamePageOpen,
  GamesList,
  gameCaption,
  gameOnlySection,
  settle,
} from "../src/components/GamesSettings";
import { firstShowing, GameNoteLine, GamesMore } from "../src/components/HomeCard";
import { I18nProvider } from "../src/i18n";
import { turns } from "../src/lib/turns";
import type {
  GameEntryDto,
  GameHelperDto,
  GameLauncherDto,
  GameNote,
  GameOnlyDto,
  GameWindowDto,
  HomeDto,
} from "../src/tauri";
import { chooseGameLaunch, pickGameLauncher, setGameRule } from "../src/tauri";

// The provider sets `document.documentElement.lang`; the server render has no document.
(globalThis as { document?: unknown }).document ??= { documentElement: {} };

const ru = translator("ru");
const en = translator("en");

/** Every command the window sends, through a stand-in for Tauri's bridge. */
const calls: { cmd: string; args: unknown }[] = [];
/** What the stand-in answers every command with. */
let state: GameOnlyDto;
/** The command it refuses, and with what code. */
let refuse: { cmd: string; code: string } | null = null;
const scope = globalThis as { window?: unknown };
const hadWindow = "window" in scope;
beforeAll(() => {
  scope.window = {
    __TAURI__: {
      core: {
        invoke: (cmd: string, args?: unknown) => {
          calls.push({ cmd, args });
          if (refuse?.cmd === cmd) return Promise.reject(refuse.code);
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
  refuse = null;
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
    launcher: null,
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
    const out = html(gameOnlySection({ home, bindings: [], bindings_known: true }, noop, noop));
    expect(out).toContain(en("app.gameOnlyToggle"));
    expect(out).toContain(en("app.gameHelperToggle"));
    expect(out).not.toContain(en("app.gamesTitle"));
    expect(out).not.toContain(en("app.gamesToggle"));
  });

  test("present: the list's section, none of today's rows", () => {
    const out = html(
      gameOnlySection(
        { home: { ...home, places: { more_games: 0 } }, bindings: [], bindings_known: true },
        noop,
        noop,
      ),
    );
    expect(out).toContain(en("app.gameOnlyTitle"));
    expect(out).not.toContain(en("app.gameOnlyToggle"));
    expect(out).not.toContain(en("app.gameOnlyNone"));
  });

  test("today's section and main row import no list command and send no game", () => {
    const root = join(import.meta.dir, "../src/components");
    for (const file of ["GameOnlySettings.tsx", "HomeCard.tsx"]) {
      const source = readFileSync(join(root, file), "utf8");
      expect(source).not.toMatch(/\b(addGame|editGame)\b/);
      // Each rule call there carries the rule alone: no game id.
      for (const m of source.matchAll(/setGameRule\(([^)]*)\)/g)) expect(m[1]).not.toContain(",");
      expect(source).not.toMatch(/chooseGameLaunch\([^)]/);
    }
  });

  test("the commands without a game are what they always were", async () => {
    await setGameRule("launch");
    await chooseGameLaunch();
    expect(calls).toEqual([
      { cmd: "set_game_rule", args: { rule: "launch" } },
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
      const list = GamesList({ dto: d, onOpenGame: (open) => opened.push(open) });
      const row = (list as ReactElement<{ children: [unknown, ReactElement[]] }>).props
        .children[1][1];
      tree = (row.type as (props: unknown) => ReactElement)(row.props);
      return null;
    }
    html(createElement(Holder));
    const button = find(tree, "button");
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

const page = (d: GameOnlyDto, at = 0) =>
  html(createElement(GamePage, { open: { at, dto: d }, onOpen: noop, onClose: noop }));

describe("a game's page (`GamePage`)", () => {
  test("the only window: no remove; the only game: removable", () => {
    const out = page(dto());
    expect(out).toContain(`placeholder="${en("app.gameWindowDefault", { n: 1 })}"`);
    expect(out).not.toContain(
      en("app.gameWindowRemove", { name: en("app.gameWindowDefault", { n: 1 }) }),
    );
    expect(buttonWith(out, en("app.gameRemove"))).not.toContain('disabled=""');
  });

  test("the only game removed: the page closes and the list shows no game", async () => {
    let closed = 0;
    const opened: GamePageOpen[] = [];
    const tree = pageTree(dto(), 0, {
      onOpen: (o) => opened.push(o),
      onClose: () => closed++,
    });
    const remove = findWhere(tree, (el) => el.props.children === en("app.gameRemove"));
    if (!remove) throw new Error("no «Убрать игру»");
    state = dto([]);
    (remove.props.onClick as () => void)();
    await new Promise((r) => setTimeout(r, 0));
    expect(calls).toEqual([{ cmd: "edit_game", args: { game: "g1", edit: { kind: "remove" } } }]);
    expect(closed).toBe(1);
    expect(opened).toEqual([{ at: 0, dto: dto([]) }]);
    expect(page(opened[0].dto, opened[0].at)).toBe("");
    const list = html(createElement(GamesList, { dto: opened[0].dto, onOpenGame: noop }));
    expect(list).toContain(en("app.gameOnlyNoGame"));
    expect(list).not.toContain("game1.exe");
  });

  test("a declined removal: the game still listed, its page stays open", async () => {
    let closed = 0;
    const opened: GamePageOpen[] = [];
    const tree = pageTree(dto(), 0, {
      onOpen: (o) => opened.push(o),
      onClose: () => closed++,
    });
    const remove = findWhere(tree, (el) => el.props.children === en("app.gameRemove"));
    if (!remove) throw new Error("no «Убрать игру»");
    (remove.props.onClick as () => void)();
    await new Promise((r) => setTimeout(r, 0));
    expect(calls).toEqual([{ cmd: "edit_game", args: { game: "g1", edit: { kind: "remove" } } }]);
    expect(closed).toBe(0);
    expect(opened).toEqual([{ at: 0, dto: dto() }]);
  });

  test("a removal refused: the page stays open, the list read again", async () => {
    for (const code of ["remove_declined", "remove_failed"]) {
      calls.length = 0;
      let closed = 0;
      const opened: GamePageOpen[] = [];
      const tree = pageTree(dto([game(1), game(2)]), 0, {
        onOpen: (o) => opened.push(o),
        onClose: () => closed++,
      });
      const remove = findWhere(tree, (el) => el.props.children === en("app.gameRemove"));
      if (!remove) throw new Error("no «Убрать игру»");
      state = dto([game(1), game(2)]);
      refuse = { cmd: "edit_game", code };
      (remove.props.onClick as () => void)();
      await new Promise((r) => setTimeout(r, 0));
      expect(calls.map((c) => c.cmd)).toEqual(["edit_game", "get_game_only"]);
      expect(closed).toBe(0);
      expect(opened).toEqual([{ at: 0, dto: state }]);
    }
  });

  test("a removal waits for Windows as a helper change: «Ждём Windows…», the buttons wait", () => {
    const tree = pageTreeAfter(dto(), (first) => {
      const remove = findWhere(first, (el) => el.props.children === en("app.gameRemove"));
      if (!remove) throw new Error("no «Убрать игру»");
      (remove.props.onClick as () => void)();
    });
    const row = find(tree, RuleRow);
    if (!row) throw new Error("no RuleRow");
    expect([row.props.busy, row.props.rule]).toEqual([true, "none"]);
    expect(html(row)).toContain(en("app.gameHelperWaiting"));
    const remove = findWhere(tree, (el) => el.props.children === en("app.gameRemove"));
    expect(remove?.props.disabled).toBe(true);
  });

  test("the way back waits for a removal; its late answer is this page's alone", async () => {
    const seen: string[] = [];
    const tree = pageTree(dto(), 0, {
      onOpen: () => seen.push("open"),
      onClose: () => seen.push("close"),
      onBusy: (busy) => seen.push(`busy:${busy}`),
    });
    const remove = findWhere(tree, (el) => el.props.children === en("app.gameRemove"));
    if (!remove) throw new Error("no «Убрать игру»");
    state = dto([]);
    (remove.props.onClick as () => void)();
    expect(seen).toEqual(["busy:true"]);
    await new Promise((r) => setTimeout(r, 0));
    // Back stays disabled until the answer has closed this page.
    expect(seen).toEqual(["busy:true", "close", "open", "busy:false"]);
    const header = html(
      createElement(
        Screen,
        { title: "game1.exe", onBack: noop, backDisabled: true, backRef: { current: null } },
        null,
      ),
    );
    expect(buttonWith(header, `aria-label="${en("common.back")}"`)).toContain('disabled=""');
  });

  test("the page's edits and a removal go one at a time, each once the last answered", async () => {
    const answers: ((d: GameOnlyDto) => void)[] = [];
    const bridge = (scope.window as { __TAURI__: { core: { invoke: unknown } } }).__TAURI__.core;
    const plain = bridge.invoke;
    bridge.invoke = (cmd: string, args?: unknown) => {
      calls.push({ cmd, args });
      return new Promise<GameOnlyDto>((r) => answers.push(r));
    };
    try {
      const opened: GamePageOpen[] = [];
      const tree = pageTree(dto(), 0, { onOpen: (o) => opened.push(o), onClose: noop });
      const name = find(tree, NameInput);
      if (!name) throw new Error("no name field");
      const commit = name.props.onCommit as (n: string) => void;
      const remove = findWhere(tree, (el) => el.props.children === en("app.gameRemove"));
      if (!remove) throw new Error("no «Убрать игру»");
      const tick = () => new Promise((r) => setTimeout(r, 0));
      const named = (n: string) => ({ game: "g1", edit: { kind: "name", name: n } });
      commit("A");
      commit("B");
      (remove.props.onClick as () => void)();
      await tick();
      expect(calls.map((c) => c.args)).toEqual([named("A")]);
      answers[0](dto([game(1, { name: "A" })]));
      await tick();
      expect(calls.map((c) => c.args)).toEqual([named("A"), named("B")]);
      answers[1](dto([game(1, { name: "B" })]));
      await tick();
      expect(calls.map((c) => c.args)).toEqual([
        named("A"),
        named("B"),
        { game: "g1", edit: { kind: "remove" } },
      ]);
      expect(opened.map((o) => o.dto.games?.[0].name)).toEqual(["A", "B"]);
    } finally {
      bridge.invoke = plain;
    }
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

  test("a change in flight: two windows keep their removes, disabled; one still has none", () => {
    const removes = (n: number) => {
      const tree = pageTreeAfter(
        dto([game(1, { windows: windows(n), launch_exe: "D:\\g.exe" })]),
        (first) => {
          const r = find(first, RuleRow)?.props as unknown as RuleRowProps;
          r.onChange("launch");
        },
      );
      expect(find(tree, RuleRow)?.props.busy).toBe(true);
      const out = html(tree);
      return windows(n)
        .map((_, i) =>
          en("app.gameWindowRemove", { name: en("app.gameWindowDefault", { n: i + 1 }) }),
        )
        .filter((label) => out.includes(label))
        .map((label) => buttonWith(out, label).includes('disabled=""'));
    };
    expect(removes(2)).toEqual([true, true]);
    expect(removes(1)).toEqual([]);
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

  test("when its rule acts: «Запускать игру» has its own words", () => {
    for (const rule of ["none", "launch", "launcher"] as const) {
      const out = page(dto([game(1, { rule })]));
      const [shown, other] =
        rule === "launch"
          ? (["app.gameHelperAbout", "app.gameRuleAbout"] as const)
          : (["app.gameRuleAbout", "app.gameHelperAbout"] as const);
      expect(out).toContain(en(shown));
      expect(out).not.toContain(en(other));
    }
  });
});

/** The element tree a page returns (rendered once inside a holder, which owns its hooks). */
function pageTree(
  d: GameOnlyDto,
  at = 0,
  on: {
    onOpen: (open: GamePageOpen) => void;
    onClose: () => void;
    onBusy?: (busy: boolean) => void;
  } = {
    onOpen: noop,
    onClose: noop,
  },
): ReactElement {
  let tree: ReactElement | null = null;
  function Holder() {
    tree = GamePage({ open: { at, dto: d }, ...on }) as ReactElement;
    return null;
  }
  html(createElement(Holder));
  return tree!;
}

/**
 * The element tree a page returns once `act` has run on its first tree: `act` runs during the
 * holder's render, so the state it sets renders again at once (the server renderer keeps no state
 * after the render ends).
 */
function pageTreeAfter(d: GameOnlyDto, act: (first: ReactElement) => void): ReactElement {
  let tree: ReactElement | null = null;
  let acted = false;
  function Holder() {
    tree = GamePage({ open: { at: 0, dto: d }, onOpen: noop, onClose: noop }) as ReactElement;
    if (!acted) {
      acted = true;
      act(tree);
    }
    return null;
  }
  html(createElement(Holder));
  return tree!;
}

/** The first element of a tree of elements that `hit` takes. */
function findWhere(
  node: ReactNode,
  hit: (el: ReactElement<Record<string, unknown>>) => boolean,
): ReactElement<Record<string, unknown>> | null {
  if (Array.isArray(node)) {
    for (const n of node) {
      const found = findWhere(n, hit);
      if (found) return found;
    }
    return null;
  }
  if (node === null || typeof node !== "object" || !("props" in node)) return null;
  const el = node as ReactElement<Record<string, unknown>>;
  return hit(el) ? el : findWhere(el.props.children as ReactNode, hit);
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

const STEAM: GameLauncherDto = { path: "C:\\Steam\\steam.exe", name: "steam.exe" };

interface RuleRowProps {
  rule: string;
  lines: { key: string; text: string; button?: { onClick: () => void } }[];
  errors: string[];
  note?: string;
  onChange: (rule: string) => void;
}

describe("the page's rule commands (`RuleRow`, «Если окно закрыто»)", () => {
  const row = (g: GameEntryDto, helperOver: Partial<GameHelperDto> = {}) => {
    const r = find(pageTree(dto([game(1), g], { helper: helper(helperOver) }), 1), RuleRow);
    if (!r) throw new Error("no RuleRow");
    return r.props as unknown as RuleRowProps;
  };
  const run = "D:\\g\\run.exe";
  /** A command goes behind the page's edits: not in the same turn. */
  const sent = async () => {
    await new Promise((r) => setTimeout(r, 0));
    return calls;
  };

  test("a rule with what it needs is sent with the game's id", async () => {
    const g = game(2, { launch_exe: run, launch_name: "run.exe", launcher: STEAM });
    row(g).onChange("launch");
    row(g).onChange("launcher");
    // The rule it has already: nothing.
    row(g).onChange("none");
    expect(await sent()).toEqual([
      { cmd: "set_game_rule", args: { rule: "launch", game: "g2" } },
      { cmd: "set_game_rule", args: { rule: "launcher", game: "g2" } },
    ]);
  });

  test("«Запускать игру» without a launch exe asks for it first; the choice saves the rule", async () => {
    row(game(2)).onChange("launch");
    expect(await sent()).toEqual([{ cmd: "choose_game_launch", args: { game: "g2" } }]);
  });

  test("«Открывать лаунчер» without a launcher opens the picker: nothing is sent", async () => {
    row(game(2)).onChange("launcher");
    expect(await sent()).toEqual([]);
  });

  test("«Запускать игру»: the helper's lines, «Выбрать» and «Разрешить» carry the game's id", async () => {
    const g = game(2, { rule: "launch" });
    row(g).lines[0]?.button?.onClick();
    const set = game(2, { rule: "launch", launch_exe: run, launch_name: "run.exe" });
    row(set, { mismatch: "launch" }).lines[0]?.button?.onClick();
    expect(row(g).lines[0]?.text).toBe(en("app.gameHelperNoLaunch"));
    expect(await sent()).toEqual([
      { cmd: "choose_game_launch", args: { game: "g2" } },
      { cmd: "set_game_rule", args: { rule: "launch", game: "g2" } },
    ]);
  });

  test("«Обновить» and «Заменить» are the PC's one helper: no game", async () => {
    const g = game(2, { rule: "launch", launch_exe: run, launch_name: "run.exe" });
    row(g, { outdated: true }).lines[0]?.button?.onClick();
    row(game(2, { ...g, found_launch: "D:\\x.exe" }))
      .lines.find((l) => l.key === "found")
      ?.button?.onClick();
    expect(await sent()).toEqual([
      { cmd: "update_game_helper", args: undefined },
      { cmd: "apply_found_launch", args: undefined },
    ]);
  });

  test("«Открывать лаунчер»: «Лаунчер: <program>», its warning, the helper's states", async () => {
    const g = game(2, { rule: "launcher", launcher: STEAM });
    const r = row(g);
    expect(r.rule).toBe("launcher");
    expect(r.lines.map((l) => l.text)).toEqual([en("app.launcherRow", { name: "steam.exe" })]);
    expect(r.note).toBe(en("app.launcherWarning"));
    // «Изменить» opens the picker: nothing sent.
    r.lines[0]?.button?.onClick();
    row(g, { mismatch: "launch" }).lines[0]?.button?.onClick();
    expect(await sent()).toEqual([
      { cmd: "set_game_rule", args: { rule: "launcher", game: "g2" } },
    ]);
    expect(row(g, { outdated: true }).lines[0]?.text).toBe(en("app.gameHelperUpdate"));
    expect(row(game(2, { rule: "launcher" })).lines[0]?.text).toBe(en("app.launcherNone"));
    // «Ничего не делать»: no lines, no warning.
    const none = row(game(2, { launcher: STEAM }));
    expect([none.lines, none.note]).toEqual([[], undefined]);
  });

  test("the page renders the select's three rules and its line under it", () => {
    const out = page(dto([game(1, { rule: "launcher", launcher: STEAM })]));
    expect(out).toContain(en("app.gameRule"));
    expect(out).toContain(en("app.gameRuleLauncher"));
    expect(out).toContain(en("app.gameRuleAbout"));
    expect(out).toContain(en("app.launcherWarning"));
    expect(out).not.toContain(en("app.gameHelperToggle"));
  });

  test("a pick names the window by its handle and process, and says whether it was confirmed", async () => {
    const w: GameWindowDto = {
      hwnd: 0x1234,
      pid: 77,
      exe_path: "C:\\Steam\\bin\\cef\\steamwebhelper.exe",
      exe_name: "steamwebhelper.exe",
      window_class: "SDL_app",
      title: "Steam",
      needs_driver: false,
    };
    await pickGameLauncher("g2", w, true);
    expect(calls).toEqual([
      { cmd: "pick_game_launcher", args: { game: "g2", hwnd: 0x1234, pid: 77, confirmed: true } },
    ]);
  });
});

describe("the windows offered as a launcher (`launcherWindows`)", () => {
  const GAME = "D:\\Games\\Äon\\Game.exe";
  const w = (exe_path: string, title = "A window"): GameWindowDto => ({
    hwnd: 1,
    pid: 1,
    exe_path,
    exe_name: exe_path.slice(exe_path.lastIndexOf("\\") + 1),
    window_class: "W",
    title,
    needs_driver: false,
  });

  test("the game's exe as Rust compares it: case, either slash, spaces around", () => {
    for (const same of [GAME, "d:/games/äON/GAME.EXE", ` ${GAME}\t`, `\u0085${GAME}`]) {
      expect(isGameExe(GAME, same)).toBe(true);
    }
    for (const other of [
      "D:\\Games\\Äon\\Launcher.exe",
      // The same file name elsewhere is another program.
      "D:\\Games\\Other\\Game.exe",
      "D:\\Games\\Äon\\\\Game.exe",
      // Rust's `trim` keeps a byte order mark, JS's drops it.
      `\uFEFF${GAME}`,
      "",
    ]) {
      expect(isGameExe(GAME, other)).toBe(false);
    }
  });

  test("neither the game's windows nor untitled ones; the rest in their order", () => {
    const launcher = w("D:\\Games\\Äon\\Launcher.exe");
    const twin = w("D:\\Games\\Other\\Game.exe");
    const all = [w(GAME), launcher, w(GAME.toUpperCase(), "Second"), w("C:\\a.exe", " "), twin];
    expect(launcherWindows(all, GAME)).toEqual([launcher, twin]);
    expect(launcherWindows([w(GAME)], GAME)).toEqual([]);
  });

  test("the page gives the launcher's picker its game's exe, the game's picker none", () => {
    const d = dto([game(1)]);
    const launcher = pageTreeAfter(d, (first) => {
      const r = find(first, RuleRow)?.props as unknown as RuleRowProps;
      r.onChange("launcher");
    });
    expect(find(launcher, WindowPicker)?.props.launcherOf).toBe(game(1).exe_path);
    const program = pageTreeAfter(d, (first) => {
      const choose = findWhere(first, (el) => el.props.children === en("app.gameOnlyChoose"));
      (choose?.props.onClick as (() => void) | undefined)?.();
    });
    const picker = find(program, WindowPicker);
    expect(picker).not.toBeNull();
    expect(picker?.props.launcherOf).toBeUndefined();
  });
});

describe("the launcher's caption in the list", () => {
  test("«Открывается лаунчер», amber while the helper waits for the owner", () => {
    const steam = game(1, { rule: "launcher", launcher: STEAM });
    expect(gameCaption(ru, helper(), steam)).toEqual({
      text: ru("app.gamesRuleLauncher"),
      tone: "text-muted",
    });
    expect(gameCaption(ru, helper({ mismatch: "launch" }), steam)).toEqual({
      text: ru("app.gameHelperConfirmNeeded"),
      tone: "text-attention",
    });
  });
});

interface NoteLineProps {
  text: string;
  tone: string;
  button: { label: string; onClick: () => void } | null;
  onDismiss?: () => void;
}

describe("the main view's line about launching the game (`GameNoteLine`)", () => {
  /** The line as drawn for `note`, and the ids of the games whose page it opened. */
  function line(note: GameNote): { props: NoteLineProps; opened: (string | null)[] } {
    const opened: (string | null)[] = [];
    let props: NoteLineProps | null = null;
    function Holder() {
      const outer = GameNoteLine({
        note,
        onChanged: noop,
        onOpenGame: (id) => {
          opened.push(id);
          return Promise.resolve();
        },
      }) as ReactElement;
      const inner = (outer.type as (p: unknown) => ReactElement)(outer.props);
      props = inner.props as NoteLineProps;
      return inner;
    }
    html(createElement(Holder));
    return { props: props!, opened };
  }
  const answered = () => new Promise((r) => setTimeout(r, 0));

  test("«Разрешить» is the helper's setup as the settings want it", async () => {
    line({ kind: "permission" }).props.button?.onClick();
    await answered();
    expect(calls).toEqual([
      { cmd: "game_line", args: { line: "permission", act: "pressed", game: null } },
      { cmd: "update_game_helper", args: undefined },
    ]);
  });

  test("a showing is counted once, with the card in sight, and again after the line went", () => {
    expect(firstShowing("closed:g1", false)).toBe(false);
    expect(firstShowing("closed:g1", true)).toBe(true);
    // The pairing steps, Settings and back: the same line.
    expect(firstShowing("closed:g1", false)).toBe(false);
    expect(firstShowing("closed:g1", true)).toBe(false);
    expect(firstShowing("offer:g1", true)).toBe(true);
    expect(firstShowing(null, true)).toBe(false);
    expect(firstShowing("offer:g1", true)).toBe(true);
  });

  test("«Автозапуск» opens the game's page, the cross only hides; one press at a time", async () => {
    const press = line({ kind: "offer", game: "g2" });
    press.props.button?.onClick();
    press.props.button?.onClick();
    press.props.onDismiss?.();
    await answered();
    expect(calls).toEqual([
      { cmd: "game_line", args: { line: "offer", act: "pressed", game: "g2" } },
    ]);
    expect(press.opened).toEqual(["g2"]);

    calls.length = 0;
    const hide = line({ kind: "closed", game: "g1" });
    hide.props.onDismiss?.();
    await answered();
    expect(calls).toEqual([
      { cmd: "game_line", args: { line: "closed", act: "dismissed", game: "g1" } },
    ]);
    expect(hide.opened).toEqual([null]);
  });

  test("a page read too late opens nothing: the owner moved on, or pressed another line", async () => {
    state = dto([game(1), game(2)]);
    const navigation = turns();
    const first = readGamePage("g1", navigation.next());
    const second = readGamePage("g2", navigation.next());
    expect(await first).toBeNull();
    expect(await second).toEqual({ at: 1, dto: state });
    const left = readGamePage("g1", navigation.next());
    navigation.next();
    expect(await left).toBeNull();
    // Still wanted: the list without the game, or not read.
    expect(await readGamePage("g9", navigation.next())).toBe("gone");
    refuse = { cmd: "get_game_only", code: "x" };
    expect(await readGamePage("g1", navigation.next())).toBe("gone");
  });

  test("the page opens though Rust did not take the press", async () => {
    refuse = { cmd: "game_line", code: "x" };
    const press = line({ kind: "failed", game: "g1" });
    press.props.button?.onClick();
    await answered();
    expect(press.opened).toEqual(["g1"]);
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
