import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { api } from "./guard";
import { createAdmin, serverSettings } from "./helpers";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

const save = (page: Page) => page.getByRole("button", { name: "Save changes" });
const advancedSection = (page: Page) => page.getByRole("button", { name: /Advanced settings/ });

test("a preset keeps the disk cache and values set by the environment", async ({ page }) => {
  // A spec cannot give the server a variable, so the answer says this value is locked.
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() !== "GET") return route.fallback();
    const view = (await api(page).get("/api/v1/settings")).json<{ settings: { performance: { read_ahead_mb: number } } }>();
    view.settings.performance.read_ahead_mb = 100;
    return route.fulfill({ json: { ...view, locked: ["performance.read_ahead_mb"] } });
  });
  await page.goto("/settings/performance");
  const cache = page.getByRole("switch", { name: "Disk cache", exact: true });
  const size = page.getByRole("spinbutton", { name: "Size limit", exact: true });
  const preset = page.getByRole("radio", { name: /Max playback/ });
  const reset = page.getByRole("button", { name: "Reset to Max playback" });
  await cache.click();
  await size.press("End");
  for (let i = 0; i < 4; i++) await size.press("Backspace");
  await expect(size).toHaveValue("");
  await size.pressSequentially("50");
  await preset.click();
  await expect(cache).toBeChecked();
  await expect(size).toHaveValue("50");
  await expect(page.getByRole("slider", { name: "Read-ahead per file" })).toHaveAttribute("aria-valuetext", "100 MB");

  // Only a value the user can change offers the reset.
  await expect(reset).toBeHidden();
  await page.getByRole("switch", { name: "Memory cache", exact: true }).click();
  await reset.click();
  await expect(preset).toBeFocused();
  await expect(cache).toBeChecked();
});

test("turning the disk cache off waits for a running save", async ({ page }) => {
  let release!: () => void;
  const released = new Promise<void>((resolve) => (release = resolve));
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PATCH") await released;
    return route.fallback();
  });
  await page.goto("/settings/performance");
  const cache = page.getByRole("switch", { name: "Disk cache", exact: true });
  await cache.click();
  await page.getByRole("spinbutton", { name: "Size limit", exact: true }).fill("50");
  await save(page).click();
  await expect(page.getByRole("button", { name: "Saving changes…" })).toBeVisible();
  // It would put back the size from before the save.
  await expect(cache).toBeDisabled();
  await cache.press("Space");
  await expect(cache).toBeChecked();
  release();
  await expect(save(page)).toBeHidden();
  await cache.click();
  await save(page).click();
  await expect(save(page)).toBeHidden();
  expect((await serverSettings(page)).performance).toMatchObject({ disk_cache_gb: 50 });
});

test("a refused save opens Advanced settings and moves to the field", async ({ page }) => {
  const path = "queue.history_retention_days";
  await page.route("**/api/v1/settings", (route) =>
    route.request().method() === "PATCH" ? route.fulfill({ status: 400, json: { error: "refused by the test", path } }) : route.fallback(),
  );
  await page.goto("/settings/imports");
  const advanced = advancedSection(page);
  await expect(advanced).toHaveAccessibleDescription("Sample size, article offsets, and how long history and NZBs are kept");
  await page.getByRole("switch", { name: /^Clear stuck imports/ }).click();
  await save(page).click();
  await expect(advanced).toHaveAttribute("aria-expanded", "true");
  await expect(page.getByRole("spinbutton", { name: /^Keep history \(days\)/ })).toBeFocused();
});

test("the save bar never covers the focused control", async ({ page }) => {
  await page.goto("/settings/imports");
  await advancedSection(page).click();
  const first = page.getByRole("switch", { name: /^Clear stuck imports/ });
  const last = page.getByRole("spinbutton", { name: /^Keep unused NZBs/ });
  const discard = page.getByRole("button", { name: "Discard" });
  /** How far the focused control reaches into the bar, which is the parent of its buttons. */
  const covered = () =>
    discard.evaluate((el) => document.activeElement!.getBoundingClientRect().bottom - el.parentElement!.getBoundingClientRect().top);

  // The bar appears where the edited control is.
  await first.evaluate((el) => el.scrollIntoView({ block: "end" }));
  await first.press("Space");
  await expect.poll(covered).toBeLessThanOrEqual(1);
  for (let i = 0; i < 40 && !(await last.evaluate((el) => el === document.activeElement)); i++) {
    await page.keyboard.press("Tab");
    expect(await covered()).toBeLessThanOrEqual(1);
  }
  await expect(last).toBeFocused();
});

test.describe("on a touch screen", () => {
  test.use({ hasTouch: true, viewport: { width: 390, height: 700 } });

  test("a swipe on a slider scrolls the page and a sideways drag sets the value", async ({ page }) => {
    await page.goto("/settings/performance");
    await advancedSection(page).click();
    // Its default, 256, is not one of the round sizes the slider stops at.
    const slider = page.getByRole("slider", { name: "Mount background requests" });
    await expect(slider).toHaveAttribute("aria-valuetext", "256");
    const devtools = await page.context().newCDPSession(page);
    const send = (type: "touchStart" | "touchMove" | "touchEnd", ...points: { x: number; y: number }[]) =>
      devtools.send("Input.dispatchTouchEvent", { type, touchPoints: points });
    /** Moves one finger from left of the thumb, on the track, through each offset, ten steps each. */
    const swipe = async (...offsets: [number, number][]) => {
      const box = (await slider.boundingBox())!;
      const [x, y] = [box.x - 40, box.y + box.height / 2];
      await send("touchStart", { x, y });
      let from: [number, number] = [0, 0];
      for (const to of offsets) {
        for (let i = 1; i <= 10; i++) {
          await send("touchMove", { x: x + from[0] + ((to[0] - from[0]) * i) / 10, y: y + from[1] + ((to[1] - from[1]) * i) / 10 });
        }
        from = to;
      }
      await send("touchEnd");
    };
    // A sideways drag sets where it ends, not where it starts.
    await slider.scrollIntoViewIfNeeded();
    await swipe([300, 0]);
    await expect(slider).toHaveAttribute("aria-valuenow", (await slider.getAttribute("aria-valuemax"))!);
    await page.getByRole("button", { name: "Discard" }).click();
    await expect(slider).toHaveAttribute("aria-valuetext", "256");

    // A swipe starts a little sideways, as a thumb does.
    await slider.scrollIntoViewIfNeeded();
    const top = await page.evaluate(() => scrollY);
    await swipe([10, 0], [10, 120]);
    await expect.poll(() => page.evaluate(() => scrollY)).toBeLessThan(top);
    await expect(slider).toHaveAttribute("aria-valuetext", "256");
    await expect(page.getByText("You have unsaved changes.")).toBeHidden();
  });
});
