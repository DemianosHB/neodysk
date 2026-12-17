import { test } from "node:test";
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import {
  pageSlug,
  rewriteLinks,
  frontMatter,
  sidebarFromWiki,
} from "./wiki.mjs";

const pages = new Set(["Home", "Quick-Start", "Stremio-Addons"]);
const WIKI = "https://github.com/DemianosHB/neodysk/wiki";

test("pageSlug lowercases the page name and maps Home to the docs root", () => {
  assert.equal(pageSlug("Quick-Start"), "quick-start");
  assert.equal(pageSlug("Upgrade-from-1x"), "upgrade-from-1x");
  assert.equal(pageSlug("Home"), "");
});

test("rewriteLinks rewrites a bare wiki link with an anchor", () => {
  assert.equal(
    rewriteLinks("[a](Quick-Start#first-run)", pages),
    "[a](/docs/quick-start/#first-run)",
  );
});

test("rewriteLinks maps Home to /docs/", () => {
  assert.equal(rewriteLinks("[h](Home)", pages), "[h](/docs/)");
});

test("rewriteLinks prefixes internal links for a locale copy", () => {
  assert.equal(
    rewriteLinks("[a](Quick-Start#first-run) and [h](Home)", pages, "/de"),
    "[a](/de/docs/quick-start/#first-run) and [h](/de/docs/)",
  );
  // External and code links stay untouched even with a prefix.
  const mixed = "[x](https://example.com) `[a](Quick-Start)` [a](Quick-Start)";
  assert.equal(
    rewriteLinks(mixed, pages, "/fr"),
    "[x](https://example.com) `[a](Quick-Start)` [a](/fr/docs/quick-start/)",
  );
});

test("rewriteLinks points wiki URLs at the site page", () => {
  assert.equal(
    rewriteLinks(`[s](${WIKI}/Stremio-Addons#native-nzb-streams-nzburl)`, pages),
    "[s](/docs/stremio-addons/#native-nzb-streams-nzburl)",
  );
});

test("rewriteLinks keeps anchors from headings that contain code", () => {
  assert.equal(
    rewriteLinks("[n](Stremio-Addons#native-nzb-streams-nzburl)", pages),
    "[n](/docs/stremio-addons/#native-nzb-streams-nzburl)",
  );
});

test("rewriteLinks leaves fenced code and inline code untouched", () => {
  const fenced = "```md\n[a](Quick-Start)\n```";
  assert.equal(rewriteLinks(fenced, pages), fenced);
  const tilde = "~~~\n[a](Quick-Start)\n~~~";
  assert.equal(rewriteLinks(tilde, pages), tilde);
  const inline = "see `[a](Quick-Start)` and [b](Quick-Start)";
  assert.equal(
    rewriteLinks(inline, pages),
    "see `[a](Quick-Start)` and [b](/docs/quick-start/)",
  );
});

test("rewriteLinks leaves external, repo, anchor and unknown links alone", () => {
  for (const s of [
    "[r](https://github.com/DemianosHB/neodysk/blob/rust/README.md)",
    "[e](https://example.com/Quick-Start)",
    "[l](#local-anchor)",
    "[m](mailto:a@b.c)",
    "[u](Not-A-Page)",
    "[p](rust/docs/Quick-Start.md)",
  ]) {
    assert.equal(rewriteLinks(s, pages), s);
  }
});

test("rewriteLinks maps the wiki root URL to /docs/", () => {
  assert.equal(rewriteLinks(`[w](${WIKI})`, pages), "[w](/docs/)");
});

test("frontMatter takes the title from the first heading and removes it", () => {
  const r = frontMatter(
    "# Quick start\n\nA new install of the Rust 2.x line, explained in a few steps for people who run Usenet already.\n",
    "Quick-Start",
  );
  assert.equal(r.title, "Quick start");
  assert.ok(!r.body.includes("# Quick start"));
  assert.ok(r.body.includes("A new install"));
});

test("frontMatter falls back when the page has no plain paragraph", () => {
  assert.equal(
    frontMatter("# Quick start\n\n| a | b |\n", "Quick-Start").description,
    "neodysk documentation: Quick start",
  );
});

test("frontMatter skips tables, lists and code before the first paragraph", () => {
  const md =
    "# Page\n\n| a | b |\n|---|---|\n\n- item one\n\n```sh\nls\n```\n\nThis is the first real paragraph of the page and it explains the topic well enough.\n";
  assert.equal(
    frontMatter(md, "Page").description,
    "This is the first real paragraph of the page and it explains the topic well enough.",
  );
});

test("frontMatter cuts a long paragraph at a word boundary within 160 chars", () => {
  const para = Array.from({ length: 80 }, (_, i) => `word${i}`).join(" ");
  assert.ok(para.length > 400 - 100);
  const { description } = frontMatter(`# T\n\n${para}\n`, "T");
  assert.ok(description.length <= 160, String(description.length));
  const cut = description.replace(/…$/, "");
  assert.ok(para.startsWith(cut));
  assert.equal(para[cut.length], " ");
});

test("frontMatter strips inline markdown from the description", () => {
  const { description } = frontMatter(
    "# T\n\nUse **bold** with `code` and a [link](https://x.y/z) in this sentence so it is long enough to count.\n",
    "T",
  );
  assert.equal(
    description,
    "Use bold with code and a link in this sentence so it is long enough to count.",
  );
});

test("sidebarFromWiki groups the real _Sidebar.md under /docs/ links", () => {
  const md = readFileSync(
    new URL("../../rust/docs/_Sidebar.md", import.meta.url),
    "utf8",
  );
  const groups = sidebarFromWiki(md);
  assert.ok(groups.length >= 4);
  assert.equal(groups[0].label, "Getting started");
  for (const g of groups) {
    assert.ok(g.items.length > 0, g.label);
    for (const i of g.items) assert.match(i.link, /^\/docs\/([a-z0-9-]+\/)?$/);
  }
  assert.deepEqual(groups[0].items[0], { label: "Home", link: "/docs/" });
});
