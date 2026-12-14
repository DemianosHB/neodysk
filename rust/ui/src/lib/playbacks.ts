// Groups a player's reads into playbacks. Shared by Recent reads (Overview) and the Sessions panel (System).

/** The fields the grouping reads; `closed_at` is empty while a read is open. */
export interface PlaybackRead {
  path: string;
  delivery: string;
  client: string;
  opened_at: number;
  closed_at?: number | null;
  /** A short read (a probe), decided by the server. An open read is never short. */
  short: boolean;
}

export interface Playback<R extends PlaybackRead> {
  /** Stable React key: the oldest read that is not short, or the probe of a probe-only row. */
  key: string;
  /** The newest read of the row; the row's file, delivery and client come from it. */
  latest: R;
  /** The oldest read that opened the playback. */
  oldest: R;
  /** The reads of the playback, newest first, without probes. Empty for a probe-only row. */
  reads: R[];
  /** Short reads that belong to the playback, or the one probe of a probe-only row. */
  probes: R[];
  /** Reads and probes together, newest first. */
  all: R[];
}

/** Players reopen the file on every seek; reopens by one program within this gap are one playback. */
export const SAME_PLAYBACK_MS = 120_000;

/** Delivery and client without the pid, so one program stays one program across restarts. */
export const program = (r: Pick<PlaybackRead, "delivery" | "client">) => `${r.delivery} ${r.client.replace(/ \(pid [^)]*\)/, "")}`;

const end = (r: PlaybackRead, now: number) => r.closed_at ?? now;

/** Milliseconds between two spans; 0 when they overlap. */
const gap = (aStart: number, aEnd: number, bStart: number, bEnd: number) => Math.max(0, aStart - bEnd, bStart - aEnd);

/**
 * `reads` newest first; each playback keeps that order.
 *
 * Reads that are not short form the playbacks: the same path and program, at most
 * `SAME_PLAYBACK_MS` apart. A short read joins the nearest playback of the same path in
 * time, whatever its delivery or client, because a player often probes the file with another
 * client or URL before it plays. Without a playback nearby it stays a row of its own.
 */
export function playbacks<R extends PlaybackRead>(reads: R[], now: number = Date.now()): Playback<R>[] {
  const groups: Playback<R>[] = [];
  for (const r of reads) {
    if (r.short) continue;
    const group = groups.find((g) => g.oldest.path === r.path && program(g.oldest) === program(r) && g.oldest.opened_at - end(r, now) <= SAME_PLAYBACK_MS);
    if (group) {
      group.reads.push(r);
      group.oldest = r;
    } else groups.push({ key: "", latest: r, oldest: r, reads: [r], probes: [], all: [] });
  }
  const alone: Playback<R>[] = [];
  for (const p of reads) {
    if (!p.short) continue;
    let best: Playback<R> | undefined;
    let nearest = Infinity;
    for (const g of groups) {
      if (g.latest.path !== p.path) continue;
      const d = gap(p.opened_at, end(p, now), g.oldest.opened_at, end(g.latest, now));
      if (d <= SAME_PLAYBACK_MS && d < nearest) {
        best = g;
        nearest = d;
      }
    }
    if (best) best.probes.push(p);
    else alone.push({ key: "", latest: p, oldest: p, reads: [], probes: [p], all: [] });
  }
  const rows = [...groups, ...alone];
  for (const g of rows) {
    // Newest first, like the input; the key does not move while probes join the playback.
    g.all = [...g.reads, ...g.probes].sort((a, b) => b.opened_at - a.opened_at);
    const first = g.reads.at(-1) ?? g.oldest;
    g.key = `${first.opened_at}-${first.path}-${first.closed_at ?? "open"}`;
  }
  const newest = (g: Playback<R>) => Math.max(...g.all.map((r) => end(r, now)));
  return rows.sort((a, b) => newest(b) - newest(a));
}
