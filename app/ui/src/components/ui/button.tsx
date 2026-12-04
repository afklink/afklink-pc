import { cva, type VariantProps } from "class-variance-authority";
import type { ComponentProps } from "react";

import { cn } from "../../lib/utils";

/**
 * Buttons — shadcn/ui shape (cva variants + `cn` so `className` wins).
 *
 * Split by consequence, not looks:
 *   primary      acid lime with Charcoal text — the one action a state is for (first pairing,
 *                Resume, Allow); lighter on hover, darker while pressed;
 *   secondary    tonal Graphite — everything that is an action but not *the* action;
 *   ghost        text-weight, for rows and icon buttons;
 *   danger       `secondary` with Cut words — a press that only opens a confirmation (a dialog,
 *                or a confirm line in place of the row's actions); nothing is gone yet;
 *   destructive  tonal Cut — the confirmation's own button, the one that ends sessions or revokes
 *                access; never the default in its group;
 *   dangerQuiet  a neutral outline that turns Cut on hover — the idle kill switch;
 *   dangerSolid  solid Cut with Charcoal text, like lime — only the kill switch's confirmation.
 *
 * The kill switch has its own three looks: `dangerQuiet` while idle, `destructive` while someone
 * is on (its press still only asks), `dangerSolid` for its confirmation. Everywhere else `danger`
 * leads to the question and `destructive` answers it.
 *
 * An action repeated on every row (e.g. «Удалить из доверенных» on each device) stays `secondary`
 * even when it asks first: three red labels in a row shout, and the red belongs to the question.
 *
 * No glows: a coloured shadow under a button says nothing the fill does not.
 *
 * Disabled is one explicit look for every variant — transparent fill, a Rule border that keeps
 * the control's shape, the disabled ink, no hover, no press — never a faded accent (opacity faded
 * the border with the fill, so a disabled button read as a different, borderless shape, and a
 * disabled primary as a murky lime). `aria-disabled` looks the same and is what a button in
 * flight uses: it keeps focus where it is, which a disabled button would lose; the handler drops
 * the press itself. The Rule border is the shape a variant already has, so `ghost`, which has
 * none, keeps none: its disabled look is the disabled ink alone (a border drew a pill around a
 * card's text action that its normal look never had).
 *
 * Focus is the window's one focus outline (`styles.css`), not a box-shadow ring: an outline with
 * an offset leaves a transparent gap on any surface, and Windows Contrast themes keep outlines but
 * drop box-shadows.
 */
const DISABLED =
  "disabled:pointer-events-none disabled:cursor-default disabled:border-line disabled:bg-transparent disabled:text-disabled disabled:shadow-none aria-disabled:pointer-events-none aria-disabled:cursor-default aria-disabled:border-line aria-disabled:bg-transparent aria-disabled:text-disabled aria-disabled:shadow-none";

const buttonVariants = cva(
  `inline-flex cursor-pointer items-center justify-center gap-2 rounded-control border text-body font-medium whitespace-nowrap transition-colors select-none active:scale-[0.99] [&_svg]:pointer-events-none [&_svg]:size-4 [&_svg]:shrink-0 ${DISABLED}`,
  {
    variants: {
      variant: {
        secondary: "border-line bg-panel text-ink hover:border-line-strong hover:bg-panel-raised",
        primary:
          "border-transparent bg-accent font-semibold text-accent-ink hover:bg-accent-strong active:bg-accent-pressed",
        ghost:
          "border-transparent bg-transparent text-muted hover:bg-white/6 hover:text-ink disabled:border-transparent aria-disabled:border-transparent",
        danger: "border-line bg-panel text-danger hover:border-line-strong hover:bg-panel-raised",
        destructive:
          "border-danger/35 bg-danger-dim font-semibold text-danger hover:border-danger/55 hover:bg-danger/15",
        dangerQuiet:
          "border-line bg-transparent text-muted hover:border-danger/45 hover:bg-danger-dim hover:text-danger",
        dangerSolid:
          "border-transparent bg-danger-solid font-semibold text-danger-ink hover:brightness-110 active:brightness-95",
      },
      /*
       * Four heights, each with its role (buttons of one kind look alike, so a size is picked by
       * what the button is for, never set by hand with `h-*`):
       *   xs         24  the status lines' actions, and only theirs (below);
       *   sm         32  an action in a card or a row: a row's own button, a card's answers, the
       *                  name field's «Сохранить» inside its 36 px field;
       *   default    36  a dialog's buttons, and the confirm line that takes a row's actions'
       *                  place («Отмена · Отвязать»), as in a dialog;
       *   block      40  the window's main action, full width (the kill switch, «Убрать ПК из пати»).
       * Icon buttons are square and keep their square beside a long neighbour (`shrink-0`):
       *   icon       32  an icon button in a row or in the window's header (Copy, Back), beside `sm`;
       *   iconBlock  40  the icon button beside a `block` action (Settings by the kill switch);
       *   close      28  the dialog's ✕, and only it: drawn 28, so the dialog's header keeps its
       *                  28 px, taking presses 32×32 (the least target with a mouse) through a
       *                  transparent `::before` 2 px past each side. No border (`border-0`): the
       *                  `::before` is placed from the padding box, so a 1 px border would leave
       *                  it 30; the hover fill is the same 28 square either way. Its colour
       *                  (`text-faint`) and place (`-mr-1.5`) are the dialog's.
       */
      size: {
        default: "h-9 px-3.5",
        sm: "h-8 px-3",
        /*
         * The status lines' actions, and only theirs: Settings → «Только игра», the helper's lines
         * under its switch («Выбрать» by «Нужен файл запуска», «Изменить», «Заменить», «Обновить»,
         * «Разрешить») — every button in those lines is this size (buttons of one kind look
         * alike), so a line is as tall as its button, 24px, not 32. The same fill,
         * border, ink, weight and 13px label as `sm`, and the same disabled look; less padding,
         * and the inner radius, so a 24px button keeps the shape of a 32px one (10px on 24px would
         * all but make it a pill).
         */
        xs: "h-6 rounded-inner px-2.5",
        block: "h-10 w-full px-4",
        icon: "size-8 shrink-0",
        iconBlock: "size-10 shrink-0",
        close:
          "relative size-7 shrink-0 border-0 before:absolute before:-inset-0.5 before:content-['']",
      },
    },
    defaultVariants: { variant: "secondary", size: "default" },
  },
);

export type ButtonProps = ComponentProps<"button"> & VariantProps<typeof buttonVariants>;

export function Button({ className, variant, size, type = "button", ...props }: ButtonProps) {
  return (
    <button
      data-slot="button"
      type={type}
      className={cn(buttonVariants({ variant, size }), className)}
      {...props}
    />
  );
}

export { buttonVariants };
