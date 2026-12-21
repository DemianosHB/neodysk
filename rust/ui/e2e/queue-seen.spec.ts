import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

// The history and Arr answers are mocked (a fresh server has none); the server, the UI build
// and the sign-in are real. The names are synthetic. Rows are newest first, like the API's.
const row = (id: string, name: string, created_at: number) => ({
  id,
  name,
  status: "completed",
  path: `/content/${id}.mkv`,
  fail_message: null,
  total_bytes: 1_000_000,
  created_at,
  category: "tv",
  download_seconds: 10,
  forwarded: false,
});
let rows: ReturnType<typeof row>[] = [];

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const now = Date.now();
  rows = [row("h2", "synthetic-release-two", now - 60_000), row("h1", "synthetic-release-one", now - 120_000)];
  // One route on the context, so a second tab answers the same way. The marker filter is
  // applied here because the real server would apply it.
  await page.context().route(
    (url) => url.pathname === "/api/v1/history",
    async (route) => {
      const u = new URL(route.request().url());
      const limit = Number(u.searchParams.get("limit") ?? "50");
      const after = u.searchParams.get("finished_after_ms");
      const data = after === null ? rows : rows.filter((r) => r.created_at > Number(after));
      await route.fulfill({ json: data.slice(0, limit) });
    },
  );
});

test("marking as seen hides finished imports, and Undo and Show all bring them back", async ({ page, context }) => {
  await page.goto("/queue");
  await expect(page.getByText("synthetic-release-one")).toBeVisible();
  await expect(page.getByText("synthetic-release-two")).toBeVisible();

  // Mark all as seen: both hide, the quiet box offers Show all, the toast offers Undo.
  await page.getByRole("button", { name: "Mark all as seen" }).click();
  await expect(page.getByText("synthetic-release-one")).toHaveCount(0);
  await expect(page.getByText("No new imports")).toBeVisible();
  const undo = page.getByRole("button", { name: "Undo" });
  await expect(undo).toBeVisible();

  // Undo restores the previous marker (none), so both rows return.
  await undo.click();
  await expect(page.getByText("synthetic-release-one")).toBeVisible();
  await expect(page.getByText("synthetic-release-two")).toBeVisible();

  // Mark again, then a newer import arrives: the hidden line offers Show all.
  await page.getByRole("button", { name: "Mark all as seen" }).click();
  await expect(page.getByText("No new imports")).toBeVisible();
  rows = [row("h3", "synthetic-release-three", Date.now()), ...rows];
  await page.reload();
  await expect(page.getByText("synthetic-release-three")).toBeVisible();
  await expect(page.getByText("synthetic-release-one")).toHaveCount(0);
  const hidden = page.getByText(/hidden in this browser/);
  await expect(hidden).toBeVisible();

  // Show all clears the marker: every row returns and the line goes.
  await page.getByRole("button", { name: "Show all" }).first().click();
  await expect(page.getByText("synthetic-release-one")).toBeVisible();
  await expect(hidden).toHaveCount(0);

  // Another tab follows the marker through the storage event, without a reload.
  const other = await context.newPage();
  await other.goto("/queue");
  await expect(other.getByText("synthetic-release-one")).toBeVisible();
  await other.getByRole("button", { name: "Mark all as seen" }).click();
  await expect(other.getByText("No new imports")).toBeVisible();
  await expect(page.getByText("synthetic-release-one")).toHaveCount(0);
  await other.close();
});

test("the Overview Arr link opens the Queue issues list", async ({ page }) => {
  await page.context().route(
    (url) => url.pathname === "/api/v1/arr/status",
    (route) =>
      route.fulfill({
        json: {
          categories: [],
          instances: [
            {
              id: "a1",
              name: "synthetic-arr",
              queue_issues: [
                {
                  kind: "download",
                  title: "synthetic-arr-release",
                  messages: ["synthetic arr reason that is long enough to wrap onto a second line"],
                },
              ],
              clients: [],
              warnings: [],
            },
          ],
        },
      }),
  );
  await page.goto("/overview");
  const link = page.locator('a[href="/queue#arr-issues"]');
  await expect(link).toBeVisible();
  await link.click();
  await expect(page).toHaveURL(/\/queue#arr-issues$/);
  // The issues list opens on the navigation and the Arr's message shows wrapped, not cut off.
  await expect(page.getByText("synthetic-arr-release")).toBeVisible();
  await expect(page.getByText(/synthetic arr reason/)).toBeVisible();
});
