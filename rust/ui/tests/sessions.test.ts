// What a playback shows on System › Sessions and Overview › Recent reads is pure, so Node runs it as it is: `npm test`.
// Paths and clients are synthetic: never media titles.
import assert from "node:assert/strict";
import { test } from "node:test";
import { type PlaybackRead, playbacks } from "../src/lib/playbacks.ts";
import { caller, playbackRows, playbackSummary } from "../src/lib/sessions.ts";

const NOW = 10_000_000;
const MB = 1_000_000;
const LONG_PATH = `/content/movies/Synthetic.Release.${"Segment.".repeat(20)}2026.1080p-GRP/file.mkv`;
const LONG_UA = `Mozilla/5.0 (Linux; Android 14; Synthetic Device) AppleWebKit/537.36 ${"(KHTML, like Gecko) ".repeat(6)}Chrome/130.0 Mobile Safari/537.36 · 192.0.2.10`;

type Read = PlaybackRead & { id: number; served: number; stalls: number; stall_ms: number };
const read = (o: Partial<Read>): Read => ({
  id: 1,
  path: LONG_PATH,
  delivery: "webdav",
  client: LONG_UA,
  opened_at: 5_000,
  closed_at: 9_000,
  short: false,
  served: 100 * MB,
  stalls: 0,
  stall_ms: 0,
  ...o,
});
const ids = (rows: { s: Read }[]) => rows.map((r) => r.s.id);

test("several reads of one playback are one group; each read keeps its own row", () => {
  const reads = [read({ id: 3, opened_at: 8_000, closed_at: 9_500 }), read({ id: 2, opened_at: 6_000, closed_at: 7_500 }), read({ id: 1, opened_at: 4_000, closed_at: 5_500 })];
  const groups = playbacks(reads, NOW);
  assert.equal(groups.length, 1);
  const rows = playbackRows(groups[0]!, false);
  assert.deepEqual(ids(rows), [3, 2, 1]);
  assert.ok(rows.every((r) => !r.probe && !r.nested));
  const sum = playbackSummary(groups[0]!);
  assert.equal(sum.opens, 3);
  assert.equal(sum.probes, 0);
  assert.equal(sum.served, 300 * MB);
});

test("a probe joins its playback: hidden until expanded, then after the reads, marked and nested", () => {
  const play = read({ id: 1, opened_at: 5_000, closed_at: 9_000 });
  const probe = read({ id: 2, client: "okhttp/5.3.2", opened_at: 4_000, closed_at: 4_500, short: true, served: 500_000 });
  const [g, ...rest] = playbacks([play, probe], NOW);
  assert.equal(rest.length, 0);
  assert.deepEqual(ids(playbackRows(g!, false)), [1]);
  const rows = playbackRows(g!, true);
  assert.deepEqual(rows.map((r) => [r.s.id, r.probe, r.nested]), [[1, false, false], [2, true, true]]);
  const sum = playbackSummary(g!);
  assert.deepEqual([sum.opens, sum.probes, sum.probeOnly], [1, 1, false]);
});

test("a probe-only row is one probe that is not nested", () => {
  const [g] = playbacks([read({ id: 7, short: true, served: 400_000 })], NOW);
  const rows = playbackRows(g!, false);
  assert.deepEqual(rows.map((r) => [r.s.id, r.probe, r.nested]), [[7, true, false]]);
  const sum = playbackSummary(g!);
  assert.deepEqual([sum.opens, sum.probes, sum.probeOnly, sum.open], [0, 1, true, false]);
});

test("an open read makes its playback open, and its stalls and bytes count", () => {
  const open = read({ id: 2, opened_at: 8_000, closed_at: null, stalls: 2, stall_ms: 1_500 });
  const closed = read({ id: 1, opened_at: 5_000, closed_at: 7_900, stalls: 1, stall_ms: 500 });
  const [g] = playbacks([open, closed], NOW);
  const sum = playbackSummary(g!);
  assert.equal(sum.open, true);
  assert.deepEqual([sum.stalls, sum.stallMs], [3, 2_000]);
  assert.equal(sum.served, 200 * MB);
});

test("a finished playback is not open", () => {
  assert.equal(playbackSummary(playbacks([read({})], NOW)[0]!).open, false);
});

test("a long raw user agent stays whole; only a FUSE caller is split into name and ids", () => {
  assert.deepEqual(caller(LONG_UA), { name: LONG_UA });
  assert.deepEqual(caller("player (pid 42) · uid 1000 gid 1000"), { name: "player", ids: "pid 42 · uid 1000 gid 1000" });
  assert.deepEqual(caller(""), { name: "" });
});
