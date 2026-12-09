// The Health page sends a bulk selection a batch at a time; `actOn` owns that loop, so Node tests it
// with a fake sender: `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { actOn, BATCH, type Action, type ActionResult } from "../src/lib/action-batch.ts";

const done = (applied: number, skipped: ActionResult["skipped"] = []): ActionResult => ({
  applied,
  skipped,
  unfinished: [],
  error: null,
});

/** A sender that answers every batch with the next result and records what it was asked for. */
function sender(results: (ActionResult | Error)[]) {
  const batches: { action: Action; ids: string[] }[] = [];
  const send = async (action: Action, ids: string[]) => {
    batches.push({ action, ids });
    const next = results.shift();
    if (next instanceof Error) throw next;
    assert.ok(next, "more batches than answers");
    return next;
  };
  return { batches, send };
}

const ids = (n: number) => Array.from({ length: n }, (_, i) => `id-${i}`);

test("A bulk run sends a batch per 1000 ids and adds up what they did", async () => {
  const { batches, send } = sender([done(1000), done(400)]);
  const result = await actOn("check", ids(1400), send, () => false);

  assert.deepEqual(
    batches.map((b) => b.ids.length),
    [BATCH, 400],
  );
  assert.deepEqual(batches[1]?.ids.slice(0, 2), ["id-1000", "id-1001"]);
  assert.ok(batches.every((b) => b.action === "check"));
  assert.deepEqual(result, done(1400));
});

test("A bulk run skips no batch for a selection under the batch size", async () => {
  const { batches, send } = sender([done(3)]);
  const result = await actOn("remove", ids(3), send, () => false);

  assert.equal(batches.length, 1);
  assert.deepEqual(batches[0]?.ids, ids(3));
  assert.deepEqual(result, done(3));
});

test("Skipped files keep one entry per reason, whatever batch they came from", async () => {
  const { send } = sender([
    done(2, [{ reason: "left_state", files: 1 }]),
    done(1, [
      { reason: "not_found", files: 1 },
      { reason: "left_state", files: 2 },
    ]),
  ]);
  const result = await actOn("repair", ids(1400), send, () => false);

  assert.deepEqual(result.skipped, [
    { reason: "left_state", files: 3 },
    { reason: "not_found", files: 1 },
  ]);
  assert.equal(result.applied, 3);
});

test("A refused batch leaves its ids and every later one unfinished", async () => {
  const { send } = sender([done(1000), new Error("send 1 to 1000 file ids")]);
  const result = await actOn("remove", ids(1400), send, (error) => error instanceof Error);

  assert.equal(result.applied, 1000);
  assert.deepEqual(result.unfinished, ids(1400).slice(1000));
  assert.equal(result.error, "send 1 to 1000 file ids");
  assert.equal(result.unknown, false);
});

test("A batch with no answer may have followed writes, so its run comes back unknown", async () => {
  const { send } = sender([new Error("connection reset")]);
  const result = await actOn("repair", ids(2), send, () => false);

  assert.deepEqual(result.unfinished, ids(2));
  assert.equal(result.error, "connection reset");
  assert.equal(result.unknown, true);
});

test("A batch the server stopped inside leaves what it did not attempt, and the later batches", async () => {
  const { send } = sender([{ applied: 2, skipped: [], unfinished: ["id-2"], error: "disk full" }]);
  const result = await actOn("check", ids(1400), send, () => false);

  assert.equal(result.applied, 2);
  assert.deepEqual(result.unfinished, ["id-2", ...ids(1400).slice(BATCH)]);
  assert.equal(result.error, "disk full");
});

test("Nothing selected sends no request", async () => {
  const { batches, send } = sender([]);
  const result = await actOn("check", [], send, () => false);

  assert.equal(batches.length, 0);
  assert.deepEqual(result, done(0));
});
