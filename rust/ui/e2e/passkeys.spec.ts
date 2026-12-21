import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { ADMIN, createAdmin } from "./helpers";

/** A passkey needs a host name and a secure context; `localhost` is both, `127.0.0.1` is neither. */
const viaLocalhost = (url: string) => url.replace("127.0.0.1", "localhost");

/** A virtual authenticator that holds a verified user, so no prompt ever appears. */
async function authenticator(page: Page) {
  const cdp = await page.context().newCDPSession(page);
  await cdp.send("WebAuthn.enable");
  await cdp.send("WebAuthn.addVirtualAuthenticator", {
    options: {
      protocol: "ctap2",
      transport: "internal",
      hasResidentKey: true,
      hasUserVerification: true,
      isUserVerified: true,
      automaticPresenceSimulation: true,
    },
  });
}

const account = (page: Page) => page.getByRole("button", { name: `${ADMIN.username}, theme and language` });

/**
 * Signs in with a passkey. After a sign-out the gate swaps the page for the sign-in form on
 * every auth answer, and a swap remounts the form and clears the field, so the fill is
 * retried until it sticks: the button stays disabled while the name is empty.
 */
async function usePasskey(page: Page, username: string): Promise<void> {
  await expect(async () => {
    await page.getByLabel("Username").fill(username);
    await expect(page.getByRole("button", { name: "Use a passkey" })).toBeEnabled();
  }).toPass({ timeout: 15_000 });
  await page.getByRole("button", { name: "Use a passkey" }).click();
}

test("adds a passkey, signs in with it instead of a password, and removing it ends the sessions", async ({ page, stack }) => {
  await authenticator(page);
  const origin = viaLocalhost(stack.url);
  await page.goto(origin);
  await page.getByLabel("Username").fill(ADMIN.username);
  await page.getByLabel("Password", { exact: true }).fill(ADMIN.password);
  await page.getByLabel("Confirm password").fill(ADMIN.password);
  await page.getByRole("button", { name: "Create account" }).click();
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);

  await page.goto(`${origin}/settings/access`);
  await page.getByRole("button", { name: "Add a passkey" }).click();
  const dialog = page.getByRole("dialog");
  await dialog.getByLabel("Name").fill("Test key");
  // The password is asked for again: a stolen session cannot add a way back in.
  await dialog.getByLabel("Current password").fill("wrong password");
  await dialog.getByRole("button", { name: "Create passkey" }).click();
  await expect(dialog.getByText(/wrong username or password/i)).toBeVisible();
  await dialog.getByLabel("Current password").fill(ADMIN.password);
  await dialog.getByRole("button", { name: "Create passkey" }).click();
  await expect(page.getByRole("list", { name: "Passkeys" }).getByText("Test key")).toBeVisible();

  // Sign out, then sign in with the passkey alone.
  await account(page).click();
  await page.getByRole("menuitem", { name: "Sign out" }).click();
  await usePasskey(page, ADMIN.username);
  await expect(account(page)).toBeVisible();

  // Removing it works, and a sign-in with a passkey then fails.
  await page.goto(`${origin}/settings/access`);
  await page.getByRole("button", { name: "Remove Test key" }).click();
  await page.getByRole("alertdialog").getByRole("button", { name: "Remove" }).click();
  await expect(page.getByRole("list", { name: "Passkeys" })).toHaveCount(0);
  await account(page).click();
  await page.getByRole("menuitem", { name: "Sign out" }).click();
  await usePasskey(page, ADMIN.username);
  await expect(page.getByText("The passkey was not accepted.")).toBeVisible();
});

test("passkeys are not offered on an address that is not secure", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.goto("/settings/access");
  // 127.0.0.1 over http is a secure context, but an IP address cannot be a relying party.
  await expect(page.getByRole("button", { name: "Add a passkey" })).toBeDisabled();
  await expect(page.getByText(/need a host name, not an IP address/)).toBeVisible();
});
