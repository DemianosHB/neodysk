import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

test("the watchlists page lists sources with their titles and offers a retry", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const counts = { pending: 0, ready: 1, queued: 0, not_found: 1, gave_up: 0, error: 0, skipped: 2 };
  await page.route("**/api/v1/watchlists", (route) =>
    route.fulfill({
      json: {
        watchlists: [
          {
            id: "wl1",
            name: "Evening list",
            kind: "mdblist",
            action: "preflight",
            enabled: true,
            poll_interval_minutes: 30,
            connected: true,
            running: false,
            error: null,
            last_run_ms: Date.now() - 60_000,
            next_run_ms: Date.now() + 600_000,
            counts,
          },
        ],
      },
    }),
  );
  await page.route("**/api/v1/watchlists/wl1/items", (route) =>
    route.fulfill({
      json: {
        items: [
          { key: "imdb:tt1", title: "Film One", media_type: "movie", state: "not_found", detail: "No release yet", attempts: 1, first_seen_ms: Date.now(), last_attempt_ms: null },
        ],
      },
    }),
  );
  await page.goto("/watchlists");
  await expect(page.getByRole("heading", { name: "Watchlists" })).toBeVisible();
  await expect(page.getByText("Evening list")).toBeVisible();
  await page.getByRole("button", { name: "Show titles" }).click();
  await expect(page.getByText("Film One")).toBeVisible();
  await expect(page.getByRole("button", { name: "Try again" })).toBeVisible();
});

test("without a search profile the page says so", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.goto("/watchlists");
  await expect(page.getByText("No search profile yet")).toBeVisible();
});

test("a Plex watchlist that is not connected offers Connect", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const counts = { pending: 0, ready: 0, queued: 0, not_found: 0, gave_up: 0, error: 0, skipped: 0 };
  await page.route("**/api/v1/watchlists", (route) =>
    route.fulfill({
      json: {
        watchlists: [
          { id: "pl", name: "Plex list", kind: "plex", action: "preflight", enabled: true, poll_interval_minutes: 30, connected: false, running: false, error: null, last_run_ms: null, next_run_ms: null, counts },
        ],
      },
    }),
  );
  await page.goto("/watchlists");
  await expect(page.getByText("Plex list")).toBeVisible();
  await expect(page.getByRole("button", { name: "Connect" })).toBeVisible();
});
