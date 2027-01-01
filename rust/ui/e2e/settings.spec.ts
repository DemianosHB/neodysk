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
  // The Save button is gone, so focus must be somewhere the keyboard can go on from.
  await expect(page.getByRole("heading", { name: "WebDAV", exact: true })).toBeFocused();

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

test("a stored key survives being typed over and emptied", async ({ page }) => {
  // The server makes a new key for an empty one, which would lock every Arr out.
  const stored = async () => (await api(page).get("/api/v1/settings/keys/sab.api_key")).json<{ value: string }>().value;
  const before = await stored();
  expect(before).toBeTruthy();
  await page.goto("/settings/download-client");
  const key = page.locator("#sab-key");
  await key.fill("placeholder-typed");
  await expect(page.getByText("Once you save, the old key stops working. Enter the new one everywhere you use it.")).toBeVisible();
  await key.fill("");
  await expect(page.getByText("You have unsaved changes.")).toBeHidden();

  // Another edit on the page saves without touching the key.
  const [name] = (await serverSettings(page)).sab.categories;
  await page.getByRole("button", { name: `Remove category ${name}`, exact: true }).click();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText("Settings saved")).toBeVisible();
  expect(await stored()).toBe(before);
});

test("a password field that appears does not hide a change made elsewhere", async ({ page }) => {
  await page.goto("/settings/webdav");
  const user = page.locator("#dav-user");
  await user.fill("mine");
  const { revision } = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const changes = { webdav: { user: "elsewhere" } };
  expect((await api(page).patch("/api/v1/settings", { data: { revision, changes } })).status).toBe(200);

  await page.getByRole("switch", { name: "Notify rclone of directory changes" }).click();
  await expect(page.locator("#rclone-rc-password")).toBeVisible();
  await page.locator("#rclone-rc-url").fill("http://127.0.0.1:5572");
  expect((await serverSettings(page)).webdav.user).toBe("elsewhere");
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect(page.getByText("The settings changed meanwhile. Your edits are kept: save again.")).toBeVisible();
  await expect(user).toHaveValue("mine");
  expect((await serverSettings(page)).webdav.user).toBe("elsewhere");
});

/** Holds every settings save at the server's door until `release` is called. */
async function holdSaves(page: Page): Promise<() => void> {
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PATCH") await released;
    return route.fallback();
  });
  return release;
}

test("an erased edit keeps the key that replaced a cleared one", async ({ page }) => {
  const { revision } = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const changes = { sab: { unread_api_key: "placeholder-old" } };
  expect((await api(page).patch("/api/v1/settings", { data: { revision, changes } })).status).toBe(200);
  const release = await holdSaves(page);
  await page.goto("/settings/download-client");
  const key = page.locator("#sab-unread-key");
  const save = page.getByRole("button", { name: "Save changes" });
  await page.getByRole("button", { name: "Clear saved key" }).click();
  await key.fill("placeholder-new");
  await save.click();
  await expect(page.getByRole("button", { name: "Saving changes…" })).toBeVisible();
  // A key cannot change while the save runs.
  await expect(key).toHaveJSProperty("readOnly", true);
  await key.press("End");
  await page.keyboard.type("-more");
  await expect(key).toHaveValue("placeholder-new");
  release();
  await expect(page.getByText("Settings saved")).toBeVisible();

  await key.fill("placeholder-later");
  await key.fill("");
  const [name] = (await serverSettings(page)).sab.categories;
  await page.getByRole("button", { name: `Remove category ${name}`, exact: true }).click();
  await save.click();
  await expect.poll(async () => (await serverSettings(page)).sab.categories).not.toContain(name);
  const stored = await api(page).get("/api/v1/settings/keys/sab.unread_api_key");
  expect(stored.json<{ value: string }>().value).toBe("placeholder-new");
});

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

test("an advanced value can be reset, and a shorter history period is confirmed", async ({ page }) => {
  await page.goto("/settings/imports#queue-history-retention");
  const days = page.locator("#queue-history-retention");
  const number = page.locator("#queue-history-retention-custom");
  const save = page.getByRole("button", { name: "Save changes" });
  const custom = async (value: string) => {
    await days.click();
    await page.getByRole("option", { name: "Custom…" }).click();
    await number.fill(value);
  };
  await custom("10");
  await page.getByRole("button", { name: /^Reset to default/ }).click();
  await expect(days).toContainText("30 days");
  await expect(days).toBeFocused();

  await custom("10");
  await save.click();
  const dialog = page.getByRole("alertdialog", { name: "Keep less history?" });
  await expect(dialog).toContainText("older than 10 days");
  expect((await serverSettings(page)).queue.history_retention_days).toBe(30);
  await dialog.getByRole("button", { name: "Save shorter period" }).click();
  await expect.poll(async () => (await serverSettings(page)).queue.history_retention_days).toBe(10);
});

