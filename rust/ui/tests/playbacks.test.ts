// Short reads (probes) join the playback they belong to, whatever client or delivery opened them.
import assert from "node:assert/strict";
import { test } from "node:test";
import { type PlaybackRead, playbacks } from "../src/lib/playbacks.ts";

const MB = 1_000_000;
const NOW = 10_000_000;
const read = (o: Partial<PlaybackRead> & { served?: number }): PlaybackRead & { served: number } => ({
  path: "/a.mkv",
  delivery: "webdav",
  client: "Chrome",
  opened_at: 1_000,
  closed_at: 2_000,
  short: false,
  served: 100 * MB,
  ...o,
});

test("a probe with another user agent joins the playback", () => {
  const play = read({ opened_at: 5_000, closed_at: 9_000 });
  const probe = read({ client: "okhttp/5.3.2", opened_at: 4_000, closed_at: 4_500, short: true, served: 500_000 });
  const rows = playbacks([play, probe], NOW);
  assert.equal(rows.length, 1);
  assert.deepEqual(rows[0]!.reads, [play]);
  assert.deepEqual(rows[0]!.probes, [probe]);
  assert.equal(rows[0]!.all.length, 2);
});

test("a probe over another delivery of the same path joins it", () => {
  const play = read({ delivery: "play", opened_at: 5_000, closed_at: 9_000 });
  const probe = read({ delivery: "webdav", client: "okhttp", opened_at: 4_000, closed_at: 4_200, short: true });
  const rows = playbacks([play, probe], NOW);
  assert.equal(rows.length, 1);
  assert.equal(rows[0]!.probes.length, 1);
});

test("a probe without a playback nearby stays its own row", () => {
  const play = read({ opened_at: 5_000_000, closed_at: 5_100_000 });
  const far = read({ opened_at: 1_000, closed_at: 1_100, short: true });
  const other = read({ path: "/b.mkv", opened_at: 5_000_000, closed_at: 5_000_100, short: true });
  const rows = playbacks([other, play, far], NOW);
  assert.equal(rows.length, 3);
  const alone = rows.filter((r) => r.reads.length === 0);
  assert.equal(alone.length, 2);
  for (const r of alone) assert.equal(r.probes.length, 1);
});

test("a probe far from the playback of its path is not attached", () => {
  const play = read({ opened_at: 1_000_000, closed_at: 1_100_000 });
  const probe = read({ opened_at: 100, closed_at: 200, short: true });
  const rows = playbacks([play, probe], NOW);
  assert.equal(rows.length, 2);
});

test("a probe joins the nearest of several playbacks", () => {
  const late = read({ opened_at: 1_000_000, closed_at: 1_100_000 });
  const early = read({ opened_at: 100_000, closed_at: 200_000 });
  const probe = read({ opened_at: 980_000, closed_at: 981_000, short: true });
  // Both playbacks are within two minutes only if the gap is small; place the probe near `late`.
  const rows = playbacks([late, probe, early], NOW);
  const withProbe = rows.find((r) => r.probes.length > 0)!;
  assert.deepEqual(withProbe.reads, [late]);
});

test("a group's opens exclude probes and its bytes include them", () => {
  const a = read({ opened_at: 5_000, closed_at: 6_000, served: 60 * MB });
  const b = read({ opened_at: 7_000, closed_at: 9_000, served: 40 * MB });
  const probe = read({ client: "okhttp", opened_at: 4_500, closed_at: 4_600, short: true, served: 500_000 });
  const row = playbacks([b, a, probe], NOW)[0]!;
  assert.equal(row.reads.length, 2);
  assert.equal(row.probes.length, 1);
  assert.equal(
    row.all.reduce((n, r) => n + r.served, 0),
    100 * MB + 500_000,
  );
});

test("an open read is never short and stays the head of its group", () => {
  const open = read({ opened_at: 5_000, closed_at: null, served: 300_000 });
  const probe = read({ client: "okhttp", opened_at: 4_000, closed_at: 4_300, short: true });
  const rows = playbacks([open, probe], 6_000);
  assert.equal(rows.length, 1);
  assert.equal(rows[0]!.latest, open);
  assert.deepEqual(rows[0]!.probes, [probe]);
});

test("the key stays when a probe joins an open group", () => {
  const first = read({ opened_at: 5_000, closed_at: 6_000 });
  const before = playbacks([first], NOW)[0]!.key;
  const probe = read({ client: "okhttp", opened_at: 4_000, closed_at: 4_300, short: true });
  assert.equal(playbacks([first, probe], NOW)[0]!.key, before);
});

test("reads of one program a short gap apart are one playback; a longer gap is two", () => {
  const near = read({ opened_at: 1_000, closed_at: 2_000 });
  const next = read({ opened_at: 100_000, closed_at: 101_000 });
  assert.equal(playbacks([next, near], NOW).length, 1);
  const later = read({ opened_at: 500_000, closed_at: 501_000 });
  assert.equal(playbacks([later, near], NOW).length, 2);
});
