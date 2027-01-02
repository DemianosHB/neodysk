import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

test("keeps the name patterns and minimum score of a search profile", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.goto("/settings/profiles");

  await page.getByLabel("Profile name").fill("Scored");
  await page.getByRole("button", { name: "Add profile" }).click();
  await expect(page.getByRole("cell", { name: "Scored", exact: true })).toBeVisible();

  const edit = page.getByRole("button", { name: "Edit Scored" });
  const sheet = page.getByRole("dialog");
  await edit.click();
  await sheet.getByRole("button", { name: "Add pattern" }).click();
  await sheet.getByLabel("Name of pattern 1").fill("Remaster");
  await sheet.getByRole("textbox", { name: "Pattern 1", exact: true }).fill("remastered(?=x)");
  await sheet.getByLabel("Score of pattern 1").pressSequentially("-25");
  await sheet.getByLabel("Minimum score").pressSequentially("5");

  // A look-around pattern is refused, and what was typed stays.
  await sheet.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText(/pattern 1:.*look-around/s)).toBeVisible();
  await sheet.getByRole("textbox", { name: "Pattern 1", exact: true }).fill("remastered");
  await sheet.getByRole("button", { name: "Save" }).click();
  await expect(sheet).toBeHidden();

  await page.reload();
  await edit.click();
  await expect(sheet.getByRole("textbox", { name: "Pattern 1", exact: true })).toHaveValue("remastered");
  await expect(sheet.getByLabel("Score of pattern 1")).toHaveValue("-25");
  await expect(sheet.getByLabel("Minimum score")).toHaveValue("5");
});
