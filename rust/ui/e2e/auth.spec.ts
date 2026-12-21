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

test("repeated wrong passwords lock sign-in with a countdown", async ({ page }) => {
  for (let i = 0; i < 5; i++) await signIn(page, `wrong ${i}`);
  await signIn(page);
  // The lockout counts down and keeps Sign in disabled until it ends. The message exists
  // twice (the ticking span and the sr-only first value), so take the visible one.
  const countdown = page.getByText(/Too many sign-in attempts\. Try again in \d+ s\./).first();
  await expect(countdown).toBeVisible();
  await expect(page.getByRole("button", { name: "Sign in" })).toBeDisabled();
  const first = await countdown.textContent();
  await expect
    .poll(async () => (await countdown.textContent()) !== first, { timeout: 5_000 })
    .toBe(true);
});

test("a user account has no Settings page", async ({ page }) => {
  await signIn(page);
  await expect(page.getByRole("button", { name: new RegExp(ADMIN.username) })).toBeVisible();
  const family = { username: "family", password: "family password" };
  const created = await page.request.post("/api/v1/auth/users", { data: { ...family, role: "user" } });
  expect(created.status()).toBe(204);
  await page.getByRole("button", { name: new RegExp(ADMIN.username) }).click();
  await page.getByRole("menuitem", { name: "Sign out" }).click();
  await page.getByLabel("Username").fill(family.username);
  await page.getByLabel("Password").fill(family.password);
  await page.getByRole("button", { name: "Sign in" }).click();
  await expect(page.getByRole("button", { name: new RegExp(family.username) })).toBeVisible();
  await expect(page.getByRole("link", { name: "Queue" }).first()).toBeVisible();
  await expect(page.getByRole("link", { name: "Settings" })).toHaveCount(0);
  // The address leads back home, and the server refuses the write.
  await page.goto("/settings");
  await expect(page).toHaveURL(/overview/);
  const refused = await page.request.put("/api/v1/settings", { data: {} });
  expect(refused.status()).toBe(403);
});
