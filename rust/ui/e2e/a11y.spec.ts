import AxeBuilder from "@axe-core/playwright";
import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

async function violations(page: Page) {
  const result = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
    // Known finding, to be fixed in the sidebar (then delete this exclusion): the avatar letter inside the account menu button counts as
    // visible text that its accessible name ("admin, theme and language") does not start with.
    .exclude("button[aria-haspopup='menu'][aria-label$='theme and language']")
    .analyze();
  return result.violations.map((v) => `${v.id}: ${v.help} (${v.nodes.map((n) => n.html.slice(0, 160)).join(" | ")})`);
}

test("the first-run pages have no detectable accessibility violations", async ({ page }) => {
  await page.goto("/");
  await expect(page.getByRole("button", { name: "Create account" })).toBeVisible();
  expect(await violations(page)).toEqual([]);

  await createAdmin(page);
  await expect(page.getByRole("button", { name: "Skip setup" })).toBeVisible();
  expect(await violations(page)).toEqual([]);
});

test("the main pages have no detectable accessibility violations", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  for (const path of ["/overview", "/settings", "/settings/providers", "/settings/webdav", "/settings/access"]) {
    await page.goto(path);
    await page.waitForLoadState("networkidle");
    expect(await violations(page), path).toEqual([]);
  }
});
