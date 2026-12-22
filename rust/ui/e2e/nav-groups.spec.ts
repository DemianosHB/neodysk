import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

const groups: [string, string[]][] = [
  ["Operate", ["Overview", "Queue", "Explorer", "Search"]],
  ["Automate", ["Watchtower", "Feeds", "Watchlists"]],
  ["Diagnose", ["Library health", "Watchdog", "Stats", "System"]],
  ["More", ["Recommendations", "Settings"]],
];

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

test("the sidebar groups all 13 destinations under four headings", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  const nav = page.getByRole("navigation", { name: "Main", exact: true }).filter({ visible: true });
  for (const [name, links] of groups) {
    const group = nav.getByRole("group", { name });
    await expect(group.getByRole("link")).toHaveText(links.map((l) => new RegExp(`^${l}`)));
  }
  await expect(nav.getByRole("link")).toHaveCount(13);
  // The route and the active state do not depend on the group.
  await nav.getByRole("link", { name: "Watchdog" }).click();
  await page.waitForURL(/\/watchdog$/);
  await expect(nav.getByRole("link", { name: "Watchdog" })).toHaveAttribute("aria-current", "page");
});

test("the phone menu shows the groups, marks the active page, closes on Escape and returns focus", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 640 });
  const open = page.getByRole("button", { name: "Open menu" });
  await open.focus();
  await page.keyboard.press("Enter");
  const nav = page.getByRole("navigation", { name: "Main", exact: true }).filter({ visible: true });
  for (const [name] of groups) await expect(nav.getByRole("group", { name })).toBeVisible();
  await expect(nav.getByRole("link", { name: "Overview" })).toHaveAttribute("aria-current", "page");
  // A tooltip open on the button takes the first Escape (DESIGN.md), so press until the menu is gone.
  await expect(async () => {
    await page.keyboard.press("Escape");
    await expect(nav).toHaveCount(0, { timeout: 500 });
  }).toPass();
  await expect(open).toBeFocused();
  // Reaching a destination by keyboard still works.
  await page.keyboard.press("Enter");
  await nav.getByRole("link", { name: "Stats" }).focus();
  await page.keyboard.press("Enter");
  await page.waitForURL(/\/stats$/);
});
