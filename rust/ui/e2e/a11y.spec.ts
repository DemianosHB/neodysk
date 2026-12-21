import AxeBuilder from "@axe-core/playwright";
import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { ADMIN, createAdmin } from "./helpers";

async function violations(page: Page) {
  const result = await new AxeBuilder({ page })
    .withTags(["wcag2a", "wcag2aa", "wcag21a", "wcag21aa"])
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
  for (const path of ["/overview", "/settings", "/settings/providers", "/settings/webdav", "/settings/access", "/watchlists"]) {
    await page.goto(path);
    await page.waitForLoadState("networkidle");
    expect(await violations(page), path).toEqual([]);
  }

  // The account menu is not modal: while it is open the page behind it stays in the
  // accessibility tree (a modal menu marks it aria-hidden while its links stay focusable).
  const accountButton = page.getByRole("button", { name: `${ADMIN.username}, theme and language` });
  await accountButton.click();
  await expect(page.getByRole("menu")).toBeVisible();
  expect(await violations(page)).toEqual([]);
  await page.keyboard.press("Escape");
  await expect(page.getByRole("menu")).toBeHidden();
  await expect(accountButton).toBeFocused();
});
