// Watchtower's pages say what is chosen and speak in units a person uses (#1134).

import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";
import { msg } from "./messages";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

test("the filters show their choice and keep the URL to what differs from the default", async ({ page }) => {
  await page.goto("/watchtower?state=nonsense");
  const state = page.locator("#wt-state");
  const sort = page.locator("#wt-sort");
  // An unfiltered page lists shows; the filters sit above them.
  await expect(state).toHaveText(msg("watchtower.filter.all_states"));
  await expect(sort).toHaveText(msg("watchtower.sort.last_updated"));
  await expect(page.locator("#src-scope")).toHaveText(msg("watchtower.scope.default"));
  await state.click();
  await page.getByRole("option", { name: msg("watchtower.state.not_ready") }).click();
  await expect(page).toHaveURL(/state=scouting/);
  await expect(state).toHaveText(msg("watchtower.state.not_ready"));
  await state.click();
  await page.getByRole("option", { name: msg("watchtower.filter.all_states") }).click();
  await expect(page).not.toHaveURL(/state=/);
  await expect(state).toHaveText(msg("watchtower.filter.all_states"));
});

test("the disabled notice leads to a running Watchtower", async ({ page }) => {
  await page.goto("/watchtower");
  await expect(page.getByRole("link", { name: msg("watchtower.off.add_profile") })).toBeVisible();
  const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: {
      revision: view.revision,
      changes: {
        indexers: { indexers: [{ name: "local", url: "http://127.0.0.1:1", apiKey: "k", enabled: true }] },
        profiles: { profiles: [{ token: "abc123", name: "Evening", indexerNames: [] }] },
      },
    },
  });
  expect(patched.status).toBe(200);
  await page.reload();
  await page.getByRole("button", { name: msg("watchtower.off.enable") }).click();
  await expect(page.getByText(msg("watchtower.off.body"))).toHaveCount(0);
  expect((await serverSettings(page)).watchtower.enabled).toBe(true);
});

// A user cannot open the settings; a read-only account can, but cannot change them.
for (const [role, link] of [["read_only", 1], ["user", 0]] as const) {
  test(`the disabled notice offers a ${role} account only what it can use`, async ({ page }) => {
    const auth = (await api(page).get("/api/v1/auth")).json<Record<string, unknown>>();
    await page.route("**/api/v1/auth", (route) => route.fulfill({ json: { ...auth, role } }));
    await page.goto("/watchtower");
    await expect(page.getByText(msg("watchtower.off.body"))).toBeVisible();
    await expect(page.getByRole("link", { name: msg("watchtower.off.settings") })).toHaveCount(link);
    await expect(page.getByRole("link", { name: msg("watchtower.off.add_profile") })).toHaveCount(0);
    await expect(page.getByRole("button", { name: msg("watchtower.off.enable") })).toHaveCount(0);
  });
}

test("the settings pick a profile by name and leave untouched values alone", async ({ page }) => {
  const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: {
      revision: view.revision,
      changes: {
        profiles: { profiles: [{ token: "abc123", name: "Evening", indexerNames: [] }] },
        watchtower: { profileToken: "gone" },
      },
    },
  });
  expect(patched.status).toBe(200);
  const before = (await serverSettings(page)).watchtower;
  await page.goto("/settings/watchtower");
  await expect(page.getByText(msg("settings.watchtower.search_profile.missing"))).toBeVisible();
  // 500 MiB is shown in MB with its fraction, not rounded away.
  await expect(page.locator("#wt-floor")).toHaveValue("524.288");
  await page.locator("#wt-profile").click();
  await page.getByRole("option", { name: "Evening" }).click();
  await page.getByRole("button", { name: "Save changes" }).click();
  await expect.poll(async () => (await serverSettings(page)).watchtower.profileToken).toBe("abc123");
  expect((await serverSettings(page)).watchtower).toEqual({ ...before, profileToken: "abc123" });

  await page.setViewportSize({ width: 360, height: 700 });
  await page.getByRole("button", { name: msg("common.advanced_settings") }).click();
  await expect(page.locator("#wt-retry")).toHaveValue("360");
  expect(await page.evaluate(() => document.documentElement.scrollWidth)).toBeLessThanOrEqual(360);
});
