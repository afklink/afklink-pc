import { useEffect, useState } from "react";
import { useT } from "../i18n";
import { type WholeScreenPerson, wholeScreenPeople } from "../lib/whole-screen";
import { type BindingDto, setWholeScreen } from "../tauri";
import { bindingName, PersonName } from "./AccessScreen";
import { ShowQuestion } from "./GamePage";
import { settle, useGameOnly } from "./GamesSettings";
import { Card, Row } from "./ui/card";
import { Switch } from "./ui/switch";

const log = (what: string) => {
  // biome-ignore lint/suspicious/noConsole: the owner's press, once per press
  console.debug(`[games] the whole screen: ${what}`);
};

/**
 * «Кто видит весь экран»: a switch for the owner and each guest, showing the state as answered,
 * never the press. Turning a guest on asks first. Nothing before the first answer.
 */
export function WholeScreenPage({ bindings }: { bindings: BindingDto[] }) {
  const t = useT();
  const [dto, setDto] = useGameOnly(bindings);
  /** The guest the question is about. */
  const [asking, setAsking] = useState<number | null>(null);
  const people = dto === null ? [] : wholeScreenPeople(dto, bindings);
  const asked = people.find((p) => !p.owner && p.binding.telegram_user_id === asking);
  const gone = asking !== null && asked === undefined;
  useEffect(() => {
    if (!gone) return;
    log("the question goes: the person is a guest no more");
    setAsking(null);
  }, [gone]);
  if (dto === null) return null;

  const set = (p: WholeScreenPerson, on: boolean) => {
    const id = p.binding.telegram_user_id;
    log(`${p.owner ? "the owner" : `guest #${id}`} → ${on ? "on" : "off"}`);
    void settle(`set_whole_screen(${on})`, setWholeScreen(id, on), setDto);
  };
  const press = (p: WholeScreenPerson, on: boolean) => {
    if (p.owner || !on) {
      set(p, on);
      return;
    }
    log(`guest #${p.binding.telegram_user_id} → on: asked first`);
    setAsking(p.binding.telegram_user_id);
  };

  return (
    <div className="animate-fade-in pb-2">
      <p className="mb-2 px-1 text-body text-muted">{t("app.wholeScreenOthers")}</p>
      <Card as="ul" aria-label={t("app.wholeScreenTitle")}>
        {people.map((p) => {
          const { name, handle } = bindingName(p.binding);
          return (
            <Row
              as="li"
              key={p.binding.telegram_user_id}
              density="person"
              className="flex items-center gap-3"
            >
              <PersonName name={name} handle={handle} owner={p.owner} />
              <Switch
                aria-label={handle ? `${name}, ${handle}` : name}
                checked={p.on}
                onCheckedChange={(on) => press(p, on)}
              />
            </Row>
          );
        })}
        {people.every((p) => p.owner) ? (
          <Row as="li" density="person">
            <p className="text-body text-muted">{t("devices.guestsEmpty")}</p>
          </Row>
        ) : null}
      </Card>
      {asked ? (
        <ShowQuestion
          title={t("app.wholeScreenAskTitle")}
          text={t("app.wholeScreenAskText", { user: bindingName(asked.binding).name })}
          confirm={t("app.wholeScreenAskConfirm")}
          onConfirm={() => {
            setAsking(null);
            set(asked, true);
          }}
          onCancel={() => {
            log(`guest #${asked.binding.telegram_user_id} → on: cancelled`);
            setAsking(null);
          }}
        />
      ) : null}
    </div>
  );
}
