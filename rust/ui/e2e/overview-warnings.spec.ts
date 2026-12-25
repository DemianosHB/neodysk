import { expect, test } from "./fixtures";
import { api } from "./guard";
import { createAdmin } from "./helpers";
import { msg } from "./messages";

// Only the two endpoints that make the warnings appear are answered here; the server, the UI build and the
// sign-in are real. The names are synthetic.
const LONG = `synthetic-arr-${"instance-".repeat(14)}end`;
const STAR_KEY = "infinidysk.dismissed-github-star-notice";

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.setViewportSize({ width: 360, height: 800 });
});

async function warn(page: import("@playwright/test").Page) {
  await page.route(
    (url) => url.pathname === "/api/v1/health/summary",
    (route) =>
      route.fulfill({
        json: {
          states: [{ state: "action_needed", files: 3 }],
          adhoc: { open: 0, recent: 0, reads: [], served_bytes: 0, stall_ms: 0, stalled: 0 },
        },
      }),
  );
  await page.route(
    (url) => url.pathname === "/api/v1/arr/status",
    (route) =>
      route.fulfill({
        json: {
          categories: [],
          instances: [
            { name: LONG, queue_issues: [{ kind: "partial_queue", read: 10, total: 500 }], clients: [], warnings: [] },
            { name: "Other", queue_issues: [{ kind: "download", title: "x", messages: [] }], clients: [], warnings: [] },
          ],
        },
      }),
  );
}

/** The install has imported or played something, so it is in use. */
async function inUse(page: import("@playwright/test").Page) {
  await page.route(
    (url) => url.pathname === "/api/v1/settings/checklist",
    (route) => route.fulfill({ json: { used: true, imported: true, items: [] } }),
  );
}

const sideways = (page: import("@playwright/test").Page) =>
  page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);

test("warnings come before the star notice, and dismissing the notice persists and leaves them", async ({ page }) => {
  await page.evaluate((k) => localStorage.removeItem(k), STAR_KEY);
  await warn(page);
  await inUse(page);
  await page.reload();
  const warnings = page.locator("section[aria-labelledby=attention]");
  const star = page.getByText("Enjoying neodysk?");
  await expect(warnings).toBeVisible();
  await expect(star).toBeVisible();
  const [w, s] = [await warnings.boundingBox(), await star.boundingBox()];
  expect(w!.y).toBeLessThan(s!.y);
  expect(await sideways(page)).toBe(true);
  await page.getByRole("button", { name: "Dismiss GitHub star notice" }).click();
  await expect(star).toHaveCount(0);
  await expect(warnings).toBeVisible();
  await page.reload();
  await expect(warnings).toBeVisible();
  await expect(star).toHaveCount(0);
});

test("without warnings the star notice is still shown", async ({ page }) => {
  await page.evaluate((k) => localStorage.removeItem(k), STAR_KEY);
  await inUse(page);
  await page.reload();
  await expect(page.getByText("Enjoying neodysk?")).toBeVisible();
  await expect(page.locator("section[aria-labelledby=attention]")).toHaveCount(0);
});

