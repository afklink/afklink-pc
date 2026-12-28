/**
 * «Сбросить доступ к этому ПК» at the bottom of «Доступ» (AccessReset.tsx): the question is drawn
 * only after Rust's yes, every end but the press tells Rust once, what it says, the line under the
 * button, and one command per press. The hook runs in React itself on a root that draws nothing.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { afterAll, afterEach, beforeAll, beforeEach, describe, expect, jest, test } from "bun:test";
import { translator } from "@afklink/i18n/pc";
import { act, createElement, type ReactElement, type ReactNode, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { renderToStaticMarkup } from "react-dom/server";
import { App } from "../src/App";
import { AccessReset, resetNote, useResetQuestion } from "../src/components/AccessReset";
import { AccessScreen } from "../src/components/AccessScreen";
import { Question } from "../src/components/TrustedDevices";
import { Button } from "../src/components/ui/button";
import { I18nProvider } from "../src/i18n";
import type { BindingDto, StatusDto, TrustedDto } from "../src/tauri";

const en = translator("en");
const noop = () => {};

/** Every command sent, and what Rust answers: yes, unless a test says otherwise. */
const calls: string[] = [];
let answer: (cmd: string) => Promise<unknown> = () => Promise.resolve();
/** Who follows Rust's events now. */
const listeners = new Set<{ event: string; handler: () => void }>();
/** The main window's X: Rust closes its side and tells the page. */
const closeWindow = () => {
  for (const l of [...listeners]) if (l.event === "pairing-window-closed") l.handler();
};
const scope = globalThis as Record<string, unknown>;
const NAMES = ["window", "document", "IS_REACT_ACT_ENVIRONMENT"] as const;
const before = NAMES.map((name) => [name, name in scope, scope[name]] as const);

/** As much of a document as React asks for around a root with nothing in it. */
const doc: Record<string, unknown> = {
  nodeType: 9,
  documentElement: {},
  addEventListener: noop,
  removeEventListener: noop,
  activeElement: null,
  visibilityState: "visible",
  createElement: () => ({ ...(container() as object), setAttribute: noop, style: {} }),
};
const container = () =>
  ({
    nodeType: 1,
    nodeName: "DIV",
    tagName: "DIV",
    namespaceURI: "http://www.w3.org/1999/xhtml",
    ownerDocument: doc,
    appendChild: noop,
    removeChild: noop,
    addEventListener: noop,
    removeEventListener: noop,
  }) as unknown as HTMLElement;

