/** How an indexer counter's next reset reads (v1 `HitTracker::compute_window`). */
export type NextReset = { kind: "rolling" } | { kind: "passed" } | { kind: "fixed"; remainingMs: number; hour: number };

/**
 * The reset of a counter window: a fixed daily hour in UTC only for 0 to 23, else the rolling 24 h
 * window, whose boundary is always "now + 24 h" and says nothing about when a hit frees up.
 */
export function nextReset(resetAtMs: number, resetHourUtc: number | null | undefined, nowMs: number): NextReset {
  if (resetHourUtc == null || resetHourUtc < 0 || resetHourUtc > 23) return { kind: "rolling" };
  const remainingMs = resetAtMs - nowMs;
  if (remainingMs <= 0) return { kind: "passed" };
  return { kind: "fixed", remainingMs, hour: resetHourUtc };
}

export type BarTone = "primary" | "warning" | "destructive";

/** One counter's bar: `capped` when the indexer has a limit, and the fill in percent with its tone. */
export function usageBar(used: number, limit: number | null | undefined): { capped: boolean; filled: number; tone: BarTone } {
  if (limit == null || limit <= 0) return { capped: false, filled: 0, tone: "primary" };
  const filled = Math.min(100, (used / limit) * 100);
  return { capped: true, filled, tone: filled >= 100 ? "destructive" : filled >= 80 ? "warning" : "primary" };
}
