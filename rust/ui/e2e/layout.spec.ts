// Navigation and layout walks over the page table (routes.ts). The group structure of the
// sidebar and the Settings search live in nav-groups.spec.ts and settings-nav.spec.ts; what
// is checked here is what those do not: every destination reached through the navigation,
// the Settings list equal to the page table, and no sideways scroll at 768px.

import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";
import { msg } from "./messages";
import { MAIN, PAGES, SETTINGS, type Route, arrived, overflow } from "./routes";

// Each entry of the main navigation and where it ends up. Settings opens its first category.
const DESTINATIONS: [string, Route][] = [
  ["layout.nav.overview", MAIN.overview],
  ["layout.nav.queue", MAIN.queue],
  ["layout.nav.explorer", MAIN.explorer],
  ["layout.nav.watchtower", MAIN.watchtower],
  ["layout.nav.feeds", MAIN.feeds],
  ["layout.nav.watchlists", MAIN.watchlists],
  ["layout.nav.library_health", MAIN.health],
  ["layout.nav.watchdog", MAIN.watchdog],
  ["layout.nav.stats", MAIN.stats],
  ["layout.nav.system", MAIN.system],
  ["layout.nav.search", MAIN.search],
  ["layout.nav.recommendations", MAIN.recommendations],
  ["layout.nav.settings", SETTINGS[0]!],
];

async function signedIn(page: import("@playwright/test").Page): Promise<void> {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
}

test("the main navigation reaches every page, through the top bar's menu at 360px", async ({ page }) => {
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 360, height: 800 });
  await signedIn(page);
  for (const [entry, route] of DESTINATIONS) {
    // The menu closes on every navigation. Open it again, retrying until the top bar has
    // rendered the button and the menu answers: a click that would find the menu already open
    // (a same-page navigation) is skipped, the button then names itself "Close menu".
    await expect(async () => {
      const openMenu = page.getByRole("button", { name: msg("layout.menu.open") });
      if (await openMenu.isVisible()) await openMenu.click();
      await expect(page.getByRole("navigation", { name: msg("layout.main_nav"), exact: true })).toBeVisible();
    }).toPass({ timeout: 15_000 });
    // Not an exact name: the Recommendations link carries a live count in its name ("Recommendations, 4 recommendations"). The names are unique inside this navigation.
    await page
      .getByRole("navigation", { name: msg("layout.main_nav"), exact: true })
      .getByRole("link", { name: msg(entry) })
      .click();
    // The final address, after any redirect.
    await arrived(page, route);
  }
});

test("the Settings navigation lists every category of the page table and opens one", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1000 });
  await signedIn(page);
  const [first, second] = [SETTINGS[0]!, SETTINGS[1]!];
  const names = SETTINGS.map((route) => msg(route.section!));
  await page.goto(first.path);
  await arrived(page, first);
  const categories = page.getByRole("navigation", { name: msg("settings.title"), exact: true });
  const links = categories.getByRole("link");
  await expect(links).toHaveText(names);
  expect(await links.evaluateAll((all) => all.map((link) => link.getAttribute("href")))).toEqual(SETTINGS.map((route) => route.path));
  await categories.getByRole("link", { name: names[1], exact: true }).click();
  await arrived(page, second);
});

// DESIGN.md › Responsive Behavior names 768px as the width where the layout changes. The
// other specs check 360px on single pages; this one walks the whole table at 768px.
test.describe("at 768px", () => {
  test.use({ viewport: { width: 768, height: 1024 } });

  test("no page scrolls sideways", async ({ page }) => {
    test.setTimeout(180_000);
    await signedIn(page);
    const wide: string[] = [];
    for (const route of PAGES) {
      await page.goto(route.path);
      await arrived(page, route);
      const pixels = await overflow(page);
      if (pixels > 0) wide.push(`${route.path}: ${pixels}px`);
    }
    expect(wide).toEqual([]);
  });
});
