/**
 * «Кто видит весь экран»: the caption's states and whose switch reads what (lib/whole-screen.ts);
 * what each press sends (WholeScreenPage.tsx) and when its row opens (GamesSettings.tsx).
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, test } from "bun:test";
import { translator } from "@afklink/i18n/pc";
import { act, createElement, type ReactElement, type ReactNode } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { ShowQuestion } from "../src/components/GamePage";
import { gameOnlySection } from "../src/components/GamesSettings";
import { Switch } from "../src/components/ui/switch";
import { WholeScreenPage } from "../src/components/WholeScreenPage";
import { I18nProvider } from "../src/i18n";
import { wholeScreenCaption, wholeScreenPeople } from "../src/lib/whole-screen";
import type { BindingDto, GameOnlyDto, HomeDto } from "../src/tauri";

const ru = translator("ru");
const en = translator("en");

const person = (id: number, role: BindingDto["role"]): BindingDto => ({
  telegram_user_id: id,
  username: null,
  first_name: `P${id}`,
  role: role ?? null,
});
const OWNER = person(1, "owner");
const GUESTS = [2, 3, 4, 5, 6].map((id) => person(id, "guest"));
const ALL = [...GUESTS, OWNER];

function dto(over: Partial<GameOnlyDto> = {}): GameOnlyDto {
  return {
    enabled: true,
    for_guests: false,
    game: null,
    helper: {} as GameOnlyDto["helper"],
    ...over,
  };
}
const caption = (over: Partial<GameOnlyDto>, bindings = ALL) =>
  wholeScreenCaption(ru, "ru", dto(over), { bindings, bindings_known: true });

describe("the caption", () => {
  test("nobody; the mode off, whoever is on", () => {
    expect(caption({})).toBe("Никто");
    expect(caption({ enabled: false, for_guests: true, whole_screen_guests: [2] })).toBe(
      "Сейчас все",
    );
  });

  test("the owner alone: by `for_guests`, by the list, by both", () => {
    expect(caption({ for_guests: true })).toBe("Только владелец");
    expect(caption({ whole_screen_guests: [1] })).toBe("Только владелец");
    expect(caption({ for_guests: true, whole_screen_guests: [1] })).toBe("Только владелец");
  });

  test("guests, with the owner and without, in the count's form", () => {
    expect(caption({ whole_screen_guests: [2] })).toBe("1 гость");
    expect(caption({ for_guests: true, whole_screen_guests: [2, 3] })).toBe("Владелец и 2 гостя");
    expect(caption({ whole_screen_guests: [1, 2, 3, 4, 5, 6] })).toBe("Владелец и 5 гостей");
    const both = dto({ for_guests: true, whole_screen_guests: [2] });
    expect(wholeScreenCaption(en, "en", both, { bindings: ALL, bindings_known: true })).toBe(
      "Owner and 1 guest",
    );
  });

  test("the server's list not heard yet: no caption, never «Никто», whatever is on", () => {
    for (const over of [{}, { enabled: false }, { for_guests: true, whole_screen_guests: [2] }]) {
      for (const bindings of [[], ALL]) {
        const people = { bindings, bindings_known: false };
        expect(wholeScreenCaption(ru, "ru", dto(over), people)).toBeNull();
      }
    }
  });

  test("an account with no access here now is not counted", () => {
    expect(caption({ whole_screen_guests: [99] })).toBe("Никто");
  });

  test("no owner on the PC: `for_guests` counts nobody", () => {
    expect(caption({ for_guests: true }, GUESTS)).toBe("Никто");
    expect(caption({ for_guests: true, whole_screen_guests: [2] }, GUESTS)).toBe("1 гость");
  });
});

describe("the people", () => {
  test("the owner first, then the guests in their order; a person with no role left out", () => {
    const people = wholeScreenPeople(dto({ for_guests: true, whole_screen_guests: [3, 7] }), [
      ...ALL,
      person(7, null),
    ]);
    expect(people.map((p) => [p.binding.telegram_user_id, p.owner, p.on])).toEqual([
      [1, true, true],
      [2, false, false],
      [3, false, true],
      [4, false, false],
      [5, false, false],
      [6, false, false],
    ]);
  });
});

type Found = ReactElement<Record<string, unknown>>;

/** The elements `hit` picks in a tree of elements. */
function all(node: ReactNode, hit: (el: Found) => boolean): Found[] {
  if (Array.isArray(node)) return node.flatMap((n) => all(n, hit));
  if (node === null || typeof node !== "object" || !("props" in node)) return [];
  const el = node as Found;
  return [...(hit(el) ? [el] : []), ...all(el.props.children as ReactNode, hit)];
}

