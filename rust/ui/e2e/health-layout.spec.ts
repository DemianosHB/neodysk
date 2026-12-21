import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

// Only the two health endpoints that decide the page's order are answered here; the server, the UI build and
// the sign-in are real. The names are synthetic.
const adhoc = { open: 1, recent: 2, reads: [], served_bytes: 1_000_000, stall_ms: 0, stalled: 0 };
const file = (n: number) => ({
  item_id: `item-${n}`,
  name: `Synthetic.Release.${"Segment.".repeat(10)}${n}.2026-GRP`,
  path: `/content/movies/Synthetic.Release.${n}/file.mkv`,
  added: 1_700_000_000_000,
  size_bytes: 4_000_000_000,
  category: "movies",
  latest: null,
  reason: null,
  requested: null,
});

async function stub(page: import("@playwright/test").Page, files: ReturnType<typeof file>[]) {
  await page.route(
    (url) => url.pathname === "/api/v1/health/action-needed",
    (route) => route.fulfill({ json: { files, total: files.length, in_progress: 0 } }),
  );
  await page.route(
    (url) => url.pathname === "/api/v1/health/summary",
    (route) => route.fulfill({ json: { adhoc, states: [] } }),
  );
}

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.setViewportSize({ width: 360, height: 800 });
});

const sideways = (page: import("@playwright/test").Page) =>
  page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);

test("files that need action come before the direct play section, and the page names its scope", async ({ page }) => {
  await stub(page, [file(1), file(2)]);
  await page.goto("/health");
  await expect(page.getByRole("heading", { name: "Library health", level: 1 })).toBeVisible();
  await expect(page.getByText("Checks of articles and library files")).toBeVisible();
  const attention = page.locator("section#health-attention");
  const direct = page.getByRole("heading", { name: "Direct play" });
  await expect(attention).toBeVisible();
  await expect(direct).toBeVisible();
  const [a, d] = [await attention.boundingBox(), await direct.boundingBox()];
  expect(a!.y).toBeLessThan(d!.y);
  expect(await sideways(page)).toBe(true);
});

test("an empty list leaves no section, and direct play links to Watchdog and Sessions", async ({ page }) => {
  await stub(page, []);
  await page.goto("/health");
  await expect(page.getByRole("heading", { name: "Direct play" })).toBeVisible();
  await expect(page.locator("section#health-attention")).toHaveCount(0);
  const section = page.locator("section", { has: page.getByRole("heading", { name: "Direct play" }) });
  await expect(section.getByRole("link", { name: "Watchdog" })).toHaveAttribute("href", "/watchdog");
  await expect(section.getByRole("link", { name: "Sessions" })).toHaveAttribute("href", "/system#sessions");
});

test("/health#health-attention focuses the section on a direct load and on client-side navigation", async ({ page }) => {
  await stub(page, [file(1)]);
  await page.setViewportSize({ width: 1280, height: 500 });
  await page.goto("/health#health-attention");
  const attention = page.locator("section#health-attention");
  await expect(attention).toBeFocused();
  await expect(attention).toBeInViewport();
  // The nav link drops the hash; going back is a navigation inside the app, not a reload.
  await page.getByRole("link", { name: "Library health" }).first().click();
  await page.waitForURL(/\/health$/);
  await page.evaluate(() => window.scrollTo(0, 0));
  await page.getByRole("link", { name: "Library health" }).first().blur();
  await page.goBack();
  await page.waitForURL(/#health-attention$/);
  await expect(attention).toBeFocused();
});
