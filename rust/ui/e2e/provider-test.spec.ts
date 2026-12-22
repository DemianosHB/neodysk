import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";

const JOB_ID = "00000000-0000-4000-8000-000000000955";

async function addProvider(page: Page): Promise<string> {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route("**/api/v1/providers/check", (route) => route.fulfill({ json: { ok: true } }));
  await page.goto("/settings/providers");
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
  const stored = (await serverSettings(page)).providers;
  return stored[0].id as string;
}

test("depth connection hint appears only with the reported depth count", async ({ page }) => {
  const providerId = await addProvider(page);

  let depthConnections: number | null = null;
  let phase = "testing port 563 (SSL) with 4 connections";
  await page.route("**/api/v1/provider-tests", (route) =>
    route.fulfill({
      json: {
        job: {
          id: JOB_ID,
          kind: "tune",
          state: "running",
          providers: [
            {
              provider_id: providerId,
              name: "Primary",
              state: "running",
              phase,
              connections: 50,
              depth_connections: depthConnections,
              sample: null,
              depths: [],
              current_depth: 4,
              recommended_depth: null,
              combos: [],
              recommended: null,
              applied: false,
              error: null,
            },
          ],
        },
        speeds: {},
      },
    }),
  );
  await page.route("**/api/v1/providers/*/tune-connections", (route) =>
    route.fulfill({ status: 202, json: { id: JOB_ID } }),
  );
  const stopped: string[] = [];
  await page.route("**/api/v1/provider-tests/*", (route) => {
    stopped.push(route.request().url().split("/").pop() ?? "");
    return route.fulfill({ status: 204 });
  });

  await page.getByRole("button", { name: "Tune connections Primary" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Start tune", exact: true }).click();
  await expect(dialog.getByText("Depth 1", { exact: true })).toBeVisible();
  await expect(dialog.getByText(/connections? while testing/)).toHaveCount(0);
  await expect(dialog.getByText("50 connections while testing", { exact: true })).toHaveCount(0);

  depthConnections = 8;
  phase = "testing pipeline depth 1";
  await expect(dialog.getByText("8 connections while testing", { exact: true })).toBeVisible();
  await expect(dialog.getByText("50 connections while testing", { exact: true })).toHaveCount(0);

  await page.keyboard.press("Escape");
  await expect(dialog).toBeHidden();
  await expect.poll(() => stopped).toEqual([JOB_ID]);
});

test("a tune shows the limit it lowered to and the connections it lost", async ({ page }) => {
  const providerId = await addProvider(page);
  await page.route("**/api/v1/provider-tests", (route) =>
    route.fulfill({
      json: {
        job: {
          id: JOB_ID,
          kind: "tune",
          state: "running",
          providers: [
            {
              provider_id: providerId,
              name: "Primary",
              state: "running",
              phase: "testing pipeline depth 4",
              connections: 50,
              tested_connections: 31,
              limit_evidence: { kind: "explicit", stage: null, reason: "502 connection limit (31) reached" },
              depth_connections: 31,
              sample: null,
              depths: [{ depth: 1, mb_per_s: 40, articles: 9, failed: 0, lost_connections: 1 }],
              current_depth: 4,
              recommended_depth: null,
              combos: [
                { tls: true, port: 563, connections: 31, mb_per_s: 90, articles: 30, failed: 0, lost_connections: 14 },
                { tls: true, port: 443, connections: 8, mb_per_s: 50, articles: 20, failed: 0, lost_connections: 0 },
              ],
              recommended: null,
              applied: false,
              error: null,
            },
          ],
        },
        speeds: {},
      },
    }),
  );
  await page.route("**/api/v1/providers/*/tune-connections", (route) =>
    route.fulfill({ status: 202, json: { id: JOB_ID } }),
  );
  await page.route("**/api/v1/provider-tests/*", (route) => route.fulfill({ status: 204 }));

  await page.getByRole("button", { name: "Tune connections Primary" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByRole("button", { name: "Start tune", exact: true }).click();
  await expect(dialog.getByText(/allowed only 31 connections/)).toBeVisible();
  await expect(dialog.getByText("502 connection limit (31) reached")).toBeVisible();
  await expect(dialog.getByText("14 connections dropped", { exact: true })).toBeVisible();
  await expect(dialog.getByText("1 connection dropped", { exact: true })).toBeVisible();
  await expect(dialog.getByText(/connections? dropped/)).toHaveCount(2);
  if (process.env.SHOT) await dialog.screenshot({ path: process.env.SHOT });
});

test("speed preview checks consent, sends its revision and resets choices on a new revision", async ({ page }) => {
  const providerId = await addProvider(page);
  const R1 = "00000000-0000-4000-8000-000000000001";
  const R2 = "00000000-0000-4000-8000-000000000002";
  let revision = R1;
  let remaining: number | null = 150_000_000;
  let tested = 48;
  const requests: unknown[] = [];

  await page.route("**/api/v1/provider-tests", (route) =>
    route.fulfill({
      json: {
        job: null,
        previews: {
          [providerId]: {
            block_consent_required: true,
            depth: 4,
            estimate_bytes: 1_300_000_000,
            in_flight_bytes: 207_700_000,
            limit_mb_per_s: 50,
            remaining_quota_bytes: remaining,
            revision,
            route: "direct",
            tested_connections: tested,
          },
        },
        speeds: {},
      },
    }),
  );
  await page.route("**/api/v1/providers/*/speed-test", (route) => {
    requests.push(route.request().postDataJSON());
    return route.fulfill({ status: 409, json: { error: "stale preview" } });
  });

  await page.getByRole("button", { name: "Speed test Primary" }).click();
  const dialog = page.getByRole("dialog");
  const budget = dialog.getByLabel("Budget", { exact: true });
  const ignore = dialog.getByRole("checkbox", { name: "Ignore the download limit for this test" });
  const block = dialog.getByRole("checkbox", { name: "Spend block quota" });
  const start = dialog.getByRole("button", { name: "Start speed test" });
  await expect(budget).toBeVisible();
  await expect(dialog.getByText(/48 connections at depth 4/)).toBeVisible();
  // The limit cannot be ignored on production workers: disabled, unchecked, explained.
  await expect(ignore).toHaveAttribute("aria-disabled", "true");
  await expect(ignore).not.toBeChecked();
  await expect(dialog.getByText(/production workers/)).toBeVisible();

  await budget.fill("100");
  await expect(dialog.getByText(/100,000,000 bytes/)).toBeVisible();
  await start.click();
  await expect(dialog.getByText("Confirm to spend block quota, or cancel the test.")).toBeVisible();
  expect(requests).toHaveLength(0);

  await block.check();
  revision = R2;
  remaining = null;
  tested = 1;
  await start.click();
  await expect(block).not.toBeChecked();
  await expect(ignore).not.toBeChecked();
  await expect(dialog.getByText("stale preview", { exact: true })).toBeVisible();
  expect(requests).toEqual([
    {
      budget_bytes: 100_000_000,
      allow_block: true,
      revision: R1,
    },
  ]);

  await budget.fill("100");
  await expect(dialog.getByText(/1 connection at depth 4/)).toBeVisible();
  await expect(dialog.getByText(/48 connections at depth 4/)).toHaveCount(0);
});
