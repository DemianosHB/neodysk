# neodysk.stream Implementation Plan

> **For agentic workers:** REQUIRED SUB-SKILL: Use superpowers:subagent-driven-development or superpowers:executing-plans to implement this plan task-by-task. Steps use checkbox (`- [ ]`) syntax for tracking.

**Goal:** A static marketing site with the wiki as docs, deployed to GitHub Pages at `neodysk.stream`.

**Architecture:** Astro + Starlight in `site/`. A sync script turns `rust/docs/*.md` into Starlight content before each build; landing and comparison pages are Astro pages. A Pages workflow builds and deploys on merges to `rust`.

**Tech Stack:** Node 22+, Astro 5, `@astrojs/starlight`, `@fontsource-variable/geist` and `@fontsource-variable/geist-mono`, `node:test`.

**Spec:** `site/DESIGN.md`

## Global Constraints

- Domain `https://neodysk.stream`; marketing pages in English (default), German and French; the docs stay English; no cookies or remote fonts; GoatCounter (visit counts, no cookies) is the only third-party script.
- Colors: background `#070e1c`, gradient `#0194f7` → `#23a336`, accent `#139c8f`. Dark-first; a light theme exists for Starlight's toggle.
- Never write media, show or release titles anywhere (copy, alt text, illustrations).
- The responsible-use note is visible on the landing page and links the legal section of the README.
- Docs text comes only from `rust/docs`; generated content under `site/src/content/docs/docs/` is gitignored. The same script writes `site/public/llms.txt`, `llms-full.txt` and one Markdown copy per page under `site/public/docs/`, also gitignored.
- Workflows: actions pinned to commit SHAs, `persist-credentials: false`, minimal `permissions`.
- Commits: Conventional Commits, `chore(site): …` for site and workflow work.

## Review Focus

- A wiki link with an anchor whose heading contains code (`Native NZB streams (\`nzbUrl\`)`) must land on the same heading on the site.
- Links inside fenced or inline code must stay untouched.
- A page whose first block after the heading is a table, list or code block still gets a plain-text description of at most 160 characters.
- Links to `https://github.com/DemianosHB/neodysk/wiki/<Page>` inside docs must point to the site page, not back to the wiki.
- Every built page has exactly one canonical URL under `https://neodysk.stream/` with a trailing slash.

---

### Task 1: Scaffold the Astro + Starlight site with the logo theme

**Files:**
- Create: `site/package.json`, `site/astro.config.mjs`, `site/tsconfig.json`, `site/.gitignore`, `site/src/content.config.ts`, `site/src/styles/theme.css`, `site/public/favicon.svg` (copy of `rust/ui/public/mark.svg`), `site/public/logo.svg` (copy of `rust/ui/public/logo.svg`), `site/public/CNAME` (`neodysk.stream`)

**Interfaces:**
- Produces: `npm run build` (runs `node scripts/sync-docs.mjs && astro build`), output in `site/dist/`; Starlight docs collection rooted at `src/content/docs/`, docs pages under `/docs/`.

- [ ] **Step 1:** `astro.config.mjs`: `site: "https://neodysk.stream"`, `trailingSlash: "always"`, Starlight with title `neodysk`, logo `/logo.svg`, `customCss: ["./src/styles/theme.css", "@fontsource-variable/geist", "@fontsource-variable/geist-mono"]`, social GitHub link, `editLink.baseUrl` unset (set per page by the sync script), sidebar from `src/sidebar.json` (written by Task 2).
- [ ] **Step 2:** `theme.css` maps the constraints' colors to Starlight's `--sl-color-*` variables (dark: background `#070e1c`, accent `#139c8f`, accent-high `#0194f7`), and sets `--sl-font: "Geist Variable"`, `--sl-font-mono: "Geist Mono Variable"`.
- [ ] **Step 3:** Run `cd site && npm install && npm run build`. Expected: exit 0, `dist/index.html` exists.
- [ ] **Step 4:** Commit `chore(site): scaffold the neodysk.stream site`.

