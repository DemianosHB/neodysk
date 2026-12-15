import { expect, test } from "./fixtures";
import { ADMIN, createAdmin, signIn } from "./helpers";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.getByRole("button", { name: new RegExp(ADMIN.username) }).click();
  await page.getByRole("menuitem", { name: "Sign out" }).click();
  await expect(page.getByRole("button", { name: "Sign in" })).toBeVisible();
});

test("signs in with the admin account and out again", async ({ page }) => {
  await signIn(page);
  await expect(page).toHaveURL(/overview/);
  await page.getByRole("button", { name: new RegExp(ADMIN.username) }).click();
  await page.getByRole("menuitem", { name: "Sign out" }).click();
  await expect(page.getByRole("button", { name: "Sign in" })).toBeVisible();
});

test("a wrong password is refused and the right one still works", async ({ page }) => {
  await signIn(page, "not the password");
  await expect(page.getByText("Wrong username or password.")).toBeVisible();
  await signIn(page);
  await expect(page).toHaveURL(/overview/);
});

test("repeated wrong passwords lock sign-in for a while", async ({ page }) => {
  for (let i = 0; i < 5; i++) await signIn(page, `wrong ${i}`);
  await signIn(page);
  await expect(page.getByText(/too many failed sign-in attempts/i)).toBeVisible();
  await expect(page.getByRole("button", { name: "Sign in" })).toBeVisible();
});
