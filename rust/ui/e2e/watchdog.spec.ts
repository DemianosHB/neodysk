import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

// Watchdog rows only exist after a real play, which needs an indexer and a provider. As in the
// sessions test, the one endpoint this page renders is answered here; the server, the UI build and
// the sign-in are real. The titles are synthetic.
const NOW = Math.floor(Date.now() / 1000);
const REQUESTED = `Synthetic.Requested.Release.${"Segment.".repeat(14)}2026.1080p-GRP`;
const REASON = `pre-verify failed: ${"article missing on every provider; ".repeat(8)}giving up`;
let polls = 0;
// The card list and the table are both in the page; CSS shows one of them.
const visible = { visible: true };

const attempt = (attemptId: number, clickId: string, at: number, o: Record<string, unknown>) => ({
  attemptId,
  clickId,
  attemptedAtUnix: at,
  contentType: "movie",
  requestedTitle: REQUESTED,
  candidateTitle: `Synthetic.Candidate.${attemptId}`,
  indexerName: "Indexer A",
  size: 4_200_000_000,
  rankIndex: 0,
  outcome: "PreVerifyDead",
  failReason: null,
  durationMs: 1200,
  isWinner: false,
  providerHost: null,
  providerNickname: null,
  clientLabel: null,
  ...o,
});

// Newest first, as the server sends them. Click "a": two failed candidates, the winner last.
// Click "b": a clean stream. Click "c": a failure and no winner.
const entries = () => [
  attempt(6, "c", NOW - 60, { requestedTitle: "Synthetic.Other.Release-GRP", candidateTitle: "Synthetic.Candidate.6", outcome: "BudgetTimeout", failReason: "out of time" }),
  attempt(5, "b", NOW - 120, { requestedTitle: "Synthetic.Clean.Release-GRP", candidateTitle: "Synthetic.Candidate.5", outcome: "Streamed", isWinner: true }),
  attempt(3, "a", NOW - 180, { candidateTitle: "Synthetic.Candidate.3", outcome: "Streamed", isWinner: true }),
  attempt(2, "a", NOW - 240, { candidateTitle: "Synthetic.Candidate.2", outcome: "PreVerifyTimeout", failReason: "timed out" }),
  attempt(1, "a", NOW - 300, { candidateTitle: "Synthetic.Candidate.1", outcome: "PreVerifyDead", failReason: REASON }),
];

test.beforeEach(async ({ page }) => {
  polls = 0;
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route(
    (url) => url.pathname === "/api/get-watchdog-entries",
    (route) => {
      polls += 1;
      return route.fulfill({ json: { status: true, entries: entries() } });
    },
  );
});

test("attempts of one click are grouped, in order, with the winner marked, and nothing scrolls sideways at 360px", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/watchdog");

  // The legend comes before the list.
  await expect(page.getByText("This does not prove that anything was played.")).toBeVisible();
  const groups = page.locator("main li", { hasText: "Synthetic.Requested.Release" }).first();
  await expect(groups).toContainText("3 attempts, 2 failed");
  await expect(groups).toContainText("Winner selected");
  const attempts = groups.getByRole("listitem");
  await expect(attempts).toHaveCount(3);
  await expect(attempts.nth(0)).toContainText("Attempt 1");
  await expect(attempts.nth(2)).toContainText("Attempt 3");
  await expect(attempts.nth(2)).toContainText("winner");
  await expect(attempts.nth(0)).not.toContainText("winner");
  // The full failure reason is on the page without hover.
  await expect(attempts.nth(0)).toContainText("giving up");
  await expect(page.getByText("No winner").filter(visible)).toBeVisible();

  const width = await page.evaluate(() => [document.documentElement.scrollWidth, document.documentElement.clientWidth]);
  expect(width[0]).toBeLessThanOrEqual(width[1]!);
});

test("Only failures hides the clean click, keeps a mixed click whole, and turns off again", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/watchdog");
  await expect(page.getByText("Synthetic.Clean.Release-GRP").filter(visible)).toBeVisible();

  const filter = page.getByRole("switch", { name: "Only failures" });
  await filter.focus();
  await page.keyboard.press("Space");
  await expect(filter).toBeChecked();
  await expect(page.getByText("Synthetic.Clean.Release-GRP").filter(visible)).toBeHidden();
  // The click with a failure keeps all three attempts, the winner too.
  await expect(page.getByText("Attempt 3")).toBeVisible();
  await expect(page.getByText("No winner").filter(visible)).toBeVisible();

  await page.keyboard.press("Space");
  await expect(filter).not.toBeChecked();
  await expect(page.getByText("Synthetic.Clean.Release-GRP").filter(visible)).toBeVisible();
});

test("Pause stops the automatic refresh and Resume loads at once, by keyboard", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  await page.goto("/watchdog");
  await expect(page.getByRole("status")).toHaveText("Refreshing automatically");

  const pause = page.getByRole("button", { name: "Pause refresh" });
  await pause.focus();
  await page.keyboard.press("Enter");
  await expect(pause).toHaveAttribute("aria-pressed", "true");
  await expect(page.getByRole("status")).toHaveText("Refresh paused");
  // Longer than one refresh period: no request goes out while paused.
  const before = polls;
  await page.waitForTimeout(6_000);
  expect(polls).toBe(before);

  await page.keyboard.press("Enter");
  await expect(pause).toHaveAttribute("aria-pressed", "false");
  await expect(page.getByRole("status")).toHaveText("Refreshing automatically");
  await expect.poll(() => polls).toBeGreaterThan(before);
});

test("the table at 1280px shows a header row per click and the attempts in order", async ({ page }) => {
  await page.setViewportSize({ width: 1280, height: 900 });
  await page.goto("/watchdog");
  const rows = page.getByRole("table").getByRole("row");
  await expect(rows.filter({ hasText: "3 attempts, 2 failed" })).toHaveCount(1);
  await expect(rows.filter({ hasText: "Synthetic.Candidate.3" }).getByText("winner")).toBeVisible();
  const details = rows.filter({ hasText: "Synthetic.Candidate.1" }).getByRole("button", { name: "Details" });
  await details.focus();
  await page.keyboard.press("Enter");
  await expect(details).toHaveAttribute("aria-expanded", "true");
  // The button names the row it opens, and that row holds the whole reason.
  const region = page.locator(`[id="${await details.getAttribute("aria-controls")}"]`);
  await expect(region).toBeVisible();
  await expect(region).toContainText("giving up");
});
