// `nextReset` and `usageBar` are the whole decision behind the indexer bars: no React, no i18n.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { nextReset, usageBar } from "../src/lib/indexer.ts";

const at = (hour: number, minute = 0) => Date.UTC(2026, 11, 10, hour, minute);

const HOUR = 3_600_000;

test("a fixed reset hour counts down to that hour of the day", () => {
  assert.deepEqual(nextReset(at(6), 6, at(3)), { kind: "fixed", remainingMs: 3 * HOUR, hour: 6 });
  assert.deepEqual(nextReset(at(6), 6, at(5, 59)), { kind: "fixed", remainingMs: 60_000, hour: 6 });
  assert.deepEqual(nextReset(at(0) + 86_400_000, 0, at(0)), { kind: "fixed", remainingMs: 86_400_000, hour: 0 });
});

test("an hour outside 0 to 23 is the rolling window, never a fixed one", () => {
  for (const hour of [null, undefined, -1, 24, 30]) {
    assert.equal(nextReset(at(6), hour, at(3)).kind, "rolling", String(hour));
  }
});

test("a reset that already passed reads as passed", () => {
  assert.equal(nextReset(at(6), 6, at(6)).kind, "passed");
  assert.equal(nextReset(at(6), 6, at(9)).kind, "passed");
});

test("an indexer without a limit has no cap to fill", () => {
  for (const limit of [null, undefined, 0, -1]) {
    assert.deepEqual(usageBar(12, limit), { capped: false, filled: 0, tone: "primary" }, String(limit));
  }
});

test("a bar fills against its limit and warns from 80 percent", () => {
  assert.deepEqual(usageBar(0, 100), { capped: true, filled: 0, tone: "primary" });
  assert.deepEqual(usageBar(25, 100), { capped: true, filled: 25, tone: "primary" });
  assert.deepEqual(usageBar(80, 100), { capped: true, filled: 80, tone: "warning" });
  assert.deepEqual(usageBar(99, 100), { capped: true, filled: 99, tone: "warning" });
  assert.deepEqual(usageBar(150, 100), { capped: true, filled: 100, tone: "destructive" });
});

test("the usage labels are plurals, one form per counter kind", () => {
  const en = JSON.parse(readFileSync(new URL("../src/locales/en/translation.json", import.meta.url), "utf8"));
  const labels = en.overview.indexers.usage.bar;
  for (const base of ["api_hits_limited", "api_hits_unlimited", "downloads_limited", "downloads_unlimited"]) {
    for (const form of ["one", "other"]) {
      assert.equal(typeof labels[`${base}_${form}`], "string", `${base}_${form}`);
    }
    assert.equal(labels[base], undefined, `${base} is not a singular message`);
  }
  assert.equal(typeof en.overview.indexers.usage.rolling_window, "string");
  assert.equal(en.overview.indexers.usage.reset_in, undefined, "the bare countdown is gone");
});
