// Two problems found in the UX audit (#1142): the Recommendations actions overflowed a phone,
// and the Arr list and dialog stayed English in other languages.

import { expect, test } from "./fixtures";
import { api } from "./guard";
import { createAdmin, serverSettings } from "./helpers";
import { overflow } from "./routes";

async function signedIn(page: import("@playwright/test").Page) {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
}

async function patch(page: import("@playwright/test").Page, changes: Record<string, unknown>) {
  const view = (await api(page).get("/api/v1/settings")).json();
  const r = await api(page).patch("/api/v1/settings", { data: { revision: view.revision, changes } });
  expect(r.status, JSON.stringify(r.json())).toBe(200);
}

for (const language of ["en", "de", "fr"]) {
  test(`a finding with four actions fits a 360px screen in ${language}`, async ({ page }) => {
    await signedIn(page);
    // Above 300 s the read-ahead window is flagged, with Open, Snooze, Ignore and Reset.
    await patch(page, { repair: { readahead_window_seconds: 600 } });
    await page.addInitScript((lng) => localStorage.setItem("language", lng), language);
    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto("/recommendations");
    await expect(page.locator("li", { hasText: "repair.readahead_window_seconds" }).first()).toBeVisible();
    expect(await overflow(page)).toBe(0);
  });
}

test("the Arr list and dialog are German in a German UI", async ({ page }) => {
  await signedIn(page);
  await patch(page, {
    arr_instances: [{ id: "00000000-0000-4000-8000-000000000001", name: "Heim", profile: "sonarr", url: "http://127.0.0.1:9", api_key: "k", enabled: true }],
  });
  expect((await serverSettings(page)).arr_instances).toHaveLength(1);
  await page.addInitScript(() => localStorage.setItem("language", "de"));
  await page.goto("/settings/arr");
  await expect(page.getByRole("button", { name: "Heim bearbeiten" })).toBeVisible();
  await expect(page.getByRole("button", { name: "Heim entfernen" })).toBeVisible();
  await page.getByRole("button", { name: "Arr-Instanz hinzufügen" }).first().click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("heading", { name: "Arr-Instanz hinzufügen" })).toBeVisible();
  await expect(dialog.getByText("Wird um Ersatz gebeten, wenn eine seiner Dateien defekt ist.")).toBeVisible();
});

test("a failed webhook delivery shows the server's text, not the markup around it", async ({ page }) => {
  await signedIn(page);
  const id = "00000000-0000-4000-8000-000000000001";
  await patch(page, {
    arr_instances: [{ id, name: "Heim", profile: "sonarr", url: "http://127.0.0.1:9", api_key: "k", enabled: true }],
  });
  await page.route(
    (url) => url.pathname === "/api/v1/arr/status",
    (route) =>
      route.fulfill({
        json: {
          categories: [],
          instances: [
            { id, name: "Heim", checked_at_ms: Date.now(), clients: [], warnings: [], queue_issues: [], webhook_url: "http://x/hook", delivery_error: "boom" },
          ],
        },
      }),
  );
  await page.goto("/settings/arr");
  await page.getByRole("button", { name: "Edit Heim" }).click();
  await expect(page.getByRole("dialog").getByText("Last delivery failed: boom")).toBeVisible();
});
