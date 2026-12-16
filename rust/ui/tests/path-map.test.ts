// The media server path mapping editor's text format in `src/path-map.ts` is pure: `npm test`.
import assert from "node:assert/strict";
import { test } from "node:test";
import { formatPathMap, parsePathMap } from "../src/path-map.ts";

test("a mapping is one line, ours then theirs", () => {
  const map = [
    { from: "/data/media", to: "/media" },
    { from: "/data/anime", to: "/anime" },
  ];
  assert.equal(formatPathMap(map), "/data/media => /media\n/data/anime => /anime");
  assert.deepEqual(parsePathMap(formatPathMap(map)), map);
});

test("lines without both sides are left out and spaces are trimmed", () => {
  assert.deepEqual(parsePathMap("  /a   =>   /b  \n\nno separator\n=> /x\n/y =>\n/c=>/d"), [
    { from: "/a", to: "/b" },
    { from: "/c", to: "/d" },
  ]);
  assert.deepEqual(parsePathMap(""), []);
});
