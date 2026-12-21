// Browser tests of the admin UI against the real server. The tests are in `e2e/`; their
// rules are at the top of `e2e/fixtures.ts`.
//
//   npm run test:e2e             runs every test (build the UI and the debug server first)
//   npx playwright test <filter> runs without building
//
// Once per Playwright version: `npx playwright install chromium`. No test needs FUSE, a
// Usenet provider or a database server.

import { defineConfig } from "@playwright/test";

const ci = !!process.env.CI;

export default defineConfig({
  testDir: "./e2e",
  fullyParallel: true,
  forbidOnly: ci,
  // One retry in CI tells a flaky test from a broken one. A flaky test still fails the run.
  retries: ci ? 1 : 0,
  failOnFlakyTests: ci,
  // Only a failed test keeps its folder: trace, server.log and database.
  preserveOutput: "failures-only",
  reporter: ci ? [["list"], ["html", { open: "never" }]] : "list",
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
