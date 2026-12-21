// Checks the built site: titles, descriptions, canonical URLs and internal links.
import { existsSync, readFileSync, readdirSync, statSync } from "node:fs";
import { join, posix, relative } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";

const ORIGIN = "https://neodysk.stream/";
const SKIP_DIRS = new Set(["pagefind"]);
const SKIP_FILES = new Set(["404.html"]);

function htmlFiles(dir, base = dir, out = []) {
  for (const name of readdirSync(dir)) {
    const full = join(dir, name);
    if (statSync(full).isDirectory()) {
      if (!SKIP_DIRS.has(name)) htmlFiles(full, base, out);
    } else if (name.endsWith(".html") && !SKIP_FILES.has(relative(base, full))) {
      out.push(full);
    }
  }
  return out;
}

const decode = (s) =>
  s
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&#x27;/g, "'")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&amp;/g, "&");

function attrs(tag) {
  const out = {};
  for (const m of tag.matchAll(/([a-zA-Z:-]+)\s*=\s*(?:"([^"]*)"|'([^']*)'|([^\s>]+))/g)) {
    out[m[1].toLowerCase()] = decode(m[2] ?? m[3] ?? m[4]);
  }
  return out;
}

function tags(html, name) {
  return [...html.matchAll(new RegExp(`<${name}\\b[^>]*>`, "gi"))].map((m) => attrs(m[0]));
}

function idsOf(html) {
  return new Set([...html.matchAll(/\sid\s*=\s*(?:"([^"]*)"|'([^']*)')/g)].map((m) => m[1] ?? m[2]));
}

// Resolves an internal link to a file in dir, or null when it is not internal.
function resolveTarget(dir, fromFile, href) {
  if (/^([a-z][a-z0-9+.-]*:|\/\/)/i.test(href)) return null;
  const [pathPart, hash = ""] = href.split("#");
  const [p] = pathPart.split("?");
  const fromUrl = "/" + relative(dir, fromFile).split("\\").join("/");
  const url = p === "" ? fromUrl : posix.resolve(posix.dirname(fromUrl), p);
  const candidates = p.endsWith("/") || p === "" && fromUrl.endsWith("/")
    ? [join(dir, url, "index.html")]
    : [join(dir, url), join(dir, url, "index.html")];
  const file = candidates.find((c) => existsSync(c) && statSync(c).isFile());
  return { file, hash, shown: href };
}

export function checkDist(dir) {
  const errors = [];
  const cache = new Map();
  const ids = (file) => {
    if (!cache.has(file)) cache.set(file, idsOf(readFileSync(file, "utf8")));
    return cache.get(file);
  };

  for (const file of htmlFiles(dir)) {
    const name = relative(dir, file);
    const html = readFileSync(file, "utf8");

    const titles = html.match(/<title[\s>]/gi) ?? [];
    if (titles.length !== 1) errors.push(`${name}: expected one <title>, found ${titles.length}`);

    const descriptions = tags(html, "meta").filter((m) => m.name === "description");
    if (descriptions.length !== 1) {
      errors.push(`${name}: expected one meta description, found ${descriptions.length}`);
    } else {
      const len = (descriptions[0].content ?? "").length;
      if (len < 50 || len > 160) errors.push(`${name}: description is ${len} characters, want 50 to 160`);
    }

    const canonicals = tags(html, "link").filter((l) => l.rel === "canonical");
    if (canonicals.length !== 1) {
      errors.push(`${name}: expected one canonical link, found ${canonicals.length}`);
    } else {
      const href = canonicals[0].href ?? "";
      if (!href.startsWith(ORIGIN) || !href.endsWith("/")) {
        errors.push(`${name}: canonical "${href}" must start with ${ORIGIN} and end with /`);
      }
    }

    const links = [
      ...tags(html, "a").map((t) => t.href),
      ...tags(html, "img").map((t) => t.src),
      ...tags(html, "script").map((t) => t.src),
      ...tags(html, "link").filter((l) => l.rel !== "canonical").map((t) => t.href),
    ].filter((v) => v !== undefined && v !== "");

    for (const href of new Set(links)) {
      const t = resolveTarget(dir, file, href);
      if (!t) continue;
      if (!t.file) {
        errors.push(`${name}: link ${href} points to a page that does not exist`);
        continue;
      }
      const hash = decodeURIComponent(t.hash);
      if (hash && t.file.endsWith(".html") && !ids(t.file).has(hash)) {
        errors.push(`${name}: link ${href} points to #${hash}, which is not on the page`);
      }
    }
  }
  return errors;
}

if (process.argv[1] && import.meta.url === pathToFileURL(process.argv[1]).href) {
  const dir = process.argv[2] ?? fileURLToPath(new URL("../dist", import.meta.url));
  const errors = checkDist(dir);
  for (const e of errors) console.error(e);
  console.log(`check-dist: ${errors.length} error(s) in ${dir}`);
  process.exit(errors.length ? 1 : 0);
}
