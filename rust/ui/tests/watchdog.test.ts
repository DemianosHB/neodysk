// The Watchdog detail view in `src/lib/watchdog.ts` is pure, so Node runs it as it is: `npm test`.
// Titles are synthetic: never media titles.
import assert from "node:assert/strict";
import { test } from "node:test";
import type { TFunction } from "i18next";
import type { WatchdogEntry } from "../src/api/fork";
import { entryDetails, entryKey, groupAttempts, isFailure, onlyFailures, providerName, refreshOptions } from "../src/lib/watchdog.ts";

const LONG_TITLE = `Synthetic.Requested.Release.${"Segment.".repeat(30)}2026.1080p.WEB-DL-GROUP`;
const LONG_REASON = `pre-verify failed: ${"article <part@example.invalid> missing on every provider; ".repeat(12)}giving up`;

const entry = (o: Partial<WatchdogEntry> = {}): WatchdogEntry => ({
  attemptId: 1,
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

test("a candidate other than the requested release keeps both titles whole", () => {
  const e = entry({ candidateTitle: "Synthetic.Fallback.Release.2026.720p-OTHER", isWinner: true, failReason: null, outcome: "Streamed" });
  assert.equal(value(e, "watchdog.column.requested"), LONG_TITLE);
  assert.equal(value(e, "watchdog.column.candidate"), "Synthetic.Fallback.Release.2026.720p-OTHER");
  assert.equal(value(e, "watchdog.detail.fail_reason"), undefined);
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

test("the key is the click and the attempt id, so equal titles in one second stay apart", () => {
  assert.notEqual(entryKey(entry({ attemptId: 1 })), entryKey(entry({ attemptId: 2 })));
  assert.equal(entryKey(entry({ attemptId: 7 })), entryKey(entry({ attemptId: 7 })));
});

// One click with three attempts, newest first as the server sends them: two dead candidates, then the winner.
const click = (id: string, at: number, firstAttemptId: number): WatchdogEntry[] => [
  entry({ clickId: id, attemptId: firstAttemptId + 2, attemptedAtUnix: at + 2, candidateTitle: "C", outcome: "Streamed", failReason: null, isWinner: true }),
  entry({ clickId: id, attemptId: firstAttemptId + 1, attemptedAtUnix: at + 1, candidateTitle: "B", outcome: "PreVerifyTimeout", isWinner: false }),
  entry({ clickId: id, attemptId: firstAttemptId, attemptedAtUnix: at, candidateTitle: "A", outcome: "PreVerifyDead", isWinner: false }),
];

test("attempts of one click form one group, oldest attempt first, winner in the last position", () => {
  const [g, ...rest] = groupAttempts(click("c1", 1_000, 10));
  assert.equal(rest.length, 0);
  assert.deepEqual(g!.attempts.map((a) => a.candidateTitle), ["A", "B", "C"]);
  assert.equal(g!.winner?.candidateTitle, "C");
  assert.equal(g!.failed, 2);
  assert.equal(g!.requestedTitle, LONG_TITLE);
  assert.equal(g!.startedAtUnix, 1_000);
});

test("a winner that is not the first attempt, and a group without a winner", () => {
  const middle = click("c1", 1_000, 10).map((a) => (a.candidateTitle === "C" ? { ...a, isWinner: false, outcome: "BudgetTimeout", failReason: "out of time" } : a.candidateTitle === "A" ? { ...a, isWinner: true, outcome: "QueueCompleted", failReason: null } : a));
  assert.equal(groupAttempts(middle)[0]!.winner?.candidateTitle, "A");
  const none = click("c2", 2_000, 20).map((a) => ({ ...a, isWinner: false }));
  const [g] = groupAttempts(none);
  assert.equal(g!.winner, null);
  assert.equal(g!.attempts.length, 3);
});

test("groups keep the order of their newest attempt, and equal times fall back to the attempt id", () => {
  const entries = [...click("new", 5_000, 30), ...click("old", 1_000, 10)];
  assert.deepEqual(groupAttempts(entries).map((g) => g.key), ["click-new", "click-old"]);
  const same = [entry({ attemptId: 2, attemptedAtUnix: 9, candidateTitle: "second" }), entry({ attemptId: 1, attemptedAtUnix: 9, candidateTitle: "first" })];
  assert.deepEqual(groupAttempts(same)[0]!.attempts.map((a) => a.candidateTitle), ["first", "second"]);
  // Grouping reads the entries: the caller's list keeps its order.
  assert.deepEqual(same.map((a) => a.attemptId), [2, 1]);
});

test("an attempt without a click id stands alone and is never joined by title or time", () => {
  const entries = [entry({ clickId: "", attemptId: 1 }), entry({ clickId: "", attemptId: 2 })];
  const groups = groupAttempts(entries);
  assert.equal(groups.length, 2);
  assert.deepEqual(groups.map((g) => g.key), ["attempt-1", "attempt-2"]);
});

test("the failure rule counts dead, failed and timed-out candidates and nothing else", () => {
  const failed = ["PreVerifyDead", "QueueFailed", "EnqueueFailed", "PreVerifyTimeout", "BudgetTimeout"];
  const fine = ["PreVerifyAvailable", "QueueCompleted", "Streamed", "Cancelled", "ExcludedByPattern", "SomethingNew"];
  for (const outcome of failed) assert.equal(isFailure(entry({ outcome })), true, outcome);
  for (const outcome of fine) assert.equal(isFailure(entry({ outcome })), false, outcome);
});

test("Only failures keeps a click with one failed attempt whole, winner included, and drops a clean click", () => {
  const clean = click("clean", 3_000, 40).map((a) => ({ ...a, outcome: "Streamed", failReason: null }));
  const groups = groupAttempts([...clean, ...click("mixed", 1_000, 10)]);
  const shown = onlyFailures(groups);
  assert.deepEqual(shown.map((g) => g.key), ["click-mixed"]);
  assert.equal(shown[0]!.attempts.length, 3);
  assert.equal(shown[0]!.winner?.candidateTitle, "C");
  // Off means all of them: the filter is a pure view, it never changes the groups.
  assert.equal(groups.length, 2);
});

test("a click with only a long failure reason is a failure and keeps the reason whole", () => {
  const [g] = onlyFailures(groupAttempts([entry()]));
  assert.equal(g!.attempts[0]!.failReason, LONG_REASON);
});

test("while paused nothing reloads in the background; resuming restores the interval", () => {
  assert.deepEqual(refreshOptions(true, 5000), { refetchInterval: false, refetchOnWindowFocus: false, refetchOnReconnect: false });
  assert.deepEqual(refreshOptions(false, 5000), { refetchInterval: 5000, refetchOnWindowFocus: true, refetchOnReconnect: true });
});
