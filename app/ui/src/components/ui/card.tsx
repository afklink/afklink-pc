import type { ComponentProps, ElementType } from "react";

import { cn } from "../../lib/utils";

/**
 * A plate of the window: the panel that holds a section's rows on the main view, in Settings, in
 * «Доступ» and in the journal — card radius, a Rule hairline, the panel fill. One look for all of
 * them; what a plate adds (padding, `overflow-hidden` so a row's hover tint keeps the corners, a
 * flex column) comes through `className`.
 *
 * Not a Card, by design: the dialog panel and the toast (a brighter edge, a shadow: they float
 * over the window), the attention panel (amber), and the wells inside an open row
 * (`rounded-inner`, a darker fill: they sit in a plate, not on the page).
 *
 * `as`: the element the plate is — a `<ul>` or `<ol>` when it is a list, a `<section>` when it is
 * its own landmark. Every other prop (ref, `tabIndex`, `aria-*`) goes to that element.
 */
type CardTag = "div" | "section" | "ul" | "ol";

export type CardProps<T extends CardTag = "div"> = { as?: T } & ComponentProps<T>;

const CARD = "rounded-card border border-line bg-panel";

export function Card<T extends CardTag = "div">({ as, className, ...props }: CardProps<T>) {
  const Element = (as ?? "div") as ElementType;
  return <Element className={cn(CARD, className)} {...props} />;
}

/**
 * A row of a plate (or of a well): a Rule hairline above every row but the first, and the padding
 * of its density. What a row lays out inside (a label left and its control right, two lines) is
 * the row's own `className`. Densities, vertical / horizontal:
 *
 *   setting  8 / 16, at least 52 px, label left and control right — a setting on one line
 *            (Settings, «Обновления»);
 *   option   12 / 16 — a label with a line under it, beside its control (Settings → «Только
 *            игра»: the game, the switches);
 *   person   10 / 16 — a person or a session: a name line and a line under it («Доступ», the
 *            journal);
 *   event    8 / 16 — a journal entry of plain lines, with nothing to open;
 *   well     8 / 12 — a row inside a well (an open row's devices and attempts);
 *   flush    none — a person or a session that opens: its full-width button carries the
 *            `person` padding, and its actions come under it when open.
 *
 * Not a Row: the main view's rows (`HomeCard`: the whole row is a link, 8 / 16 / 12) and the
 * pairing steps (`Steps`), which lay their padding out on their own button; the device ID's row in
 * Diagnostics (its icon button sits 8 px from the edge).
 *
 * `as`: `li` in a list, `div` otherwise. Every other prop goes to that element.
 */
const ROW_DENSITY = {
  setting: "flex min-h-13 items-center justify-between gap-3 px-4 py-2",
  option: "px-4 py-3",
  person: "px-4 py-2.5",
  event: "px-4 py-2",
  well: "px-3 py-2",
  flush: "",
} as const;

export type RowDensity = keyof typeof ROW_DENSITY;

type RowTag = "div" | "li";

export type RowProps<T extends RowTag = "div"> = {
  as?: T;
  density: RowDensity;
} & ComponentProps<T>;

export function Row<T extends RowTag = "div">({ as, density, className, ...props }: RowProps<T>) {
  const Element = (as ?? "div") as ElementType;
  return (
    <Element
      className={cn("border-t border-line first:border-t-0", ROW_DENSITY[density], className)}
      {...props}
    />
  );
}