### Task 2: Sync the wiki into Starlight

**Files:**
- Create: `site/scripts/sync-docs.mjs`, `site/scripts/wiki.mjs`, `site/scripts/wiki.test.mjs`

**Interfaces:**
- Produces (`wiki.mjs`):
  - `pageSlug(name: string) -> string` — `"Quick-Start"` → `"quick-start"`, `"Home"` → `""`.
  - `rewriteLinks(markdown: string, pages: Set<string>) -> string` — rewrites bare wiki links and `https://github.com/DemianosHB/neodysk/wiki/<Page>` links to `/docs/<slug>/#anchor`; leaves code, external and repo links alone.
  - `frontMatter(markdown: string, name: string) -> {title: string, description: string, body: string}` — title from the first `# ` heading (removed from body), description from the first paragraph as plain text, cut at a word boundary to ≤ 160 chars, fallback `"neodysk documentation: <title>"`.
  - `sidebarFromWiki(sidebarMd: string) -> Array<{label: string, items: Array<{label: string, link: string}>}>` — groups by the bold or heading lines of `_Sidebar.md`.
- `sync-docs.mjs` writes `src/content/docs/docs/<slug>.md` (Home → `index.md`) with front matter `title`, `description`, `editUrl: https://github.com/DemianosHB/neodysk/edit/rust/rust/docs/<Name>.md`, and `src/sidebar.json`. Skips `_Sidebar.md` and `_Footer.md`.

