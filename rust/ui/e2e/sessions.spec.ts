import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

const NOW = Date.now();
// The card list (phones) and the table (from 1280px) are both in the page; CSS shows one of them.
const visible = (l: import("@playwright/test").Locator) => l.filter({ visible: true });
const session = (id: number) => ({
  id,
  item_id: `item-${id}`,
  path: `/content/movies/film-${String(id).padStart(2, "0")}.mkv`,
  delivery: "webdav",
  client: `player-${id}`,
  opened_at: NOW - id * 600_000,
  closed_at: NOW - id * 600_000 + 300_000,
  size: 5_000_000_000,
  served: 2_000_000_000,
  position: 0,
  traced: false,
  player: null,
  first_byte_ms: 80,
  stalls: 0,
  stall_ms: 0,
  seeks: 0,
  short: false,
  handle: null,
  pending: [],
  summary: null,
});

test("the sessions table shows ten sessions per page", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const all = Array.from({ length: 25 }, (_, i) => session(i + 1));
  await page.route("**/api/v1/sessions", (route) => route.fulfill({ json: all }));
  await page.goto("/system");

  const rows = page.locator("section", { hasText: "film-01.mkv" }).getByRole("row");
  // Header row plus ten sessions.
  await expect(rows).toHaveCount(11);
  await expect(visible(page.getByText("film-10.mkv"))).toBeVisible();
  await expect(visible(page.getByText("film-11.mkv"))).toBeHidden();

  await page.getByRole("button", { name: "Next" }).click();
  await expect(visible(page.getByText("film-11.mkv"))).toBeVisible();
  await expect(visible(page.getByText("film-01.mkv"))).toBeHidden();
  await page.getByRole("button", { name: "Next" }).click();
  await expect(visible(page.getByText("film-25.mkv"))).toBeVisible();
  await expect(page.getByRole("button", { name: "Next" })).toBeDisabled();
});

test("probes show only after their playback is expanded", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const read = session(1);
  const probe = { ...session(2), path: read.path, opened_at: read.opened_at - 1_000, closed_at: read.opened_at, short: true };
  await page.route("**/api/v1/sessions", (route) => route.fulfill({ json: [read, probe] }));
  await page.goto("/system");

  const section = page.locator("section#sessions");
  const client = visible(section.getByText("player-2"));
  const probes = visible(section.getByRole("button", { name: "1 probe" }));
  await expect(probes).toHaveAttribute("aria-expanded", "false");
  await expect(client).toHaveCount(0);
  await probes.click();
  await expect(client).toBeVisible();
  await probes.click();
  await expect(client).toHaveCount(0);
});

test("the direct plays on the Queue page show ten per page", async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const plays = Array.from({ length: 12 }, (_, i) => ({ ...session(i + 1), label: `play-${String(i + 1).padStart(2, "0")}`, end_reason: "closed" }));
  // A probe of the first play: a short read of the same file, just before it.
  const probe = { ...plays[0]!, label: "probe-of-play-01", short: true, opened_at: plays[0]!.opened_at - 1_000, closed_at: plays[0]!.opened_at };
  await page.route("**/api/v1/history/plays", (route) => route.fulfill({ json: [...plays, probe] }));
  await page.goto("/queue");

  await expect(page.getByText("play-10", { exact: true })).toBeVisible();
  await expect(page.getByText("play-11", { exact: true })).toBeHidden();
  await expect(page.getByText("probe-of-play-01")).toBeHidden();
  await page.getByRole("button", { name: "1 probe" }).click();
  await expect(page.getByText("probe-of-play-01")).toBeVisible();
  await page.getByRole("button", { name: "Next" }).click();
  await expect(page.getByText("play-11", { exact: true })).toBeVisible();
  await expect(page.getByText("play-01", { exact: true })).toBeHidden();
});