describe("the page and its row, mounted", () => {
  const noop = () => {};
  const scope = globalThis as Record<string, unknown>;
  const NAMES = ["window", "document", "IS_REACT_ACT_ENVIRONMENT"] as const;
  const before = NAMES.map((name) => [name, name in scope, scope[name]] as const);
  /** Every command about the section, and the state each is answered with. */
  let calls: unknown[] = [];
  let state = dto();
  /** While set, reads wait here, in the order begun, each for its answer. */
  let held: ((answer: GameOnlyDto) => void)[] | null = null;
  const mounted: (() => void)[] = [];

  /** As much of a document as React asks for around a root with nothing in it. */
  const doc = {
    nodeType: 9,
    documentElement: {},
    addEventListener: noop,
    removeEventListener: noop,
    activeElement: null,
  };
  const container = () =>
    ({
      nodeType: 1,
      nodeName: "DIV",
      tagName: "DIV",
      namespaceURI: "http://www.w3.org/1999/xhtml",
      ownerDocument: doc,
      addEventListener: noop,
      removeEventListener: noop,
    }) as unknown as HTMLElement;

  beforeAll(() => {
    scope.document = doc;
    scope.IS_REACT_ACT_ENVIRONMENT = true;
    scope.window = {
      document: doc,
      HTMLIFrameElement: class {},
      addEventListener: noop,
      removeEventListener: noop,
      __TAURI__: {
        core: {
          invoke: (cmd: string, args?: { telegramUserId: number; on: boolean }) => {
            if (cmd === "set_whole_screen") calls.push([args?.telegramUserId, args?.on]);
            else if (cmd === "get_game_only") {
              calls.push("read");
              const reads = held;
              if (reads) return new Promise<GameOnlyDto>((answer) => reads.push(answer));
            }
            return Promise.resolve(state);
          },
        },
      },
    };
  });
  afterAll(() => {
    for (const [name, had, value] of before) {
      if (had) scope[name] = value;
      else delete scope[name];
    }
  });
  beforeEach(() => {
    calls = [];
    held = null;
    state = dto({ whole_screen_guests: [2] });
  });
  afterEach(() => {
    for (const unmount of mounted.splice(0)) unmount();
  });

  /** `draw`'s elements, mounted: the tree now, and the same drawn again with other people. */
  async function mount(draw: (bindings: BindingDto[]) => ReactNode) {
    let tree: ReactNode = null;
    let people = ALL;
    function Holder() {
      tree = draw(people);
      return null;
    }
    const root = createRoot(container());
    const render = () =>
      act(async () => root.render(createElement(I18nProvider, null, createElement(Holder))));
    await render();
    mounted.push(() => act(() => root.unmount()));
    return {
      tree: () => tree,
      people: (next: BindingDto[]) => {
        people = next;
        return render();
      },
    };
  }

  async function page() {
    const m = await mount((bindings) => WholeScreenPage({ bindings }));
    expect(calls).toEqual(["read"]);
    calls = [];
    const question = () => all(m.tree(), (el) => el.type === ShowQuestion)[0]?.props;
    const toggle = (id: number) => {
      const row = all(m.tree(), (el) => el.key === String(id));
      return all(row, (el) => el.type === Switch)[0]?.props;
    };
    return {
      ...m,
      on: (id: number) => toggle(id)?.checked,
      press: (id: number, on: boolean) => {
        const change = toggle(id)?.onCheckedChange as (on: boolean) => void;
        return act(async () => change(on));
      },
      question,
      answer: (how: "onConfirm" | "onCancel") => {
        const press = question()?.[how] as () => void;
        return act(async () => press());
      },
    };
  }

  test("a guest on: the question and no command; «Показывать» sends one", async () => {
    const p = await page();
    await p.press(3, true);
    expect(p.question()).toBeDefined();
    expect(calls).toEqual([]);
    await p.answer("onConfirm");
    expect(p.question()).toBeUndefined();
    expect(calls).toEqual([[3, true]]);
    await p.press(3, true);
    await p.answer("onCancel");
    expect(p.question()).toBeUndefined();
    expect(calls).toHaveLength(1);
  });

  test("a guest off, and the owner either way: sent at once, no question", async () => {
    const p = await page();
    for (const [id, on] of [
      [2, false],
      [1, true],
      [1, false],
    ] as const) {
      await p.press(id, on);
      expect(p.question()).toBeUndefined();
      expect(calls.splice(0)).toEqual([[id, on]]);
    }
  });

  test("the person asked about leaves: the question goes and does not come back with them", async () => {
    const p = await page();
    await p.press(3, true);
    await p.people(ALL.filter((b) => b.telegram_user_id !== 3));
    expect(p.question()).toBeUndefined();
    await p.people(ALL);
    expect(p.question()).toBeUndefined();
    // Read again with each change of who has access, not when the same list comes again.
    expect(calls).toEqual(["read", "read"]);
    await p.people(ALL.map((b) => ({ ...b })));
    expect(calls).toEqual(["read", "read"]);
  });

  test("a read begun before a command and answered after it: the command's answer stands", async () => {
    const p = await page();
    const reads: ((answer: GameOnlyDto) => void)[] = [];
    held = reads;
    await p.people(ALL.filter((b) => b.telegram_user_id !== 6));
    expect(reads).toHaveLength(1);
    state = dto({ whole_screen_guests: [2, 3] });
    await p.press(3, true);
    await p.answer("onConfirm");
    expect(p.on(3)).toBe(true);
    await act(async () => reads[0]?.(dto({ whole_screen_guests: [2] })));
    expect(p.on(3)).toBe(true);
  });

  test("two reads answered in reverse order: the newer stands", async () => {
    const p = await page();
    const reads: ((answer: GameOnlyDto) => void)[] = [];
    held = reads;
    await p.people(ALL.filter((b) => b.telegram_user_id !== 6));
    await p.people(ALL);
    expect(reads).toHaveLength(2);
    await act(async () => reads[1]?.(dto({ whole_screen_guests: [3] })));
    expect([p.on(2), p.on(3)]).toEqual([false, true]);
    await act(async () => reads[0]?.(dto({ whole_screen_guests: [2] })));
    expect([p.on(2), p.on(3)]).toEqual([false, true]);
  });

  /** The row's markup, with the server's list heard or not, and how it follows the people. */
  async function row(bindings_known: boolean) {
    const home = { places: { more_games: 0 } } as unknown as HomeDto;
    const m = await mount((bindings) => {
      const section = gameOnlySection({ home, bindings, bindings_known }, noop, noop);
      return (section.type as (props: unknown) => ReactNode)(section.props);
    });
    const title = en("app.wholeScreenTitle");
    const markup = () =>
      renderToStaticMarkup(all(m.tree(), (el) => el.props.label === title)[0] ?? null);
    return { ...m, markup };
  }

  test("the row opens with the mode on and the people known, and only then", async () => {
    expect((await row(true)).markup()).not.toContain('disabled=""');
    expect((await row(false)).markup()).toContain('disabled=""');
    state = dto({ enabled: false });
    expect((await row(true)).markup()).toContain('disabled=""');
  });

  test("the row's caption is read again when who has access changes", async () => {
    const r = await row(true);
    expect(r.markup()).toContain(en("app.partyGuestsOne", { count: 1 }));
    state = dto();
    // Someone not on the list leaves: only the read can change the caption.
    await r.people(ALL.filter((b) => b.telegram_user_id !== 6));
    expect(r.markup()).toContain(en("app.wholeScreenNobody"));
  });
});
