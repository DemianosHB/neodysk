// What the Watchdog page shows for one play attempt. Pure, so `npm test` runs it under Node.
import type { TFunction } from "i18next";
import type { WatchdogEntry } from "../api/fork";
import { bytes, millis, stamp } from "../format";

/** Stable React key: one click tries each candidate once. */
export function entryKey(e: WatchdogEntry): string {
  return `${e.clickId}-${e.candidateTitle}-${e.attemptedAtUnix}`;
}

/** Whether the attempted candidate is another release than the one the play asked for. */
export function candidateDiffers(e: WatchdogEntry): boolean {
  return e.candidateTitle !== "" && e.candidateTitle !== e.requestedTitle;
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
