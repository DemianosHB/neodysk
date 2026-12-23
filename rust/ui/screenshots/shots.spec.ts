// Screenshots for the docs and the website, taken from a throw-away instance with made-up data, in
// the app's dark theme. `npm run screenshots` writes them to site/public/screenshots/.
import { mkdirSync } from "node:fs";
import { fileURLToPath } from "node:url";
import type { Page } from "@playwright/test";
import { api, test } from "../e2e/fixtures";
import { createAdmin } from "../e2e/helpers";
import { liveReads, overviewPatch } from "./data";

const OUT = fileURLToPath(new URL("../../../site/public/screenshots/", import.meta.url));
mkdirSync(OUT, { recursive: true });

async function patch(page: Page, changes: Record<string, unknown>) {
  const current = (await api(page).get("/api/v1/settings")).json<{ revision: unknown }>();
  const answer = await api(page).patch("/api/v1/settings", { data: { revision: current.revision, changes } });
  if (answer.status !== 200) throw new Error(`settings patch failed: ${answer.status}`);
}

const provider = (id: string, name: string, hostname: string, priority: number, connections: number) => ({
  id,
  name,
  profile: null,
  backbone: null,
  hostname,
  port: 563,
  tls: true,
  username: "reader",
  password: "made-up-password",
  max_connections: connections,
  pipeline_depth: 4,
  priority,
  enabled: true,
  quota: null,
});

async function shoot(page: Page, name: string, path?: string) {
  if (path) await page.goto(path);
  await page.waitForLoadState("networkidle");
  await page.waitForTimeout(600);
  // The old product name must not show: not as text and not in a field's value. The upper-case
  // INFINIDYSK_ prefix of the environment variables is a real setting name and stays.
  const shown = await page.evaluate(() => {
    const values = [...document.querySelectorAll("input,textarea")].map((e) => (e as HTMLInputElement).value);
    return [document.body.innerText, ...values].join("\n");
  });
  const old = shown.split("\n").filter((line) => /infinidysk/i.test(line.replace(/INFINIDYSK_/g, "")));
  if (old.length > 0) throw new Error(`${name} still shows the old name: ${old.join(" | ")}`);
  await page.screenshot({ path: `${OUT}${name}.png` });
}

test("settings pages", async ({ page }) => {
  await page.addInitScript(() => localStorage.setItem("theme", "dark"));
  await createAdmin(page);

  // No test talks to a Usenet server: the provider check answers as a working login would.
  await page.route("**/api/v1/providers/check", (route) => route.fulfill({ json: { error: null } }));

  // The wizard asks how neodysk will be used, then shows its provider step: filled in and tested.
  await page.waitForURL(/setup/);
  await page.getByRole("radio", { name: /^Streaming only/ }).click();
  await page.getByRole("button", { name: "Continue", exact: true }).click();
  await page.getByLabel("Name", { exact: true }).fill("Primary EU");
  await page.getByLabel("Server", { exact: true }).fill("news-eu.example.net");
  await page.getByLabel("Connections", { exact: true }).fill("30");
  await page.getByLabel("Username", { exact: true }).fill("reader");
  await page.getByLabel("Password", { exact: true }).fill("made-up-password");
  await page.getByRole("button", { name: "Test connection" }).click();
  await page.getByText(/Logged in|Connected|worked/i).first().waitFor({ timeout: 5000 }).catch(() => {});
  await shoot(page, "setup-provider");

  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await patch(page, {
    network: { public_url: "https://neodysk.example.com" },
    providers: [
      provider("00000000-0000-4000-8000-000000000001", "Primary EU", "news-eu.example.net", 0, 30),
      provider("00000000-0000-4000-8000-000000000002", "Primary US", "news-us.example.net", 0, 30),
      provider("00000000-0000-4000-8000-000000000003", "Backup", "backup.example.org", 1, 8),
    ],
  });
  // The made-up servers do not exist: the providers page shows what a healthy setup looks like.
  await page.route("**/api/v1/providers/status", (route) =>
    route.fulfill({ json: ["1", "2", "3"].map((n) => ({ id: `00000000-0000-4000-8000-00000000000${n}`, state: "connected" })) }),
  );
  await page.route("**/api/v1/provider-usage", (route) =>
    route.fulfill({
      json: {
        providers: Object.fromEntries(
          [["1", 412e9], ["2", 388e9], ["3", 9e9]].map(([n, used]) => [
            `00000000-0000-4000-8000-00000000000${n}`,
            { exhausted: false, since: Date.now() - 6 * 86_400_000, used },
          ]),
        ),
      },
    }),
  );
  // A day of made-up activity for the overview: the real answer with the numbers swapped.
  // `route.fetch()` would go through the context's proxy and end in the sink, so the real
  // answer comes through `api()`, which asks the test's own server directly.
  await page.route("**/api/v1/overview**", async (route) => {
    const url = new URL(route.request().url());
    const real = (await api(page).get(`${url.pathname}${url.search}`)).json<Record<string, unknown>>();
    await route.fulfill({ json: { ...real, ...overviewPatch(real as never) } });
  });
  await page.route("**/api/v1/live**", async (route) => {
    const url = new URL(route.request().url());
    const real = (await api(page).get(`${url.pathname}${url.search}`)).json<Record<string, unknown>>();
    await route.fulfill({ json: { ...real, read_bps: 50e6, fetch_bps: 61e6, reads: liveReads() } });
  });
  // The overview shows an install in use: no getting-started list, and no warning that the made-up
  // servers cannot be reached.
  await page.route("**/api/v1/settings/checklist", (route) =>
    route.fulfill({ json: { used: true, imported: true, items: [] } }),
  );
  await page.route("**/api/v1/settings/recommendations**", async (route) => {
    const url = new URL(route.request().url());
    const real = (await api(page).get(`${url.pathname}${url.search}`)).json<{ id: string }[]>();
    await route.fulfill({ json: real.filter((r) => r.id !== "setup.provider_reachable") });
  });
  // The live stream would overwrite the made-up first paint with the idle instance.
  await page.route("**/api/v1/events", (route) => route.abort());
  await page.evaluate(() => localStorage.setItem("infinidysk.dismissed-github-star-notice", "true"));
  await shoot(page, "overview", "/overview");
  await shoot(page, "settings-providers", "/settings/providers");
  await shoot(page, "settings-performance", "/settings/performance");
  await shoot(page, "settings-download-client", "/settings/download-client");
  await shoot(page, "settings-access", "/settings/access");
  await shoot(page, "settings-webdav", "/settings/webdav");
  await shoot(page, "recommendations", "/recommendations");
});
