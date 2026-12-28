import type { TranslationKey } from "@afklink/i18n/pc";
import { useId } from "react";
import { useT } from "../i18n";
import { type StatusDto, setDarkScreen, setKeepAwake } from "../tauri";
import { Row } from "./ui/card";
import { Label } from "./ui/input";
import { Switch } from "./ui/switch";

/**
 * «Затемнять монитор» and «Не давать ПК засыпать», in Settings → «Этот ПК»: rows of its plate. Rust
 * applies, saves and logs each change; the next status read shows what is in effect.
 */
export function DisplayPowerRows({
  status,
  onRefresh,
}: {
  status: StatusDto;
  onRefresh: () => void;
}) {
  const apply = (name: string, set: (enabled: boolean) => Promise<void>) => (enabled: boolean) => {
    set(enabled).then(onRefresh, (e: unknown) => {
      console.warn(`[ipc] ${name}(${enabled}) failed: ${String(e)}`);
      onRefresh();
    });
  };
  return (
    <>
      <SwitchRow
        label="app.darkScreen"
        hint="app.darkScreenHint"
        checked={status.dark_screen}
        onChange={apply("set_dark_screen", setDarkScreen)}
      />
      <SwitchRow
        label="app.keepAwake"
        hint="app.keepAwakeHint"
        checked={status.keep_awake}
        onChange={apply("set_keep_awake", setKeepAwake)}
      />
    </>
  );
}

function SwitchRow({
  label,
  hint,
  checked,
  onChange,
}: {
  label: TranslationKey;
  hint: TranslationKey;
  checked: boolean;
  onChange: (enabled: boolean) => void;
}) {
  const t = useT();
  const id = useId();
  const hintId = useId();
  return (
    <Row density="option" className="flex items-center justify-between gap-3">
      <div className="min-w-0">
        <Label htmlFor={id} className="cursor-pointer">
          {t(label)}
        </Label>
        <p id={hintId} className="mt-0.5 text-balance text-hint text-muted">
          {t(hint)}
        </p>
      </div>
      <Switch id={id} aria-describedby={hintId} checked={checked} onCheckedChange={onChange} />
    </Row>
  );
}
