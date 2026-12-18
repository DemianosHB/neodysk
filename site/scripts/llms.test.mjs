import { test } from "node:test";
import assert from "node:assert/strict";
import { absoluteLinks, buildLlmsTxt, fullMarkdown, markdownPath, pageMarkdown } from "./llms.mjs";

test("markdownPath maps a docs page to its Markdown file", () => {
  assert.equal(markdownPath("/docs/"), "/docs/index.md");
  assert.equal(markdownPath("/docs/quick-start/"), "/docs/quick-start.md");
});

test("absoluteLinks rewrites root-relative links outside code fences only", () => {
  const md = "[a](/docs/x/)\n```\n[b](/docs/y/)\n```\n[c](https://example.com/)";
  assert.equal(
    absoluteLinks(md),
    "[a](https://neodysk.stream/docs/x/)\n```\n[b](/docs/y/)\n```\n[c](https://example.com/)",
  );
});

test("pageMarkdown starts with the title, the description and the source URL", () => {
  const out = pageMarkdown({ title: "T", description: "D", link: "/docs/t/", body: "Body [x](/docs/y/)\n" });
  assert.equal(out, "# T\n\n> D\n\nSource: https://neodysk.stream/docs/t/\n\nBody [x](https://neodysk.stream/docs/y/)\n");
});

test("buildLlmsTxt lists every sidebar item with its Markdown URL", () => {
  const out = buildLlmsTxt([{ label: "Getting started", items: [{ label: "Quick start", link: "/docs/quick-start/" }] }]);
  assert.match(out, /^# neodysk\n\n> /);
  assert.match(out, /## Getting started\n\n- \[Quick start\]\(https:\/\/neodysk\.stream\/docs\/quick-start\.md\)/);
});

test("fullMarkdown joins the pages", () => {
  const page = (n) => ({ title: n, description: "d", link: `/docs/${n}/`, body: "b" });
  const out = fullMarkdown([page("a"), page("b")]);
  assert.match(out, /# a\n[\s\S]*---\n\n# b\n/);
});
