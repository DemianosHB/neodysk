// The first-run wizard (#582). Each test pins one of the follow-up fixes the wizard needed
// after it first shipped: repeatability, preset overrides, catalog provider fields, retried
// saves, an empty profile name, docs links, locked inputs while saving, copy failures.

import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";

const WIKI = "https://github.com/DemianosHB/neodysk/wiki/";

async function openWizard(page: Page) {
  await createAdmin(page);
  await expect(page.getByRole("heading", { name: "Set up neodysk" })).toBeVisible();
}

/** Answers the provider test without reaching a real Usenet server. */
async function providerCheck(page: Page, error: string | null) {
  await page.route("**/api/v1/providers/check", (route) => route.fulfill({ json: { error } }));
}

async function ownProvider(page: Page, name = "Home news") {
  await page.getByLabel("Name", { exact: true }).fill(name);
  await page.getByLabel("Server", { exact: true }).fill("news.invalid");
  await page.getByLabel("Username", { exact: true }).fill("reader");
  await page.getByLabel("Password", { exact: true }).fill("s3cret");
}

const next = (page: Page) => page.getByRole("button", { name: "Save and continue" });
const later = (page: Page) => page.getByRole("button", { name: "Do this later" });

test("walks all four steps and stores what each step collected", async ({ page }) => {
  await providerCheck(page, null);
  await openWizard(page);
  await expect(page.getByText("Step 1 of 4")).toBeVisible();

  await ownProvider(page);
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText("The provider answered and accepted the login.")).toBeVisible();
  await next(page).click();

  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  await page.getByLabel("Name", { exact: true }).fill("Main indexer");
  await page.getByLabel("URL", { exact: true }).fill("https://indexer.invalid/api");
  await page.getByLabel("API key", { exact: true }).fill("indexer-key");
  await page.getByRole("button", { name: "Add and continue" }).click();

  await expect(page.getByText("Step 3 of 4")).toBeVisible();
  await page.getByRole("radio", { name: /Low resources/ }).click();
  await next(page).click();

  await expect(page.getByText("Step 4 of 4")).toBeVisible();
  await page.getByLabel("Profile name", { exact: true }).fill("Default");
  await page.getByRole("button", { name: "Create profile and show the URL" }).click();
  await expect(page.getByRole("button", { name: "Copy URL" })).toBeVisible();
  await page.getByRole("button", { name: "Finish" }).click();
  await expect(page).toHaveURL(/\/overview$/);

  const settings = await serverSettings(page);
  expect(settings.providers).toHaveLength(1);
  expect(settings.providers[0]).toMatchObject({ name: "Home news", hostname: "news.invalid", username: "reader" });
  expect(settings.indexers.indexers.map((i: { name: string }) => i.name)).toEqual(["Main indexer"]);
  expect(settings.performance.preset).toBe("low_resources");
  expect(settings.profiles.profiles.map((p: { name: string }) => p.name)).toEqual(["Default"]);
});

test("a failed provider test names the reason and a changed login drops it", async ({ page }) => {
  await providerCheck(page, "login refused");
  await openWizard(page);
  await ownProvider(page);
  await page.getByRole("button", { name: "Test connection" }).click();
  await expect(page.getByText("login refused")).toBeVisible();
  // The result belongs to the login it checked.
  await page.getByLabel("Password", { exact: true }).fill("another");
  await expect(page.getByText("login refused")).toBeHidden();
});

test("back and forth: the steps can be skipped and the wizard still finishes", async ({ page }) => {
  await openWizard(page);
  await later(page).click();
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  await later(page).click();
  await expect(page.getByText("Step 3 of 4")).toBeVisible();
  await later(page).click();
  await expect(page.getByText("Step 4 of 4")).toBeVisible();
  await page.getByRole("button", { name: "Finish" }).click();
  await expect(page).toHaveURL(/\/overview$/);
  expect((await serverSettings(page)).providers).toHaveLength(0);
});

