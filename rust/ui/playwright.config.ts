import { defineConfig } from "@playwright/test";

export default defineConfig({
  testDir: "./e2e",
  fullyParallel: true,
  forbidOnly: !!process.env.CI,
  retries: process.env.CI ? 1 : 0,
  reporter: process.env.CI ? [["list"], ["html", { open: "never" }]] : "list",
  use: {
    trace: "retain-on-failure",
    screenshot: "only-on-failure",
    launchOptions: {
      // A browser that is already installed, when the Playwright download is not wanted.
      executablePath: process.env.CHROMIUM_PATH || undefined,
    },
  },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
});