beforeAll(() => {
  scope.document = doc;
  scope.IS_REACT_ACT_ENVIRONMENT = true;
  scope.window = {
    document: doc,
    HTMLIFrameElement: class {},
    setInterval,
    clearInterval,
    matchMedia: () => ({ addEventListener: noop, removeEventListener: noop }),
    addEventListener: noop,
    removeEventListener: noop,
    __TAURI__: {
      core: {
        invoke: (cmd: string, args?: { open?: boolean }) => {
          calls.push(args?.open === undefined ? cmd : `${cmd}(${args.open})`);
          return answer(cmd);
        },
      },
      event: {
        listen: (event: string, handler: () => void) => {
          const heard = { event, handler };
          listeners.add(heard);
          return Promise.resolve(() => void listeners.delete(heard));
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

const OPEN = "access_reset_question(true)";
const CLOSE = "access_reset_question(false)";

type Hook = ReturnType<typeof useResetQuestion>;
const mounted: (() => void)[] = [];

/** The hook mounted in React: what it says now, every phase it was drawn at, and its unmount. */
function mount(strict = false) {
  const phases: string[] = [];
  let hook: Hook | undefined;
  let changed = 0;
  const onChanged = () => {
    changed += 1;
  };
  function Holder() {
    hook = useResetQuestion(onChanged);
    if (phases.at(-1) !== hook.phase) phases.push(hook.phase);
    return null;
  }
  const root = createRoot(container());
  const holder = createElement(Holder);
  act(() => root.render(strict ? createElement(StrictMode, null, holder) : holder));
  const unmount = () => act(() => root.unmount());
  mounted.push(unmount);
  return {
    phases,
    unmount,
    get: () => hook as Hook,
    changed: () => changed,
    run: (press: (h: Hook) => unknown) =>
      act(async () => {
        press(hook as Hook);
      }),
  };
}

type Mounted = ReturnType<typeof mount>;

async function asked(strict = false) {
  const q = mount(strict);
  await q.run((h) => h.open());
  expect(q.get().phase).toBe("asking");
  expect(q.get().ask).not.toBeNull();
  return q;
}

beforeEach(() => {
  calls.length = 0;
  answer = () => Promise.resolve();
});
afterEach(() => {
  for (const unmount of mounted.splice(0)) unmount();
});

describe("the question waits for Rust", () => {
  test("nothing is drawn until the yes; a second press meanwhile sends nothing", async () => {
    let yes = noop;
    answer = () =>
      new Promise<void>((r) => {
        yes = r;
      });
    const q = mount();
    await q.run((h) => {
      h.open();
      h.open();
    });
    expect(calls).toEqual([OPEN]);
    expect(q.phases).toEqual(["idle", "opening"]);
    expect(q.get().ask).toBeNull();
    await q.run(() => yes());
    expect(q.phases).toEqual(["idle", "opening", "asking"]);
    expect(q.get().ask).not.toBeNull();
  });

  test("a refusal: never drawn, nothing to close, and it can be asked again", async () => {
    answer = () => Promise.reject("busy");
    const q = mount();
    await q.run((h) => h.open());
    expect(q.get().phase).toBe("refused");
    expect(q.phases).not.toContain("asking");
    expect(q.get().ask).toBeNull();
    expect(calls).toEqual([OPEN]);
    answer = () => Promise.resolve();
    await q.run((h) => h.open());
    expect(q.get().phase).toBe("asking");
  });

  for (const [name, leave] of [
    ["the block goes", (q: Mounted) => q.unmount()],
    ["the window is closed", () => act(closeWindow)],
  ] as const) {
    test(`${name} before the yes: closed at once, a late yes draws nothing`, async () => {
      let yes = noop;
      answer = () =>
        calls.at(-1) === OPEN
          ? new Promise<void>((r) => {
              yes = r;
            })
          : Promise.resolve();
      const q = mount();
      await q.run((h) => h.open());
      leave(q);
      expect(calls).toEqual([OPEN, CLOSE]);
      await act(async () => yes());
      expect(calls).toEqual([OPEN, CLOSE]);
      expect(q.phases).not.toContain("asking");
    });
  }

  test("a remount of the same block (StrictMode) still asks", async () => {
    await asked(true);
    expect(calls).toEqual([OPEN]);
  });
});

describe("every end but the press tells Rust once", () => {
  test("a cancel, said twice", async () => {
    const q = await asked();
    await q.run((h) => {
      h.ask?.onCancel("Esc");
      h.ask?.onCancel("Esc");
    });
    expect(q.get().ask).toBeNull();
    q.unmount();
    expect(calls).toEqual([OPEN, CLOSE]);
  });

  test("the window is closed: the question is gone, and can be asked again", async () => {
    const q = await asked();
    act(closeWindow);
    expect(q.get().ask).toBeNull();
    act(closeWindow);
    expect(calls).toEqual([OPEN, CLOSE]);
    await q.run((h) => h.open());
    expect(q.get().phase).toBe("asking");
  });

  test("a block that is gone follows the window no more", async () => {
    const q = await asked();
    q.unmount();
    await act(async () => {});
    expect(listeners.size).toBe(0);
  });

  test("the block goes", async () => {
    const q = await asked();
    q.unmount();
    expect(calls).toEqual([OPEN, CLOSE]);
  });

  test("2 minutes without an answer, not a moment earlier", async () => {
    jest.useFakeTimers();
    try {
      const q = await asked();
      act(() => void jest.advanceTimersByTime(119_999));
      expect(q.get().phase).toBe("asking");
      act(() => void jest.advanceTimersByTime(1));
      expect(q.get().phase).toBe("idle");
      act(() => void jest.advanceTimersByTime(300_000));
      expect(calls).toEqual([OPEN, CLOSE]);
    } finally {
      jest.useRealTimers();
    }
  });

  test("the window's page, as it loads, closes what an earlier page left", async () => {
    // The language never comes: the window stays at its empty first frame.
    answer = () => new Promise(noop);
    const root = createRoot(container());
    await act(async () => root.render(createElement(I18nProvider, null, createElement(App))));
    const told = calls.filter((c) => c.startsWith("access_reset_question"));
    await act(async () => root.unmount());
    expect(told).toEqual([CLOSE]);
  });
});

describe("«Сбросить»", () => {
  test("a double press sends one command, and no close: Rust ends the question itself", async () => {
    const q = await asked();
    await q.run((h) => {
      h.ask?.onConfirm();
      h.ask?.onConfirm();
      h.ask?.onCancel("Esc");
    });
    expect(calls).toEqual([OPEN, "reset_access"]);
    expect(q.get().ask).toBeNull();
    expect(q.get().phase).toBe("idle");
    expect(q.changed()).toBe(1);
    q.unmount();
    expect(calls).toEqual([OPEN, "reset_access"]);
  });

  test("the block goes while the press is on its way: no close either", async () => {
    const q = await asked();
    answer = () => new Promise(noop);
    await q.run((h) => h.ask?.onConfirm());
    expect(q.get().ask?.sending).toBe(true);
    q.unmount();
    expect(calls).toEqual([OPEN, "reset_access"]);
  });

  test("a press Rust refused: the question goes; Rust has closed it already", async () => {
    const q = await asked();
    answer = (cmd) => (cmd === "reset_access" ? Promise.reject("refused") : Promise.resolve());
    await q.run((h) => h.ask?.onConfirm());
    expect(q.get().phase).toBe("refused");
    expect(q.get().ask).toBeNull();
    expect(calls).toEqual([OPEN, "reset_access"]);
  });
});

const owner: BindingDto = {
  telegram_user_id: 1,
  username: null,
  first_name: "Vera",
  role: "owner",
};
const guest: BindingDto = { ...owner, telegram_user_id: 2, first_name: "Dima", role: "guest" };

function status(over: Partial<StatusDto> = {}): StatusDto {
  return { connected: true, bindings: [owner, guest], access_reset: null, ...over } as StatusDto;
}

function trusted(over: Partial<TrustedDto> = {}): TrustedDto {
  return {
    state: "ok",
    damage: null,
    trusted_mode: false,
    people: [],
    waiting: [],
    clean: true,
    token: "1",
    full: false,
    ...over,
  };
}

const PARTY = {
  party_id: "p1",
  party: "Eagles",
  leader: { telegram_user_id: 9, first_name: null, username: null },
};

type Found = ReactElement<Record<string, unknown>>;

/** Every element of `type` in a tree of elements. */
function all(node: ReactNode, type: unknown): Found[] {
  if (Array.isArray(node)) return node.flatMap((n) => all(n, type));
  if (node === null || typeof node !== "object" || !("props" in node)) return [];
  const el = node as Found;
  return [...(el.type === type ? [el] : []), ...all(el.props.children as ReactNode, type)];
}

/**
 * The elements the block returns, mounted; `ask`: with its button pressed and Rust's yes; `then`:
 * the status read after that.
 */
async function block(
  s: StatusDto,
  list: TrustedDto | null,
  ask: boolean,
  then: StatusDto = s,
): Promise<ReactNode> {
  let tree: ReactNode = null;
  let read = s;
  function Holder() {
    tree = AccessReset({ status: read, trusted: list, onChanged: noop });
    return null;
  }
  const root = createRoot(container());
  // The provider asks Rust for the language: its answer is waited for here, not after the test.
  const render = () => root.render(createElement(I18nProvider, null, createElement(Holder)));
  await act(async () => render());
  mounted.push(() => act(() => root.unmount()));
  if (ask) {
    const press = all(tree, Button)[0]?.props.onClick as () => void;
    await act(async () => press());
  }
  read = then;
  await act(async () => render());
  return tree;
}

/** What the block's question draws: its dialog and the two buttons. */
function drawn(tree: ReactNode) {
  const [question] = all(tree, Question);
  let dialog: Found | undefined;
  function Holder() {
    dialog = Question(question?.props as unknown as Parameters<typeof Question>[0]) as Found;
    return null;
  }
  renderToStaticMarkup(createElement(I18nProvider, null, createElement(Holder)));
  const footer = dialog?.props.footer as ReactNode;
  const button = (key: "common.cancel" | "app.accessResetAction") =>
    all(footer, Button).find((b) => b.props.children === en(key));
  return {
    dialog,
    said: all(footer, "p")[0]?.props.children,
    cancel: button("common.cancel"),
    action: button("app.accessResetAction"),
  };
}

describe("what the question says", () => {
  const lines = async (bindings: BindingDto[], list: TrustedDto | null) => {
    const [question] = all(await block(status({ bindings }), list, true), Question);
    return question?.props.lines;
  };
  const party = trusted({ parties: [PARTY] });

  test("an owner, a party, both, neither", async () => {
    const note = en("app.accessResetNote");
    const guests = en("app.accessResetNoteNoOwner");
    const leaves = en("app.accessResetParty");
    const keeps = en("app.accessResetKeeps");
    const told = en("app.accessResetOwnerNote");
    expect(await lines([owner, guest], null)).toEqual([note, keeps, told]);
    expect(await lines([owner, guest], party)).toEqual([note, leaves, keeps, told]);
    expect(await lines([guest], party)).toEqual([guests, leaves, keeps]);
    expect(await lines([guest], trusted())).toEqual([guests, keeps]);
  });

  test("no question before the button; then the kit's, focus on «Отмена», the title whole", async () => {
    expect(all(await block(status(), null, false), Question)).toHaveLength(0);
    const { dialog, cancel, action } = drawn(await block(status(), null, true));
    expect(cancel?.props.ref).toBeDefined();
    expect(cancel?.props.ref).toBe(dialog?.props.initialFocus);
    expect(action?.props.variant).toBe("destructive");
    expect(dialog?.props.titleWraps).toBe(true);
  });

  test("the connection drops under the question: «Сбросить» is inert and says why", async () => {
    const live = drawn(await block(status(), null, true));
    expect(live.said).toBeNull();
    expect(live.action?.props["aria-disabled"]).toBeUndefined();
    calls.length = 0;
    const off = drawn(await block(status(), null, true, status({ connected: false })));
    expect(off.said).toBe(en("app.statusDisconnected"));
    expect(off.action?.props["aria-disabled"]).toBe(true);
    await act(async () => (off.action?.props.onClick as (() => void) | undefined)?.());
    expect(calls).not.toContain("reset_access");
    calls.length = 0;
    await act(async () => (live.action?.props.onClick as (() => void) | undefined)?.());
    expect(calls).toEqual(["reset_access"]);
  });
});

describe("the line under the button", () => {
  const key = (over: Partial<StatusDto>, refused = false) =>
    resetNote(status(over), refused)?.[0] ?? null;
  const held = async (over: Partial<StatusDto>) => {
    const [button] = all(await block(status(over), null, false), Button);
    return button?.props.disabled;
  };

  test("busy, failed, half", async () => {
    expect(key({})).toBeNull();
    expect(key({ access_reset: undefined })).toBeNull();
    expect(key({ access_reset: "busy" })).toBe("app.accessResetBusy");
    expect(key({ access_reset: "failed" })).toBe("app.accessResetFailed");
    expect(key({}, true)).toBe("app.accessResetFailed");
    expect(key({ access_reset: "half" })).toBe("app.accessResetHalf");
    expect(await held({ access_reset: "busy" })).toBe(true);
    for (const access_reset of [null, "failed", "half"] as const) {
      expect(await held({ access_reset })).toBe(false);
    }
  });

  test("no connection holds the button and says so; a reset going on is said first", async () => {
    expect(key({ connected: false })).toBe("app.statusDisconnected");
    expect(key({ connected: false, access_reset: "half" })).toBe("app.statusDisconnected");
    expect(key({ connected: false, access_reset: "busy" })).toBe("app.accessResetBusy");
    expect(await held({ connected: false })).toBe(true);
  });
});

describe("where the block is", () => {
  const screen = (bindings: BindingDto[], list: TrustedDto | null, over: Partial<StatusDto> = {}) =>
    renderToStaticMarkup(
      createElement(
        I18nProvider,
        null,
        createElement(AccessScreen, {
          sessions: [],
          bindings,
          heldPair: null,
          ownerRequestBusy: false,
          trusted: list,
          status: status({ bindings, ...over }),
          onChanged: noop,
          onShowCode: noop,
        }),
      ),
    );

  test("under «Начать привязку» while somebody is bound", () => {
    const html = screen([owner], null);
    const at = html.indexOf(en("app.accessResetLabel"));
    expect(at).toBeGreaterThan(html.indexOf(en("app.showCode")));
  });

  test("with nobody bound, while a device is trusted", () => {
    const device = { key_id: "k", key_short: "k", unconfirmed: false } as never;
    const person = { telegram_user_id: 2, first_name: "Dima", username: null, devices: [device] };
    expect(screen([], trusted({ people: [person] }))).toContain(en("app.accessResetButton"));
  });

  test("while the reset goes on, also once the last person has left the list", () => {
    const html = screen([], trusted(), { access_reset: "busy" });
    expect(html).toContain(en("app.accessResetBusy"));
    expect(html).toContain(en("app.accessResetLabel"));
  });

  test("after a reset: pairing is offered and nothing of the block is left", () => {
    const html = screen([], trusted());
    expect(html).toContain(en("app.showCode"));
    expect(html).not.toContain(en("app.accessResetLabel"));
    expect(html).not.toContain(en("app.accessResetButton"));
  });
});
