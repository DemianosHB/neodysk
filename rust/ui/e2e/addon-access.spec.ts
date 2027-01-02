import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

test("creates a personal addon link, shows it once and revokes it alone", async ({ page, stack }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.goto("/settings/profiles");

  await page.getByLabel("Profile name").fill("Family");
  await page.getByRole("button", { name: "Add profile" }).click();
  await expect(page.getByRole("cell", { name: "Family", exact: true })).toBeVisible();

  // One link per person.
  const links = { Anna: "", Ben: "" };
  for (const person of ["Anna", "Ben"] as const) {
    await page.getByRole("button", { name: "Add link" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("Who is it for?").fill(person);
    await dialog.getByRole("button", { name: "Create link" }).click();
    const url = await page.getByRole("textbox", { name: "Addon URL" }).inputValue();
    expect(url).toMatch(/\/adapters\/addon\/ndaddon_[0-9a-f]+\/manifest\.json$/);
    await page.getByRole("button", { name: "Done" }).click();
    links[person] = stack.backend + new URL(url).pathname;
  }
  // The manifest is served by the backend, which the browser never talks to (the front server
  // proxies only /api, /view and /auth/oidc), so the test process asks for it directly. The
  // guard confines the browser, not this fetch.
  expect((await fetch(links.Anna)).status).toBe(200);
  expect((await fetch(links.Ben)).status).toBe(200);

  // A limit is saved, shown, and a past last day ends the link like a revocation.
  await page.getByRole("button", { name: "Edit limits of Ben" }).click();
  const limits = page.getByRole("dialog");
  await limits.getByLabel("Streams at the same time").fill("2");
  await limits.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("2 streams")).toBeVisible();
  await page.getByRole("button", { name: "Edit limits of Anna" }).click();
  await limits.getByLabel("Last day of the link").fill("2020-01-31");
  await limits.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText("Expired", { exact: true })).toBeVisible();
  expect((await fetch(links.Anna)).status).toBe(404);
  expect((await fetch(links.Ben)).status).toBe(200);

  // Revoking Anna ends her link and leaves Ben's.
  await page.getByRole("button", { name: "Revoke Anna" }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText("Revoked", { exact: true })).toBeVisible();
  expect((await fetch(links.Anna)).status).toBe(404);
  expect((await fetch(links.Ben)).status).toBe(200);
});
