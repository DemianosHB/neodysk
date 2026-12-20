// The Settings category list and its search are pure, so Node runs them against the real catalogs: `npm test`.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { categories, categoryDescriptions, categoryTitles, groupLabels, groups } from "../src/pages/settings/model.ts";
import { filterCategories } from "../src/pages/settings/search.ts";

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