test("a catalog provider fills and locks its server fields; own server unlocks them", async ({ page }) => {
  await openWizard(page);
  await page.getByRole("combobox", { name: "Provider" }).click();
  await page.getByRole("option", { name: "Astraweb" }).click();
  const server = page.getByLabel("Server", { exact: true });
  const port = page.getByLabel("Port", { exact: true });
  await expect(server).not.toHaveValue("");
  await expect(server).toBeDisabled();
  await expect(port).toBeDisabled();
  await expect(page.getByText("Filled in from the catalog profile; pick Own server to type one.")).toBeVisible();
  const catalogHost = await server.inputValue();

  await page.getByRole("combobox", { name: "Provider" }).click();
  await page.getByRole("option", { name: "Own server" }).click();
  await expect(server).toBeEnabled();
  await expect(port).toBeEnabled();

  // The catalog login is stored with its profile, so the backbone is known.
  await page.getByRole("combobox", { name: "Provider" }).click();
  await page.getByRole("option", { name: "Astraweb" }).click();
  await page.getByLabel("Name", { exact: true }).fill("Catalog news");
  await page.getByLabel("Username", { exact: true }).fill("reader");
  await page.getByLabel("Password", { exact: true }).fill("s3cret");
  await next(page).click();
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  const [stored] = (await serverSettings(page)).providers;
  expect(stored).toMatchObject({ hostname: catalogHost, username: "reader" });
  expect(stored.profile).toBeTruthy();
});

test("required provider fields are flagged and block the save", async ({ page }) => {
  await openWizard(page);
  await expect(next(page)).toBeDisabled();
  await expect(page.getByRole("button", { name: "Test connection" })).toBeDisabled();
  await ownProvider(page);
  await expect(next(page)).toBeEnabled();
});

test("a failed save keeps the form and the retry stores one provider with the latest password", async ({ page }) => {
  await openWizard(page);
  await ownProvider(page);
  const sent: { providers: { id: string; password: string }[] }[] = [];
  let failures = 1;
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PATCH") {
      sent.push((route.request().postDataJSON() as { changes: (typeof sent)[number] }).changes);
      if (failures-- > 0) {
        await route.fulfill({ status: 500, json: { error: "disk full" } });
        return;
      }
    }
    await route.fallback();
  });
  await next(page).click();
  await expect(page.getByText("Disk full", { exact: false })).toBeVisible();
  await expect(page.getByText("Step 1 of 4")).toBeVisible();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("Home news");

  // The login is changed after the lost save; the retry stores it, once.
  await page.getByLabel("Password", { exact: true }).fill("changed-password");
  await next(page).click();
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  expect(sent).toHaveLength(2);
  // The same provider id: a retry replaces the provider instead of adding a second one.
  expect(sent[1]?.providers.map((p) => p.id)).toEqual(sent[0]?.providers.map((p) => p.id));
  expect(sent[1]?.providers[0]?.password).toBe("changed-password");
  expect((await serverSettings(page)).providers).toHaveLength(1);
});

test("the inputs are locked while a save is in flight", async ({ page }) => {
  await openWizard(page);
  await ownProvider(page);
  let release: () => void = () => {};
  const held = new Promise<void>((resolve) => {
    release = resolve;
  });
  await page.route("**/api/v1/settings", async (route) => {
    if (route.request().method() === "PATCH") await held;
    await route.fallback();
  });
  await next(page).click();
  for (const label of ["Name", "Username", "Password", "Connections"]) {
    await expect(page.getByLabel(label, { exact: true })).toBeDisabled();
  }
  await expect(next(page)).toBeDisabled();
  release();
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
});

test("a performance preset clears the overrides it owns", async ({ page }) => {
  await openWizard(page);
  const before = await page.request.get("/api/v1/settings");
  const view = (await before.json()) as { revision: string };
  const patched = await page.request.patch("/api/v1/settings", {
    data: { revision: view.revision, changes: { performance: { read_ahead_mb: 64 } } },
  });
  expect(patched.ok()).toBe(true);
  expect((await serverSettings(page)).performance.read_ahead_mb).toBe(64);

  // The wizard loaded its settings before the override; reload so it builds on the current ones.
  await page.reload();
  await later(page).click();
  await later(page).click();
  await expect(page.getByText("Step 3 of 4")).toBeVisible();
  await page.getByRole("radio", { name: /Max playback/ }).click();
  await next(page).click();
  await expect(page.getByText("Step 4 of 4")).toBeVisible();
  const { performance } = await serverSettings(page);
  expect(performance.preset).toBe("max_playback");
  expect(performance.read_ahead_mb).toBeNull();
});

