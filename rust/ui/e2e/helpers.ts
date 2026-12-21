import type { Page } from "@playwright/test";
import { api } from "./guard";

export const ADMIN = { username: "admin", password: "correct horse battery" };

/** Creates the admin account on a fresh server; the first-run wizard opens afterwards. */
export async function createAdmin(page: Page): Promise<void> {
  await page.goto("/");
  await page.getByLabel("Username").fill(ADMIN.username);
  await page.getByLabel("Password", { exact: true }).fill(ADMIN.password);
  await page.getByLabel("Confirm password").fill(ADMIN.password);
  await page.getByRole("button", { name: "Create account" }).click();
}

export async function signIn(page: Page, password = ADMIN.password): Promise<void> {
  await page.getByLabel("Username").fill(ADMIN.username);
  await page.getByLabel("Password").fill(password);
  await page.getByRole("button", { name: "Sign in" }).click();
}

/** The settings the server holds right now, read with the page's own session. */
export async function serverSettings(page: Page): Promise<Record<string, any>> {
  const answer = await api(page).get("/api/v1/settings");
  return answer.json<{ settings: Record<string, any> }>().settings;
}
