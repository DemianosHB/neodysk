// What the System › Sessions list and the Overview reads show for a playback. Pure, so `npm test` runs it under Node.
import type { Playback, PlaybackRead } from "./playbacks";

/** A FUSE caller's process name and, apart, the ids behind it; only the name when the process is hidden. */
export const caller = (client: string) => {
  const m = /^(.+?) \((pid [^)]*)\) · (uid .*)$/.exec(client);
  return m ? { name: m[1]!, ids: `${m[2]} · ${m[3]}` } : { name: client };
};

/** One read of a playback as a row: a probe is dimmed, and indented when it sits under reads. */
export type PlaybackRow<R> = { s: R; probe: boolean; nested: boolean };

/**
 * The rows of one playback in the order the list shows them: its reads, then its probes. A
 * probe that joined a playback with reads is nested under them and listed only when
 * `showProbes`; a probe-only playback is always its one plain probe row. Every row keeps its
 * own details button.
 */
export function playbackRows<R extends PlaybackRead>(p: Playback<R>, showProbes: boolean): PlaybackRow<R>[] {
  const nested = p.reads.length > 0;
  return [
    ...p.reads.map((s) => ({ s, probe: false, nested: false })),
    ...(showProbes || !nested ? p.probes : []).map((s) => ({ s, probe: true, nested })),
  ];
}

type Counted = PlaybackRead & { served: number; stalls: number; stall_ms: number };

/** The totals a playback shows in its header. `open` means a read of it is still open (a probe never is). */
export function playbackSummary<R extends Counted>(p: Playback<R>) {
  return {
    opens: p.reads.length,
    probes: p.probes.length,
    probeOnly: p.reads.length === 0,
    open: p.reads.some((r) => r.closed_at == null),
    served: p.all.reduce((n, r) => n + r.served, 0),
    stalls: p.all.reduce((n, r) => n + r.stalls, 0),
    stallMs: p.all.reduce((n, r) => n + r.stall_ms, 0),
  };
}