test("a blank profile name cannot create a profile", async ({ page }) => {
  await openWizard(page);
  for (let step = 0; step < 3; step++) await later(page).click();
  const create = page.getByRole("button", { name: "Create profile and show the URL" });
  await expect(create).toBeDisabled();
  await page.getByLabel("Profile name", { exact: true }).fill("   ");
  await expect(create).toBeDisabled();
  await page.getByLabel("Profile name", { exact: true }).fill("Default");
  await expect(create).toBeEnabled();
});

test("every step links to its wiki page in a new tab", async ({ page }) => {
  await openWizard(page);
  const docs = page.getByRole("link", { name: "Open the documentation for this step" });
  const pages = ["Configuration", "Search-and-Profiles", "Settings-Reference#performance", "Streaming-Only"];
  for (const [index, wiki] of pages.entries()) {
    await expect(docs).toHaveAttribute("href", `${WIKI}${wiki}`);
    await expect(docs).toHaveAttribute("target", "_blank");
    await expect(docs).toHaveAttribute("rel", /noreferrer/);
    if (index < pages.length - 1) await later(page).click();
  }
});

test("the addon URL copies, and a refused copy says why", async ({ page }) => {
  await openWizard(page);
  for (let step = 0; step < 3; step++) await later(page).click();
  await page.getByLabel("Profile name", { exact: true }).fill("Default");
  await page.getByRole("button", { name: "Create profile and show the URL" }).click();
  const url = await page.locator("code").first().innerText();
  expect(url).toContain("/adapters/");

  await page.evaluate(() => {
    (window as unknown as { copied: string[] }).copied = [];
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: {
        writeText: (text: string) => {
          (window as unknown as { copied: string[] }).copied.push(text);
          return Promise.resolve();
        },
      },
    });
  });
  await page.getByRole("button", { name: "Copy URL" }).click();
  await expect(page.getByText("URL copied")).toBeVisible();
  expect(await page.evaluate(() => (window as unknown as { copied: string[] }).copied)).toEqual([url]);

  await page.evaluate(() => {
    Object.defineProperty(navigator, "clipboard", {
      configurable: true,
      value: { writeText: () => Promise.reject(new Error("Clipboard access was denied")) },
    });
  });
  await page.getByRole("button", { name: "Copy URL" }).click();
  await expect(page.getByText("Clipboard access was denied")).toBeVisible();
});

test("the wizard can run a second time without duplicating the first run", async ({ page }) => {
  await providerCheck(page, null);
  await openWizard(page);
  await ownProvider(page, "First");
  await next(page).click();
  for (let step = 0; step < 2; step++) await later(page).click();
  await page.getByRole("button", { name: "Finish" }).click();
  await expect(page).toHaveURL(/\/overview$/);

  await page.goto("/setup");
  await expect(page.getByRole("heading", { name: "Set up neodysk" })).toBeVisible();
  await expect(page.getByText("Step 1 of 4")).toBeVisible();
  await ownProvider(page, "Second");
  await next(page).click();
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  const names = (await serverSettings(page)).providers.map((p: { name: string }) => p.name);
  expect(names).toEqual(["First", "Second"]);
});

test("the tab title is the page's own text, not a message key", async ({ page }) => {
  await openWizard(page);
  await expect(page).toHaveTitle("Set up | neodysk");
});

test("skipping is remembered per browser and the wizard is not shown again", async ({ page }) => {
  await openWizard(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await expect(page).toHaveURL(/\/overview$/);
  expect(await page.evaluate(() => Object.keys(localStorage).some((k) => k.toLowerCase().includes("setup")))).toBe(true);
});
