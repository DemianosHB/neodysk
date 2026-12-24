/** The most columns the read-ahead chart draws: one per few pixels on a phone. */
const COLUMNS = 96;
const SECOND = 1e9;
/** Samples are taken once a second, so a longer silence than this is a pause, not timing drift. */
const PAUSE = 2.5 * SECOND;

/** One span of time in the chart. A column without samples is part of a pause. */
export type Column = {
  /** Indexes into the samples; unset for a pause. */
  first?: number;
  last?: number;
  /** The fewest segments ready in this span. */
  low?: number;
  /** The most segments ready or downloading in this span. */
  peak?: number;
  /** A pause too short for a column of its own ended in this span. */
  paused?: boolean;
};

/** The whole recording as at most `COLUMNS` equal spans of time, keeping the lows, the peaks and the pauses. */
export function columns(samples: readonly { at_ns: number; ready: number; in_flight: number }[]): Column[] {
  if (samples.length === 0) return [];
  const start = samples[0]!.at_ns;
  const span = samples.at(-1)!.at_ns - start;
  const slots = Math.min(COLUMNS, Math.floor(span / SECOND) + 1);
  const width = span / slots || SECOND;
  const out: Column[] = [];
  let i = 0;
  for (let slot = 0; slot < slots; slot++) {
    const column: Column = {};
    for (; i < samples.length && Math.min(slots - 1, Math.floor((samples[i]!.at_ns - start) / width)) === slot; i++) {
      const s = samples[i]!;
      column.first ??= i;
      column.last = i;
      column.low = Math.min(column.low ?? s.ready, s.ready);
      column.peak = Math.max(column.peak ?? 0, s.ready + s.in_flight);
      const before = out.at(-1);
      if (i > 0 && s.at_ns - samples[i - 1]!.at_ns > PAUSE && !(before && before.first === undefined)) column.paused = true;
    }
    // A span that only drift left empty is dropped; inside a pause it stays, as the pause's width.
    if (column.first !== undefined || samples[i]!.at_ns - samples[i - 1]!.at_ns > PAUSE) out.push(column);
  }
  return out;
}
