import assert from "node:assert/strict";
import test from "node:test";
import { mergeChanges } from "../src/recommendations.ts";

test("changes on different settings merge into one patch", () => {
  assert.deepEqual(mergeChanges([{ queue: { concurrency: 2 } }, { queue: { history_retention_days: 30 } }, { arr: { remove_unimportable: true } }]), {
    queue: { concurrency: 2, history_retention_days: 30 },
    arr: { remove_unimportable: true },
  });
});

test("two findings on one provider both survive the merge", () => {
  const a = { providers: [{ id: "a", max_connections: 10, pipeline_depth: 16 }, { id: "b", max_connections: 50 }] };
  const b = { providers: [{ id: "a", max_connections: 50, pipeline_depth: 4 }, { id: "b", max_connections: 10 }] };
  assert.deepEqual(mergeChanges([a, b]), {
    providers: [
      { id: "a", max_connections: 50, pipeline_depth: 4 },
      { id: "b", max_connections: 10 },
    ],
  });
});
