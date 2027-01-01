import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

const SLUGS = [
  "providers", "webdav", "mount", "performance", "arr", "library", "imports", "health", "download-client", "play", "preflight", "grab",
  "repair", "watchtower", "indexers", "profiles", "prowlarr", "warden", "nntp", "notifications", "search", "access", "network", "tls",
  "database", "backups", "maintenance", "experiments",
];

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

test("the streaming group lists playback, preflight, stall failover and repairs together", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.goto("/settings/providers");
  const nav = page.getByRole("navigation", { name: "Settings" });
  const group = nav.locator("div", { has: page.getByText("Playback & streaming", { exact: true }) }).last();
  await expect(group.getByRole("link")).toHaveText(["Playback", "Preflight", "Stall failover", "Repairs"]);
});

test("all 28 categories keep their address", async ({ page }) => {
  // The walk loads 28 pages; the origin guard's per-request interception adds latency to each.
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 1280, height: 1000 });
  for (const slug of SLUGS) {
    await page.goto(`/settings/${slug}`);
    await expect(page.getByRole("navigation", { name: "Settings" }).locator('a[aria-current="page"]')).toHaveAttribute("href", `/settings/${slug}`);
  }
});

test("search narrows the list, selects by click and by Enter, clears with Escape and says when nothing matches", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.goto("/settings/providers");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  const nav = page.getByRole("navigation", { name: "Settings" });
  const status = page.locator('p[role="status"]');
  await search.fill("failover");
  await expect(nav.getByRole("link")).toHaveText(["Stall failover"]);
  await expect(status).toContainText("1 category found");
  await nav.getByRole("link", { name: "Stall failover" }).click();
  await page.waitForURL(/\/settings\/grab$/);
  // After the choice the full list is back and the category is the active one.
  await expect(search).toHaveValue("");
  await expect(nav.locator('a[aria-current="page"]')).toHaveText("Stall failover");
  // Enter opens the first match.
  await search.fill("preflight");
  await search.press("Enter");
  await page.waitForURL(/\/settings\/preflight$/);
  // Nothing matches: a message, and Clear brings the list back.
  await search.fill("zzzzqq");
  await expect(status).toContainText("No settings match “zzzzqq”.");
  await expect(nav.getByRole("link")).toHaveCount(0);
  await page.getByRole("button", { name: "Clear search" }).click();
  await expect(nav.getByRole("link")).toHaveCount(28);
  await search.fill("backup");
  await search.press("Escape");
  await expect(search).toHaveValue("");
  await expect(search).toBeFocused();
});

test("the search box stays in place when the category changes, so typing on is not lost", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.goto("/settings/providers");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  await search.fill("preflight");
  const box = await search.elementHandle();
  await search.press("Enter");
  await page.waitForURL(/\/settings\/preflight$/);
  await expect(page.getByRole("navigation", { name: "Settings" }).locator('a[aria-current="page"]')).toHaveText("Preflight");
  // The same element, not a new one in its place: a rebuilt box drops the focus and what was typed.
  expect(await box!.evaluate((e) => e.isConnected)).toBe(true);
  await expect(search).toBeFocused();
});

test("a page that breaks does not block the next page", async ({ page }) => {
  await page.route(/\/assets\/queue-[^/]*\.js$/, (route) =>
    route.fulfill({ contentType: "text/javascript", body: 'export function Queue() { throw new Error("broken page"); }' }),
  );
  await page.getByRole("link", { name: "Queue", exact: true }).click();
  await expect(page.getByRole("main").getByRole("button", { name: "Reload page" })).toBeVisible();
  await page.getByRole("link", { name: "Overview", exact: true }).click();
  await expect(page.getByRole("main").getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
});

test("on a phone the same search filters the category select, which still names the open category", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/settings/webdav");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  const select = page.getByRole("combobox", { name: "Settings category" });
  await expect(select).toContainText("WebDAV");
  await search.fill("failover");
  await expect(select).toContainText("WebDAV");
  await select.click();
  await expect(page.getByRole("option")).toHaveText(["Stall failover"]);
  await page.keyboard.press("Enter");
  await page.waitForURL(/\/settings\/grab$/);
  await expect(select).toContainText("Stall failover");
  await expect(search).toHaveValue("");
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)).toBe(true);
});
