import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

test("shows what an imported rules document changes before taking it over", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.goto("/settings/profiles");

  await page.getByLabel("Profile name").fill("Shared");
  await page.getByRole("button", { name: "Add profile" }).click();
  await expect(page.getByRole("cell", { name: "Shared", exact: true })).toBeVisible();

  const edit = page.getByRole("button", { name: "Edit Shared" });
  const sheet = page.getByRole("dialog", { name: "Edit Shared" });
  const dialog = page.getByRole("dialog", { name: "Import rules" });
  await edit.click();
  await sheet.getByRole("button", { name: "Import rules" }).click();

  const text = dialog.getByLabel("Rules to import");
  await text.fill('{"kind":"neodysk-search-rules","version":2,"rules":{}}');
  await expect(dialog.getByRole("alert")).toHaveText("This export comes from a newer version of neodysk.");
  await expect(dialog.getByRole("button", { name: "Take over" })).toBeDisabled();

  await text.fill(JSON.stringify({ kind: "neodysk-search-rules", version: 1, name: "Theirs", rules: { maxPerResolution: 3, patterns: [{ name: "Remaster", pattern: "remastered", score: 7 }] } }));
  await expect(dialog.getByText("not set → 3")).toBeVisible();
  await dialog.getByRole("button", { name: "Take over" }).click();
  await expect(sheet.getByLabel("Score of pattern 1")).toHaveValue("7");
  await sheet.getByRole("button", { name: "Save" }).click();
  await expect(sheet).toBeHidden();

  await page.reload();
  await edit.click();
  await expect(sheet.getByRole("textbox", { name: "Pattern 1", exact: true })).toHaveValue("remastered");
  const download = page.waitForEvent("download");
  await sheet.getByRole("button", { name: "Export rules" }).click();
  const exported = JSON.parse(await (await download).createReadStream().then(async (s) => Buffer.concat(await s.toArray()).toString()));
  expect(exported.rules.maxPerResolution).toBe(3);
  expect(Object.keys(exported)).toEqual(["kind", "version", "name", "rules"]);
});
