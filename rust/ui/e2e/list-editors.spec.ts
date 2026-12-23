// A list editor saves the whole document, so it must be refused when the settings changed since the page read them.

import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";
import { msg } from "./messages";

const indexer = (name: string) => ({ name, url: "http://127.0.0.1:1", apiKey: "k", enabled: true });

async function patch(page: Page, changes: Record<string, unknown>) {
  const { revision } = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const answer = await api(page).patch("/api/v1/settings", { data: { revision, changes } });
  expect(answer.status).toBe(200);
}

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route("**/api/v1/providers/check", (route) => route.fulfill({ json: { ok: true } }));
  await patch(page, {
    providers: [{ id: "8f4a1c9e-6b1d-4f7e-9a2b-3c5d7e9f1a2b", name: "Primary", hostname: "news.example.com", port: 563, tls: true,
      username: "reader", password: "placeholder", max_connections: 10, pipeline_depth: 4, priority: 0, enabled: true }],
    arr_instances: [{ id: "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e", name: "tv", profile: "sonarr", url: "http://127.0.0.1:1",
      api_key: "k", enabled: true }],
    indexers: { indexers: [indexer("first"), indexer("second")] },
    profiles: { profiles: [{ token: "abc123", name: "Evening" }] },
    notifications: {
      webhooks: [{ id: "2c3d4e5f-6a7b-4c8d-9e0f-1a2b3c4d5e6f", name: "phone", url: "https://example.com/hook", format: "generic",
        enabled: true, events: [], secret: null, recipient: "" }],
      media_servers: [{ id: "3d4e5f6a-7b8c-4d9e-8f1a-2b3c4d5e6f7a", name: "den", type: "plex", url: "http://127.0.0.1:1",
        token: "t", scan_mode: "full", path_map: [] }],
    },
  });
});

/** Someone else saves after the page was loaded. */
const changeElsewhere = (page: Page) => patch(page, { webdav: { idle_timeout_seconds: 42 } });

const editors: { slug: string; shows: string; act: (page: Page) => Promise<void>; left: (s: Record<string, any>) => unknown; before: unknown; after: unknown }[] = [
  {
    slug: "providers",
    shows: "Primary",
    act: async (page) => {
      await page.getByRole("button", { name: msg("common.more_actions", { name: "Primary" }) }).click();
      await page.getByRole("menuitem", { name: msg("common.remove") }).click();
      await page.getByRole("alertdialog").getByRole("button", { name: msg("common.remove") }).click();
    },
    left: (s) => s.providers.length, before: 1, after: 0,
  },
  {
    slug: "arr",
    shows: "tv",
    act: async (page) => {
      await page.getByRole("button", { name: msg("arr.remove.label", { name: "tv" }) }).click();
      await page.getByRole("alertdialog").getByRole("button", { name: msg("common.remove") }).click();
    },
    left: (s) => s.arr_instances.length, before: 1, after: 0,
  },
  {
    slug: "indexers",
    shows: "first",
    act: (page) => page.getByRole("switch", { name: msg("settings.indexers.enable", { name: "first" }) }).click(),
    left: (s) => s.indexers.indexers[0].enabled, before: true, after: false,
  },
  {
    slug: "profiles",
    shows: "Evening",
    act: async (page) => {
      await page.getByRole("button", { name: msg("settings.profiles.remove", { name: "Evening" }) }).click();
      await page.getByRole("alertdialog").getByRole("button", { name: msg("settings.profiles.delete.confirm") }).click();
    },
    left: (s) => s.profiles.profiles.length, before: 1, after: 0,
  },
  {
    slug: "notifications",
    shows: "phone",
    act: (page) => page.getByRole("switch", { name: msg("notifications.enable", { name: "phone" }) }).click(),
    left: (s) => s.notifications.webhooks[0].enabled, before: true, after: false,
  },
  {
    slug: "notifications",
    shows: "den",
    act: async (page) => {
      await page.getByTitle(msg("media_servers.delete.title")).click();
      // The dialog of a refused removal stays open.
      const dialog = page.getByRole("dialog");
      await dialog.getByRole("button", { name: msg("media_servers.delete.confirm") }).click();
    },
    left: (s) => s.notifications.media_servers.length, before: 1, after: 0,
  },
];

