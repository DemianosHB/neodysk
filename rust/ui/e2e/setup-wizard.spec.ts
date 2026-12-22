// The first-run wizard (#582). Each test pins one of the follow-up fixes the wizard needed
// after it first shipped: repeatability, preset overrides, catalog provider fields, retried
// saves, an empty profile name, docs links, locked inputs while saving, copy failures.

import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";

const WIKI = "https://github.com/DemianosHB/neodysk/wiki/";

async function openWizard(page: Page, use = "Streaming only") {
  await createAdmin(page);
  await expect(page.getByRole("heading", { name: "Set up neodysk" })).toBeVisible();
  await choose(page, use);
}

/** The question before the first step; asked again after a reload. */
async function choose(page: Page, use = "Streaming only") {
  await page.getByRole("radio", { name: new RegExp(`^${use}`) }).click();
  await page.getByRole("button", { name: "Continue", exact: true }).click();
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
  await providerCheck(page, null);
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

test("an untouched form shows no error; a submit marks and focuses the first missing field", async ({ page }) => {
  await openWizard(page);
  await expect(page.getByText("Fill this in")).toHaveCount(0);
  await next(page).click();
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
  await expect(page.getByText("Fill this in")).toHaveCount(4);
  await expect(page.getByText("Step 1 of 4")).toBeVisible();
  await page.getByLabel("Name", { exact: true }).fill("Home news");
  await next(page).click();
  await expect(page.getByLabel("Server", { exact: true })).toBeFocused();
});

test("an error appears once a cleared field was left", async ({ page }) => {
  await openWizard(page);
  const name = page.getByLabel("Name", { exact: true });
  await name.fill("x");
  await name.fill("");
  await expect(page.getByText("Fill this in")).toHaveCount(0);
  await page.keyboard.press("Tab");
  await expect(page.getByText("Fill this in")).toHaveCount(1);
});

test("the wizard can be completed with Enter", async ({ page }) => {
  await providerCheck(page, null);
  await openWizard(page);
  await ownProvider(page);
  await page.keyboard.press("Enter");
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
  await page.keyboard.type("Main indexer");
  await page.getByLabel("URL", { exact: true }).fill("https://indexer.invalid/api");
  await page.getByLabel("API key", { exact: true }).fill("indexer-key");
  await page.keyboard.press("Enter");
  await expect(page.getByText("Step 3 of 4")).toBeVisible();
  await expect(page.getByRole("radio", { name: /Balanced/ })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page.getByLabel("Profile name", { exact: true })).toBeFocused();
  await page.keyboard.type("Default");
  await page.keyboard.press("Enter");
  await expect(page.getByRole("button", { name: "Copy URL" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Finish" })).toBeFocused();
  await page.keyboard.press("Enter");
  await expect(page).toHaveURL(/\/overview$/);
});

test("Back keeps the input and saving again adds no second provider or indexer", async ({ page }) => {
  await providerCheck(page, null);
  await openWizard(page);
  await ownProvider(page);
  await next(page).click();
  await page.getByLabel("Name", { exact: true }).fill("Main indexer");
  await page.getByLabel("URL", { exact: true }).fill("https://indexer.invalid/api");
  await page.getByLabel("API key", { exact: true }).fill("indexer-key");
  await page.getByRole("button", { name: "Add and continue" }).click();
  await expect(page.getByText("Step 3 of 4")).toBeVisible();

  await page.getByRole("button", { name: "Back" }).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("Main indexer");
  await page.getByLabel("Name", { exact: true }).fill("Renamed indexer");
  // The finished step in the list is a way back too.
  await page.getByRole("button", { name: /Provider.*done/ }).click();
  await expect(page.getByLabel("Server", { exact: true })).toHaveValue("news.invalid");
  await page.getByLabel("Name", { exact: true }).fill("Renamed news");
  await next(page).click();
  await expect(page.getByLabel("Name", { exact: true })).toHaveValue("Renamed indexer");
  await page.getByRole("button", { name: "Add and continue" }).click();
  await expect(page.getByText("Step 3 of 4")).toBeVisible();

  const settings = await serverSettings(page);
  expect(settings.providers.map((p: { name: string }) => p.name)).toEqual(["Renamed news"]);
  expect(settings.indexers.indexers.map((i: { name: string }) => i.name)).toEqual(["Renamed indexer"]);
});

test("a provider that failed its test needs Save anyway and is not shown as done", async ({ page }) => {
  await page.route("**/api/v1/providers/check", (route) =>
    route.fulfill({ json: { error: "Could not reach the server: it refused the connection.", detail: "os error 111" } }),
  );
  await openWizard(page);
  await ownProvider(page);
  await next(page).click();
  await expect(page.getByText("it refused the connection")).toBeVisible();
  await expect(page.getByText("os error 111")).toBeHidden();
  await page.getByText("Details").click();
  await expect(page.getByText("os error 111")).toBeVisible();
  expect((await serverSettings(page)).providers).toHaveLength(0);

  await page.getByRole("button", { name: "Save anyway" }).click();
  await expect(page.getByText("Step 2 of 4")).toBeVisible();
  expect((await serverSettings(page)).providers).toHaveLength(1);
  await expect(page.getByRole("button", { name: /saved, but the connection test failed/ })).toBeVisible();
});

test("a skipped step says so and is not shown as done", async ({ page }) => {
  await openWizard(page);
  await later(page).click();
  await expect(page.getByRole("button", { name: /Provider.*skipped/ })).toBeVisible();
  await expect(page.getByRole("button", { name: /done/ })).toHaveCount(0);
});

test("the indexer step tests the connection", async ({ page }) => {
  await page.route("**/api/v1/indexers/test", (route) =>
    route.fulfill({ json: { outcome: "key_refused", reachable: true, keyAccepted: false, detail: "HTTP 401" } }),
  );
  await openWizard(page);
  await later(page).click();
  const test = page.getByRole("button", { name: "Test connection" });
  await test.click();
  await expect(page.getByLabel("Name", { exact: true })).toBeFocused();
  await page.getByLabel("Name", { exact: true }).fill("Main indexer");
  await page.getByLabel("URL", { exact: true }).fill("https://indexer.invalid/api");
  await page.getByLabel("API key", { exact: true }).fill("wrong");
  await test.click();
  await expect(page.getByText("Details")).toBeVisible();
});

test("a failed save keeps the form and the retry stores one provider with the latest password", async ({ page }) => {
  await providerCheck(page, null);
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
  await providerCheck(page, null);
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
  const before = await api(page).get("/api/v1/settings");
  const view = before.json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: { revision: view.revision, changes: { performance: { read_ahead_mb: 64 } } },
  });
  expect(patched.status).toBe(200);
  expect((await serverSettings(page)).performance.read_ahead_mb).toBe(64);

  // The wizard loaded its settings before the override; reload so it builds on the current ones.
  await page.reload();
  await choose(page);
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
  await page.getByLabel("Profile name", { exact: true }).fill("   ");
  await create.click();
  await expect(page.getByText("Fill this in")).toBeVisible();
  expect((await serverSettings(page)).profiles.profiles).toHaveLength(0);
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
  await choose(page);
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

/** Stubs the Arr: its test answers, and adding the download client fails once. */
async function arrCalls(page: Page) {
  const sent: Record<string, unknown>[] = [];
  await page.route("**/api/v1/arr/test", (route) => route.fulfill({ json: { version: "4.0.0", error: null } }));
  await page.route("**/api/v1/arr/*/download-client", (route) => {
    sent.push(route.request().postDataJSON() as Record<string, unknown>);
    return sent.length === 1
      ? route.fulfill({ status: 400, json: { error: "Unable to connect to SABnzbd" } })
      : route.fulfill({ json: { created: true, name: "neodysk" } });
  });
  return sent;
}

test("the Sonarr and Radarr path ends with a download client and no key copied by hand", async ({ page }) => {
  const sent = await arrCalls(page);
  await openWizard(page, "Sonarr and Radarr");
  await expect(page.getByText("Step 1 of 5")).toBeVisible();
  await later(page).click();

  await page.getByLabel("URL", { exact: true }).fill("http://sonarr.invalid:8989");
  await page.getByLabel("API key", { exact: true }).fill("arr-key");
  await next(page).click();

  await page.getByLabel("Address of neodysk", { exact: true }).fill("wrong-host");
  await page.getByRole("button", { name: "Add neodysk as download client" }).click();
  await expect(page.getByText("Unable to connect to SABnzbd")).toBeVisible();
  await page.getByLabel("Address of neodysk", { exact: true }).fill("neodysk");
  await page.getByRole("button", { name: "Add neodysk as download client" }).click();
  await expect(page.getByText("Added to the Arr as “neodysk”.")).toBeVisible();
  expect(sent[1]).toMatchObject({ host: "neodysk", category: "tv" });
  await next(page).click();

  await expect(page.getByText("Step 4 of 5")).toBeVisible();
  await next(page).click();
  await next(page).click();
  await expect(page).toHaveURL(/\/overview$/);
  const settings = await serverSettings(page);
  expect(settings.arr_instances).toHaveLength(1);
  expect(settings.arr_instances[0]).toMatchObject({ profile: "sonarr", url: "http://sonarr.invalid:8989" });
});

test("both ways of using it walks the Arr steps and the streaming steps", async ({ page }) => {
  await openWizard(page, "Both");
  await expect(page.getByText("Step 1 of 7")).toBeVisible();
});

test("a saved Arr without this install as a client offers to add it", async ({ page }) => {
  const id = "00000000-0000-4000-8000-000000000001";
  const sent = await arrCalls(page);
  await openWizard(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const view = (await api(page).get("/api/v1/settings")).json();
  await api(page).patch("/api/v1/settings", {
    data: { revision: view.revision, changes: { arr_instances: [{ id, name: "Home", profile: "radarr", url: "http://radarr.invalid:7878", api_key: "k", enabled: true }] } },
  });
  await page.route("**/api/v1/arr/status", (route) =>
    route.fulfill({ json: { categories: [], instances: [{ id, name: "Home", checked_at_ms: Date.now(), version: "5.0.0", clients: [], warnings: [], queue_issues: [] }] } }),
  );
  await page.goto("/settings/arr");
  await page.getByRole("button", { name: "Edit Home" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Add neodysk as download client" }).click();
  await dialog.getByRole("button", { name: "Add neodysk as download client" }).click();
  await expect(dialog.getByText("Unable to connect to SABnzbd")).toBeVisible();
  await dialog.getByRole("button", { name: "Add neodysk as download client" }).click();
  await expect(dialog.getByText("Added to the Arr as “neodysk”.")).toBeVisible();
  expect(sent[1]).toMatchObject({ category: "movies" });
});
