// The Settings category list and its search are pure, so Node runs them against the real catalogs: `npm test`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { categories, categoryDescriptions, categoryTitles, groupLabels, groups } from "../src/pages/settings/model.ts";
import { filterCategories, findSettings } from "../src/pages/settings/search.ts";
import { advancedDefaults, settingsIndex } from "../src/pages/settings/settings-index.ts";

const catalog = (lang: string) => JSON.parse(readFileSync(new URL(`../src/locales/${lang}/translation.json`, import.meta.url), "utf8")) as Record<string, unknown>;
const lookup = (doc: Record<string, unknown>) => (key: string) => {
  const text = key.split(".").reduce<unknown>((v, k) => (v as Record<string, unknown> | undefined)?.[k], doc);
  assert.equal(typeof text, "string", `missing message ${key}`);
  return text as string;
};
const en = lookup(catalog("en"));
const de = lookup(catalog("de"));
const fr = lookup(catalog("fr"));
const slugs = (list: readonly { slug: string }[]) => list.map((c) => c.slug);
// A German reader: the shown language first, English second.
const german = [de, en] as never;
const english = [en] as never;

test("all 28 categories exist once, each in a labelled group", () => {
  assert.equal(categories.length, 28);
  assert.equal(new Set(slugs(categories)).size, 28);
  assert.deepEqual(groups, ["platform", "automation", "streaming", "extras", "system"]);
  for (const c of categories) assert.ok(groupLabels[c.group], c.slug);
});

test("playback, preflight, stall failover and repairs share the streaming group", () => {
  assert.deepEqual(slugs(categories.filter((c) => c.group === "streaming")), ["play", "preflight", "grab", "repair"]);
  assert.equal(en(groupLabels.streaming), "Playback & streaming");
  assert.equal(de(groupLabels.streaming), "Wiedergabe & Streaming");
  assert.ok(fr(groupLabels.streaming));
});

test("every category has a title and description in en, de and fr", () => {
  for (const c of categories) {
    for (const t of [en, de, fr]) {
      assert.ok(t(categoryTitles[c.slug]));
      assert.ok(t(categoryDescriptions[c.slug]));
    }
  }
});

test("search finds categories by English terms", () => {
  assert.equal(filterCategories("", categories, english).length, 28);
  assert.deepEqual(slugs(filterCategories("failover", categories, english)), ["grab"]);
  assert.ok(slugs(filterCategories("playback", categories, english)).includes("play"));
  // Every word has to match, and a group name counts.
  assert.deepEqual(slugs(filterCategories("streaming failover", categories, english)), ["grab"]);
  assert.ok(slugs(filterCategories("streaming", categories, english)).includes("preflight"));
});

test("search finds categories by German terms, and English still works for a German reader", () => {
  assert.ok(slugs(filterCategories("Wiedergabe", categories, german)).includes("play"));
  assert.ok(slugs(filterCategories("Vorabpruefung", categories, german)).length === 0);
  assert.deepEqual(slugs(filterCategories("vorabprufung", categories, german)), ["preflight"]);
  assert.ok(slugs(filterCategories("preflight", categories, german)).includes("preflight"));
  assert.ok(slugs(filterCategories("Stall-Failover", categories, german)).includes("grab"));
});

test("a search that matches nothing returns an empty list, and spaces alone return all", () => {
  assert.deepEqual(filterCategories("zzzzqq", categories, german), []);
  assert.equal(filterCategories("   ", categories, german).length, 28);
});

const matches = (query: string, t: readonly ((key: string) => string)[] = [en]) => findSettings(query, settingsIndex, t as never);
const found = (query: string, t?: readonly ((key: string) => string)[]) => matches(query, t).map((m) => m.entry);
const terms = ["password", "theme", "language", "regex", "retention", "umask", "fallback", "category", "symlink", "strm", "plex", "public url", "2fa", "two-factor", "rate limit", "timeout", "cache", "connections"];

test("every everyday term finds a setting or the page it lives on, in every shown language", () => {
  for (const [name, t] of [["en", [en]], ["de", [de, en]], ["fr", [fr, en]]] as const) {
    for (const term of terms) assert.ok(found(term, t).length > 0, `${name}: ${term}`);
  }
});

test("a config key, accents, a translated label and a synonym match single settings", () => {
  assert.equal(found("queue.nzb_retention_days")[0]?.anchor, "queue-retention");
  assert.ok(found("aufbewahrung", [de, en]).some((s) => s.anchor === "queue-retention"));
  assert.ok(found("retention", [de, en]).some((s) => s.anchor === "queue-retention"));
  assert.ok(found("dark mode").some((s) => s.elsewhere === "account"));
  assert.ok(found("reverse proxy").some((s) => s.anchor === "trusted-proxies"));
  assert.deepEqual(found("zzzzqq"), []);
  assert.deepEqual(found("  "), []);
});

test("whole words come before a match inside a word, and a name before the other text", () => {
  const ports = found("port");
  // The HTTPS port has the word; "Import" only holds the letters.
  assert.equal(ports[0]?.anchor, "tls-port");
  assert.ok(ports.some((s) => s.anchor === "import-strategy"));
});

test("a result says why it was found when its name does not", () => {
  assert.equal(matches("queue.nzb_retention_days")[0]?.why, "queue.nzb_retention_days");
  assert.equal(matches(en("settings.mount.epoch")).find((m) => m.entry.anchor === "mount-epoch-times")?.why, undefined);
  // A word from the hint brings its sentence; a search word is never shown.
  const spare = matches("disk space").find((m) => m.entry.anchor === "card-compact-database");
  assert.match(spare?.why ?? "", /disk/);
  assert.ok(matches("Jellyfin").every((m) => m.why !== en("settings.find.media_server")));
});

test("maintenance jobs and backup storage are found", () => {
  assert.equal(found("compact database")[0]?.anchor, "card-compact-database");
  assert.ok(found("backup folder").some((s) => s.anchor === "backup-dir"));
});

test("every indexed setting has its messages in en, de and fr, and an address", () => {
  for (const s of settingsIndex) {
    for (const t of [en, de, fr]) {
      for (const key of [s.label, s.hint]) if (key) assert.ok(t(key));
      if (s.keywords) assert.ok(s.keywords(t as never));
    }
    assert.ok(s.slug || s.elsewhere, s.label);
  }
});

test("no hint is only a range", () => {
  const walk = (value: unknown, path: string): [string, string][] =>
    typeof value === "string" ? [[path, value]] : Object.entries(value as object).flatMap(([k, v]) => walk(v, `${path}.${k}`));
  for (const lang of ["en", "de", "fr"]) {
    const rangeOnly = walk(catalog(lang), lang).filter(([path, text]) => /hint/.test(path) && /^[\d\s.,]+[–-][\d\s.,]+[^.;:]{0,12}(, [^.]{1,25})?\.?$/.test(text));
    assert.deepEqual(rangeOnly, []);
  }
});

test("the advanced defaults the UI compares with are the documented ones", () => {
  const reference = readFileSync(new URL("../../docs/Settings-Reference.md", import.meta.url), "utf8");
  for (const [path, value] of Object.entries(advancedDefaults)) {
    const row = reference.split("\n").find((line) => line.startsWith(`| \`${path}\` |`));
    assert.ok(row, path);
    const documented = row.split("|")[2]!.trim().replaceAll("`", "");
    const expected = value === true ? "On" : value === false ? "Off" : value === "" ? "Empty" : String(value);
    assert.equal(documented, expected, path);
  }
});
