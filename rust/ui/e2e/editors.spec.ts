// An open provider or Arr editor must not undo a change made elsewhere, nor lose what was typed (DESIGN.md, Editors
// and changes made elsewhere).

import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";
import { msg } from "./messages";

const PROVIDER = {
  id: "8f4a1c9e-6b1d-4f7e-9a2b-3c5d7e9f1a2b", name: "Primary", hostname: "news.example.com", port: 563, tls: true,
  username: "reader", password: "placeholder", max_connections: 10, pipeline_depth: 4, priority: 0, enabled: true,
};
const OTHER = { ...PROVIDER, id: "9a5b2d0f-7c2e-4a8f-8b3c-4d6e8f0a2b3c", name: "Second", hostname: "other.example.com" };
const ARR = {
  id: "1b2c3d4e-5f6a-4b7c-8d9e-0f1a2b3c4d5e", name: "tv", profile: "sonarr", url: "http://127.0.0.1:1", api_key: "k",
  enabled: false,
};

async function patch(page: Page, changes: Record<string, unknown>) {
  const { revision } = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const answer = await api(page).patch("/api/v1/settings", { data: { revision, changes } });
  expect(answer.status).toBe(200);
}

/** Changes the stored list the way another page would, keeping the masked secrets. */
async function elsewhere(page: Page, list: "providers" | "arr_instances", change: (entries: any[]) => any[]) {
  await patch(page, { [list]: change((await serverSettings(page))[list]) });
}
const unrelated = (page: Page) => patch(page, { webdav: { idle_timeout_seconds: 42 } });

/** Makes the page read the settings again, as after a lost connection. */
async function reconnect(page: Page) {
  const read = page.waitForResponse((r) => r.url().endsWith("/api/v1/settings") && r.request().method() === "GET");
  await page.evaluate(() => {
    dispatchEvent(new Event("offline"));
    dispatchEvent(new Event("online"));
  });
  await read;
}

/** Holds every request to `url` with `method` until the returned function is called. */
async function hold(page: Page, url: string, method: string) {
  let release!: () => void;
  const released = new Promise<void>((resolve) => { release = resolve; });
  await page.route(url, async (route) => {
    if (route.request().method() === method) await released;
    return route.fallback();
  });
  return release;
}

/** Answers the first save with `status`; `stored` sends it to the server first, so only the answer is lost. */
async function failFirstSave(page: Page, status: number, error: string, stored = false) {
  let failed = false;
  await page.route("**/api/v1/settings", async (route) => {
    if (failed || route.request().method() !== "PATCH") return route.fallback();
    failed = true;
    if (stored) await api(page).patch("/api/v1/settings", { data: route.request().postDataJSON() });
    return route.fulfill({ status, json: { error } });
  });
}

const sheet = (page: Page) => page.getByRole("dialog");
const footer = (page: Page) => sheet(page).locator('[data-slot="sheet-footer"]');
const button = (page: Page, name: string) => footer(page).getByRole("button", { name });
const field = (page: Page, id: string) => sheet(page).locator(`#${id}`);

async function editProvider(page: Page) {
  await page.goto("/settings/providers");
  await page.getByRole("button", { name: msg("providers.row.edit", { name: "Primary" }) }).click();
}

async function editArr(page: Page) {
  await page.goto("/settings/arr");
  await page.getByRole("button", { name: msg("arr.edit", { name: "tv" }) }).click();
}

async function addProvider(page: Page) {
  await page.goto("/settings/providers");
  await page.getByRole("button", { name: msg("providers.add") }).first().click();
  await field(page, "profile").click();
  await page.getByRole("option", { name: msg("providers.sheet.custom") }).click();
  await field(page, "hostname").fill("third.example.com");
  await field(page, "name").fill("Third");
  await field(page, "username").fill("reader");
  await field(page, "password").fill("typed");
}

