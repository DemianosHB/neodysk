// Copies rust/docs/*.md into the Starlight content folder and writes the sidebar.
// Run before every build; the output is generated and gitignored.
// The docs stay English in every locale: the de/fr copies below carry the same English
// text with locale-prefixed internal links, so /de/docs/… and /fr/docs/… exist and the
// language picker works; only the marketing pages are actually translated.
import { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { buildLlmsTxt, fullMarkdown, pageMarkdown, markdownPath } from "./llms.mjs";
import { fileURLToPath } from "node:url";
import { docsSeo } from "./seo.mjs";
import { frontMatter, pageSlug, rewriteLinks, sidebarFromWiki } from "./wiki.mjs";

const root = fileURLToPath(new URL("..", import.meta.url));
const docsDir = fileURLToPath(new URL("../../rust/docs/", import.meta.url));
// Default locale (en) at the content root; de and fr in their locale folders.
const locales = ["", "de", "fr"];
const outDirs = locales.map((locale) => `${root}src/content/docs/${locale ? `${locale}/` : ""}docs/`);
const editBase = "https://github.com/DemianosHB/neodysk/edit/rust/rust/docs/";

const names = readdirSync(docsDir)
  .filter((f) => f.endsWith(".md") && !f.startsWith("_"))
  .map((f) => f.slice(0, -3));
const pages = new Set(names);

for (const outDir of outDirs) {
  rmSync(outDir, { recursive: true, force: true });
  mkdirSync(outDir, { recursive: true });
}

const collected = new Map();
for (const name of names) {
  const source = readFileSync(`${docsDir}${name}.md`, "utf8");
  const parsed = frontMatter(source, name);
  const { title, body } = parsed;
  // The plain fallback is too short for a search snippet; extend it.
  const seo = docsSeo[name];
  const description =
    seo?.description ??
    (parsed.description.length < 50
      ? `${parsed.description}, part of the docs for the self-hosted Usenet streaming server`
      : parsed.description);
  collected.set(name, { title, description, body: rewriteLinks(body, pages, ""), link: pageSlug(name) ? `/docs/${pageSlug(name)}/` : "/docs/" });
  const head = [
    "---",
    `title: ${JSON.stringify(title)}`,
    `description: ${JSON.stringify(description)}`,
    `editUrl: ${JSON.stringify(`${editBase}${name}.md`)}`,
    "---",
    "",
  ].join("\n");
  for (const [i, outDir] of outDirs.entries()) {
    const localePrefix = locales[i] ? `/${locales[i]}` : "";
    writeFileSync(`${outDir}${pageSlug(name) || "index"}.md`, head + rewriteLinks(body, pages, localePrefix));
  }
}

const sidebar = sidebarFromWiki(readFileSync(`${docsDir}_Sidebar.md`, "utf8"));
// Files for language models: llms.txt, llms-full.txt and one Markdown copy per page.
const publicDir = `${root}public/`;
const mdDir = `${publicDir}docs/`;
rmSync(mdDir, { recursive: true, force: true });
mkdirSync(mdDir, { recursive: true });
const order = sidebar.flatMap((g) => g.items.map((i) => i.link));
const pageList = [...collected.values()].sort((a, b) => {
  const ia = order.indexOf(a.link);
  const ib = order.indexOf(b.link);
  return (ia < 0 ? order.length : ia) - (ib < 0 ? order.length : ib);
});
for (const page of pageList) {
  writeFileSync(`${publicDir}${markdownPath(page.link).slice(1)}`, pageMarkdown(page));
}
writeFileSync(`${publicDir}llms.txt`, buildLlmsTxt(sidebar));
writeFileSync(`${publicDir}llms-full.txt`, fullMarkdown(pageList));
writeFileSync(`${root}src/sidebar.json`, `${JSON.stringify(sidebar, null, 2)}\n`);
console.log(`sync-docs: ${names.length} pages x ${outDirs.length} locales, ${sidebar.length} sidebar groups`);
