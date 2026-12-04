/**
 * The window's kit: a button's height by its role, the plate (`Card`) and the row (`Row`) every
 * screen builds on, so a screen cannot drift a few pixels off them unnoticed.
 * Run: `bun test ./app/ui/tests` from agent/.
 */

import { describe, expect, test } from "bun:test";
import { createElement } from "react";
import { renderToStaticMarkup } from "react-dom/server";

import { Button, buttonVariants } from "../src/components/ui/button";
import { Card, Row } from "../src/components/ui/card";
import { Checkbox } from "../src/components/ui/checkbox";
import { cn } from "../src/lib/utils";

/** The class list of the first element in `html`, as a set. */
function classes(html: string): Set<string> {
  const m = html.match(/class="([^"]*)"/);
  const list = (m?.[1] ?? "").replaceAll("&#x27;", "'");
  return new Set(list.split(" ").filter(Boolean));
}

function has(html: string, ...names: string[]) {
  const set = classes(html);
  for (const name of names) expect(set.has(name)).toBe(true);
}

describe("button sizes by role", () => {
  test("text buttons: 24 status-line, 32 in a card or row, 36 dialog, 40 main action", () => {
    expect(buttonVariants({ size: "xs" })).toContain("h-6");
    expect(buttonVariants({ size: "sm" })).toContain("h-8");
    expect(buttonVariants({})).toContain("h-9");
    expect(buttonVariants({ size: "block" })).toContain("h-10 w-full");
  });

  test("icon buttons: 32 in a row or the header, 40 beside a main action; neither shrinks", () => {
    const icon = classes(renderToStaticMarkup(createElement(Button, { size: "icon" })));
    expect(icon.has("size-8")).toBe(true);
    expect(icon.has("size-9")).toBe(false);
    expect(icon.has("shrink-0")).toBe(true);
    has(renderToStaticMarkup(createElement(Button, { size: "iconBlock" })), "size-10", "shrink-0");
  });

  test("the dialog's ✕: drawn 28, a ::before 2 px past each side for a 32 px target", () => {
    const html = renderToStaticMarkup(createElement(Button, { variant: "ghost", size: "close" }));
    has(
      html,
      "size-7",
      "border-0",
      "relative",
      "before:absolute",
      "before:-inset-0.5",
      "before:content-['']",
      "shrink-0",
    );
    // The ::before sits on the padding box: with the kit's 1 px border it would be 26 + 4 = 30.
    expect(classes(html).has("border")).toBe(false);
  });

  test("a call site's colour beats the variant's (the ✕ is faint, not muted)", () => {
    const html = renderToStaticMarkup(
      createElement(Button, { variant: "ghost", size: "close", className: "-mr-1.5 text-faint" }),
    );
    has(html, "text-faint", "-mr-1.5", "hover:text-ink");
    expect(classes(html).has("text-muted")).toBe(false);
  });
});

describe("Card", () => {
  test("a div with the plate's classes by default", () => {
    const html = renderToStaticMarkup(createElement(Card, null, "x"));
    expect(html).toBe('<div class="rounded-card border border-line bg-panel">x</div>');
  });

  test("takes its element, its additions and the rest of its props", () => {
    const html = renderToStaticMarkup(
      createElement(Card, {
        as: "ul",
        className: "shrink-0 overflow-hidden outline-none",
        tabIndex: -1,
        "aria-label": "list",
      }),
    );
    expect(html.startsWith("<ul ")).toBe(true);
    expect(html).toContain('tabindex="-1"');
    expect(html).toContain('aria-label="list"');
    has(html, "rounded-card", "border", "border-line", "bg-panel", "shrink-0", "overflow-hidden");
    for (const as of ["section", "ol"] as const) {
      expect(renderToStaticMarkup(createElement(Card, { as })).startsWith(`<${as} `)).toBe(true);
    }
  });
});

describe("Row", () => {
  const densities = {
    setting: "flex min-h-13 items-center justify-between gap-3 px-4 py-2",
    option: "px-4 py-3",
    person: "px-4 py-2.5",
    event: "px-4 py-2",
    well: "px-3 py-2",
    flush: "",
  } as const;

  for (const [density, padding] of Object.entries(densities)) {
    test(`${density}: the hairline above all but the first, then ${padding || "no padding"}`, () => {
      const html = renderToStaticMarkup(
        createElement(Row, { density: density as keyof typeof densities }),
      );
      expect(html).toBe(
        `<div class="${cn("border-t border-line first:border-t-0", padding)}"></div>`,
      );
    });
  }

  test("an li in a list, with the row's own classes and props", () => {
    const html = renderToStaticMarkup(
      createElement(Row, { as: "li", density: "flush", className: "bg-white/4", id: "r" }),
    );
    expect(html).toBe('<li class="border-t border-line first:border-t-0 bg-white/4" id="r"></li>');
  });
});

describe("radius tokens", () => {
  test("the checkbox's corner is the `check` token, a step under inner", () => {
    const html = renderToStaticMarkup(
      createElement(Checkbox, { checked: false, onCheckedChange() {} }, "x"),
    );
    expect(html).toContain("rounded-check");
    expect(html).not.toContain("rounded-[4px]");
    // The merger knows it as a radius: a later radius replaces it.
    expect(cn("rounded-check", "rounded-inner")).toBe("rounded-inner");
  });
});