const saveProvider = (page: Page) => button(page, msg("common.save_changes"));
const addButton = (page: Page) => button(page, msg("providers.add"));

async function expectLocked(page: Page, reason: "editor.changed" | "editor.removed") {
  await expect(sheet(page).getByText(msg(reason))).toBeVisible();
  await expect(footer(page).getByRole("button")).toHaveText([msg("common.close")]);
  await expect(button(page, msg("common.close"))).toBeFocused();
}

for (const viewport of [{ width: 1280, height: 800 }, { width: 360, height: 740 }]) {
  test.describe(`at ${viewport.width}px`, () => {
    test.use({ viewport });

    test.beforeEach(async ({ page }) => {
      await createAdmin(page);
      await page.getByRole("button", { name: "Skip setup" }).click();
      await page.waitForURL(/overview/);
      await page.route("**/api/v1/providers/check", (route) => route.fulfill({ json: { ok: true } }));
      await patch(page, { providers: [PROVIDER], arr_instances: [ARR] });
    });

    test("a provider changed elsewhere locks the editor", async ({ page }) => {
      await editProvider(page);
      await field(page, "name").fill("Renamed");
      await elsewhere(page, "providers", ([p]) => [{ ...p, max_connections: 18 }]);
      await reconnect(page);
      await expectLocked(page, "editor.changed");
      await expect(field(page, "name")).toBeDisabled();
      await expect(field(page, "name")).toHaveValue("Renamed");
      expect((await serverSettings(page)).providers[0].max_connections).toBe(18);
    });

    test("an Arr enabled or removed elsewhere locks the editor", async ({ page }) => {
      await editArr(page);
      await field(page, "arr-name").fill("films");
      await elsewhere(page, "arr_instances", ([a]) => [{ ...a, enabled: true }]);
      await button(page, msg("common.save_changes")).click();
      await expectLocked(page, "editor.changed");
      await expect(field(page, "arr-name")).toBeDisabled();
      expect((await serverSettings(page)).arr_instances[0]).toMatchObject({ name: "tv", enabled: true });
      await button(page, msg("common.close")).click();
      await page.getByRole("button", { name: msg("common.discard.confirm") }).click();

      await page.getByRole("button", { name: msg("arr.edit", { name: "tv" }) }).click();
      await elsewhere(page, "arr_instances", () => []);
      await reconnect(page);
      await expectLocked(page, "editor.removed");
    });

    test("a change to other settings keeps the draft, and a move stays", async ({ page }) => {
      await patch(page, { providers: [PROVIDER, OTHER] });
      await editProvider(page);
      await field(page, "name").fill("Renamed");
      await unrelated(page);
      await elsewhere(page, "providers", (list) => list.map((p) => (p.id === PROVIDER.id ? { ...p, priority: 1 } : p)));
      await reconnect(page);
      await expect(field(page, "name")).toHaveValue("Renamed");
      await saveProvider(page).click();
      await expect(sheet(page)).toBeHidden();
      const stored = await serverSettings(page);
      expect(stored.webdav.idle_timeout_seconds).toBe(42);
      expect(stored.providers.find((p: any) => p.id === PROVIDER.id)).toMatchObject({ name: "Renamed", priority: 1 });
    });

    test("a new provider gets its own last level", async ({ page }) => {
      await addProvider(page);
      await elsewhere(page, "providers", (list) => [...list, { ...OTHER, priority: 1 }]);
      await reconnect(page);
      await addButton(page).click();
      await expect(sheet(page)).toBeHidden();
      const levels = (await serverSettings(page)).providers.map((p: any) => [p.name, p.priority]);
      expect(levels).toEqual([["Primary", 0], ["Second", 1], ["Third", 2]]);
    });

    test("a typed password is refused once after settings changed", async ({ page }) => {
      await editProvider(page);
      await field(page, "password").fill("typed");
      await unrelated(page);
      await reconnect(page);
      let saves = 0;
      page.on("request", (r) => r.method() === "PATCH" && saves++);
      await saveProvider(page).click();
      await expect(sheet(page).getByText(msg("editor.password_refused"))).toBeVisible();
      expect(saves).toBe(0);
      await saveProvider(page).click();
      await expect(sheet(page)).toBeHidden();
      expect(saves).toBe(1);
    });

    test("a typed key refused by the server is not refused a second time", async ({ page }) => {
      await editArr(page);
      await field(page, "arr-key").fill("typed");
      await unrelated(page);
      await button(page, msg("common.save_changes")).click();
      await expect(sheet(page).getByText(msg("settings.save.stale_list"))).toBeVisible();
      await button(page, msg("common.save_changes")).click();
      await expect(sheet(page)).toBeHidden();
    });

    test("a typed key is refused once after settings changed", async ({ page }) => {
      await editArr(page);
      await field(page, "arr-key").fill("typed");
      await unrelated(page);
      await reconnect(page);
      await button(page, msg("common.save_changes")).click();
      await expect(sheet(page).getByText(msg("editor.key_refused"))).toBeVisible();
      await button(page, msg("common.save_changes")).click();
      await expect(sheet(page)).toBeHidden();
    });

    test("an add stays an add with disabled fields while it saves", async ({ page }) => {
      await addProvider(page);
      const release = await hold(page, "**/api/v1/settings", "PATCH");
      await addButton(page).click();
      await expect(field(page, "name")).toBeDisabled();
      await expect(sheet(page).getByRole("heading", { name: msg("providers.sheet.title_add") })).toBeVisible();
      await expect(field(page, "name")).toHaveValue("Third");
      release();
      await expect(sheet(page)).toBeHidden();
    });

    test("fields are disabled during the login check, and a change meanwhile is not overwritten", async ({ page }) => {
      await editProvider(page);
      await field(page, "username").fill("another");
      const release = await hold(page, "**/api/v1/providers/check", "POST");
      await saveProvider(page).click();
      await expect(field(page, "username")).toBeDisabled();
      await elsewhere(page, "providers", ([p]) => [{ ...p, max_connections: 18 }]);
      await reconnect(page);
      const checked = page.waitForResponse("**/api/v1/providers/check");
      release();
      await checked;
      await expectLocked(page, "editor.changed");
      expect((await serverSettings(page)).providers[0]).toMatchObject({ username: "reader", max_connections: 18 });
    });

    test("a refused add keeps the form and focus, and can be sent again", async ({ page }) => {
      await addProvider(page);
      await failFirstSave(page, 400, "not this time");
      await field(page, "name").press("Enter");
      await expect(sheet(page).getByText("not this time")).toBeVisible();
      await expect(field(page, "name")).toHaveValue("Third");
      await expect(field(page, "name")).toBeFocused();
      await addButton(page).click();
      await expect(sheet(page)).toBeHidden();
      expect((await serverSettings(page)).providers).toHaveLength(2);
    });

    test("an add stored with a lost reply is not added twice", async ({ page }) => {
      await addProvider(page);
      await failFirstSave(page, 500, "the answer got lost", true);
      await addButton(page).click();
      await expect(sheet(page).getByText("the answer got lost")).toBeVisible();
      await addButton(page).click();
      await expect(sheet(page)).toBeHidden();
      expect((await serverSettings(page)).providers).toHaveLength(2);
    });

    test("a failed refresh keeps the draft and says so in the editor", async ({ page }) => {
      await editProvider(page);
      await field(page, "name").fill("Renamed");
      await page.route("**/api/v1/settings", (route) => route.fulfill({ status: 500, json: { error: "cannot read now" } }));
      await reconnect(page);
      await expect(sheet(page).getByRole("status").filter({ hasText: "cannot read now" })).toBeVisible();
      await expect(field(page, "name")).toHaveValue("Renamed");
      await expect(field(page, "name")).toBeEnabled();
    });
  });
}
