// The Watchdog detail view in `src/lib/watchdog.ts` is pure, so Node runs it as it is: `npm test`.
// Titles are synthetic: never media titles.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { TFunction } from "i18next";
import type { WatchdogEntry } from "../src/api/fork";
import { candidateDiffers, entryDetails, entryKey, providerName } from "../src/lib/watchdog.ts";

const LONG_TITLE = `Synthetic.Requested.Release.${"Segment.".repeat(30)}2026.1080p.WEB-DL-GROUP`;
const LONG_REASON = `pre-verify failed: ${"article <part@example.invalid> missing on every provider; ".repeat(12)}giving up`;

const entry = (o: Partial<WatchdogEntry> = {}): WatchdogEntry => ({
  clickId: "click-1",
  attemptedAtUnix: 1_800_000_000,
  contentType: "movie",
  requestedTitle: LONG_TITLE,
  candidateTitle: LONG_TITLE,
  indexerName: "Indexer A",
  size: 4_200_000_000,
  rankIndex: 0,
  outcome: "PreVerifyDead",
  failReason: LONG_REASON,
  durationMs: 1234,
  isWinner: false,
  providerHost: "news.example.invalid",
  providerNickname: "Main",
  ...o,
});

// Returns the message ID, so a test sees which label a fact gets.
const t = ((key: string) => key) as unknown as TFunction;
const details = (e: WatchdogEntry, inline = false) => entryDetails(e, t, inline);
const value = (e: WatchdogEntry, label: string, inline = false) => details(e, inline).find((d) => d.label === label)?.value;

test("a long failure reason stays whole and is marked as server text", () => {
  const reason = details(entry()).find((d) => d.label === "watchdog.detail.fail_reason");
  assert.equal(reason?.value, LONG_REASON);
  assert.equal(reason?.kind, "reason");
});

test("a long requested title stays whole and breaks anywhere", () => {
  const requested = details(entry()).find((d) => d.label === "watchdog.column.requested");
  assert.equal(requested?.value, LONG_TITLE);
  assert.equal(requested?.kind, "release");
});

test("a candidate other than the requested release is told apart", () => {
  const e = entry({ candidateTitle: "Synthetic.Fallback.Release.2026.720p-OTHER", isWinner: true, failReason: null, outcome: "Streamed" });
  assert.equal(candidateDiffers(e), true);
  assert.equal(value(e, "watchdog.column.requested"), LONG_TITLE);
  assert.equal(value(e, "watchdog.column.candidate"), "Synthetic.Fallback.Release.2026.720p-OTHER");
  assert.equal(value(e, "watchdog.detail.fail_reason"), undefined);
});

test("the requested release tried as is is not a different candidate", () => {
  assert.equal(candidateDiffers(entry()), false);
  assert.equal(candidateDiffers(entry({ candidateTitle: "" })), false);
});

test("the details give the absolute time and every secondary fact", () => {
  const labels = details(entry()).map((d) => d.label);
  assert.deepEqual(labels, [
    "watchdog.detail.attempted",
    "watchdog.column.requested",
    "watchdog.column.candidate",
    "watchdog.detail.fail_reason",
    "watchdog.column.indexer",
    "watchdog.column.size",
    "watchdog.column.took",
    "watchdog.column.provider",
    "watchdog.detail.provider_host",
    "watchdog.detail.click_id",
  ]);
  assert.match(value(entry(), "watchdog.detail.attempted") ?? "", /\d/);
  assert.equal(value(entry(), "watchdog.column.provider"), "Main");
  assert.equal(value(entry(), "watchdog.detail.provider_host"), "news.example.invalid");
});

test("inline details leave out what the phone card already shows", () => {
  const labels = details(entry(), true).map((d) => d.label);
  assert.deepEqual(labels, ["watchdog.detail.attempted", "watchdog.detail.provider_host", "watchdog.detail.click_id"]);
});

test("a provider without nickname shows its host once", () => {
  const e = entry({ providerNickname: null });
  assert.equal(providerName(e), "news.example.invalid");
  assert.equal(value(e, "watchdog.detail.provider_host"), undefined);
  assert.equal(providerName(entry({ providerNickname: null, providerHost: null })), null);
});

test("the key tells apart the candidates of one click", () => {
  assert.notEqual(entryKey(entry()), entryKey(entry({ candidateTitle: "Other" })));
});
