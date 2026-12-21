import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route("**/api/v1/providers/check", (route) => route.fulfill({ json: { ok: true } }));
  await page.goto("/settings/providers");
});

test("adds, edits and removes a provider", async ({ page }) => {
  await expect(page.getByText("No providers yet")).toBeVisible();

  await page.getByRole("button", { name: "Add provider" }).first().click();
  const sheet = page.getByRole("dialog");
  await sheet.getByRole("combobox", { name: "Provider" }).click();
  await page.getByRole("option", { name: "Custom server" }).click();
  await sheet.getByLabel("Hostname").fill("news.example.com");
  await sheet.getByLabel("Display name").fill("Primary");
  await sheet.getByLabel("Username", { exact: true }).fill("reader");
  await sheet.getByLabel("Password", { exact: true }).fill("hunter2");
  await sheet.getByRole("button", { name: "Add provider" }).click();
  await expect(sheet).toBeHidden();
  await expect(page.getByRole("listitem").getByText("Primary")).toBeVisible();

  let stored = (await serverSettings(page)).providers;
  expect(stored).toHaveLength(1);
  expect(stored[0]).toMatchObject({ name: "Primary", hostname: "news.example.com", username: "reader" });
  expect(stored[0].password).not.toBe("hunter2");

  await page.getByRole("button", { name: "Edit Primary" }).click();
  await expect(sheet.getByLabel("Display name")).toHaveValue("Primary");
  await sheet.getByLabel("Display name").fill("Renamed");
  await sheet.getByRole("button", { name: "Save changes" }).click();
  await expect(sheet).toBeHidden();
  await expect(page.getByRole("listitem").getByText("Renamed")).toBeVisible();
  stored = (await serverSettings(page)).providers;
  expect(stored).toHaveLength(1);
  expect(stored[0].name).toBe("Renamed");

  await page.getByRole("button", { name: "More actions for Renamed" }).click();
  await page.getByRole("menuitem", { name: "Remove" }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByText("No providers yet")).toBeVisible();
  expect((await serverSettings(page)).providers).toHaveLength(0);
});

test("a changed setting survives a reload and secrets stay masked", async ({ page }) => {
  await page.goto("/settings/webdav");
  await page.locator("#dav-ro-user").fill("viewer");
  await page.locator("#dav-ro-password").fill("secret-ro-password");
  await page.locator("#dav-idle-timeout").fill("600");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByRole("button", { name: "Save changes" })).toBeHidden();

  await page.reload();
  await expect(page.locator("#dav-idle-timeout")).toHaveValue("600");
  await expect(page.locator("#dav-ro-user")).toHaveValue("viewer");
  await expect(page.locator("#dav-ro-password")).not.toHaveValue("secret-ro-password");

  const answer = await api(page).get("/api/v1/settings");
  const body = JSON.stringify(answer.json());
  expect(body).not.toContain("secret-ro-password");
  const { settings } = answer.json<{ settings: { webdav: Record<string, unknown> } }>();
  expect(settings.webdav).toMatchObject({ idle_timeout_seconds: 600, read_only_user: "viewer", read_only_password: "********" });
});
