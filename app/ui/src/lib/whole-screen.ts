import type { Locale, Translator } from "@afklink/i18n/pc";

import type { BindingDto, GameOnlyDto, StatusDto } from "../tauri";
import { guestsCount } from "./party";

/** Who sees the whole screen under «Показывать только игры»: a person and their switch. */
export interface WholeScreenPerson {
  binding: BindingDto;
  owner: boolean;
  on: boolean;
}

/**
 * The PC's people with their switches, the owner first. On is being in `whole_screen_guests`; the
 * owner is on by `for_guests` too. A person with no role (a server older than roles) is left out:
 * they see the games only, whatever the list says.
 */
export function wholeScreenPeople(dto: GameOnlyDto, bindings: BindingDto[]): WholeScreenPerson[] {
  const listed = new Set(dto.whole_screen_guests);
  return [
    ...bindings
      .filter((b) => b.role === "owner")
      .map((binding) => ({
        binding,
        owner: true,
        on: dto.for_guests || listed.has(binding.telegram_user_id),
      })),
    ...bindings
      .filter((b) => b.role === "guest")
      .map((binding) => ({ binding, owner: false, on: listed.has(binding.telegram_user_id) })),
  ];
}

/**
 * The caption of «Кто видит весь экран»: who does now — with the mode off, everyone. None until the
 * server's list is heard this run: who has access is not known, so nor is who sees what.
 */
export function wholeScreenCaption(
  t: Translator,
  locale: Locale,
  dto: GameOnlyDto,
  { bindings, bindings_known }: Pick<StatusDto, "bindings" | "bindings_known">,
): string | null {
  if (!bindings_known) return null;
  if (!dto.enabled) return t("app.wholeScreenEveryone");
  const on = wholeScreenPeople(dto, bindings).filter((p) => p.on);
  const owner = on.some((p) => p.owner);
  const guests = on.filter((p) => !p.owner).length;
  if (guests === 0) return t(owner ? "app.wholeScreenOwnerOnly" : "app.wholeScreenNobody");
  const count = guestsCount(t, locale, guests);
  return owner ? t("app.wholeScreenOwnerAnd", { guests: count }) : count;
}
