import { createHmac } from "node:crypto";
import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { ADMIN, createAdmin, signIn } from "./helpers";

const BASE32 = "ABCDEFGHIJKLMNOPQRSTUVWXYZ234567";

/** The RFC 6238 code (SHA-1, 6 digits, 30 s) for a base32 secret, `offset` steps from now. */
function totp(secret: string, offset = 0): string {
  let bits = "";
  for (const c of secret.toUpperCase()) bits += BASE32.indexOf(c).toString(2).padStart(5, "0");
  const key = Buffer.from((bits.match(/.{8}/g) ?? []).map((b) => parseInt(b, 2)));
  const counter = Buffer.alloc(8);
  counter.writeBigUInt64BE(BigInt(Math.floor(Date.now() / 30_000) + offset));
  const mac = createHmac("sha1", key).update(counter).digest();
  const at = mac[19] & 0x0f;
  const word = ((mac[at] & 0x7f) << 24) | (mac[at + 1] << 16) | (mac[at + 2] << 8) | mac[at + 3];
  return String(word % 1_000_000).padStart(6, "0");
}

/** The account menu, which only a signed-in page has. */
const account = (page: Page) => page.getByRole("button", { name: `${ADMIN.username}, theme and language` });

async function signOut(page: Page) {
  await account(page).click();
  await page.getByRole("menuitem", { name: "Sign out" }).click();
  await expect(page.getByRole("button", { name: "Sign in" })).toBeVisible();
}

test("turns on two-factor sign-in, then needs a code, and a recovery code works once", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);

  // Enrollment: QR code and key, a wrong code is refused, the right one shows recovery codes.
  await page.goto("/settings/access");
  await page.getByRole("button", { name: "Turn on two-factor sign-in" }).click();
  const dialog = page.getByRole("dialog");
  await expect(dialog.getByRole("img", { name: "QR code for your authenticator app" })).toBeVisible();
  const secret = (await dialog.locator("code").innerText()).trim();
  await dialog.getByLabel("Code", { exact: true }).fill("000000");
  await dialog.getByRole("button", { name: "Turn on", exact: true }).click();
  await expect(dialog.getByText(/wrong or used code/i)).toBeVisible();
  await dialog.getByLabel("Code", { exact: true }).fill(totp(secret));
  await dialog.getByRole("button", { name: "Turn on", exact: true }).click();
  await expect(dialog.getByRole("heading", { name: "Recovery codes" })).toBeVisible();
  const recovery = await dialog.getByRole("list", { name: "Recovery codes" }).getByRole("listitem").allInnerTexts();
  expect(recovery).toHaveLength(10);
  await dialog.getByRole("button", { name: "I saved them" }).click();
  await expect(page.getByText("On. 10 recovery codes left.")).toBeVisible();
  await signOut(page);

  // Sign-in now has a second step; a wrong code stays on it.
  await signIn(page);
  await expect(page.getByText("Enter the code from your authenticator app.")).toBeVisible();
  await page.getByLabel("Code", { exact: true }).fill("000000");
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(page.getByText(/Wrong or already used code/)).toBeVisible();
  // The next step is inside the skew window, and the enrollment code is used up.
  await page.getByLabel("Code", { exact: true }).fill(totp(secret, 1));
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(account(page)).toBeVisible();
  await signOut(page);

  // A recovery code signs in once.
  await signIn(page);
  await page.getByLabel("Code", { exact: true }).fill(recovery[0]);
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(account(page)).toBeVisible();
  await signOut(page);
  await signIn(page);
  await page.getByLabel("Code", { exact: true }).fill(recovery[0]);
  await page.getByRole("button", { name: "Verify" }).click();
  await expect(page.getByText(/Wrong or already used code/)).toBeVisible();
});
