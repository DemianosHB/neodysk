import type { Schemas } from "./api/client";

export type Job = Schemas["Job"];
export type Run = Schemas["Run"];
export type RunState = Schemas["RunState"];
export type Preview = Schemas["SpeedTestPreview"];
export type Speed = Schemas["Speed"];
export type Sample = Schemas["Sample"];

export function active(state: RunState | undefined): boolean {
  return state === "pending" || state === "running" || state === "stopping";
}

export type Track = { kind: "draft" } | { kind: "starting" } | { kind: "job"; id: string; since: number };
export type View = { kind: "waiting" } | { kind: "job"; job: Job } | { kind: "gone" };

export function viewOf(status: { job?: Job | null } | undefined, updatedAt: number, id: string, since: number): View {
  const job = status?.job;
  if (job?.id === id) return { kind: "job", job };
  return status !== undefined && updatedAt > since ? { kind: "gone" } : { kind: "waiting" };
}

export function watching(track: Track, view: View | null): boolean {
  if (track.kind !== "job" || view === null) return false;
  return view.kind === "waiting" || (view.kind === "job" && active(view.job.state));
}

export function stopOnClose(track: Track, view: View | null): string | null {
  if (track.kind !== "job" || !track.id) return null;
  if (view?.kind === "gone") return null;
  if (view?.kind === "job" && (view.job.state === "stopping" || !active(view.job.state))) return null;
  return track.id;
}

export function afterStart(closed: boolean, id: string, now: number): { follow: Track } | { stop: string } {
  return closed ? { stop: id } : { follow: { kind: "job", id, since: now } };
}

export function shownEstimate(preview: Preview, ignoreLimit: boolean): number | null {
  if (ignoreLimit && preview.limit_mb_per_s != null) return null;
  return preview.estimate_bytes ?? null;
}

export function submittedBudget(typed: number, remaining: number | null | undefined): number {
  return remaining != null && remaining > 0 ? Math.min(typed, remaining) : typed;
}

const MB = 1_000_000;
const DEFAULT_SUGGESTED_BYTES = 2_000_000_000;
const TIMED_SECONDS = 12;

function roundUpMb(bytes: number): number {
  const mb = Math.ceil(bytes / MB);
  if (mb <= 100) return Math.max(10, Math.ceil(mb / 10) * 10);
  if (mb <= 1000) return Math.ceil(mb / 100) * 100;
  return Math.ceil(mb / 500) * 500;
}

export function suggestedBudgetMb(preview: Preview, ignoreLimit: boolean): number {
  const remaining = preview.remaining_quota_bytes;
  const suggested = unheldBudgetMb(preview, ignoreLimit);
  if (remaining === 0) return 0;
  if (remaining == null || remaining < 0) return suggested;
  const wholeMb = Math.floor(remaining / MB);
  if (wholeMb * MB <= preview.in_flight_bytes) return Math.floor(remaining) / MB;
  return Math.min(suggested, wholeMb);
}

function unheldBudgetMb(preview: Preview, ignoreLimit: boolean): number {
  const floor = preview.in_flight_bytes;
  const estimate = shownEstimate(preview, ignoreLimit);
  if (estimate != null) return roundUpMb(Math.max(estimate * 1.25, floor * 1.25));
  if (!ignoreLimit && preview.limit_mb_per_s != null) {
    return roundUpMb(preview.limit_mb_per_s * MB * TIMED_SECONDS + floor);
  }
  return roundUpMb(Math.max(DEFAULT_SUGGESTED_BYTES, floor * 2));
}

export function timedPercent(sample: Sample | null | undefined): number | undefined {
  if (!sample) return undefined;
  const total = sample.warmup_ms + sample.window_ms;
  if (total <= 0) return undefined;
  return Math.min(100, Math.round((sample.elapsed_ms / total) * 100));
}

export type Rate =
  | { kind: "warming" }
  | { kind: "window"; mb_per_s: number | null }
  | { kind: "checking" }
  | { kind: "result"; mb_per_s: number | null }
  | { kind: "none" };

export function shownRate(run: Run): Rate | null {
  const sample = run.sample;
  if (!sample) return null;
  if (run.state === "done") return { kind: "result", mb_per_s: sample.mb_per_s ?? null };
  if (run.state !== "running") return { kind: "none" };
  if (sample.warming || run.stage === "warming_up") return { kind: "warming" };
  if (run.stage === "measuring") return { kind: "window", mb_per_s: sample.mb_per_s ?? null };
  return { kind: "checking" };
}

export function speedConnections(
  speed: Speed,
  configured: number,
): { productive: number; reserved: number | null; configured: number } | null {
  const productive = speed.sustained_connections;
  const of = speed.configured_connections;
  if (productive == null || of == null) return null;
  if (productive >= of && of === configured) return null;
  return { productive, reserved: speed.reserved_connections ?? null, configured: of };
}

export function speedDepth(speed: Speed, saved: number): number | null {
  return speed.depth != null && speed.depth !== saved ? speed.depth : null;
}
