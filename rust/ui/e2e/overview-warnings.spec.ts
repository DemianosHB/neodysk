import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

// Only the two endpoints that make the warnings appear are answered here; the server, the UI build and the
// sign-in are real. The names are synthetic.
const LONG = `synthetic-arr-${"instance-".repeat(14)}end`;
const STAR_KEY = "infinidysk.dismissed-github-star-notice";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.setViewportSize({ width: 360, height: 800 });
});

async function warn(page: import("@playwright/test").Page) {
  await page.route(
    (url) => url.pathname === "/api/v1/health/summary",
    (route) =>
      route.fulfill({
        json: {
          states: [{ state: "action_needed", files: 3 }],
          adhoc: { open: 0, recent: 0, reads: [], served_bytes: 0, stall_ms: 0, stalled: 0 },
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/v1/arr/status",
    (route) =>
      route.fulfill({
        json: {
          categories: [],
          instances: [
            { name: LONG, queue_issues: [{ kind: "partial_queue", read: 10, total: 500 }], clients: [], warnings: [] },
            { name: "Other", queue_issues: [{ kind: "download", title: "x", messages: [] }], clients: [], warnings: [] },
          ],
        },
      }),
  );
}

const sideways = (page: import("@playwright/test").Page) =>
  page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);

test("warnings come before the star notice, and dismissing the notice persists and leaves them", async ({ page }) => {
  await page.evaluate((k) => localStorage.removeItem(k), STAR_KEY);
  await warn(page);
  await page.reload();
  const warnings = page.locator("section[aria-labelledby=attention]");
  const star = page.getByText("Enjoying neodysk?");
  await expect(warnings).toBeVisible();
  await expect(star).toBeVisible();
  const [w, s] = [await warnings.boundingBox(), await star.boundingBox()];
  expect(w!.y).toBeLessThan(s!.y);
  expect(await sideways(page)).toBe(true);
  await page.getByRole("button", { name: "Dismiss GitHub star notice" }).click();
  await expect(star).toHaveCount(0);
  await expect(warnings).toBeVisible();
  await page.reload();
  await expect(warnings).toBeVisible();
  await expect(star).toHaveCount(0);
});

test("without warnings the star notice is still shown", async ({ page }) => {
  await page.evaluate((k) => localStorage.removeItem(k), STAR_KEY);
  await page.reload();
  await expect(page.getByText("Enjoying neodysk?")).toBeVisible();
  await expect(page.locator("section[aria-labelledby=attention]")).toHaveCount(0);
});

test("links go to Watchdog, Sessions and the Health attention section", async ({ page }) => {
  await warn(page);
  await page.route(
    (url) => url.pathname === "/api/v1/health/action-needed",
    (route) =>
      route.fulfill({
        json: {
          total: 1,
          in_progress: 0,
          files: [
            { item_id: "i1", name: "Synthetic.Release.2026-GRP", path: "/content/movies/a/file.mkv", added: 1_700_000_000_000, size_bytes: 1, category: "movies", latest: null, reason: null, requested: null },
          ],
        },
      }),
  );
  await page.reload();
  const nav = page.getByRole("navigation", { name: "Diagnose playback:" });
  await expect(nav.getByRole("link", { name: "Watchdog" })).toHaveAttribute("href", "/watchdog");
  await expect(nav.getByRole("link", { name: "Sessions" })).toHaveAttribute("href", "/system#sessions");
  await page.getByRole("link", { name: /files? need/i }).first().click();
  await page.waitForURL(/\/health#health-attention$/);
  await expect(page.locator("section#health-attention")).toBeFocused();
  await page.goBack();
  await nav.getByRole("link", { name: "Sessions" }).click();
  await page.waitForURL(/\/system#sessions$/);
  await expect(page.locator("section#sessions")).toBeFocused();
});
