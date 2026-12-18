// Builds the files that help language models and agents read the site: /llms.txt (an index),
// /llms-full.txt (all docs in one Markdown file) and one Markdown copy per docs page.
// Called by sync-docs.mjs; the output lands in public/ and is gitignored.

export const ORIGIN = "https://neodysk.stream";

// "/docs/" -> "/docs/index.md", "/docs/quick-start/" -> "/docs/quick-start.md".
export function markdownPath(link) {
  return link === "/docs/" ? "/docs/index.md" : `${link.replace(/\/$/, "")}.md`;
}

// Turns root-relative Markdown links into absolute ones, so a copy read away from the site
// still points to the right page. Fenced code blocks stay as they are.
export function absoluteLinks(markdown) {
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
      return fence ? line : line.replace(/\]\(\//g, `](${ORIGIN}/`);
    })
    .join("\n");
}

// One docs page as a standalone Markdown file.
export function pageMarkdown({ title, description, link, body }) {
  return `# ${title}\n\n> ${description}\n\nSource: ${ORIGIN}${link}\n\n${absoluteLinks(body).trimEnd()}\n`;
}

// Every docs page in sidebar order, then any page the sidebar does not list.
export function fullMarkdown(pages) {
  const intro = `# neodysk documentation\n\n> Complete documentation of neodysk, the self-hosted Usenet virtual filesystem, in one file. Index: ${ORIGIN}/llms.txt\n`;
  return `${intro}\n${pages.map((p) => pageMarkdown(p)).join("\n---\n\n")}`;
}

const INTRO = `# neodysk

> neodysk is a self-hosted, Usenet-backed virtual filesystem. Sonarr, Radarr and other Arr apps add it as a SABnzbd download client. Plex, Jellyfin and Emby read the files over a FUSE mount or WebDAV, and neodysk streams them from your Usenet providers when you press play. Nothing is downloaded to disk first. It is a fork of infinidysk, written in Rust, free and MIT licensed. It works with your own Usenet accounts and hosts no content.

Use the Markdown pages below: each is one docs page without navigation. The same text as a single file is at ${ORIGIN}/llms-full.txt. The docs are English only; the marketing pages also exist in German (/de/) and French (/fr/).

## Website

- [Home](${ORIGIN}/): what neodysk is and what it adds
- [How it works](${ORIGIN}/how-it-works/): the read path from request to stream
- [Compare](${ORIGIN}/compare/): against download-first SABnzbd and rclone mounts
- [Switching](${ORIGIN}/switching/): moving over from SABnzbd, rclone, altmount, Decypharr or nzbdav
- [neodysk vs infinidysk](${ORIGIN}/neodysk-vs-infinidysk/): what this fork changes
`;

// `sidebar` is the output of sidebarFromWiki (groups of { label, link }).
export function buildLlmsTxt(sidebar) {
  const groups = sidebar
    .map((g) => `## ${g.label}\n\n${g.items.map((i) => `- [${i.label}](${ORIGIN}${markdownPath(i.link)})`).join("\n")}`)
    .join("\n\n");
  const optional = `## Optional\n\n- [Source code](https://github.com/DemianosHB/neodysk)\n- [Releases](https://github.com/DemianosHB/neodysk/releases)`;
  return `${INTRO}\n${groups}\n\n${optional}\n`;
}
