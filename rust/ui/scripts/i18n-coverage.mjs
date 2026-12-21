// Per-language coverage of the English catalog, shared by `npm run i18n:status` and the build
// (vite.config.ts computes the same numbers, so the language picker can hide a half-done catalog).
import { readdirSync, readFileSync } from "node:fs";
import { fileURLToPath } from "node:url";

const localesDir = fileURLToPath(new URL("../src/locales/", import.meta.url));

/** Flattens a nested catalog to dot-separated leaf paths. */
function flatten(object, prefix = "") {
  const out = {};
  for (const [key, value] of Object.entries(object)) {
    const path = prefix ? `${prefix}.${key}` : key;
    if (value != null && typeof value === "object") Object.assign(out, flatten(value, path));
    else out[path] = value;
  }
  return out;
}

const readCatalog = (tag) => JSON.parse(readFileSync(`${localesDir}${tag}/translation.json`, "utf8"));

/**
 * Coverage of every catalog against English: `{ [tag]: { total, translated, percent, missing } }`.
 * A key counts as translated when the other language has a non-empty string at the same path; an
 * empty string shows the English text (`returnEmptyString: false`), so it counts as missing.
 */
export function languageCoverage() {
  const source = flatten(readCatalog("en"));
  const total = Object.keys(source).length;
  const report = { en: { total, translated: total, percent: 100, missing: [] } };
  for (const entry of readdirSync(localesDir, { withFileTypes: true })) {
    const tag = entry.name;
    if (!entry.isDirectory() || tag === "en") continue;
    const catalog = flatten(readCatalog(tag));
    const missing = Object.keys(source).filter((key) => {
      const value = catalog[key];
      return typeof value !== "string" || value === "";
    });
    report[tag] = {
      total,
      translated: total - missing.length,
      percent: (100 * (total - missing.length)) / total,
      missing,
    };
  }
  return report;
}
