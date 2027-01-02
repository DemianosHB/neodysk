import assert from "node:assert/strict";
import { test } from "node:test";
import { renderTemplate } from "../src/lib/label-template.ts";

// The cases of crates/search/src/labels.rs.
test("placeholders are filled and lines with only empty ones left out", () => {
  const values = { indexer: "one", size: "2 GB" };
  assert.equal(renderTemplate("{indexer} · {hdr}\n💬 {languages}\n{audio} {codec}\nfixed { text }\n{size}", values), "one · \nfixed { text }\n2 GB");
  assert.equal(renderTemplate("{hdr}", values), "");
});
