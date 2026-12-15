import { defineConfig } from "@playwright/test";

// Makes the screenshots of the docs and the website (`npm run screenshots`). Not part of `test:e2e`.
export default defineConfig({
  testDir: "./screenshots",
  workers: 1,
  timeout: 240_000,
  reporter: "list",
  use: {
    colorScheme: "dark",
    viewport: { width: 1440, height: 900 },
    deviceScaleFactor: 1,
    launchOptions: { executablePath: process.env.CHROMIUM_PATH || undefined },
  },
  projects: [{ name: "chromium", use: { browserName: "chromium" } }],
});
