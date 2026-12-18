// Copies rust/docs/*.md into the Starlight content folder and writes the sidebar.
// Run before every build; the output is generated and gitignored.
// The docs stay English in every locale: the de/fr copies below carry the same English
// text with locale-prefixed internal links, so /de/docs/… and /fr/docs/… exist and the
// language picker works; only the marketing pages are actually translated.
import { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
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
writeFileSync(`${root}src/sidebar.json`, `${JSON.stringify(sidebar, null, 2)}\n`);
console.log(`sync-docs: ${names.length} pages x ${outDirs.length} locales, ${sidebar.length} sidebar groups`);
