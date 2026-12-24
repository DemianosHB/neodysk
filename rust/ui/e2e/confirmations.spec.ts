// Nothing is deleted without a question, and success is said only when it happened (#1132).

import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";
import { msg } from "./messages";

async function setUp(page: Page) {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: {
      revision: view.revision,
      changes: {
        indexers: { indexers: [{ name: "local", url: "http://127.0.0.1:1", apiKey: "k", enabled: true }] },
        profiles: { profiles: [{ token: "abc123", name: "Evening" }] },
        watchtower: { profileToken: "abc123" },
      },
    },
  });
  expect(patched.status).toBe(200);
}

/** Opens the confirmation from the keyboard, cancels it, then opens it again and confirms. */
async function cancelThenConfirm(page: Page, button: string, confirm: string, left: () => Promise<number>) {
  await page.getByRole("button", { name: button }).press("Enter");
  await expect(page.getByRole("alertdialog")).toBeVisible();
  // The trigger's tooltip can appear or still be fading and takes the first Escape.
  await expect(async () => {
    await page.keyboard.press("Escape");
    await expect(page.getByRole("alertdialog")).toHaveCount(0, { timeout: 1000 });
  }).toPass();
  expect(await left()).toBe(1);
  await page.getByRole("button", { name: button }).press("Enter");
  await page.getByRole("alertdialog").getByRole("button", { name: confirm }).click();
  await expect.poll(left).toBe(0);
}

test("removing an indexer or a profile asks first", async ({ page }) => {
  await setUp(page);
  await page.goto("/settings/indexers");
  await cancelThenConfirm(page, msg("settings.indexers.remove", { name: "local" }), msg("settings.indexers.delete.confirm"),
    async () => (await serverSettings(page)).indexers.indexers.length);

  await page.goto("/settings/profiles");
  await page.getByRole("button", { name: msg("settings.profiles.remove", { name: "Evening" }) }).click();
  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toContainText(msg("settings.profiles.delete.addons"));
  await expect(dialog).toContainText(msg("settings.profiles.delete.watchtower"));
  await dialog.getByRole("button", { name: msg("common.cancel") }).click();
  await cancelThenConfirm(page, msg("settings.profiles.remove", { name: "Evening" }), msg("settings.profiles.delete.confirm"),
    async () => (await serverSettings(page)).profiles.profiles.length);
});

test("a webhook that could not be saved stays in the dialog with its error", async ({ page }) => {
  await setUp(page);
  await page.route("**/api/v1/settings", (route) =>
    route.request().method() === "PATCH" ? route.fulfill({ status: 500, json: { error: "disk full" } }) : route.continue(),
  );
  await page.goto("/settings/notifications");
  await page.getByRole("button", { name: msg("notifications.add") }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel(msg("notifications.field.name")).fill("phone");
  await dialog.getByLabel(msg("notifications.field.url"), { exact: true }).fill("https://example.com/hook");
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  await expect(dialog.getByRole("alert")).toContainText("disk full");
  await expect(dialog.getByLabel(msg("notifications.field.name"))).toHaveValue("phone");
  await expect(dialog.getByLabel(msg("notifications.field.url"), { exact: true })).toHaveValue("https://example.com/hook");
  await expect(page.getByText(msg("notifications.toast.saved"), { exact: true })).toHaveCount(0);
});

test("a webhook draft cannot change while its save is on the way", async ({ page }) => {
  await setUp(page);
  let release: () => void = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PATCH") await held;
    await route.fallback();
  });
  await page.goto("/settings/notifications");
  await page.getByRole("button", { name: msg("notifications.add") }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel(msg("notifications.field.name")).fill("phone");
  await dialog.getByLabel(msg("notifications.field.url"), { exact: true }).fill("https://example.com/hook");
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  for (const field of ["notifications.field.name", "notifications.field.format", "notifications.field.secret", "notifications.enabled"]) {
    await expect(dialog.getByLabel(msg(field), { exact: true })).toBeDisabled();
  }
  await expect(dialog.getByRole("button", { name: msg("common.cancel") })).toBeEnabled();
  release();
  await expect(dialog).toBeHidden();
});

for (const refused of [false, true]) {
  test(`copying a manifest URL ${refused ? "that the browser refuses shows the URL" : "says so"}`, async ({ page }) => {
    await page.addInitScript((deny) => {
      Object.defineProperty(navigator, "clipboard", {
        value: { writeText: () => (deny ? Promise.reject(new Error("denied")) : Promise.resolve()) },
      });
    }, refused);
    await setUp(page);
    await page.goto("/settings/profiles");
    await page.getByRole("button", { name: msg("settings.profiles.copy_manifest", { name: "Evening" }) }).click();
    if (!refused) {
      await expect(page.getByText(msg("common.copied"), { exact: true })).toBeVisible();
      return;
    }
    await expect(page.getByText(msg("common.copy.failed"))).toBeVisible();
    await expect(page.getByLabel(msg("common.copy.field"))).toHaveValue(/\/adapters\/addon\/abc123\/manifest\.json$/);
  });
}
