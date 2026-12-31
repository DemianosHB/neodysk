import { type ComponentProps, useState } from "react";
import { Input } from "@/components/ui/input";
import { fromUnit, toUnit } from "../units";

/**
 * A number of a form draft. It passes on exactly what is typed: an empty field is `NaN`, never 0, so the draft
 * counts as changed and `required` stops the save.
 */
export function NumberInput({ value, onChange, ...props }: { value: number; onChange: (value: number) => void } & Omit<ComponentProps<typeof Input>, "type" | "value" | "onChange">) {
  return <Input type="number" required value={Number.isNaN(value) ? "" : value} onChange={(e) => onChange(e.target.valueAsNumber)} {...props} />;
}

/**
 * Points at the first empty or out-of-range number of a form. A button that sends a draft without submitting the form
 * asks this first, because an empty number would reach the server as null.
 */
export function hasInvalidNumber(form: HTMLFormElement | null) {
  const input = form?.querySelector<HTMLInputElement>('input[type="number"]:invalid');
  input?.reportValidity();
  return !!input;
}

/**
 * A stored number typed in a larger unit, such as bytes as MB. Only typing changes the stored value, so one that
 * is not a whole number of units stays as it is. Empty is `NaN`, as in `NumberInput`; `min` and `max` are in the unit.
 */
export function UnitInput({
  value,
  unit,
  onChange,
  ...props
}: { value: number; unit: number; onChange: (value: number) => void } & Omit<ComponentProps<typeof Input>, "type" | "value" | "onChange">) {
  const show = (stored: number) => (Number.isNaN(stored) ? "" : toUnit(stored, unit));
  const [text, setText] = useState(() => show(value));
  // A value set from outside, such as a discarded draft, replaces what was typed.
  if (!Object.is(fromUnit(text, unit) ?? NaN, value)) setText(show(value));
  return (
    <Input
      type="number"
      step="any"
      required
      value={text}
      onChange={(e) => {
        setText(e.target.value);
        onChange(fromUnit(e.target.value, unit) ?? NaN);
      }}
      {...props}
    />
  );
}
