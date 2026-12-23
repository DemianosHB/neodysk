import type { Page } from "@playwright/test";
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

/** Holds every settings save at the server's door until `release` is called. */
async function holdSaves(page: Page): Promise<() => void> {
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PUT") await released;
    return route.fallback();
  });
  return release;
}

// The second run puts the old value back, which must not look like an untouched field.
for (const back of [false, true]) {
  test(`${back ? "putting a field back" : "changing a field"} while a save runs keeps that edit unsaved`, async ({ page }) => {
    const release = await holdSaves(page);
    await page.goto("/settings/webdav");
    const user = page.locator("#dav-user");
    const password = page.locator("#dav-password");
    await expect(user).not.toHaveValue("");
    const later = back ? await user.inputValue() : "second";
    await user.fill("first");
    // With the old value back, nothing on the page differs from the loaded settings.
    if (!back) await password.fill("placeholder-webdav");
    await page.getByRole("button", { name: "Save changes" }).click();
    await expect(page.getByRole("button", { name: "Saving changes…" })).toBeDisabled();
    await user.fill(later);
    release();

    await expect(page.getByText("Settings saved")).toBeVisible();
    await expect(page.getByText("You have unsaved changes.")).toBeVisible();
    await expect(user).toHaveValue(later);
    // The stored password comes back masked, which the field shows as empty.
    await expect(password).toHaveValue("");
    expect((await serverSettings(page)).webdav.user).toBe("first");

    await page.getByRole("button", { name: "Save changes" }).click();
    await expect(page.getByText("You have unsaved changes.")).toBeHidden();
    expect((await serverSettings(page)).webdav.user).toBe(later);
  });
}

test("a cleared number blocks the save, and a typed 0 is saved", async ({ page }) => {
  await page.goto("/settings/imports");
  const days = page.locator("#queue-retention");
  const save = page.getByRole("button", { name: "Save changes" });
  const before = (await serverSettings(page)).queue.nzb_retention_days;
  expect(before).toBeGreaterThan(0);
  await expect(days).toHaveValue(String(before));

  await days.fill("");
  await expect(days).toHaveValue("");
  await expect(page.getByText("You have unsaved changes.")).toBeVisible();
  await save.click();
  await expect(days).toBeFocused();
  await expect(save).toBeEnabled();
  expect((await serverSettings(page)).queue.nzb_retention_days).toBe(before);

  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(days).toHaveValue(String(before));

  await days.fill("0");
  await save.click();
  await expect(page.getByText("You have unsaved changes.")).toBeHidden();
  await expect(days).toHaveValue("0");
  expect((await serverSettings(page)).queue.nzb_retention_days).toBe(0);
});

test("the keyboard removes a category, except when the environment sets them", async ({ page }) => {
  // A spec cannot give the server a variable, so the answer says the categories are locked.
  let lock = false;
  await page.route("**/api/v1/settings", async (route) => {
    const view = (await api(page).get("/api/v1/settings")).json<Record<string, unknown>>();
    return route.fulfill({ json: lock ? { ...view, locked: ["sab.categories"] } : view });
  });
  await page.goto("/settings/download-client");
  const [name] = (await serverSettings(page)).sab.categories;
  const remove = page.getByRole("button", { name: `Remove ${name}`, exact: true });

  await remove.press("Enter");
  await expect(remove).toBeHidden();
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(remove).toBeEnabled();

  lock = true;
  await page.reload();
  await expect(remove).toBeDisabled();
});

test("a change made elsewhere right after a save shows up", async ({ page }) => {
  // The save lands, someone else saves, and only then does the first answer arrive.
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    const mine = (await api(page).put("/api/v1/settings", { data: route.request().postDataJSON() })).json<{ settings: Record<string, any> }>();
    const theirs = structuredClone(mine.settings);
    theirs.webdav.idle_timeout_seconds = 42;
    expect((await api(page).put("/api/v1/settings", { data: theirs })).status).toBe(200);
    return route.fulfill({ json: mine });
  });
  await page.goto("/settings/webdav");
  await page.locator("#dav-user").fill("first");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.locator("#dav-idle-timeout")).toHaveValue("42");
});

test("a save that fails after it was stored keeps the field put back meanwhile", async ({ page }) => {
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() !== "PUT") return route.fallback();
    await api(page).put("/api/v1/settings", { data: route.request().postDataJSON() });
    await released;
    return route.fulfill({ status: 500, json: { error: "stored, then failed" } });
  });
  await page.goto("/settings/webdav");
  const user = page.locator("#dav-user");
  await expect(user).not.toHaveValue("");
  const before = await user.inputValue();
  await user.fill("first");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByRole("button", { name: "Saving changes…" })).toBeDisabled();
  await user.fill(before);
  const reread = page.waitForResponse((r) => r.url().endsWith("/api/v1/settings") && r.request().method() === "GET");
  release();
  await reread;

  await expect(page.getByRole("button", { name: "Save changes" })).toBeEnabled();
  await expect(user).toHaveValue(before);
});
