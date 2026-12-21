import { test } from "node:test";
import assert from "node:assert/strict";
import { mkdtempSync, mkdirSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import { checkDist } from "./check-dist.mjs";

const DESC = "A description that is long enough to count as a real meta description.";

function page({ title = "<title>T</title>", desc = DESC, canonical, body = "" } = {}) {
  const canon = canonical ?? [];
  return `<!doctype html><html><head>${title}
<meta name="description" content="${desc}">
${canon.map((c) => `<link rel="canonical" href="${c}">`).join("\n")}
</head><body>${body}</body></html>`;
}

function site(files) {
  const dir = mkdtempSync(join(tmpdir(), "check-dist-"));
  for (const [rel, html] of Object.entries(files)) {
    mkdirSync(dirname(join(dir, rel)), { recursive: true });
    writeFileSync(join(dir, rel), html);
  }
  return dir;
}

const home = (extra = {}) =>
  page({ canonical: ["https://neodysk.stream/"], ...extra });

test("a clean site has no errors", () => {
  const dir = site({
    "index.html": home({ body: '<a href="/docs/#intro">d</a><a href="https://example.com/x">e</a>' }),
    "docs/index.html": page({ canonical: ["https://neodysk.stream/docs/"], body: '<h2 id="intro">x</h2>' }),
  });
  assert.deepEqual(checkDist(dir), []);
});

test("a missing anchor is reported with the file and the anchor", () => {
  const dir = site({
    "index.html": home({ body: '<a href="/docs/#nope">d</a>' }),
    "docs/index.html": page({ canonical: ["https://neodysk.stream/docs/"] }),
  });
  const errors = checkDist(dir);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /index\.html/);
  assert.match(errors[0], /#nope/);
});

test("a link to a missing page is reported with the file and the target", () => {
  const dir = site({ "index.html": home({ body: '<a href="/gone/">x</a>' }) });
  const errors = checkDist(dir);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /index\.html/);
  assert.match(errors[0], /\/gone\//);
});

test("two canonical links are reported", () => {
  const dir = site({
    "index.html": page({ canonical: ["https://neodysk.stream/", "https://neodysk.stream/"] }),
  });
  const errors = checkDist(dir);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /index\.html.*canonical/);
});

test("a canonical without trailing slash or on another host is reported", () => {
  const a = site({ "index.html": page({ canonical: ["https://neodysk.stream/docs"] }) });
  assert.match(checkDist(a).join("\n"), /canonical/);
  const b = site({ "index.html": page({ canonical: ["https://example.com/"] }) });
  assert.match(checkDist(b).join("\n"), /canonical/);
});

test("a 20 character description is reported", () => {
  const dir = site({ "index.html": home({ desc: "Twenty chars exactly" }) });
  const errors = checkDist(dir);
  assert.equal(errors.length, 1);
  assert.match(errors[0], /index\.html.*description/);
});

test("a description over 160 characters is reported", () => {
  const dir = site({ "index.html": home({ desc: "x".repeat(161) }) });
  assert.match(checkDist(dir).join("\n"), /description/);
});

test("a missing or duplicate title is reported", () => {
  const none = site({ "index.html": home({ title: "" }) });
  assert.match(checkDist(none).join("\n"), /title/);
  const two = site({ "index.html": home({ title: "<title>a</title><title>b</title>" }) });
  assert.match(checkDist(two).join("\n"), /title/);
});

test("404.html and the pagefind folder are not checked as pages", () => {
  const dir = site({
    "index.html": home(),
    "404.html": "<html><body>no meta</body></html>",
    "pagefind/x.html": "<html></html>",
  });
  assert.deepEqual(checkDist(dir), []);
});

test("relative links and index.html targets resolve", () => {
  const dir = site({
    "docs/a/index.html": page({ canonical: ["https://neodysk.stream/docs/a/"], body: '<a href="../b/">b</a><a href="/logo.svg">l</a>' }),
    "docs/b/index.html": page({ canonical: ["https://neodysk.stream/docs/b/"] }),
    "logo.svg": "<svg/>",
  });
  assert.deepEqual(checkDist(dir), []);
});
