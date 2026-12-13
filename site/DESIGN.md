# neodysk.stream — design

## Intent

A public website at `neodysk.stream` that convinces people who already run Usenet with Sonarr/Radarr (and today use SABnzbd with downloads, rclone, altmount or nzbdav) to try neodysk. The wiki in `rust/docs` hangs behind it as the documentation; it stays the single source for the docs text.

## Goals

- A landing page that answers in one screen: what neodysk is, why it beats the setup the visitor has, how to install it.
- Pages for search intent: how it works, an honest comparison, switching guides.
- All wiki pages as documentation on the same site, with search, rebuilt on every merge to `rust`.
- Good SEO basics: prerendered HTML, per-page title and description, canonical URLs, sitemap, robots.txt, Open Graph image, `SoftwareApplication` JSON-LD.

## Non-goals

- No German version for now (English only).
- No newcomer Usenet tutorial (what is Usenet, which provider to buy).
- No blog, no analytics, no cookies, no third-party fonts or scripts.

## Anti-goals

- Piracy wording or examples with real media titles. The site describes a tool; the responsible-use note is visible on the landing page.
- A second copy of the docs that drifts from the wiki.

## Constraints

- Hosting: GitHub Pages from this repository, custom domain `neodysk.stream` (CNAME file plus DNS at the registrar).
- Colors from `rust/ui/public/logo.svg`: navy `#070e1c` background, blue `#0194f7` → green `#23a336` gradient, teal `#139c8f` accent. Dark-first.
- Fonts: Geist and Geist Mono, self-hosted (as in the app).
- Screenshots never show real media or release names.
- Workflows follow the repo rules: actions pinned to SHAs, no persisted credentials, `zizmor` clean.

## Approaches

1. **Astro Starlight (picked)** — Astro landing pages plus Starlight for the docs: built-in Pagefind search (offline, no service), sitemap, dark mode, mobile layout, edit links. Node is already used in the repo. Cost: a build step that converts wiki links.
2. MkDocs Material — excellent docs, but the landing page fights the theme and it adds a Python toolchain.
3. Hand-written HTML plus a small converter — full control, but search, sitemap and navigation would be rebuilt by hand.

## How it is built

- `site/` holds an Astro project. `site/scripts/sync-docs.mjs` copies `rust/docs/*.md` into the Starlight content folder before each build: it adds front matter (title from the first heading, description from the first paragraph), rewrites wiki links (`Quick-Start#first-run` → `/docs/quick-start/#first-run`), turns `_Sidebar.md` into the sidebar, and adds an "edit on GitHub" link per page. The copied files are generated and gitignored.
- Landing (`/`), `/how-it-works/`, `/compare/`, `/switching/` are Astro pages with their own copy. Docs live under `/docs/`.
- `.github/workflows/site.yml` builds on pushes to `rust` that touch `site/` or `rust/docs/`, and deploys with the official Pages actions.
- The wiki pages get a short note pointing to the same page on neodysk.stream (handled by the wiki sync, not in `rust/docs`, so the site does not show it).

## Left to the builder

- Exact copy and section order on the landing page, within the intent above.
- Screenshots: taken later from a test instance with made-up data; the first version uses an illustration instead.
- Impressum: the owner decided against one, so the footer has no slot for it.
