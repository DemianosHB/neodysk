// The pages a signed-in admin can open: the twelve of the sidebar besides Settings, and every
// Settings category. The message IDs are literals, so a renamed key fails here with its name.
// `layout.spec.ts` compares the Settings rows with the navigation the UI shows, so a new
// category fails until it gets a row.
//
// The paths come from the router (ui/src/main.tsx) and the order of SETTINGS from the
// Settings navigation (ui/src/pages/settings/model.ts); the titles are the message IDs those
// files hand to the page headers.

import { type Page, expect } from "@playwright/test";
import { msg } from "./messages";

export interface Route {
  path: string;
  /** The message ID of the page's heading. */
  title: string;
  /** A Settings category: the message ID of its own heading, under the page's. */
  section?: string;
}

export const MAIN = {
  overview: { path: "/overview", title: "overview.title" },
  queue: { path: "/queue", title: "queue.title" },
  explorer: { path: "/explorer", title: "explorer.title" },
  watchtower: { path: "/watchtower", title: "watchtower.title" },
  feeds: { path: "/feeds", title: "feeds.title" },
  watchlists: { path: "/watchlists", title: "watchlists.title" },
  health: { path: "/health", title: "health.heading" },
  watchdog: { path: "/watchdog", title: "watchdog.title" },
  stats: { path: "/stats", title: "stats.title" },
  system: { path: "/system", title: "system.title" },
  search: { path: "/search", title: "search.title" },
  recommendations: { path: "/recommendations", title: "recommendations.title" },
} satisfies Record<string, Route>;

/** In the order of the Settings navigation. */
export const SETTINGS: Route[] = [
  { path: "/settings/providers", title: "settings.title", section: "settings.category.providers.title" },
  { path: "/settings/webdav", title: "settings.title", section: "settings.category.webdav.title" },
  { path: "/settings/mount", title: "settings.title", section: "settings.category.mount.title" },
  { path: "/settings/performance", title: "settings.title", section: "settings.category.performance.title" },
  { path: "/settings/arr", title: "settings.title", section: "settings.category.arr.title" },
  { path: "/settings/library", title: "settings.title", section: "settings.category.library.title" },
  { path: "/settings/imports", title: "settings.title", section: "settings.category.imports.title" },
  { path: "/settings/health", title: "settings.title", section: "settings.category.health.title" },
  { path: "/settings/download-client", title: "settings.title", section: "settings.category.download_client.title" },
  { path: "/settings/play", title: "settings.title", section: "settings.category.play.title" },
  { path: "/settings/preflight", title: "settings.title", section: "settings.category.preflight.title" },
  { path: "/settings/grab", title: "settings.title", section: "settings.category.grab.title" },
  { path: "/settings/repair", title: "settings.title", section: "settings.category.repair.title" },
  { path: "/settings/watchtower", title: "settings.title", section: "settings.category.watchtower.title" },
  { path: "/settings/indexers", title: "settings.title", section: "settings.category.indexers.title" },
  { path: "/settings/profiles", title: "settings.title", section: "settings.category.profiles.title" },
  { path: "/settings/prowlarr", title: "settings.title", section: "settings.category.prowlarr.title" },
  { path: "/settings/warden", title: "settings.title", section: "settings.category.warden.title" },
  { path: "/settings/nntp", title: "settings.title", section: "settings.category.nntp.title" },
  { path: "/settings/notifications", title: "settings.title", section: "settings.category.notifications.title" },
  { path: "/settings/search", title: "settings.title", section: "settings.category.search.title" },
  { path: "/settings/access", title: "settings.title", section: "settings.category.access.title" },
  { path: "/settings/network", title: "settings.title", section: "settings.category.network.title" },
  { path: "/settings/tls", title: "settings.title", section: "settings.category.tls.title" },
  { path: "/settings/database", title: "settings.title", section: "settings.category.database.title" },
  { path: "/settings/backups", title: "settings.title", section: "settings.category.backups.title" },
  { path: "/settings/maintenance", title: "settings.title", section: "settings.category.maintenance.title" },
  { path: "/settings/experiments", title: "settings.title", section: "settings.category.experiments.title" },
];

export const PAGES: Route[] = [...Object.values(MAIN), ...SETTINGS];

/**
 * The browser is on `route` and the page is drawn: the final address and the page's own
 * headings. An unknown Settings category redirects to the first one, so a check that skips
 * the address can pass on the wrong page. A category can draw its section title more than
 * once, so the section heading is not required to be the only one.
 */
export async function arrived(page: Page, route: Route): Promise<void> {
  await expect(page).toHaveURL(route.path);
  await expect(page.getByRole("heading", { level: 1, name: msg(route.title), exact: true })).toBeVisible();
  if (route.section) await expect(page.getByRole("heading", { level: 2, name: msg(route.section), exact: true }).first()).toBeVisible();
}

/** How many pixels the page is wider than the window. DESIGN.md › Responsive Behavior: no page scrolls sideways. */
export function overflow(page: Page): Promise<number> {
  return page.evaluate(() => document.documentElement.scrollWidth - document.documentElement.clientWidth);
}
