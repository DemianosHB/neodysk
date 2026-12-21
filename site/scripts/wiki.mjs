// Turns the GitHub wiki sources in rust/docs into Starlight content.

const WIKI_URL = "https://github.com/DemianosHB/neodysk/wiki";
const FALLBACK_PREFIX = "neodysk documentation: ";
const MIN_DESCRIPTION = 50;
const MAX_DESCRIPTION = 160;

export function pageSlug(name) {
  return name === "Home" ? "" : name.toLowerCase();
}

function docsPath(name, localePrefix = "") {
  const slug = pageSlug(name);
  return slug ? `${localePrefix}/docs/${slug}/` : `${localePrefix}/docs/`;
}

// Calls fn(line, inFence) for each line; fence state follows ``` and ~~~.
function mapLines(markdown, fn) {
  let fence = null;
  return markdown
    .split("\n")
    .map((line) => {
      const m = /^\s*(`{3,}|~{3,})/.exec(line);
      if (m) {
        if (!fence) fence = m[1][0];
        else if (m[1][0] === fence) fence = null;
        return line;
      }
      return fence ? line : fn(line);
    })
    .join("\n");
}

function rewriteTarget(target, pages, localePrefix) {
  let t = target;
  if (t === WIKI_URL || t === `${WIKI_URL}/`) return docsPath("Home", localePrefix);
  if (t.startsWith(`${WIKI_URL}/`)) t = t.slice(WIKI_URL.length + 1);
  else if (/^([a-z][a-z0-9+.-]*:|\/|#)/i.test(t)) return target;
  const [name, anchor] = t.split("#");
  if (!pages.has(name)) return target;
  return docsPath(name, localePrefix) + (anchor ? `#${anchor}` : "");
}

export function rewriteLinks(markdown, pages, localePrefix = "") {
  return mapLines(markdown, (line) =>
    // Odd segments between backtick runs are inline code.
    line
      .split(/(`+[^`]*`+)/)
      .map((seg, i) =>
        i % 2
          ? seg
          : seg.replace(
              /(\]\()([^)\s]+)((?:\s+"[^"]*")?\))/g,
              (_, a, target, c) => a + rewriteTarget(target, pages, localePrefix) + c,
            ),
      )
      .join(""),
  );
}

function plainText(s) {
  return s
    .replace(/!\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/\[([^\]]*)\]\([^)]*\)/g, "$1")
    .replace(/<[^>]+>/g, "")
    .replace(/`+([^`]*)`+/g, "$1")
    .replace(/(\*\*|__)(.+?)\1/g, "$2")
    .replace(/(^|[\s(])[*_]([^*_]+)[*_]/g, "$1$2")
    .replace(/\s+/g, " ")
    .trim();
}

function cutDescription(text) {
  if (text.length <= MAX_DESCRIPTION) return text;
  const cut = text.slice(0, MAX_DESCRIPTION - 1);
  const space = cut.lastIndexOf(" ");
  const base = (text[MAX_DESCRIPTION - 1] === " " ? cut : cut.slice(0, space))
    .replace(/[\s,;:.\-–—]+$/, "");
  return `${base}…`;
}

// Plain paragraphs only: no headings, tables, lists, quotes, code or HTML.
function paragraphs(body) {
  const out = [];
  let cur = [];
  let fence = false;
  const flush = () => {
    if (cur.length) out.push(cur.join(" "));
    cur = [];
  };
  for (const line of body.split("\n")) {
    if (/^\s*(`{3,}|~{3,})/.test(line)) {
      flush();
      fence = !fence;
      continue;
    }
    if (fence) continue;
    if (!line.trim()) flush();
    else if (/^\s*([#>|<]|[-*+]\s|\d+[.)]\s)/.test(line)) flush();
    else cur.push(line.trim());
  }
  flush();
  return out;
}

export function frontMatter(markdown, name) {
  const lines = markdown.split("\n");
  let fence = false;
  let at = -1;
  for (let i = 0; i < lines.length; i++) {
    if (/^\s*(`{3,}|~{3,})/.test(lines[i])) fence = !fence;
    if (!fence && /^# /.test(lines[i])) {
      at = i;
      break;
    }
  }
  const title = at >= 0 ? plainText(lines[at].slice(2)) : name.replace(/-/g, " ");
  const body = (at >= 0 ? [...lines.slice(0, at), ...lines.slice(at + 1)] : lines)
    .join("\n")
    .replace(/^\n+/, "");
  const text = paragraphs(body)
    .map(plainText)
    .find((p) => p.length >= MIN_DESCRIPTION);
  return {
    title,
    description: text ? cutDescription(text) : `${FALLBACK_PREFIX}${title}`,
    body,
  };
}

export function sidebarFromWiki(sidebarMd, localePrefix = "") {
  const groups = [];
  for (const line of sidebarMd.split("\n")) {
    if (line.trim() === "---") break;
    const group = /^\*\*(.+)\*\*\s*$/.exec(line);
    if (group) {
      groups.push({ label: group[1], items: [] });
      continue;
    }
    const item = /^- \[([^\]]+)\]\(([^)\s]+)\)/.exec(line);
    if (item && groups.length) {
      groups.at(-1).items.push({ label: item[1], link: docsPath(item[2], localePrefix) });
    }
  }
  return groups.filter((g) => g.items.length > 0);
}