test("the storage experiment link reveals the bucket settings while PAR2 repair is off", async ({ page }) => {
  await page.goto("/settings/health#health-par2-repair");
  const link = page.getByText("To store repairs in an S3-compatible bucket").getByRole("link");
  const store = page.getByRole("switch", { name: "Store repairs in my bucket" });
  await expect(store).toBeHidden();
  await link.click();
  await page.getByRole("switch", { name: "Keep PAR2 repairs in S3-compatible storage" }).click();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect.poll(async () => (await serverSettings(page)).experiments).toContain("par2-bucket");

  await page.goto("/settings/health");
  await expect(store).toBeVisible();
  await expect(store).not.toBeChecked();
  await expect(page.getByText("PAR2 storage · Experimental")).toBeVisible();
  expect((await serverSettings(page)).health.par2_repair).toBe(false);
});

test("a cleared number blocks the save, and a typed 0 is saved", async ({ page }) => {
  await page.goto("/settings/imports#queue-retention");
  const list = page.locator("#queue-retention");
  const days = page.locator("#queue-retention-custom");
  const save = page.getByRole("button", { name: "Save changes" });
  const before = (await serverSettings(page)).queue.nzb_retention_days;
  expect(before).toBeGreaterThan(0);
  await list.click();
  await page.getByRole("option", { name: "Custom…" }).click();
  await days.fill(String(before + 1));
  await save.click();
  await expect(page.getByText("You have unsaved changes.")).toBeHidden();
  // Its toast lies over the save button, and stays while the pointer is on it.
  await page.mouse.move(0, 0);
  await expect(page.getByText("Settings saved")).toHaveCount(0, { timeout: 15_000 });

  await days.fill("");
  await expect(days).toHaveValue("");
  await expect(page.getByText("You have unsaved changes.")).toBeVisible();
  await save.click();
  await expect(days).toBeFocused();
  await expect(save).toBeEnabled();
  expect((await serverSettings(page)).queue.nzb_retention_days).toBe(before + 1);

  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(days).toHaveValue(String(before + 1));

  await days.fill("0");
  await save.click();
  await expect(page.getByText("You have unsaved changes.")).toBeHidden();
  await expect(list).toContainText("Delete at once");
  expect((await serverSettings(page)).queue.nzb_retention_days).toBe(0);
});

test("Download client keeps the Arr key and the streaming client key in separate panels", async ({ page }) => {
  await page.goto("/settings/download-client");
  const arr = page.getByRole("region", { name: "Arr connection" });
  const streaming = page.getByRole("region", { name: "Streaming client access (optional)" });
  await expect(arr.getByLabel("API key", { exact: true })).toBeVisible();
  await expect(arr.getByLabel("Unread cleanup key", { exact: true })).toHaveCount(0);
  await expect(streaming.getByLabel("Unread cleanup key", { exact: true })).toBeVisible();
  await expect(streaming.getByLabel("API key", { exact: true })).toHaveCount(0);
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
  const remove = page.getByRole("button", { name: `Remove category ${name}`, exact: true });

  await remove.press("Enter");
  await expect(remove).toBeHidden();
  await page.getByRole("button", { name: "Discard", exact: true }).click();
  await expect(remove).toBeEnabled();

  lock = true;
  await page.reload();
  await expect(remove).toBeDisabled();
});

test("non-strict tags keep typed text and the final pasted segment", async ({ page }) => {
  await page.goto("/settings/download-client");
  const input = page.locator("#fallback-categories");
  const chips = input.locator("..");
  await input.pressSequentially("tv");
  await expect(input).toHaveValue("tv");
  await input.press("Enter");
  await expect(input).toHaveValue("");
  await expect(chips.getByText("tv", { exact: true })).toBeVisible();

  await input.fill("audio, movies");
  await expect(input).toHaveValue("movies");
  await expect(chips.getByText("audio", { exact: true })).toBeVisible();
  await input.press("Enter");
  await expect(input).toHaveValue("");
  await expect(chips.getByText("movies", { exact: true })).toBeVisible();
});

