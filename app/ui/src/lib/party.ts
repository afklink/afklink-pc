import { type Locale, pluralRu, type TranslationKey, type Translator } from "@afklink/i18n/pc";

import type {
  BindingDto,
  BindingRole,
  TrustedDeviceDto,
  TrustedDto,
  TrustedPartyDto,
} from "../tauri";

/**
 * The parties in «Доступ» (party spec §3.1, process §6): a card per party the PC is in. The server
 * says who is a guest here through which party (`BindingDto.parties`) and whose binding lives through
 * parties alone (`via: "party"`); the trusted list says whose device a party's leader let in
 * (`TrustedDeviceDto.party_id`). A server that does not say leaves the devices alone to tell.
 *
 * Who stands where: a person bound through parties alone stands under the card of each of those
 * parties (with their devices, or a plain row while they have none) and not in the list; anyone with
 * a personal reason stays in the list, with «также в пати "…"» when they are in a party too.
 */

/** A party's card. */
export interface PartyCard {
  party: TrustedPartyDto;
  /** Telegram ids of the party's guests on this PC: bound through it, or with a device it let in. */
  guests: number[];
  /** How many of them have a device this party's leader let in here. */
  entered: number;
}

/** The PC's parties, each with its guests; none from an older agent or a damaged list. */
export function partyCards(
  trusted: TrustedDto | null,
  bindings: readonly BindingDto[],
): PartyCard[] {
  if (trusted === null || trusted.state === "damaged") return [];
  return (trusted.parties ?? []).map((party) => {
    const id = party.party_id;
    const entered = trusted.people
      .filter((p) => p.devices.some((d) => d.party_id === id))
      .map((p) => p.telegram_user_id);
    const bound = bindings
      .filter((b) => b.role !== "owner" && (b.parties ?? []).includes(id))
      .map((b) => b.telegram_user_id);
    return { party, guests: [...new Set([...bound, ...entered])], entered: entered.length };
  });
}

/**
 * The cards a person stands under rather than in the list (ids, in the cards' order); empty: they
 * stay in the list. `binding` is theirs (null: none); `devices` theirs in the trusted list.
 *
 * - The owner, and anyone the server names with a personal reason (no `via`, some `parties`): the
 *   list.
 * - `via: "party"`: under each card of their parties (with or without devices).
 * - The server does not say (an older one, or no binding): under the cards of their devices when
 *   every device of theirs came by a party the PC is in.
 */
export function cardsOf(
  cards: readonly PartyCard[],
  binding: BindingDto | null,
  devices: readonly TrustedDeviceDto[] | null,
  owner: boolean,
): string[] {
  if (owner) return [];
  const ids = cards.map((c) => c.party.party_id);
  const parties = binding?.parties ?? [];
  if (binding?.via === "party") {
    const under = ids.filter((id) => parties.includes(id));
    if (under.length > 0) return under;
  } else if (parties.length > 0) {
    return [];
  }
  if (devices === null || devices.length === 0) return [];
  if (!devices.every((d) => d.party_id != null && ids.includes(d.party_id))) return [];
  return ids.filter((id) => devices.some((d) => d.party_id === id));
}

/** The leader as the card names him: the first name, else the @handle, else the #id. */
export function leaderName(party: TrustedPartyDto): string {
  const l = party.leader;
  return l.first_name ?? (l.username ? `@${l.username}` : `#${l.telegram_user_id}`);
}

const GUESTS = {
  one: "app.partyGuestsOne",
  few: "app.partyGuestsFew",
  many: "app.partyGuestsMany",
} as const satisfies Record<string, TranslationKey>;

/** «1 гость», «2 гостя», «8 гостей»; `n` is not 0. */
export function guestsCount(t: Translator, locale: Locale, n: number): string {
  const key = locale === "ru" ? pluralRu(n, GUESTS) : n === 1 ? GUESTS.one : GUESTS.many;
  return t(key, { count: n });
}

/** «Лидер: Лёха · 8 гостей», or «… · гостей пока нет». */
export function delegationLine(
  t: Translator,
  locale: Locale,
  party: TrustedPartyDto,
  guests: number,
): string {
  return t("app.partyDelegation", {
    leader: leaderName(party),
    guests: guests === 0 ? t("app.partyGuestsNone") : guestsCount(t, locale, guests),
  });
}

