// Windows contrast themes replace backgrounds and drop shadows. What only a fill or a shadow showed must still show.

import { type Locator, expect } from "@playwright/test";
import { settled, test } from "./fixtures";
import { msg } from "./messages";

test.use({ contextOptions: { forcedColors: "active" } });

const style = (control: Locator, name: "backgroundColor" | "outlineStyle" | "outlineWidth") =>
  control.evaluate((node, property) => getComputedStyle(node)[property], name);

test("a contrast theme still tells on from off, chosen from not chosen, and where the focus is", async ({ signedIn: page }) => {
  await page.goto("/settings/health");
  await settled(page);
  const toggle = page.getByRole("switch", { name: msg("settings.health.routine"), exact: true });
  await expect(toggle).toBeChecked();
  const on = await style(toggle, "backgroundColor");
  await toggle.click();
  await expect(toggle).not.toBeChecked();
  await expect.poll(() => style(toggle, "backgroundColor")).not.toBe(on);
  // The thumb shows on which side it is.
  expect(await style(toggle.locator("[data-slot=switch-thumb]"), "backgroundColor")).not.toBe(await style(toggle, "backgroundColor"));

  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Tab");
  await expect(toggle).toBeFocused();
  // The outline may still be on its way to its width.
  await expect.poll(async () => [await style(toggle, "outlineStyle"), await style(toggle, "outlineWidth")]).toEqual(["solid", "2px"]);

  await page.goto("/overview");
  await settled(page);
  const windows = page.getByRole("radiogroup", { name: msg("overview.window.label") }).or(page.getByRole("group", { name: msg("overview.window.label") }));
  const chosen = windows.getByRole("radio", { checked: true });
  expect(await style(chosen, "outlineStyle")).toBe("solid");
  expect(await style(windows.getByRole("radio", { checked: false }).first(), "outlineStyle")).toBe("none");

});