test("a change made elsewhere right after a save shows up", async ({ page }) => {
  // The save lands, someone else saves, and only then does the first answer arrive.
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() !== "PATCH") return route.fallback();
    const mine = (await api(page).patch("/api/v1/settings", { data: route.request().postDataJSON() })).json<{ settings: Record<string, any> }>();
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
    if (route.request().method() !== "PATCH") return route.fallback();
    await api(page).patch("/api/v1/settings", { data: route.request().postDataJSON() });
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

/**
 * Stores every save but answers it with an error. With `cutOff`, settings cannot be read from the first such save
 * until `reconnect` is called; from then on, saves are answered normally.
 */
async function loseSaves(page: Page, cutOff: boolean): Promise<{ release: () => void; reconnect: () => void }> {
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  let lost = true;
  let down = false;
  await page.route("**/api/v1/settings", async (route) => {
    const method = route.request().method();
    if (method === "GET") return down ? route.fulfill({ status: 502, body: "" }) : route.fallback();
    if (!lost) return route.fallback();
    await api(page)[method === "PUT" ? "put" : "patch"]("/api/v1/settings", { data: route.request().postDataJSON() });
    await released;
    down = cutOff;
    return route.fulfill({ status: 502, json: { error: "the answer got lost" } });
  });
  return { release, reconnect: () => { lost = down = false; } };
}

const saveChanges = (page: Page) => page.getByRole("button", { name: "Save changes" });
const discard = (page: Page) => page.getByRole("button", { name: "Discard", exact: true });

for (const back of [false, true]) {
  test(`${back ? "a field put back" : "an edit"} stays when neither the save nor the settings can be read`, async ({ page }) => {
    const { release, reconnect } = await loseSaves(page, true);
    await page.goto("/settings/webdav");
    const user = page.locator("#dav-user");
    await expect(user).not.toHaveValue("");
    const wanted = back ? await user.inputValue() : "first";
    await user.fill("first");
    await saveChanges(page).click();
    await expect(page.getByRole("button", { name: "Saving changes…" })).toBeDisabled();
    await user.fill(wanted);
    release();

    await expect(page.getByRole("alert")).toHaveText("the answer got lost");
    await expect(user).toHaveValue(wanted);
    // Whether the save went through is unknown, so both stay possible.
    await expect(saveChanges(page)).toBeEnabled();
    await expect(discard(page)).toBeEnabled();
    expect((await serverSettings(page)).webdav.user).toBe("first");

    reconnect();
    await saveChanges(page).click();
    if (back) {
      // The lost save moved the settings on, so this one is refused once.
      await expect(page.getByRole("alert")).toContainText("The settings changed meanwhile");
      await expect(user).toHaveValue(wanted);
      await saveChanges(page).click();
    }
    await expect(page.getByText("Settings saved")).toBeVisible();
    await expect(saveChanges(page)).toBeHidden();
    await expect(user).toHaveValue(wanted);
    expect((await serverSettings(page)).webdav.user).toBe(wanted);
  });
}

test("Discard after a lost save shows what the server holds", async ({ page }) => {
  const { release, reconnect } = await loseSaves(page, true);
  await page.goto("/settings/webdav");
  const user = page.locator("#dav-user");
  await expect(user).not.toHaveValue("");
  await user.fill("first");
  await saveChanges(page).click();
  await user.fill("second");
  release();
  await expect(page.getByRole("alert")).toHaveText("the answer got lost");

  // Still cut off: there is nothing to go back to yet, so the edit stays.
  await discard(page).click();
  await expect(page.locator("#main").getByText("Bad Gateway", { exact: true })).toBeVisible();
  await expect(user).toHaveValue("second");

  reconnect();
  await discard(page).click();
  await expect(user).toHaveValue("first");
  await expect(discard(page)).toBeHidden();
});

test("Discard dismisses the error of a save that was stored", async ({ page }) => {
  const { release } = await loseSaves(page, false);
  await page.goto("/settings/webdav");
  const user = page.locator("#dav-user");
  await expect(user).not.toHaveValue("");
  await user.fill("first");
  await saveChanges(page).click();
  release();
  await expect(page.getByRole("alert")).toHaveText("the answer got lost");
  await expect(saveChanges(page)).toBeDisabled();
  await discard(page).click();
  await expect(page.getByRole("alert")).toBeHidden();
  await expect(user).toHaveValue("first");
});

test("a save never undoes a change made elsewhere since the page read the settings", async ({ page }) => {
  await page.goto("/settings/webdav");
  const user = page.locator("#dav-user");
  await expect(user).not.toHaveValue("");
  const theirs = await serverSettings(page);
  theirs.webdav.idle_timeout_seconds = 42;
  expect((await api(page).put("/api/v1/settings", { data: theirs })).status).toBe(200);

  await user.fill("first");
  await saveChanges(page).click();
  await expect(page.getByRole("alert")).toContainText("The settings changed meanwhile");
  await expect(user).toHaveValue("first");
  await expect(page.locator("#dav-idle-timeout")).toHaveValue("42");
  expect((await serverSettings(page)).webdav).toMatchObject({ user: theirs.webdav.user, idle_timeout_seconds: 42 });

  await saveChanges(page).click();
  await expect(saveChanges(page)).toBeHidden();
  expect((await serverSettings(page)).webdav).toMatchObject({ user: "first", idle_timeout_seconds: 42 });
});

test("a maintenance job waits while a save may have changed what it does", async ({ page }) => {
  const { release } = await loseSaves(page, true);
  await page.goto("/settings/maintenance");
  const list = page.locator("#unread-days");
  await expect(list).toContainText("30 days");
  const pick = async (option: string) => {
    await list.click();
    await page.getByRole("option", { name: option }).click();
  };
  const waits = page.getByText("Save these settings first to run it.");
  await expect(waits).toBeHidden();
  await pick("90 days");
  await saveChanges(page).click();
  await pick("30 days default");
  release();
  await expect(page.getByRole("alert").filter({ hasText: "the answer got lost" })).toBeVisible();
  await expect(waits).toBeVisible();
});

test("a webhook draft stays open when neither the save nor the settings can be read", async ({ page }) => {
  const { release } = await loseSaves(page, true);
  release();
  await page.goto("/settings/notifications");
  await page.getByRole("button", { name: "Add webhook" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name").fill("phone");
  await dialog.getByLabel("URL", { exact: true }).fill("https://example.com/hook");
  await dialog.getByRole("button", { name: "Save", exact: true }).click();
  await expect(dialog.getByRole("alert")).toHaveText("the answer got lost");
  await expect(dialog.getByLabel("Name")).toHaveValue("phone");
});

test("what is typed while Discard reads the settings stays", async ({ page }) => {
  const { release, reconnect } = await loseSaves(page, true);
  await page.goto("/settings/webdav");
  const user = page.locator("#dav-user");
  await expect(user).not.toHaveValue("");
  await user.fill("first");
  await saveChanges(page).click();
  release();
  await expect(page.getByRole("alert")).toHaveText("the answer got lost");

  reconnect();
  let answer!: () => void;
  const answered = new Promise<void>((resolve) => { answer = resolve; });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "GET") await answered;
    return route.fallback();
  });
  await discard(page).click();
  // Nothing may be saved or discarded again while that read runs.
  await expect(discard(page)).toBeDisabled();
  await expect(saveChanges(page)).toBeDisabled();
  await user.fill("typed");
  answer();
  await expect(discard(page)).toBeEnabled();
  await expect(user).toHaveValue("typed");
});

