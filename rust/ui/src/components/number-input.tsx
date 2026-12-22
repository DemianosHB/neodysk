import type { ComponentProps } from "react";
import { Input } from "@/components/ui/input";

/**
 * A number of a form draft. It passes on exactly what is typed: an empty field is `NaN`, never 0, so the draft
 * counts as changed and `required` stops the save.
 */
export function NumberInput({ value, onChange, ...props }: { value: number; onChange: (value: number) => void } & Omit<ComponentProps<typeof Input>, "type" | "value" | "onChange">) {
  return <Input type="number" required value={Number.isNaN(value) ? "" : value} onChange={(e) => onChange(e.target.valueAsNumber)} {...props} />;
}
