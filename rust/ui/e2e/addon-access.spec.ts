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
  const links: Record<string, string> = {};
  for (const person of ["Anna", "Ben"]) {
    await page.getByRole("button", { name: "Add link" }).click();
    const dialog = page.getByRole("dialog");
    await dialog.getByLabel("Who is it for?").fill(person);
    await dialog.getByRole("button", { name: "Create link" }).click();
    const url = await page.getByRole("textbox", { name: "Addon URL" }).inputValue();
    expect(url).toMatch(/\/adapters\/addon\/ndaddon_[0-9a-f]+\/manifest\.json$/);
    await page.getByRole("button", { name: "Done" }).click();
    links[person] = stack.backend + new URL(url).pathname;
  }
  expect((await page.request.get(links.Anna)).status()).toBe(200);
  expect((await page.request.get(links.Ben)).status()).toBe(200);

  // Revoking Anna ends her link and leaves Ben's.
  await page.getByRole("button", { name: "Revoke Anna" }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Revoke" }).click();
  await expect(page.getByText("Revoked", { exact: true })).toBeVisible();
  expect((await page.request.get(links.Anna)).status()).toBe(404);
  expect((await page.request.get(links.Ben)).status()).toBe(200);
});