/**
 * What else holds a person here, as «также в пати "Орлы"» for each of the cards that have them as a
 * guest, but `except` (the card the row stands under; null: a row in the list) — so removing the PC
 * from one party alone is not read as closing it to them.
 */
export function alsoIn(
  t: Translator,
  cards: readonly PartyCard[],
  except: string | null,
  userId: number,
): string {
  return cards
    .filter((c) => c.party.party_id !== except && c.guests.includes(userId))
    .map((c) => t("app.partyAlsoIn", { party: c.party.party }))
    .join(" · ");
}

/** A sentence cut around one value: `name` null when the sentence does not have it. */
export interface Around {
  before: string;
  name: string | null;
  after: string;
}

/** Where the value goes in a sentence, cut apart there. */
const MARK = "\u0000";

/**
 * `key` said with `values`, cut around the value of `slot` (`shown`), so the window can cut that
 * value alone and never the words around it: «Убрать ПК из пати "» «Орлы» «"», «Новый гость: »
 * «Коля» «». A sentence without the slot is all `before`.
 */
export function around(
  t: Translator,
  key: TranslationKey,
  values: Record<string, string>,
  slot: string,
  shown: string,
): Around {
  const text = t(key, { ...values, [slot]: MARK });
  const at = text.indexOf(MARK);
  if (at < 0) return { before: text, name: null, after: "" };
  return { before: text.slice(0, at), name: shown, after: text.slice(at + MARK.length) };
}

/**
 * «Убрать ПК из пати» may be pressed: no session other than a confirmed owner's is live or pending
 * (`clean`). It is an organ of trust (party spec §6): the agent refuses it `session` otherwise,
 * whatever the window shows; the window shows it disabled, as every trust control.
 */
export function leaveOffered(trusted: TrustedDto | null): boolean {
  return trusted?.clean === true;
}

/**
 * The wait for the leader (process §6, the card's two states «гости пати» / «ждёт лидера»): with
 * «Доверенные устройства» on, nobody has a device this party's leader let in here yet — whether the
 * party has guests bound here or none at all.
 */
export function waitsForLeader(card: PartyCard, mode: boolean): boolean {
  return mode && card.entered === 0;
}

/**
 * The question about leaving `partyId` has nothing left to ask: the party is gone from the list (left
 * by the server's word meanwhile). A list not read yet says nothing.
 */
export function partyQuestionGone(trusted: TrustedDto | null, partyId: string): boolean {
  if (trusted === null) return false;
  return trusted.parties?.some((p) => p.party_id === partyId) !== true;
}

/**
 * The party the notes about removing a person's devices name: the first the PC is in that let one
 * of `devices` in, else the first that holds the person here (`binding`); null: none.
 */
export function devicesParty(
  trusted: TrustedDto | null,
  devices: readonly TrustedDeviceDto[] | null,
  binding: BindingDto | null,
): TrustedPartyDto | null {
  const ids = [...(devices ?? []).map((d) => d.party_id), ...(binding?.parties ?? [])];
  for (const id of ids) {
    const p = trusted?.parties?.find((x) => x.party_id === id);
    if (p) return p;
  }
  return null;
}

/**
 * Whether `partyId` is all that lets the person in, so «Убрать ПК из пати» closes the PC to them: a
 * binding through that party alone, or none at all. Personal access or another party: no.
 */
export function onlyPartyHolds(binding: BindingDto | null, partyId: string): boolean {
  if (binding === null) return true;
  return binding.via === "party" && (binding.parties ?? []).every((id) => id === partyId);
}

/**
 * «Убрать доступ?» on a guest a party holds here too (`BindingDto.parties`): what goes and what
 * stays — they stay a guest through the party (`app.revokePartyStaysOne` by its name,
 * `app.revokePartyStaysMany` for several); their listed devices that did not come through a party
 * leave the list — a leader can bring them back only into a party the PC's list names
 * (`app.revokeDevicesNoteAgain` otherwise); and their session from such a device ends. One party
 * the PC's list does not name: `app.revokePartyStaysUnnamed`. Nobody else: no lines — with no party
 * to stay through, every device goes with the access.
 */