test("leaving after a lost save keeps the jobs waiting until the settings are read", async ({ page }) => {
  const { release } = await loseSaves(page, true);
  await page.goto("/settings/maintenance");
  const list = page.locator("#unread-days");
  await expect(list).toContainText("30 days");
  const pick = async (option: string) => {
    await list.click();
    await page.getByRole("option", { name: option }).click();
  };
  await pick("90 days");
  await saveChanges(page).click();
  release();
  await expect(page.getByRole("alert").filter({ hasText: "the answer got lost" })).toBeVisible();

  await page.getByRole("link", { name: "WebDAV", exact: true }).click();
  await page.getByRole("button", { name: "Discard changes" }).click();
  await expect(page).toHaveURL(/settings\/webdav/);
  // Leaving again asks again: what the server holds is still unknown.
  await page.getByRole("link", { name: "Maintenance", exact: true }).click();
  await page.getByRole("button", { name: "Discard changes" }).click();
  await expect(list).toContainText("30 days");
  await expect(page.getByText("Save these settings first to run it.")).toBeVisible();
});

test("file manager deletes need an advanced opt-in and a restart", async ({ page }) => {
  await page.goto("/settings/webdav");
  const advanced = page.getByRole("button", { name: /Advanced settings/ });
  const allow = page.getByRole("switch", { name: "Allow deletions", exact: true });
  const save = page.getByRole("button", { name: "Save changes" });
  await expect(advanced).toHaveAttribute("aria-expanded", "false");
  await expect(allow).toBeHidden();
  await advanced.click();
  await expect(allow).not.toBeChecked();
  await expect(allow).toHaveAccessibleDescription("Anyone with the WebDAV login or write access to the FUSE mount can permanently delete downloads in categories no Arr uses. neodysk does not ask for confirmation. Changes take effect after a restart.");
  await page.getByRole("button", { name: "How it works for deletions" }).click();
  await expect(page.getByText("You cannot delete files that clients have open for reading or downloads imported by an Arr. If neodysk cannot check which categories an Arr uses, it refuses the delete.")).toBeVisible();
  await allow.click();
  await save.click();
  await expect(save).toBeHidden();
  await page.reload();
  await advanced.click();
  await expect(allow).toBeChecked();
});
