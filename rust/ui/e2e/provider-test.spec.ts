import { expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";

const JOB_ID = "00000000-0000-4000-8000-000000000955";

test("depth connection hint appears only with the reported depth count", async ({ page }) => {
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
  const providerId = stored[0].id as string;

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
});
