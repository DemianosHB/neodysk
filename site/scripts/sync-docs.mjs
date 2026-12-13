// Copies rust/docs/*.md into the Starlight content folder and writes the sidebar.
// Run before every build; the output is generated and gitignored.
import { mkdirSync, readFileSync, readdirSync, rmSync, writeFileSync } from "node:fs";
import { fileURLToPath } from "node:url";
import { frontMatter, pageSlug, rewriteLinks, sidebarFromWiki } from "./wiki.mjs";

const root = fileURLToPath(new URL("..", import.meta.url));
const docsDir = fileURLToPath(new URL("../../rust/docs/", import.meta.url));
const outDir = `${root}src/content/docs/docs/`;
const editBase = "https://github.com/DemianosHB/neodysk/edit/rust/rust/docs/";

const names = readdirSync(docsDir)
  .filter((f) => f.endsWith(".md") && !f.startsWith("_"))
  .map((f) => f.slice(0, -3));
const pages = new Set(names);

rmSync(outDir, { recursive: true, force: true });
mkdirSync(outDir, { recursive: true });

for (const name of names) {
  const source = readFileSync(`${docsDir}${name}.md`, "utf8");
  const parsed = frontMatter(source, name);
  const { title, body } = parsed;
  // The plain fallback is too short for a search snippet; extend it.
  const description =
    parsed.description.length < 50
      ? `${parsed.description}, part of the docs for the self-hosted Usenet streaming server`
      : parsed.description;
  const head = [
    "---",
    `title: ${JSON.stringify(title)}`,
    `description: ${JSON.stringify(description)}`,
    `editUrl: ${JSON.stringify(`${editBase}${name}.md`)}`,
    "---",
    "",
  ].join("\n");
  writeFileSync(`${outDir}${pageSlug(name) || "index"}.md`, head + rewriteLinks(body, pages));
}

const sidebar = sidebarFromWiki(readFileSync(`${docsDir}_Sidebar.md`, "utf8"));
writeFileSync(`${root}src/sidebar.json`, `${JSON.stringify(sidebar, null, 2)}\n`);
console.log(`sync-docs: ${names.length} pages, ${sidebar.length} sidebar groups`);
