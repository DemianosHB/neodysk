// Typing in a Settings field. The categories below once saved the whole document on every key
// and corrected the number while it was typed, so the stored value was not the typed one:
// 300 became 1000, and on a slow connection letters of a URL changed places.

import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

const saveButton = (page: Page) => page.getByRole("button", { name: "Save changes" });

/** Saves and waits for the server's answer: while it is pending the button reads "Saving changes…". */
async function save(page: Page) {
  await saveButton(page).click();
  await expect(page.getByText("Settings saved")).toBeVisible();
  await expect(saveButton(page)).toBeHidden();
}

/** Replaces a field's content one key at a time, as a person does. */
async function type(page: Page, id: string, text: string) {
  const field = page.locator(`#${id}`);
  await field.click();
  await field.press("ControlOrMeta+a");
  await field.pressSequentially(text, { delay: 40 });
}

/** One entry per category: the field, what is typed and where the server keeps it. */
const cases: { slug: string; id: string; typed: string; section: string; key: string; stored: unknown }[] = [
  { slug: "preflight", id: "preflight-ttl", typed: "300", section: "preflight", key: "ttlSeconds", stored: 300 },
  { slug: "play", id: "play-budget", typed: "45", section: "play", key: "totalBudgetSeconds", stored: 45 },
  { slug: "grab", id: "grab-window", typed: "15", section: "grab", key: "stallFailoverWindowSeconds", stored: 15 },
  { slug: "repair", id: "repair-readahead-window", typed: "120", section: "repair", key: "readahead_window_seconds", stored: 120 },
  { slug: "search", id: "search-user-agent", typed: "Mozilla/5.0 test agent", section: "search", key: "user_agent", stored: "Mozilla/5.0 test agent" },
  // Typed in MB, stored in bytes.
  { slug: "watchtower", id: "wt-floor", typed: "2000", section: "watchtower", key: "sizeFloorBytes", stored: 2_000_000_000 },
  { slug: "prowlarr", id: "prowlarr-url", typed: "http://prowlarr.local:9696", section: "prowlarr", key: "url", stored: "http://prowlarr.local:9696" },
  { slug: "warden", id: "warden-quorum", typed: "12", section: "warden", key: "quorum", stored: 12 },
  { slug: "nntp", id: "nntp-idle", typed: "300", section: "nntp_listener", key: "idle_timeout_seconds", stored: 300 },
];

for (const { slug, id, typed, section, key, stored } of cases) {
  test(`${slug}: the typed value is the saved value`, async ({ page }) => {
    // A slow connection: answers arrive while the next keys are typed.
    let saves = 0;
    await page.route("**/api/v1/settings", async (route) => {
      if (route.request().method() === "PATCH") {
        saves += 1;
        await new Promise((resolve) => setTimeout(resolve, 150));
      }
      await route.continue();
    });
    // The hash opens "Advanced settings" when the field is behind it, also after a reload.
    await page.goto(`/settings/${slug}#${id}`);
    await type(page, id, typed);
    await expect(page.locator(`#${id}`)).toHaveValue(typed);
    expect(saves, "nothing is saved before Save changes").toBe(0);

    await save(page);
    expect(saves).toBe(1);
    expect((await serverSettings(page))[section][key]).toBe(stored);
    await page.reload();
    await expect(page.locator(`#${id}`)).toHaveValue(typed);
  });
}

test("a typed Prowlarr API key is sent whole", async ({ page }) => {
  await page.goto("/settings/prowlarr");
  await type(page, "prowlarr-key", "abc123def456");
  const sent = page.waitForRequest((r) => r.method() === "PATCH" && r.url().endsWith("/api/v1/settings"));
  await save(page);
  expect((await sent).postDataJSON().changes.prowlarr.api_key).toBe("abc123def456");
  await expect(page.locator("#prowlarr-key")).toHaveValue("********");
});

test("a value outside the limits is refused instead of changed", async ({ page }) => {
  // Preflight is inside the settings form, Warden joins it from outside.
  for (const [slug, id, section, key] of [
    ["preflight", "preflight-ttl", "preflight", "ttlSeconds"],
    ["warden", "warden-quorum", "warden", "quorum"],
  ] as const) {
    const before = (await serverSettings(page))[section][key];
    await page.goto(`/settings/${slug}#${id}`);
    await type(page, id, "0");
    await saveButton(page).click();
    await expect(page.locator(`#${id}`)).toHaveJSProperty("validity.valid", false);
    await expect(page.locator(`#${id}`)).toBeFocused();
    expect((await serverSettings(page))[section][key]).toBe(before);
    await page.getByRole("button", { name: "Discard" }).click();
    await expect(page.locator(`#${id}`)).toHaveValue(String(before));
  }
});

test("a cleared number stays empty and is not saved as 0", async ({ page }) => {
  // The limits of the first two allow 0, so only the empty field itself can stop the save.
  for (const [slug, id, section, key] of [
    ["preflight", "preflight-indexer-wait", "preflight", "indexerMaxWaitSeconds"],
    ["watchtower", "wt-floor", "watchtower", "sizeFloorBytes"],
    ["warden", "warden-quorum", "warden", "quorum"],
    ["nntp", "nntp-tls-port", "nntp_listener", "tls_port"],
    ["tls", "tls-port", "tls", "https_port"],
  ] as const) {
    const before = (await serverSettings(page))[section][key];
    await page.goto(`/settings/${slug}#${id}`);
    const field = page.locator(`#${id}`);
    await field.click();
    await field.press("ControlOrMeta+a");
    await field.press("Backspace");
    await expect(field).toHaveValue("");
    await saveButton(page).click();
    await expect(field).toBeFocused();
    expect((await serverSettings(page))[section][key]).toBe(before);
    // Typing after clearing leaves no zero in front.
    await field.pressSequentially("30");
    await expect(field).toHaveValue("30");
    await save(page);
    // The size is typed in MB and stored in bytes.
    expect((await serverSettings(page))[section][key]).toBe(key === "sizeFloorBytes" ? 30_000_000 : 30);
  }
});

test("a switch waits for Save changes and leaving asks first", async ({ page }) => {
  await page.goto("/settings/play");
  const before = (await serverSettings(page)).play.watchdogEnabled;
  await page.locator("#play-watchdog").click();
  await expect(saveButton(page)).toBeVisible();
  expect((await serverSettings(page)).play.watchdogEnabled).toBe(before);

  await page.getByRole("link", { name: "Preflight", exact: true }).click();
  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toContainText("Your unsaved changes to Playback will be lost.");
  await dialog.getByRole("button", { name: "Keep editing" }).click();
  await save(page);
  expect((await serverSettings(page)).play.watchdogEnabled).toBe(!before);
});

test("a failed save keeps the edits", async ({ page }) => {
  await page.route("**/api/v1/settings", (route) =>
    route.request().method() === "PATCH" ? route.fulfill({ status: 500, json: { error: "disk full" } }) : route.continue(),
  );
  await page.goto("/settings/prowlarr");
  await type(page, "prowlarr-url", "http://prowlarr:9696");
  await saveButton(page).click();
  await expect(page.getByRole("alert").filter({ hasText: "disk full" })).toBeVisible();
  await expect(page.locator("#prowlarr-url")).toHaveValue("http://prowlarr:9696");
});
