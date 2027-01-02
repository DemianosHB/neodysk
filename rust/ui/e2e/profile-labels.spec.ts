import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

test("previews stream label templates and refuses an unknown placeholder", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.goto("/settings/profiles");

  await page.getByLabel("Profile name").fill("Labels");
  await page.getByRole("button", { name: "Add profile" }).click();
  await expect(page.getByRole("cell", { name: "Labels", exact: true })).toBeVisible();

  const edit = page.getByRole("button", { name: "Edit Labels" });
  const sheet = page.getByRole("dialog");
  await edit.click();
  const name = sheet.getByLabel("Stream name");
  await name.fill("{indexer} {nope}");
  await expect(sheet.getByText("players such as AIOStreams")).toBeVisible();
  await sheet.getByRole("button", { name: "Save" }).click();
  await expect(page.getByText(/unknown placeholder/)).toBeVisible();

  await name.fill("{resolution} · {indexer}");
  await expect(sheet.getByText("players such as AIOStreams")).toBeHidden();
  await expect(sheet.getByRole("group", { name: "Preview with an invented release" })).toContainText("2160p · Indexer");
  await sheet.getByRole("button", { name: "Save" }).click();
  await expect(sheet).toBeHidden();

  await page.reload();
  await edit.click();
  await expect(name).toHaveValue("{resolution} · {indexer}");
});
