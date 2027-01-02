import assert from "node:assert/strict";
import { test } from "node:test";
import { changedRules, describeRule, exportRules, readRules } from "../src/lib/rules-share.ts";

const read = (document: string) => {
  const result = readRules(document);
  assert.ok(result.ok);
  return result.rules;
};
const document = (rules: object, extra: object = {}) => JSON.stringify({ kind: "neodysk-search-rules", version: 1, name: "n", rules, ...extra });

test("an export reads back as the same rules, and left out fields are unset", () => {
  const rules = read(document({ maxPerResolution: 2, audio: { prefer: ["atmos"] }, patterns: [{ name: "a", pattern: "b", score: -1 }] }));
  assert.deepEqual(rules.audio, { require: [], prefer: ["atmos"], exclude: [] });
  assert.equal(rules.minScore, null);
  assert.deepEqual(read(exportRules("x", rules)), rules);
});

test("an export holds the name and the rules only", () => {
  assert.deepEqual(Object.keys(JSON.parse(exportRules("x", read(document({}))))), ["kind", "version", "name", "rules"]);
});

test("another document, a newer version and unknown fields are told apart", () => {
  const problem = (text: string) => {
    const result = readRules(text);
    return result.ok ? "" : result.problem;
  };
  assert.equal(problem("{"), "json");
  assert.equal(problem("{}"), "kind");
  assert.equal(problem(document({}, { version: 2 })), "version");
  for (const text of [
    document({ newRule: 1 }),
    document({}, { token: "t" }),
    document({ audio: { prefer: "atmos" } }),
    document({ patterns: [{ name: "a", flags: "i" }] }),
    document({ patterns: [{ score: 7 }] }),
    document({ patterns: [{ name: "a", pattern: "", score: 1 }] }),
    document({ maxPerResolution: -1 }),
    document({ constructor: 1 }),
  ])
    assert.equal(problem(text), "fields", text);
});

test("only the rules that differ are listed", () => {
  const before = read(document({ movieSize: { maxMb: 5 }, sortOrder: ["size"] }));
  const after = read(document({ sortOrder: ["size"], group: { exclude: ["g"] } }));
  assert.deepEqual(changedRules(before, after), ["group", "movieSize"]);
  assert.equal(describeRule("movieSize", before), "0–5 MB");
  assert.equal(describeRule("movieSize", after), "");
  assert.equal(describeRule("group", after), "−g");
});
