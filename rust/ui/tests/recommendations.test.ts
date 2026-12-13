import assert from "node:assert/strict";
import test from "node:test";
import { combineFindings, mergeChanges } from "../src/recommendations.ts";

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

test("two findings that each carry the whole provider list keep both fixes", () => {
  const saved = { providers: [{ id: "a", max_connections: 50, pipeline_depth: 16, tls: true }, { id: "b", max_connections: 60, pipeline_depth: 4, tls: true }] };
  const fix = (id: string, field: string, value: number) => ({
    changes: { providers: saved.providers.map((p) => (p.id === id ? { ...p, [field]: value } : p)) },
    undo: saved,
  });
  assert.deepEqual(combineFindings([fix("a", "max_connections", 10), fix("a", "pipeline_depth", 4), fix("b", "max_connections", 10)]), {
    providers: [
      { id: "a", max_connections: 10, pipeline_depth: 4, tls: true },
      { id: "b", max_connections: 10, pipeline_depth: 4, tls: true },
    ],
  });
});

test("findings on other settings combine next to the provider list", () => {
  const found = combineFindings([
    { changes: { queue: { concurrency: 2 } }, undo: { queue: { concurrency: 40 } } },
    { changes: { arr: { remove_unimportable: true } }, undo: { arr: { remove_unimportable: false } } },
  ]);
  assert.deepEqual(found, { queue: { concurrency: 2 }, arr: { remove_unimportable: true } });
});
