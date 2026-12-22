// A stored number shown in a larger unit. The draft is a string, so what is typed stays as typed; an unedited
// value converts back to exactly what was stored.

/** The stored value in `unit`s, as the field shows it; empty when nothing is stored. */
export function toUnit(stored: number | null | undefined, unit: number): string {
  return stored == null ? "" : String(stored / unit);
}

/** The typed value back in the stored unit, rounded to a whole number. Empty is `null`. */
export function fromUnit(typed: string, unit: number): number | null {
  return typed.trim() === "" ? null : Math.round(Number(typed) * unit);
}
