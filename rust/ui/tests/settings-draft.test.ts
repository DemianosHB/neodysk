// How the Settings draft takes in what the server holds. Pure, so Node runs it as it is: `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { rebase } from "../src/pages/settings/model.ts";

const read = { webdav: { user: "old", idle: 300 }, tags: ["a"] };
const doc = (user: string, idle = 300, tags = ["a"]) => ({ webdav: { user, idle }, tags });

test("untouched values follow the server and edits stay", () => {
  assert.deepEqual(rebase(read, [read], doc("theirs", 42)), doc("theirs", 42));
  assert.deepEqual(rebase(doc("mine"), [read], doc("theirs", 42, ["b"])), doc("mine", 42, ["b"]));
});

test("a value put back after any of several saves were sent stays", () => {
  const sent = [doc("first"), doc("second")];
  assert.deepEqual(rebase(doc("old"), [read, ...sent], doc("first", 42)), doc("old", 42));
  assert.deepEqual(rebase(doc("second"), [read, ...sent], doc("first", 42)), doc("second", 42));
});

test("a refused save keeps what it sent as an edit", () => {
  assert.deepEqual(rebase(doc("first"), [read, doc("first")], doc("old", 42)), doc("first", 42));
});
