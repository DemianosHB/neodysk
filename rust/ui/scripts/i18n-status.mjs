// `npm run i18n:status`: per-language coverage against the English catalog, with the missing keys.
// English is the source; a language below 100 % falls back to English per key, and below the picker
// threshold (i18n.ts) it does not show in the language picker at all.
import { languageCoverage } from "./i18n-coverage.mjs";

const report = languageCoverage();
const tags = Object.keys(report).sort((a, b) => (a === "en" ? -1 : b === "en" ? 1 : a.localeCompare(b)));
const width = Math.max(...tags.map((tag) => tag.length));

for (const tag of tags) {
  const { total, translated, percent, missing } = report[tag];
  const label = tag === "en" ? " (source)" : "";
  console.log(`${tag.padEnd(width)}  ${String(translated).padStart(4)}/${total}  ${percent.toFixed(1).padStart(5)}%${label}`);
  for (const key of missing) console.log(`  missing  ${key}`);
}
