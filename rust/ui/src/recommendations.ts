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

/** What `changes` sets differently from `saved`: the same shape with only the values that differ. */
function onlyChanged(changes: unknown, saved: unknown): unknown {
  if (Array.isArray(changes) && Array.isArray(saved)) {
    return changes
      .map((entry: Changes) => {
        const was = saved.find((x: Changes) => x.id !== undefined && x.id === entry.id) as Changes | undefined;
        const diff = (onlyChanged(entry, was) ?? {}) as Changes;
        return Object.keys(diff).length ? { ...diff, id: entry.id } : undefined;
      })
      .filter((entry) => entry !== undefined);
  }
  if (changes && typeof changes === "object" && saved && typeof saved === "object") {
    const out: Changes = {};
    for (const [key, value] of Object.entries(changes as Changes)) {
      const diff = onlyChanged(value, (saved as Changes)[key]);
      if (diff !== undefined && !(Array.isArray(diff) && diff.length === 0) && !(typeof diff === "object" && diff !== null && !Array.isArray(diff) && Object.keys(diff).length === 0)) out[key] = diff;
    }
    return out;
  }
  return JSON.stringify(changes) === JSON.stringify(saved) ? undefined : changes;
}

/**
 * The findings' changes as one patch. A finding on a provider carries the whole provider
 * list with current values for everything it does not change, so each finding first
 * shrinks to what it really changes, and the sum is laid over the saved settings.
 * `saved[i]` holds the saved values for `changes[i]`.
 */
export function combineFindings(findings: { changes: Changes; undo: Changes }[]): Changes {
  const saved = mergeChanges(findings.map((f) => f.undo));
  const diffs = findings.map((f) => onlyChanged(f.changes, f.undo) as Changes);
  return mergeChanges([saved, mergeChanges(diffs)]);
}
