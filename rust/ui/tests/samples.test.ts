import assert from "node:assert/strict";
import { test } from "node:test";
import { columns } from "../src/lib/samples.ts";

const S = 1e9;
const sample = (second: number, ready = 8, in_flight = 2) => ({ at_ns: Math.round(second * S), ready, in_flight });

test("at most 96 columns keep the lows and the peaks", () => {
  const all = Array.from({ length: 600 }, (_, i) => sample(i + 1, i === 123 ? 0 : 8, i === 599 ? 90 : 2));
  const out = columns(all);
  assert.ok(out.length <= 96 && out.length > 60, `${out.length}`);
  assert.equal(Math.min(...out.map((c) => c.low ?? Infinity)), 0);
  assert.equal(Math.max(...out.map((c) => c.peak ?? 0)), 98);
  assert.equal(out[0]!.first, 0);
  assert.equal(out.at(-1)!.last, 599);
});

test("a long pause is empty columns", () => {
  const all = Array.from({ length: 600 }, (_, i) => sample(i + 1 + (i >= 300 ? 300 : 0)));
  const out = columns(all);
  assert.ok(out.length <= 96);
  assert.ok(out.filter((c) => c.first === undefined).length > 20);
});

test("a pause shorter than a column is still marked", () => {
  const all = Array.from({ length: 3000 }, (_, i) => sample(i + 1 + (i >= 1500 ? 10 : 0)));
  assert.equal(columns(all).filter((c) => c.paused).length, 1);
});

test("timing drift in a continuous read makes no gap", () => {
  const all = Array.from({ length: 90 }, (_, i) => sample((i + 1) * 1.004 + (i % 7) * 0.03));
  const out = columns(all);
  assert.ok(out.every((c) => c.first !== undefined && !c.paused));
});

test("one sample is one column", () => {
  assert.equal(columns([sample(1)]).length, 1);
});
