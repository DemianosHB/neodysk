import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";
import { overflow } from "./routes";

// Phone and keyboard usability (#1235).

async function signedIn(page: Page) {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
}

test("a focused preset that is already selected looks different from one that is not focused", async ({ page }) => {
  await signedIn(page);
  await page.goto("/settings/performance");
  const selected = page.getByRole("radiogroup", { name: "Preset" }).getByRole("radio", { checked: true });
  const ring = () => selected.evaluate((el) => getComputedStyle(el).boxShadow);
  await expect(selected).toBeVisible();
  const resting = await ring();
  // Tab, not focus(): the ring only shows for keyboard focus.
  await selected.focus();
  await page.keyboard.press("Shift+Tab");
  await page.keyboard.press("Tab");
  await expect(selected).toBeFocused();
  await expect.poll(ring).not.toBe(resting);
});

test("sliders announce the value they show, not their stop number", async ({ page }) => {
  await signedIn(page);
  await page.goto("/settings/performance");
  const slider = page.getByRole("slider", { name: "Read-ahead" });
  await expect(slider).toHaveAttribute("aria-valuetext", /^[\d,.]+ (MB|GB)$/);
});

test("field outlines have 3:1 against the page in both themes", async ({ page }) => {
  await signedIn(page);
  for (const scheme of ["light", "dark"] as const) {
    await page.emulateMedia({ colorScheme: scheme });
    await page.goto("/explorer");
    await expect(page.locator("html")).toHaveClass(scheme === "dark" ? /\bdark\b/ : /^(?!.*\bdark\b)/);
    const input = page.locator("input[data-slot=input]").first();
    await expect(input).toBeVisible();
    // Painted on a canvas, so oklch and alpha come back as the pixel a person sees.
    const contrast = await input.evaluate((el) => {
      const canvas = document.createElement("canvas").getContext("2d", { willReadFrequently: true })!;
      const pixel = (...colors: string[]) => {
        for (const color of colors) {
          canvas.fillStyle = color;
          canvas.fillRect(0, 0, 1, 1);
        }
        const [r, g, b] = canvas.getImageData(0, 0, 1, 1).data;
        const channel = (c: number) => (c / 255 <= 0.03928 ? c / 255 / 12.92 : ((c / 255 + 0.055) / 1.055) ** 2.4);
        return 0.2126 * channel(r!) + 0.7152 * channel(g!) + 0.0722 * channel(b!);
      };
      const page = getComputedStyle(document.body).backgroundColor;
      const behind = pixel(page);
      const outline = pixel(page, getComputedStyle(el).borderTopColor);
      return (Math.max(behind, outline) + 0.05) / (Math.min(behind, outline) + 0.05);
    });
    expect(contrast, scheme).toBeGreaterThanOrEqual(3);
  }
});

test("a sheet does not slide when motion is reduced", async ({ page }) => {
  await signedIn(page);
  await page.emulateMedia({ reducedMotion: "reduce" });
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/settings/providers");
  await page.getByRole("button", { name: "Add provider" }).first().click();
  const sheet = page.locator("[data-slot=sheet-content]");
  await expect(sheet).toBeVisible();
  expect(await sheet.evaluate((el) => getComputedStyle(el).animationName)).toBe("none");
});

// German runs longest, so it shows what does not wrap.
test("long German labels and controls wrap on a 320px screen", async ({ page }) => {
  await signedIn(page);
  await page.addInitScript(() => localStorage.setItem("language", "de"));
  await page.setViewportSize({ width: 320, height: 800 });
  for (const path of ["/overview", "/stats", "/system", "/settings/mount", "/settings/access"]) {
    await page.goto(path);
    await page.waitForLoadState("networkidle");
    expect(await overflow(page), path).toBe(0);
  }
});