for (const { slug, shows, act, left, before, after } of editors) {
  test(`${slug} (${shows}): a stale page is refused once and then saves`, async ({ page }) => {
    await page.goto(`/settings/${slug}`);
    await expect(page.getByText(shows).first()).toBeVisible();
    await changeElsewhere(page);
    await act(page);
    await expect(page.getByText(msg("settings.save.stale_list")).first()).toBeVisible();
    let stored = await serverSettings(page);
    expect(left(stored)).toBe(before);
    expect(stored.webdav.idle_timeout_seconds).toBe(42);
    if (await page.getByRole("dialog").count()) await page.keyboard.press("Escape");

    await act(page);
    await expect.poll(async () => left(await serverSettings(page))).toBe(after);
    stored = await serverSettings(page);
    expect(stored.webdav.idle_timeout_seconds).toBe(42);
  });
}

test("a refused media server stays in the dialog and is not said to be saved", async ({ page }) => {
  await page.goto("/settings/notifications");
  await expect(page.getByText("den", { exact: true })).toBeVisible();
  await changeElsewhere(page);
  await page.getByRole("button", { name: msg("media_servers.add") }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel(msg("media_servers.field.name")).fill("attic");
  await dialog.getByLabel(msg("media_servers.field.url"), { exact: true }).fill("http://127.0.0.1:2");
  await dialog.getByLabel(msg("media_servers.field.token")).fill("t2");
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  await expect(page.getByText(msg("settings.save.stale_list")).first()).toBeVisible();
  await expect(dialog.getByLabel(msg("media_servers.field.name"))).toHaveValue("attic");
  await expect(page.getByText(msg("media_servers.toast.saved"))).toHaveCount(0);
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  await expect(dialog).toBeHidden();
  expect((await serverSettings(page)).notifications.media_servers).toHaveLength(2);
});

test("an indexer edited while another was removed elsewhere keeps its own row", async ({ page }) => {
  await page.goto("/settings/indexers");
  await page.getByRole("button", { name: msg("settings.indexers.edit", { name: "second" }) }).click();
  const sheet = page.getByRole("dialog");
  await sheet.getByLabel(msg("settings.indexers.field.name")).fill("renamed");
  await patch(page, { indexers: { indexers: [indexer("second"), indexer("third")] } });
  const save = sheet.getByRole("button", { name: msg("common.save_changes") });
  await save.click();
  await expect(sheet.getByText(msg("settings.save.stale_list"))).toBeVisible();
  await save.click();
  await expect(sheet).toBeHidden();
  expect((await serverSettings(page)).indexers.indexers.map((ix: { name: string }) => ix.name)).toEqual(["renamed", "third"]);
});

const gone: { slug: string; open: (page: Page) => Promise<void>; removed: Record<string, unknown>; save: string; count: (s: Record<string, any>) => number }[] = [
  {
    slug: "indexers",
    open: (page) => page.getByRole("button", { name: msg("settings.indexers.edit", { name: "second" }) }).click(),
    removed: { indexers: { indexers: [indexer("first")] } },
    save: msg("common.save_changes"),
    count: (s) => s.indexers.indexers.length - 1,
  },
  {
    slug: "profiles",
    open: (page) => page.getByRole("button", { name: msg("settings.profiles.edit", { name: "Evening" }) }).click(),
    removed: { profiles: { profiles: [] } },
    save: msg("common.save_changes"),
    count: (s) => s.profiles.profiles.length,
  },
  {
    slug: "notifications",
    open: (page) => page.getByRole("button", { name: msg("media_servers.edit"), exact: true }).last().click(),
    removed: { notifications: { media_servers: [] } },
    save: msg("common.save"),
    count: (s) => s.notifications.media_servers.length,
  },
];

for (const { slug, open, removed, save, count } of gone) {
  test(`${slug}: an entry removed elsewhere is neither added again nor said to be saved`, async ({ page }) => {
    await page.goto(`/settings/${slug}`);
    await open(page);
    const dialog = page.getByRole("dialog");
    await expect(dialog).toBeVisible();
    await patch(page, removed);
    const button = dialog.getByRole("button", { name: save });
    await button.click();
    await expect(page.getByText(msg("settings.save.stale_list")).first()).toBeVisible();
    await button.click();
    await expect(page.getByText(msg("settings.save.gone")).first()).toBeVisible();
    await expect(dialog).toBeVisible();
    await expect(page.getByText(msg("media_servers.toast.saved"))).toHaveCount(0);
    expect(count(await serverSettings(page))).toBe(0);
  });
}

/** Holds every save until the returned function is called. */
async function holdSaves(page: Page) {
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PATCH") await released;
    return route.fallback();
  });
  return async () => {
    const answered = page.waitForResponse((r) => r.request().method() === "PATCH");
    release();
    await answered;
    await page.waitForLoadState("networkidle");
  };
}

