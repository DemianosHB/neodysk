import { categories } from "../src/pages/settings/model";
import { settingsIndex } from "../src/pages/settings/settings-index";
import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

test("every indexed field is on its category's page", async ({ page }) => {
  // The walk loads 28 pages; the origin guard's per-request interception adds latency to each.
  test.setTimeout(120_000);
  await page.setViewportSize({ width: 1280, height: 1000 });
  for (const { slug } of categories) {
    const anchors = settingsIndex.flatMap((s) => (s.slug === slug && s.anchor ? [s.anchor] : []));
    if (anchors.length === 0) continue;
    for (const anchor of anchors) {
      // A link to the field is how a result reaches it, so it also opens a closed section.
      await page.goto(`/settings/${slug}#${anchor}`);
      await expect(page.locator(`#${anchor}`), `${slug}#${anchor}`).toBeVisible();
    }
  }
});

test("a result opens the category with the field focused, also at 360px and inside a closed section", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/settings/webdav");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  await search.fill("queue.nzb_retention_days");
  await page.getByRole("region", { name: "Single settings" }).getByRole("link").first().click();
  await page.waitForURL(/\/settings\/imports#queue-retention$/);
  await expect(page.locator("#queue-retention")).toBeFocused();
  await expect(page.locator("#queue-retention")).toBeInViewport();
  await expect(search).toHaveValue("");

  await search.fill("body samples");
  await search.press("Enter");
  await page.waitForURL(/\/settings\/play#play-verify-samples$/);
  await expect(page.locator("#play-verify-samples")).toBeFocused();
  await expect(page.locator("#play-verify-samples")).toBeInViewport();
  expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)).toBe(true);
});

test("arrow keys move through the results and back to the search", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1000 });
  await page.goto("/settings/providers");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  await search.fill("umask");
  await search.press("ArrowDown");
  const result = page.getByRole("region", { name: "Single settings" }).getByRole("link").first();
  await expect(result).toBeFocused();
  await page.keyboard.press("ArrowUp");
  await expect(search).toBeFocused();
  await search.press("ArrowDown");
  await page.keyboard.press("Enter");
  await page.waitForURL(/\/settings\/library#imports-umask$/);
  await expect(page.locator("#imports-umask")).toBeFocused();
});

for (const width of [1280, 360]) {
  test(`theme is found and opens the account menu at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 900 });
    await page.goto("/settings/providers");
    await page.getByRole("searchbox", { name: "Search settings" }).fill("dark mode");
    await page.getByRole("region", { name: "Single settings" }).getByRole("button", { name: "Theme" }).click();
    await expect(page.getByRole("menuitemradio", { name: "Dark" })).toBeVisible();
  });
}

test("playback and preflight keep the expert settings closed and say how many were changed", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 1000 });
  for (const slug of ["play", "preflight"]) {
    await page.goto(`/settings/${slug}`);
    const form = page.locator("form#settings");
    await expect(form.getByRole("button", { name: "Advanced settings" })).toHaveAttribute("aria-expanded", "false");
    const shown = form.locator("input:not([aria-hidden=true]):visible, textarea:visible, [role=combobox]:visible, [role=switch]:visible");
    await expect(shown.first()).toBeVisible();
    expect(await shown.evaluateAll((all) => all.map((e) => e.id || e.outerHTML.slice(0, 80)))).toHaveLength(slug === "play" ? 8 : 3);
  }
  await page.goto("/settings/preflight");
  const advanced = page.getByRole("button", { name: "Advanced settings" });
  await advanced.click();
  await page.locator("#preflight-ttl").fill("60");
  await advanced.click();
  await expect(page.getByRole("button", { name: "Advanced settings · 1 customized" })).toBeVisible();
});

test("a section with a value out of bounds stays open, so the save still refuses it", async ({ page }) => {
  await page.goto("/settings/preflight#preflight-ttl");
  await page.locator("#preflight-ttl").fill("0");
  await page.getByRole("button", { name: "Advanced settings" }).click();
  await expect(page.locator("#preflight-ttl")).toBeVisible();
});

test("Ctrl+K goes to the search, and a result says why it was found", async ({ page }) => {
  await page.goto("/settings/webdav");
  const search = page.getByRole("searchbox", { name: "Search settings" });
  await expect(search).toBeVisible();
  await page.keyboard.press("Control+k");
  await expect(search).toBeFocused();
  await search.fill("queue.nzb_retention_days");
  await expect(page.getByRole("region", { name: "Single settings" }).getByRole("link").first()).toContainText("queue.nzb_retention_days");
  await search.fill("zzzzqq");
  await expect(page.getByRole("status").filter({ hasText: "account menu" })).toBeVisible();
});

test("a maintenance job is found and brought into view", async ({ page }) => {
  await page.goto("/settings/webdav");
  await page.getByRole("searchbox", { name: "Search settings" }).fill("compact database");
  await page.getByRole("region", { name: "Single settings" }).getByRole("link", { name: /Compact database/ }).click();
  await expect(page).toHaveURL(/\/settings\/maintenance#card-compact-database$/);
  await expect(page.locator("#card-compact-database")).toBeInViewport();
});
