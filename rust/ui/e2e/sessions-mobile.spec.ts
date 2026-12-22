import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

// Like sessions.spec.ts, the session endpoints this page renders are answered here, because a read
// session needs a real player. The server, the UI build and the sign-in are real. The names are synthetic.
const NOW = Date.now();
const FILE = `Synthetic.Release.${"Segment.".repeat(14)}2026.1080p-GRP`;
const PATH = `/content/movies/${FILE}/${FILE}.mkv`;
const UA = `Mozilla/5.0 (Linux; Android 14; Synthetic Device) AppleWebKit/537.36 ${"(KHTML, like Gecko) ".repeat(5)}Chrome/130.0 Mobile Safari/537.36 · 192.0.2.10`;

const session = (id: number, o: Record<string, unknown>) => ({
  id,
  item_id: `item-${id}`,
  path: PATH,
  delivery: "webdav",
  client: UA,
  opened_at: NOW - 600_000 + id * 10_000,
  closed_at: NOW - 500_000 + id * 10_000,
  size: 5_000_000_000,
  served: 2_000_000_000,
  position: 1_000_000_000,
  traced: false,
  player: "player-synthetic-id",
  first_byte_ms: 80,
  stalls: 0,
  stall_ms: 0,
  seeks: 3,
  short: false,
  handle: null,
  pending: [],
  summary: null,
  ...o,
});

// Newest first. One playback: an open read, a finished read and a probe. Another path: a probe alone.
const all = [
  session(3, { opened_at: NOW - 400_000, closed_at: null, stalls: 2, stall_ms: 1500 }),
  session(2, {}),
  session(1, { short: true, served: 400_000, opened_at: NOW - 620_000, closed_at: NOW - 619_000, client: "okhttp/5.3.2 · 192.0.2.10" }),
  session(4, { path: "/content/movies/Synthetic.Other.2026-GRP/other.mkv", short: true, served: 300_000, closed_at: NOW - 3_000_000, opened_at: NOW - 3_001_000, client: "okhttp/5.3.2 · 192.0.2.10" }),
];

// A phone: touch input, a 360px screen.
test.use({ hasTouch: true });

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route(
    (url) => /^\/api\/v1\/sessions(\/\d+)?$/.test(url.pathname),
    (route) => {
      const id = /\/(\d+)$/.exec(new URL(route.request().url()).pathname)?.[1];
      return route.fulfill({ json: id ? all.find((s) => s.id === Number(id)) : all });
    },
  );
  await page.setViewportSize({ width: 360, height: 800 });
});

const sideways = (page: import("@playwright/test").Page) =>
  page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth);

test("a playback is one card, its probes are folded away, every row has a details button, and the whole client is in the details", async ({ page }) => {
  await page.goto("/system#sessions");
  const sessions = page.locator("section#sessions");
  const cards = sessions.locator("ul.divide-y > li").filter({ visible: true });
  await expect(cards).toHaveCount(2);
  const card = cards.first();
  await expect(card).toContainText("2 opens");
  await expect(card).toContainText(/1 probe/);
  await expect(card.getByRole("button", { name: "Details" })).toHaveCount(2);
  const probes = card.getByRole("button", { name: "1 probe" });
  await expect(probes).toHaveAttribute("aria-expanded", "false");
  await probes.tap();
  await expect(card.getByRole("button", { name: "Details" })).toHaveCount(3);
  // The raw user agent is not the card's main text: one clamped line, the whole string in the details.
  const details = card.getByRole("button", { name: "Details" }).first();
  await details.focus();
  await page.keyboard.press("Enter");
  await expect(details).toHaveAttribute("aria-expanded", "true");
  const region = page.locator(`[id="${await details.getAttribute("aria-controls")}"]`);
  await expect(region).toContainText(UA);
  await expect(region).toContainText(PATH);
  await expect(region).toContainText("player-synthetic-id");
  expect(await sideways(page)).toBe(true);
  await page.keyboard.press("Enter");
  await expect(details).toHaveAttribute("aria-expanded", "false");
});

test("the probe explanation opens by tap on a phone", async ({ page }) => {
  await page.goto("/system#sessions");
  const tip = page.locator("section#sessions").getByRole("button", { name: "What is a probe?" }).filter({ visible: true }).first();
  await tip.tap();
  await expect(page.getByText("A short read of less than 10 MB or 1 % of the file.")).toBeVisible();
});

test("/system#sessions scrolls to the section and focuses it on a direct load", async ({ page }) => {
  await page.goto("/system#sessions");
  const section = page.locator("section#sessions");
  await expect(section).toBeFocused();
  await expect.poll(async () => (await section.boundingBox())!.y).toBeLessThan(200);
  expect(await sideways(page)).toBe(true);
});

test("the Overview link opens System at the Sessions section", async ({ page }) => {
  await page.goto("/overview");
  await page.getByRole("link", { name: "All sessions" }).click();
  await expect(page).toHaveURL(/\/system#sessions$/);
  const section = page.locator("section#sessions");
  await expect(section).toBeFocused();
  await expect.poll(async () => (await section.boundingBox())!.y).toBeLessThan(200);
});
