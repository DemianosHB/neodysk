import assert from "node:assert/strict";
import { test } from "node:test";
import { fromUnit, toUnit } from "../src/units.ts";

test("a stored value shown in a larger unit converts back to itself", () => {
  // 500 MiB is not a whole number of MB or GB; neither are these seconds in minutes.
  for (const [stored, unit] of [[524_288_000, 1e6], [524_288_000, 1e9], [1, 1e9], [100, 60], [21_600, 60], [0, 60]])
    assert.equal(fromUnit(toUnit(stored, unit), unit), stored);
  assert.equal(toUnit(524_288_000, 1e6), "524.288");
});

test("empty stays empty", () => {
  assert.equal(toUnit(null, 60), "");
  assert.equal(fromUnit("  ", 60), null);
});
