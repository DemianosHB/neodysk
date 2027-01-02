// What the Watchdog page shows for one play attempt. Pure, so `npm test` runs it under Node.
import type { TFunction } from "i18next";
import type { WatchdogEntry } from "../api/fork";
import { bytes, millis, stamp } from "../format";

/** Stable React key of an attempt: its row id is unique, the click id alone is not. */
export function entryKey(e: WatchdogEntry): string {
  return `${e.clickId}-${e.attemptId}`;
}

/**
 * The outcomes the "Only failures" filter counts. The server reports eleven; these five say that a
 * candidate did not work: it was found dead, its queue job or enqueue failed, or it ran out of
 * time. `Cancelled` (the play stopped trying) and `ExcludedByPattern` (the user's own rule ruled
 * the candidate out) are decisions, not defects, and so is `LinkRefused` (an access link's
 * limit). `PreVerifyAvailable`, `QueueCompleted` and
 * `Streamed` worked. A new server outcome is not a failure until it is added here.
 */
const FAILURE_OUTCOMES: ReadonlySet<string> = new Set([
  "PreVerifyDead",
  "QueueFailed",
  "EnqueueFailed",
  "PreVerifyTimeout",
  "BudgetTimeout",
]);

/** Whether an attempt failed, by the rule above. */
export function isFailure(e: WatchdogEntry): boolean {
  return FAILURE_OUTCOMES.has(e.outcome);
}

/**
 * All attempts of one play click. `winner` is the attempt the server marked as winner: the
 * candidate Watchdog selected. That is not proof that the player played it.
 */
export type ClickGroup = {
  key: string;
  requestedTitle: string;
  /** Unix seconds of the first attempt. */
  startedAtUnix: number;
  /** Oldest first, so the list reads in the order the candidates were tried. */
  attempts: WatchdogEntry[];
  winner: WatchdogEntry | null;
  failed: number;
};

const byAttempt = (a: WatchdogEntry, b: WatchdogEntry) => a.attemptedAtUnix - b.attemptedAtUnix || a.attemptId - b.attemptId;

/**
 * Groups attempts by click. The server gives every play click one id and writes it on every
 * attempt of that click (a click that joins a running one gets its own), so equal ids are one
 * click. An attempt without a click id stands alone: nothing else says what it belongs to, and
 * title or time would be a guess. Groups keep the order of their newest attempt in `entries`
 * (newest first); attempts inside a group run oldest first.
 */
export function groupAttempts(entries: WatchdogEntry[]): ClickGroup[] {
  const groups = new Map<string, WatchdogEntry[]>();
  for (const e of entries) {
    const key = e.clickId ? `click-${e.clickId}` : `attempt-${e.attemptId}`;
    const group = groups.get(key);
    if (group) group.push(e);
    else groups.set(key, [e]);
  }
  return [...groups].map(([key, list]) => {
    const attempts = [...list].sort(byAttempt);
    return {
      key,
      requestedTitle: attempts[0]!.requestedTitle,
      startedAtUnix: attempts[0]!.attemptedAtUnix,
      attempts,
      winner: attempts.find((a) => a.isWinner) ?? null,
      failed: attempts.filter(isFailure).length,
    };
  });
}

/** "Only failures": the clicks with at least one failed attempt, shown whole so the winner stays in view. */
export function onlyFailures(groups: ClickGroup[]): ClickGroup[] {
  return groups.filter((g) => g.failed > 0);
}

/**
 * The refresh options of the page. While paused nothing reloads in the background, not even on
 * focus or reconnect; the shown data stays as it is until the user resumes.
 */
export function refreshOptions(paused: boolean, intervalMs: number) {
  return {
    refetchInterval: paused ? (false as const) : intervalMs,
    refetchOnWindowFocus: !paused,
    refetchOnReconnect: !paused,
  };
}

/** The provider as configured: its nickname, else its host; empty when no provider served the attempt. */
export function providerName(e: WatchdogEntry): string | null {
  return e.providerNickname || e.providerHost || null;
}

/**
 * How a detail value is set: `release` breaks anywhere, `reason` is server text shown in English as
 * sent, `mono` is an identifier.
 */
export type DetailKind = "text" | "release" | "reason" | "mono";

/** One fact: `id` is stable for React keys and tests, `label` is already translated. */
export type Detail = { id: DetailId; label: string; value: string; kind: DetailKind };

export type DetailId =
  | "attempted"
  | "requested"
  | "candidate"
  | "failReason"
  | "indexer"
  | "size"
  | "took"
  | "provider"
  | "providerHost"
  | "clickId";

/**
 * The facts of one attempt for its detail view, in reading order. Values stay whole: nothing is
 * truncated or rewritten. With `inline`, the facts the phone card already shows (titles, failure
 * reason, indexer, size, duration and provider) are left out.
 */
export function entryDetails(e: WatchdogEntry, t: TFunction, inline = false): Detail[] {
  const rows: Detail[] = [{ id: "attempted", label: t("watchdog.detail.attempted"), value: stamp(e.attemptedAtUnix * 1000), kind: "text" }];
  if (!inline) {
    rows.push({ id: "requested", label: t("watchdog.column.requested"), value: e.requestedTitle, kind: "release" });
    if (e.candidateTitle) rows.push({ id: "candidate", label: t("watchdog.column.candidate"), value: e.candidateTitle, kind: "release" });
    if (e.failReason) rows.push({ id: "failReason", label: t("watchdog.detail.fail_reason"), value: e.failReason, kind: "reason" });
    if (e.indexerName) rows.push({ id: "indexer", label: t("watchdog.column.indexer"), value: e.indexerName, kind: "text" });
    rows.push({ id: "size", label: t("watchdog.column.size"), value: bytes(e.size), kind: "text" });
    rows.push({ id: "took", label: t("watchdog.column.took"), value: millis(e.durationMs), kind: "text" });
    const provider = providerName(e);
    if (provider) rows.push({ id: "provider", label: t("watchdog.column.provider"), value: provider, kind: "text" });
  }
  // The host is the only provider fact that the nickname hides.
  if (e.providerHost && e.providerNickname && e.providerHost !== e.providerNickname) {
    rows.push({ id: "providerHost", label: t("watchdog.detail.provider_host"), value: e.providerHost, kind: "mono" });
  }
  if (e.clickId) rows.push({ id: "clickId", label: t("watchdog.detail.click_id"), value: e.clickId, kind: "mono" });
  return rows;
}
