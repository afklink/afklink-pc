#!/usr/bin/env bun
/**
 * The agent's table of Windows' keyboard layouts (`crates/input/src/fakerinput/language/table.rs`
 * reads it): what each typing key makes with and without Shift and Caps Lock, and its virtual key.
 *
 *   bun scripts/layout-table.ts <keys.tsv> <layouts.tsv>            write the table
 *   bun scripts/layout-table.ts <keys.tsv> <layouts.tsv> --check    compare it, writing nothing
 *
 * The two files are read once on a PC with Windows, from the layouts Windows itself has (Microsoft's
 * own files, no input methods, no languages without a number of their own):
 *
 *   keys.tsv      layout id, scan code, Shift (0 or 1), character with Caps Lock off, with it on (hex;
 *                 0000 none, ffff a dead key), virtual key (hex)
 *   layouts.tsv   layout id, language tag, the language's default input, name, number of dead keys
 *
 * Left out here: a language whose default is an input method, not a layout; the space bar; a layout
 * that makes on every key what another of its language with a smaller id does.
 *
 * A line of the table, tab-separated: the layout's id; `*` when it is its language's default; the
 * number of its row of virtual keys; the number of its row for Caps Lock; its characters without
 * Shift, one per key of `KEYS`; those with Shift. A space is no character, `DEAD` a dead key. A row for
 * Caps Lock has per key `=` (makes the same) or `^` (makes the other Shift's). The rows come first, as lines that
 * begin with `v` and `c`.
 */
import { readFileSync, writeFileSync } from "node:fs";
import { join } from "node:path";

const OUT = join(import.meta.dir, "../crates/input/src/fakerinput/language/layouts.tsv");
/** The scan codes of the typing keys but the space bar, in the table's order. */
const KEYS = [
  ...range(0x02, 0x0d),
  ...range(0x10, 0x1b),
  ...range(0x1e, 0x29),
  ...range(0x2b, 0x35),
  0x56,
];
const NONE = " ";
const DEAD = "\u2400";

type Made = { off: string; on: string; vk: string };

function range(from: number, to: number): number[] {
  return Array.from({ length: to - from + 1 }, (_, i) => from + i);
}

function rows(path: string): string[][] {
  const text = readFileSync(path, "utf8").replace(/^\ufeff/, "");
  const lines = text.split(/\r?\n/).filter((line) => line !== "");
  return lines.slice(1).map((line) => line.split("\t"));
}

function character(hex: string): string {
  const unit = Number.parseInt(hex, 16);
  if (unit === 0xffff) return DEAD;
  if (unit >= 0xd800 && unit < 0xe000) throw new Error(`half of a character: ${hex}`);
  return unit <= 0x20 || (unit >= 0x7f && unit < 0xa0) ? NONE : String.fromCharCode(unit);
}

function build(keysPath: string, layoutsPath: string): string {
  const made = new Map<string, Map<string, Made>>();
  for (const [id = "", scan = "", shift = "", off = "", on = "", vk = ""] of rows(keysPath)) {
    const keys = made.get(id) ?? new Map<string, Made>();
    keys.set(`${Number.parseInt(scan, 16)}/${shift}`, {
      off: character(off),
      on: character(on),
      vk,
    });
    made.set(id, keys);
  }
  const layouts = rows(layoutsPath);
  const defaults = new Set(layouts.map((l) => l[2]?.split(":")[1]?.toLowerCase()));
  const vkRows: string[] = [];
  const capsRows: string[] = [];
  const index = (list: string[], row: string) => {
    if (!list.includes(row)) list.push(row);
    return list.indexOf(row);
  };
  const lines: string[] = [];
  const seen = new Set<string>();
  for (const [id = "", , byDefault = ""] of layouts.toSorted((a, b) =>
    (a[0] ?? "") < (b[0] ?? "") ? -1 : 1,
  )) {
    const keys = made.get(id);
    if (!keys) throw new Error(`no keys of ${id}`);
    if (byDefault.includes("{")) continue;
    const at = (scan: number, shift: 0 | 1) => keys.get(`${scan}/${shift}`);
    const row = (shift: 0 | 1) => KEYS.map((scan) => at(scan, shift)?.off ?? NONE).join("");
    const vks = KEYS.map((scan) => at(scan, 0)?.vk ?? at(scan, 1)?.vk ?? "00").join("");
    const caps = KEYS.map((scan) => {
      const [plain, shifted] = [at(scan, 0), at(scan, 1)];
      const [off, on] = [plain?.off ?? NONE, plain?.on ?? NONE];
      const [offS, onS] = [shifted?.off ?? NONE, shifted?.on ?? NONE];
      if (off === on && offS === onS) return "=";
      if (on !== offS || onS !== off) throw new Error(`Caps Lock of ${id} makes a third character`);
      return "^";
    }).join("");
    const body = [index(vkRows, vks), index(capsRows, caps), row(0), row(1)].join("\t");
    const language = `${id.slice(4)}\t${body}`;
    const isDefault = defaults.has(id);
    if (seen.has(language) && !isDefault) continue;
    seen.add(language);
    lines.push(`${id}\t${isDefault ? "*" : ""}\t${body}`);
  }
  const shared = [...vkRows.map((r) => `v\t${r}`), ...capsRows.map((r) => `c\t${r}`)];
  return `${[...shared, ...lines].join("\n")}\n`;
}

const [keysPath, layoutsPath, flag] = process.argv.slice(2);
if (!keysPath || !layoutsPath) {
  console.error("usage: bun scripts/layout-table.ts <keys.tsv> <layouts.tsv> [--check]");
  process.exit(2);
}
const table = build(keysPath, layoutsPath);
const bytes = Buffer.byteLength(table);
if (flag === "--check") {
  const same = readFileSync(OUT, "utf8") === table;
  console.log(same ? `the table is current (${bytes} bytes)` : "the table differs");
  process.exit(same ? 0 : 1);
}
writeFileSync(OUT, table);
console.log(`${OUT}: ${table.split("\n").length - 1} lines, ${bytes} bytes`);