- [ ] **Step 1: Write the failing tests** in `wiki.test.mjs` (`node:test`, `node:assert/strict`):
  - `rewriteLinks("[a](Quick-Start#first-run)", pages)` → `"[a](/docs/quick-start/#first-run)"`
  - `rewriteLinks("[h](Home)", pages)` → `"[h](/docs/)"`
  - `rewriteLinks("[s](https://github.com/DemianosHB/neodysk/wiki/Stremio-Addons#native-nzb-streams-nzburl)", pages)` → `"[s](/docs/stremio-addons/#native-nzb-streams-nzburl)"`
  - text inside ```` ``` ```` fences and inline code is unchanged; `[r](https://github.com/DemianosHB/neodysk/blob/rust/README.md)` is unchanged
  - `frontMatter("# Quick start\n\n| a | b |\n", "Quick-Start").description === "neodysk documentation: Quick start"`
  - a 400-character first paragraph gives a description ≤ 160 chars that does not end mid-word; inline markdown (`**x**`, `` `y` ``, `[z](u)`) is stripped to text
  - `sidebarFromWiki` on the real `rust/docs/_Sidebar.md` returns groups whose links all start with `/docs/`
- [ ] **Step 2:** Run `cd site && node --test scripts/`. Expected: FAIL (module missing).
- [ ] **Step 3:** Implement `wiki.mjs` and `sync-docs.mjs` as specified.
- [ ] **Step 4:** Run `node --test scripts/` (PASS) and `npm run build` (exit 0; `dist/docs/quick-start/index.html` exists).
- [ ] **Step 5:** Commit `chore(site): build the docs from the wiki pages`.

### Task 3: Landing, how-it-works, compare and switching pages with SEO

**Files:**
- Create: `site/src/pages/index.astro`, `site/src/pages/how-it-works.astro`, `site/src/pages/compare.astro`, `site/src/pages/switching.astro`, `site/src/layouts/Marketing.astro`, `site/src/components/Seo.astro`, `site/public/og.png` (1200×630, logo on `#070e1c` with the tagline), `site/public/robots.txt`
- Modify: `site/astro.config.mjs` (add `@astrojs/sitemap`), `site/package.json`

**Interfaces:**
- `Seo.astro` props: `{title: string, description: string, path: string, jsonLd?: object}` — renders `<title>`, meta description, `<link rel="canonical" href="https://neodysk.stream{path}">`, Open Graph and Twitter tags with `/og.png`, and the JSON-LD script.

- [ ] **Step 1:** Landing sections in order: hero (tagline "Your media library, streamed from Usenet", one-line explanation, copyable install command from the README Quick start, buttons "Quick start" → `/docs/quick-start/` and "GitHub"), a flow illustration (Sonarr/Radarr → neodysk → Plex/Jellyfin/Emby, "no download"), six "Why neodysk" points (README), "Switching from…" cards (SABnzbd + downloads, rclone, altmount/nzbdav) linking `/switching/#…`, a short compare table linking `/compare/`, responsible-use note, footer (GitHub, docs, license, credits to infinidysk, Impressum slot). JSON-LD `SoftwareApplication` with `name`, `operatingSystem: "Linux"`, `applicationCategory: "MultimediaApplication"`, `offers.price: "0"`, `license`, `url`, `codeRepository`.
- [ ] **Step 2:** `compare.astro`: a feature table neodysk vs SABnzbd (download) vs rclone-mounted WebDAV vs altmount, every cell factual and sourced from the wiki (Fork-vs-Upstream, Features); `switching.astro`: one section per source setup with the steps condensed from `Upgrade-from-1x` and `Connect-Arr-Apps`, linking the docs; `how-it-works.astro`: the read path from `What-is-neodysk` and `Architecture` in plain words.
- [ ] **Step 3:** Run `npm run build`. Expected: exit 0; `dist/sitemap-index.xml` and `dist/robots.txt` exist.
- [ ] **Step 4:** Commit `chore(site): add the landing, compare, switching and how-it-works pages`.

### Task 4: Check the built site

**Files:**
- Create: `site/scripts/check-dist.mjs`, `site/scripts/check-dist.test.mjs`

**Interfaces:**
- `checkDist(dir: string) -> string[]` (errors): every HTML page has one `<title>`, a meta description of 50–160 chars, exactly one canonical starting `https://neodysk.stream/` and ending `/`; every internal `href`/`src` resolves to a file in `dir` and every `#anchor` to an `id` on the target page.

- [ ] **Step 1:** Tests on a fixture dir: a clean page passes; a missing anchor, a missing page, two canonicals and a 20-char description each produce an error naming the file.
- [ ] **Step 2:** Run `node --test scripts/` (FAIL), implement, run again (PASS).
- [ ] **Step 3:** Add `"check": "node scripts/check-dist.mjs dist"` to `package.json`; run `npm run build && npm run check`. Expected: 0 errors.
- [ ] **Step 4:** Commit `chore(site): check titles, canonicals and links of the built site`.

### Task 5: Deploy workflow, wiki pointer, README

**Files:**
- Create: `.github/workflows/site.yml`
- Modify: `.github/workflows/rust-wiki-sync.yml` (append to each published page, outside `rust/docs`: `> This page is also on [neodysk.stream](https://neodysk.stream/docs/<slug>/).`), `README.md` (website link in the nav row), `rust/docs/Contributing.md` (the site is built from `rust/docs`)

- [ ] **Step 1:** `site.yml`: on push to `rust` with paths `site/**`, `rust/docs/**`, `.github/workflows/site.yml`, plus `workflow_dispatch`; job `build` (checkout, setup-node 22, `npm ci`, `node --test scripts/`, `npm run build`, `npm run check`, upload-pages-artifact from `site/dist`); job `deploy` (`permissions: pages: write, id-token: write`, environment `github-pages`, deploy-pages). Same file on `pull_request` runs build and check only.
- [ ] **Step 2:** Verify YAML parses (`python3 -c "import yaml,sys;yaml.safe_load(open('.github/workflows/site.yml'))"`) and `python3 .github/scripts/check-doc-links.py .` reports 0.
- [ ] **Step 3:** Commit `chore(site): deploy neodysk.stream with GitHub Pages`, push once, open the PR.
- [ ] **Step 4 (owner):** In repo settings → Pages, source "GitHub Actions"; at the registrar, `A`/`AAAA` records for `neodysk.stream` to GitHub Pages and `CNAME www → demianoshb.github.io`; then enforce HTTPS; add the domain to Google Search Console and Bing Webmaster Tools and submit `/sitemap-index.xml`.