export function revokeStays(
  t: Translator,
  trusted: TrustedDto | null,
  binding: BindingDto | null,
  user: string,
): string[] {
  const parties = binding?.parties ?? [];
  if (binding?.role !== "guest" || parties.length === 0) return [];
  const lines: string[] = [];
  if (parties.length > 1) {
    lines.push(t("app.revokePartyStaysMany", { user, count: parties.length }));
  } else {
    const party = trusted?.parties?.find((p) => p.party_id === parties[0]);
    lines.push(
      party
        ? t("app.revokePartyStaysOne", { user, party: party.party })
        : t("app.revokePartyStaysUnnamed", { user }),
    );
  }
  const person = trusted?.people.find((p) => p.telegram_user_id === binding.telegram_user_id);
  const go = (person?.devices ?? []).filter((d) => d.role === "guest" && d.through_party === false);
  const mode = trusted?.trusted_mode === true;
  const leader = trusted?.parties?.some((p) => parties.includes(p.party_id)) === true;
  if (go.length > 0) {
    lines.push(t(leader ? "app.revokeDevicesNote" : "app.revokeDevicesNoteAgain"));
  }
  if (go.some((d) => d.in_session)) {
    lines.push(t(mode ? "app.revokeDevicesLive" : "app.revokeDevicesLiveObserve"));
  }
  return lines;
}

/**
 * «Убрать ПК из пати»'s lines: with «Доверенные устройства» on, someone with personal access here
 * whose device leaves with the party is told to need it added again. A device is the party's when
 * its leader let it in, or when it came through a party by a device on the list; one whose way in
 * cannot be read off the list counts too.
 */
export function leaveNotes(
  t: Translator,
  trusted: TrustedDto | null,
  bindings: readonly BindingDto[],
  partyId: string,
): string[] {
  const lines = [t("app.partyLeaveNote")];
  if (trusted?.trusted_mode !== true) return lines;
  const byKey = new Map(trusted.people.flatMap((p) => p.devices).map((d) => [d.key_id, d]));
  const goes = (d: TrustedDeviceDto): boolean => {
    if (d.role !== "guest" || d.through_party !== true) return false;
    const seen = new Set<string>();
    let at: TrustedDeviceDto | undefined = d;
    while (at !== undefined && at.party_id == null && !seen.has(at.key_id)) {
      seen.add(at.key_id);
      at = at.by_key_id === null ? undefined : byKey.get(at.by_key_id);
    }
    return at?.party_id == null || at.party_id === partyId;
  };
  const personal = new Set(
    bindings.filter((b) => b.role !== "owner" && b.via !== "party").map((b) => b.telegram_user_id),
  );
  if (trusted.people.some((p) => personal.has(p.telegram_user_id) && p.devices.some(goes))) {
    lines.push(t("app.partyLeaveDevicesNote"));
  }
  return lines;
}

/** The words on the button that takes a person's binding away. */
export type RevokeKey = "app.revokeAccess" | "app.removeAccess";

/**
 * «Убрать доступ» on a guest, held by a party too or not; «Отвязать» on the owner and on anyone
 * whose role is not known. The action is the same.
 */
export function revokeKey(person: { role?: BindingRole | null }): RevokeKey {
  return person.role === "guest" ? "app.removeAccess" : "app.revokeAccess";
}

/**
 * A guest only through parties: nothing personal to take from them, so no «Убрать доступ», in
 * «Доступ» and in the journal alike — who comes through a party is its leader's to decide.
 */
export function onlyThroughParties(person: {
  via?: BindingDto["via"] | undefined;
  role?: BindingRole | null;
}): boolean {
  return person.via === "party" && person.role !== "owner";
}

/** The button a journal's entry offers on the person, or null (`onlyThroughParties`). */
export function journalRevokeKey(binding: BindingDto): RevokeKey | null {
  return onlyThroughParties(binding) ? null : revokeKey(binding);
}

/**
 * The lines over «Отвязать?»'s buttons: the owner's request note (`app.unbindOwnerNote`) on the
 * owner, then what stays through a party (`revokeStays`).
 */
export function revokeNotes(t: Translator, owner: boolean, stays: readonly string[]): string[] {
  return [...(owner ? [t("app.unbindOwnerNote")] : []), ...stays];
}
