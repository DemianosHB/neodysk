// The sign-in answer helpers in `src/api/client.ts` are pure apart from the `document` read
// `src/base.ts` does at import, so Node runs them with that stubbed: `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";

(globalThis as Record<string, unknown>).document = { querySelector: () => null };

const { HttpError, Throttled, retryAfter, signInAnswer } = await import("../src/api/client.ts");

test("retryAfter reads seconds and HTTP dates, and refuses the rest", () => {
  assert.equal(retryAfter(null), null);
  assert.equal(retryAfter(""), null);
  assert.equal(retryAfter("   "), null);
  assert.equal(retryAfter("60"), 60);
  assert.equal(retryAfter("0"), 0);
  assert.equal(retryAfter("-5"), 0, "a past wait is no wait");
  assert.equal(retryAfter("abc"), null);
  const soon = retryAfter(new Date(Date.now() + 120_000).toUTCString());
  assert.ok(soon !== null && soon > 110 && soon <= 120, `an HTTP date reads as seconds: ${soon}`);
  assert.equal(retryAfter(new Date(Date.now() - 60_000).toUTCString()), 0, "a past date is no wait");
});

const answer = (status: number, error: unknown, headers: Record<string, string> = {}) =>
  Promise.resolve({
    data: undefined,
    error,
    response: new Response(null, { status, headers }),
  });

test("signInAnswer turns a longer lockout into Throttled", async () => {
  const error = await signInAnswer(answer(429, { error: "too many failed sign-in attempts; try again later" }, { "Retry-After": "60" })).then(
    () => null,
    (e: unknown) => e,
  );
  assert.ok(error instanceof Throttled);
  assert.equal(error.status, 429);
  assert.equal(error.message, "too many failed sign-in attempts; try again later");
  assert.equal(error.until - error.at, 60_000);
});

test("signInAnswer reads an HTTP-date Retry-After", async () => {
  const error = await signInAnswer(
    answer(429, { error: "too many failed sign-in attempts; try again later" }, { "Retry-After": new Date(Date.now() + 120_000).toUTCString() }),
  ).then(
    () => null,
    (e: unknown) => e,
  );
  assert.ok(error instanceof Throttled);
  const wait = error.until - error.at;
  assert.ok(wait > 110_000 && wait <= 120_000, `the date becomes a wait: ${wait}`);
});

test("signInAnswer keeps the server's message for a one-second refusal", async () => {
  const error = await signInAnswer(answer(429, { error: "too many failed sign-in attempts; try again later" }, { "Retry-After": "1" })).then(
    () => null,
    (e: unknown) => e,
  );
  assert.ok(error instanceof HttpError);
  assert.ok(!(error instanceof Throttled), "one second is a busy refusal, not a lockout");
  assert.equal(error.message, "too many failed sign-in attempts; try again later");
});

test("signInAnswer keeps other answers as they are", async () => {
  const noHeader = await signInAnswer(answer(429, { error: "too many failed sign-in attempts; try again later" })).then(
    () => null,
    (e: unknown) => e,
  );
  assert.ok(noHeader instanceof HttpError && !(noHeader instanceof Throttled));
  const wrong = await signInAnswer(answer(401, { error: "wrong username or password" })).then(
    () => null,
    (e: unknown) => e,
  );
  assert.ok(wrong instanceof HttpError && !(wrong instanceof Throttled));
  assert.equal(wrong.status, 401, "the pending-token flow still sees its 401");
  const ok = await signInAnswer(Promise.resolve({ data: { user: "admin" }, error: undefined, response: new Response(null, { status: 200 }) }));
  assert.deepEqual(ok, { user: "admin" });
});