test("a late media server save leaves the dialog opened since", async ({ page }) => {
  await page.goto("/settings/notifications");
  await expect(page.getByText("den", { exact: true })).toBeVisible();
  const release = await holdSaves(page);
  const dialog = page.getByRole("dialog");
  await page.getByRole("button", { name: msg("media_servers.edit"), exact: true }).last().click();
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  await dialog.getByRole("button", { name: msg("common.cancel") }).click();
  await page.getByRole("button", { name: msg("media_servers.add") }).click();
  await dialog.getByLabel(msg("media_servers.field.name")).fill("attic");
  await release();
  await expect(page.getByText(msg("media_servers.toast.saved"))).toBeVisible();
  await expect(dialog.getByLabel(msg("media_servers.field.name"))).toHaveValue("attic");
});

test("a late profile save leaves the profile opened since", async ({ page }) => {
  await patch(page, { profiles: { profiles: [{ token: "abc123", name: "Evening" }, { token: "def456", name: "Morning" }] } });
  await page.goto("/settings/profiles");
  const release = await holdSaves(page);
  const sheet = page.getByRole("dialog");
  await page.getByRole("button", { name: msg("settings.profiles.edit", { name: "Evening" }) }).click();
  await sheet.getByRole("button", { name: msg("common.save_changes") }).click();
  await page.keyboard.press("Escape");
  await expect(sheet).toHaveCount(0);
  await page.getByRole("button", { name: msg("settings.profiles.edit", { name: "Morning" }) }).click();
  await release();
  await expect(sheet).toBeVisible();
});

/** The first save is stored, but its answer is lost. */
async function loseFirstAnswer(page: Page) {
  let lost = false;
  await page.route("**/api/v1/settings", async (route) => {
    if (lost || route.request().method() !== "PATCH") return route.fallback();
    lost = true;
    await api(page).patch("/api/v1/settings", { data: route.request().postDataJSON() });
    return route.fulfill({ status: 500, json: { error: "the answer got lost" } });
  });
}

test("adding a media server again after a lost answer does not add it twice", async ({ page }) => {
  await page.goto("/settings/notifications");
  await expect(page.getByText("den", { exact: true })).toBeVisible();
  await loseFirstAnswer(page);
  await page.getByRole("button", { name: msg("media_servers.add") }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel(msg("media_servers.field.name")).fill("attic");
  await dialog.getByLabel(msg("media_servers.field.url"), { exact: true }).fill("http://127.0.0.1:2");
  await dialog.getByLabel(msg("media_servers.field.token")).fill("t2");
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  await expect(page.getByText("the answer got lost").first()).toBeVisible();
  await dialog.getByRole("button", { name: msg("common.save") }).click();
  await expect(dialog).toBeHidden();
  expect((await serverSettings(page)).notifications.media_servers).toHaveLength(2);
});

test("adding a profile again after a lost answer does not add it twice", async ({ page }) => {
  await page.goto("/settings/profiles");
  await expect(page.getByText("Evening").first()).toBeVisible();
  await loseFirstAnswer(page);
  const name = page.getByLabel(msg("settings.profiles.field.profile_name"));
  const add = page.getByRole("button", { name: msg("settings.profiles.add") });
  await name.fill("Weekend");
  await add.click();
  await expect(page.getByText("the answer got lost").first()).toBeVisible();
  await add.click();
  await expect(name).toHaveValue("");
  const profiles = (await serverSettings(page)).profiles.profiles;
  expect(profiles.map((p: { name: string }) => p.name)).toEqual(["Evening", "Weekend"]);
});
