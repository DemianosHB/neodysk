// Export and import of a search profile's release rules (#1382). Pure, so `npm test` runs it under
// Node. The document holds the rules and a name only: never a token, indexer names or settings.
import type { ProfileRules } from "../api/fork";

export const RULES_KIND = "neodysk-search-rules";
export const RULES_VERSION = 1;

type Check = (value: unknown) => boolean;

const object = (value: unknown): value is Record<string, unknown> => typeof value === "object" && value !== null && !Array.isArray(value);
const text: Check = (v) => typeof v === "string";
const count: Check = (v) => typeof v === "number" && Number.isInteger(v) && v >= 0;
const score: Check = (v) => typeof v === "number" && Number.isInteger(v);
const list = (item: Check): Check => (v) => Array.isArray(v) && v.every(item);
const fields = (shape: Record<string, Check>): Check => (v) =>
  object(v) && Object.entries(v).every(([key, value]) => Object.hasOwn(shape, key) && shape[key]!(value));

const values = fields({ require: list(text), prefer: list(text), exclude: list(text) });
const size = fields({ minMb: count, maxMb: count });
const patternFields = fields({ name: text, pattern: text, score });
// Nothing is filled in here: a missing or empty pattern would match every release.
const pattern: Check = (v) => patternFields(v) && object(v) && "name" in v && "score" in v && typeof v.pattern === "string" && v.pattern !== "";

/** Every field of `Rules` in crates/search/src/rules.rs; the server checks the values when saving. */
const SHAPE: Record<keyof ProfileRules, Check> = {
  resolution: values,
  source: values,
  hdr: values,
  videoCodec: values,
  audio: values,
  group: values,
  movieSize: size,
  episodeSize: size,
  sortOrder: list(text),
  maxPerResolution: count,
  patterns: list(pattern),
  minScore: (v) => v === null || score(v),
};

const emptyValues = () => ({ require: [], prefer: [], exclude: [] });
const emptyRules = (): ProfileRules => ({
  resolution: emptyValues(),
  source: emptyValues(),
  hdr: emptyValues(),
  videoCodec: emptyValues(),
  audio: emptyValues(),
  group: emptyValues(),
  movieSize: { minMb: 0, maxMb: 0 },
  episodeSize: { minMb: 0, maxMb: 0 },
  sortOrder: [],
  maxPerResolution: 0,
  patterns: [],
  minScore: null,
});

/** Fields a document leaves out are unset, as the server reads them. */
function complete(rules: Partial<ProfileRules>): ProfileRules {
  const out = emptyRules();
  for (const [key, value] of Object.entries(rules)) {
    const base = out[key as keyof ProfileRules];
    Object.assign(out, { [key]: object(base) && object(value) ? { ...base, ...value } : value });
  }
  out.patterns ??= [];
  return out;
}

export function exportRules(name: string, rules: ProfileRules): string {
  return JSON.stringify({ kind: RULES_KIND, version: RULES_VERSION, name, rules }, null, 2);
}

export type ImportProblem = "json" | "kind" | "version" | "fields";
export type Imported = { ok: true; name: string; rules: ProfileRules } | { ok: false; problem: ImportProblem };

export function readRules(document: string): Imported {
  let data: unknown;
  try {
    data = JSON.parse(document);
  } catch {
    return { ok: false, problem: "json" };
  }
  if (!object(data) || data.kind !== RULES_KIND) return { ok: false, problem: "kind" };
  if (data.version !== RULES_VERSION) return { ok: false, problem: "version" };
  const rules = data.rules;
  const known = fields({ kind: text, version: score, name: text, rules: fields(SHAPE) });
  if (!known(data) || !object(rules)) return { ok: false, problem: "fields" };
  return { ok: true, name: typeof data.name === "string" ? data.name : "", rules: complete(rules as Partial<ProfileRules>) };
}

/** The rules `next` would change, in the order of the editor. */
export function changedRules(current: ProfileRules, next: ProfileRules): (keyof ProfileRules)[] {
  const a = complete(current);
  const b = complete(next);
  // Key order differs between the two sources, so objects are compared by their sorted keys.
  const stable = (v: unknown): string =>
    JSON.stringify(v, (_, x: unknown) => (object(x) ? Object.fromEntries(Object.entries(x).sort(([k], [l]) => k.localeCompare(l))) : x));
  return (Object.keys(SHAPE) as (keyof ProfileRules)[]).filter((key) => stable(a[key]) !== stable(b[key]));
}

/** One rule as short text for the confirmation; empty when unset. */
export function describeRule(key: keyof ProfileRules, rules: ProfileRules): string {
  const r = complete(rules);
  switch (key) {
    case "movieSize":
    case "episodeSize":
      return r[key].minMb || r[key].maxMb ? `${r[key].minMb}–${r[key].maxMb || "∞"} MB` : "";
    case "sortOrder":
      return r.sortOrder.join(" → ");
    case "maxPerResolution":
      return r.maxPerResolution ? String(r.maxPerResolution) : "";
    case "minScore":
      return r.minScore == null ? "" : String(r.minScore);
    case "patterns":
      return (r.patterns ?? []).map((p) => `${p.name} ${p.pattern} (${p.score})`).join(", ");
    default:
      return (["require", "prefer", "exclude"] as const)
        .flatMap((mode) => r[key][mode].map((v) => `${{ require: "=", prefer: "+", exclude: "−" }[mode]}${v}`))
        .join(" ");
  }
}