test("links go to Watchdog, Sessions and the Health attention section", async ({ page }) => {
  await warn(page);
  await page.route(
    (url) => url.pathname === "/api/v1/health/action-needed",
    (route) =>
      route.fulfill({
        json: {
          total: 1,
          in_progress: 0,
          files: [
            { item_id: "i1", name: "Synthetic.Release.2026-GRP", path: "/content/movies/a/file.mkv", added: 1_700_000_000_000, size_bytes: 1, category: "movies", latest: null, reason: null, requested: null },
          ],
        },
      }),
  );
  await page.reload();
  const nav = page.getByRole("navigation", { name: "Diagnose playback:" });
  await expect(nav.getByRole("link", { name: "Watchdog" })).toHaveAttribute("href", "/watchdog");
  await expect(nav.getByRole("link", { name: "Sessions" })).toHaveAttribute("href", "/system#sessions");
  await page.getByRole("link", { name: /files? need/i }).first().click();
  await page.waitForURL(/\/health#health-attention$/);
  await expect(page.locator("section#health-attention")).toBeFocused();
  await page.goBack();
  await nav.getByRole("link", { name: "Sessions" }).click();
  await page.waitForURL(/\/system#sessions$/);
  await expect(page.locator("section#sessions")).toBeFocused();
});

test("a fresh install shows the next steps and asks for no star", async ({ page }) => {
  await page.evaluate((k) => localStorage.removeItem(k), STAR_KEY);
  await page.reload();
  const card = page.getByRole("region", { name: "Get started" });
  await expect(card.getByRole("link", { name: "Add a Usenet provider" })).toHaveAttribute("href", "/settings/providers");
  await expect(card.getByRole("link", { name: "Connect Sonarr or Radarr" })).toHaveAttribute("href", "/settings/arr");
  await expect(card.getByRole("link", { name: "Add an indexer" })).toHaveAttribute("href", "/settings/indexers");
  await expect(page.getByText("Charts appear here once something has been imported or played.")).toBeVisible();
  await expect(page.getByText("Enjoying neodysk?")).toHaveCount(0);
  expect(await sideways(page)).toBe(true);
});

test("a hidden getting-started card stays hidden", async ({ page }) => {
  const card = page.getByRole("region", { name: "Get started" });
  await card.getByRole("button", { name: "Hide" }).click();
  await expect(card).toHaveCount(0);
  await page.reload();
  await expect(page.getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
  await expect(card).toHaveCount(0);
});

test("an install that is in use never sees the getting-started card", async ({ page }) => {
  await inUse(page);
  await page.reload();
  await expect(page.getByText("Enjoying neodysk?")).toBeVisible();
  await expect(page.getByRole("region", { name: "Get started" })).toHaveCount(0);
});

test("an unreachable provider is named once, with its reason and a link", async ({ page }) => {
  const id = "00000000-0000-4000-8000-000000000001";
  await page.route(
    (url) => url.pathname === "/api/v1/settings/recommendations",
    (route) =>
      route.fulfill({
        json: [
          {
            id: "setup.provider_reachable",
            key: `setup.provider_reachable:${id}`,
            satisfied: false,
            ignored: false,
            params: { name: "Alpha", error: "connection refused" },
          },
        ],
      }),
  );
  // The same provider's circuit breaker is open too.
  const live = (await api(page).get("/api/v1/live")).json();
  await page.route(
    (url) => url.pathname === "/api/v1/live",
    (route) => route.fulfill({ json: { ...live, providers: [{ key: id, name: "Alpha", priority: 0, live: 0, busy: 0, active: 0, max_connections: 1, open_for_ms: 5000, bps: 0, requests: 0, failures: 0 }] } }),
  );
  await page.route((url) => url.pathname === "/api/v1/events", (route) => route.abort());
  await page.reload();
  const attention = page.locator("section[aria-labelledby=attention]");
  await expect(attention.getByRole("link")).toHaveCount(1);
  await expect(attention.getByRole("link")).toHaveText(/Alpha cannot be reached: connection refused/);
  await expect(attention.getByRole("link")).toHaveAttribute("href", "/settings/providers");
});

test("a playback without an import shows no star request", async ({ page }) => {
  await page.evaluate((k) => localStorage.removeItem(k), STAR_KEY);
  await page.route(
    (url) => url.pathname === "/api/v1/settings/checklist",
    (route) => route.fulfill({ json: { used: true, imported: false, items: [] } }),
  );
  await page.reload();
  await expect(page.getByRole("heading", { name: "Overview", level: 1 })).toBeVisible();
  await expect(page.getByRole("heading", { name: "History" })).toBeVisible();
  await expect(page.getByText("Enjoying neodysk?")).toHaveCount(0);
});

test("indexer use is shown before anything was imported or played", async ({ page }) => {
  const history = (await api(page).get("/api/v1/overview?window=24h")).json();
  await page.route(
    (url) => url.pathname === "/api/v1/overview",
    (route) => route.fulfill({ json: { ...history, indexers: [{ name: "Alpha", completed: 0, failed: 1, success_rate: 0, avg_seconds: 0, bytes_completed: 0, direct_plays: 0 }] } }),
  );
  await page.reload();
  await expect(page.getByRole("heading", { name: "Indexers" })).toBeVisible();
});

for (const language of ["en", "de", "fr"]) {
  test(`an indexer that only served direct plays shows them on a phone in ${language}`, async ({ page }) => {
    const history = (await api(page).get("/api/v1/overview?window=24h")).json();
    await page.route(
      (url) => url.pathname === "/api/v1/overview",
      (route) =>
        route.fulfill({
          json: {
            ...history,
            indexers: [{ name: "Alpha", completed: 0, failed: 0, success_rate: 0, avg_seconds: 0, bytes_completed: 0, direct_plays: 1234 }],
          },
        }),
    );
    await page.addInitScript((lng) => localStorage.setItem("language", lng), language);
    await page.reload();
    const row = page.getByRole("row", { name: /Alpha/ });
    await row.scrollIntoViewIfNeeded();
    // The name is still readable next to the columns, and the count is on the screen.
    await expect(row.getByText("Alpha")).toBeInViewport({ ratio: 1 });
    expect((await row.getByText("Alpha").boundingBox())!.width).toBeGreaterThan(40);
    await expect(row.getByRole("cell", { name: /^1\D?234$/ })).toBeInViewport({ ratio: 1 });
    // German and French need a scroll inside the table for this one; English fits without.
    if (language === "en") {
      await expect(page.getByRole("columnheader", { name: msg("overview.indexers.column.failed") })).toBeInViewport({ ratio: 1 });
    }
    expect(await sideways(page)).toBe(true);
  });
}

test("nobody is asked to choose between two ways that are both set up", async ({ page }) => {
  const step = (id: string, path: "arr" | "streaming") => ({ id, done: true, path, section: null });
  await page.route(
    (url) => url.pathname === "/api/v1/settings/checklist",
    (route) =>
      route.fulfill({
        json: { used: false, imported: false, items: [step("setup.arr_connected", "arr"), step("setup.indexer_configured", "streaming")] },
      }),
  );
  await page.reload();
  const card = page.getByRole("region", { name: "Get started" });
  await expect(card).toBeVisible();
  await expect(card.getByText(msg("overview.start.choose"))).toHaveCount(0);
});
