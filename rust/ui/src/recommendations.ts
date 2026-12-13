/** Pure helpers of the recommendations page. */

type Changes = Record<string, unknown>;

/**
 * Several findings' changes as one patch. Objects merge key by key; a list of entries with
 * ids (the providers) merges entry by entry, so two findings on one provider both stay.
 */
export function mergeChanges(all: Changes[]): Changes {
  const merge = (a: unknown, b: unknown): unknown => {
    if (Array.isArray(a) && Array.isArray(b)) {
      const out = a.map((entry) => ({ ...(entry as Changes) }));
      for (const entry of b as Changes[]) {
        const at = out.findIndex((x) => x.id !== undefined && x.id === entry.id);
        if (at < 0) out.push(entry);
        else out[at] = merge(out[at], entry) as Changes;
      }
      return out;
    }
    if (a && b && typeof a === "object" && typeof b === "object" && !Array.isArray(a) && !Array.isArray(b)) {
      const out: Changes = { ...(a as Changes) };
      for (const [key, value] of Object.entries(b as Changes)) out[key] = key in out ? merge(out[key], value) : value;
      return out;
    }
    return b;
  };
  return all.reduce<Changes>((acc, changes) => merge(acc, changes) as Changes, {});
}
