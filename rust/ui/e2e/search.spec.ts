// Queueing from the Search page, against the real server and a loopback indexer (#1131).

import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import { api, expect, test } from "./fixtures";
import { createAdmin } from "./helpers";
import { msg } from "./messages";

const NZB =
  '<?xml version="1.0"?><nzb><file poster="p" date="0" subject="a.mkv"><groups><group>a.b</group></groups><segments><segment bytes="100" number="1">a@b</segment></segments></file></nzb>';

/** An indexer on a private address whose second result links to another private host. */
async function indexer() {
  const server = createServer((req, res) => {
    const { port } = server.address() as AddressInfo;
    if (req.url?.startsWith("/job.nzb")) return res.end(NZB);
    const item = (title: string, link: string) =>
      `<item><title>${title}</title><guid>${title}</guid><enclosure url="${link}" length="100"/></item>`;
    res.setHeader("content-type", "application/rss+xml");
    res.end(
      `<?xml version="1.0"?><rss version="2.0"><channel>${item("sample-own", `http://127.0.0.1:${port}/job.nzb`)}${item("sample-other", `http://localhost:${port}/job.nzb?other`)}</channel></rss>`,
    );
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  return server;
}

test("a refused enqueue says why and claims no success; the indexer's own host works", async ({ page }) => {
  const server = await indexer();
  try {
    await createAdmin(page);
    await page.getByRole("button", { name: "Skip setup" }).click();
    await page.waitForURL(/overview/);
    const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
    const url = `http://127.0.0.1:${(server.address() as AddressInfo).port}`;
    const patched = await api(page).patch("/api/v1/settings", {
      data: { revision: view.revision, changes: { indexers: { indexers: [{ name: "local", url, apiKey: "k", enabled: true }] } } },
    });
    expect(patched.status).toBe(200);

    await page.goto("/search?q=sample");
    const row = (title: string) => page.getByRole("listitem").filter({ hasText: title });
    await row("sample-other").getByRole("button", { name: msg("search.queue") }).click();
    await expect(page.getByText("Fetch NZBs from local addresses")).toBeVisible();
    await expect(page.getByText(msg("search.toast.queued"))).toHaveCount(0);

    await row("sample-own").getByRole("button", { name: msg("search.queue") }).click();
    await expect(page.getByText(msg("search.toast.queued"))).toBeVisible();
    await page.getByRole("button", { name: msg("search.toast.view_queue") }).click();
    await page.waitForURL(/\/queue/);
  } finally {
    server.closeAllConnections();
    server.close();
  }
});

const hit = (title: string, gib: number, resolution: string, posted: string) => ({
  indexer: "Alpha",
  title,
  nzbUrl: `http://indexer.invalid/${title}`,
  size: gib * 1024 ** 3,
  posted,
  sourceIndexer: null,
  language: title === "sample-big" ? "German" : null,
  subs: null,
  infoHash: null,
  availability: null,
  resolution,
});

/** Stubbed results; returns what the page sent to the queue and asked the indexers. */
async function stubbed(page: import("@playwright/test").Page) {
  const sent: string[] = [];
  const asked: URLSearchParams[] = [];
  await page.route(
    (url) => url.pathname === "/api/search-indexers",
    async (route) => {
      asked.push(new URL(route.request().url()).searchParams);
      await route.fulfill({
        json: {
          status: true,
          indexers: [{ name: "Alpha", ok: true, resultCount: 100, error: null, elapsedMs: 5 }],
          results: [hit("sample-small", 2, "1080p", "2026-01-02T00:00:00Z"), hit("sample-big", 30, "2160p", "2026-01-01T00:00:00Z")],
        },
      });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/v1/queue/from-url",
    async (route) => {
      sent.push(route.request().postData() ?? "");
      // The first request stays open, so the other row has to work beside it.
      if (sent.length > 1) await route.fulfill({ status: 201, json: { ids: ["x"], rejected: [], error: null } });
    },
  );
  return { sent, asked };
}

test.describe("with stubbed results", () => {
  test.beforeEach(async ({ page }) => {
    await createAdmin(page);
    await page.getByRole("button", { name: "Skip setup" }).click();
    await page.waitForURL(/overview/);
  });

  const titles = (page: import("@playwright/test").Page) => page.getByRole("listitem").filter({ hasText: "sample-" }).locator("div.font-medium");

  test("sorting and filters stay in the URL and survive a reload", async ({ page }) => {
    await stubbed(page);
    await page.goto("/search?q=sample");
    await expect(titles(page)).toHaveText(["sample-small", "sample-big"]);
    await page.getByRole("combobox", { name: "Sort by" }).click();
    await page.getByRole("option", { name: "Largest first" }).click();
    await expect(titles(page)).toHaveText(["sample-big", "sample-small"]);
    await page.getByRole("combobox", { name: "Resolution" }).click();
    await page.getByRole("option", { name: "2160p" }).click();
    await page.reload();
    await expect(titles(page)).toHaveText(["sample-big"]);
    await expect(page.getByText("1 of 2 results")).toBeVisible();
    await expect(page.getByText("Language: German")).toBeVisible();
    expect(new URL(page.url()).searchParams.get("sort")).toBe("size");
  });

  test("one request does not block another, carries the category and points out a repeat", async ({ page }) => {
    const { sent, asked } = await stubbed(page);
    await page.route(
      (url) => url.pathname === "/api/v1/history",
      (route) => route.fulfill({ json: [] }),
    );
    await page.goto("/search?q=sample");
    const row = (title: string) => page.getByRole("listitem").filter({ hasText: title });
    await page.getByRole("combobox", { name: "Category" }).click();
    const category = page.getByRole("option").nth(1);
    const name = (await category.textContent()) ?? "";
    await category.click();
    await row("sample-small").getByRole("button", { name: "Queue" }).click();
    await expect(row("sample-small").getByRole("button", { name: "Queue" })).toBeDisabled();
    await row("sample-big").getByRole("button", { name: "Queue" }).click();
    await expect(row("sample-big").getByRole("link", { name: "Queued" })).toHaveAttribute("href", "/queue");
    expect(new URLSearchParams(sent[1]).get("category")).toBe(name);
    await page.getByRole("button", { name: "Load up to 500" }).click();
    await expect.poll(() => asked.at(-1)?.get("limit")).toBe("500");
  });

  test("a release already in the history asks before it is queued", async ({ page }) => {
    const { sent } = await stubbed(page);
    await page.route(
      (url) => url.pathname === "/api/v1/history",
      (route) => route.fulfill({ json: [{ id: "h", name: "sample-big", status: "completed", path: null, fail_message: null, total_bytes: 1, created_at: 1, category: "tv", download_seconds: 1, forwarded: false }] }),
    );
    await page.goto("/search?q=sample");
    const row = page.getByRole("listitem").filter({ hasText: "sample-big" });
    await expect(row.getByText("Already in queue or history")).toBeVisible();
    await row.getByRole("button", { name: "Queue" }).click();
    expect(sent).toEqual([]);
    await expect(page.getByRole("alertdialog", { name: "Queue it again?" })).toBeVisible();
  });

  test("the results fit a 360px screen", async ({ page }) => {
    await stubbed(page);
    await page.setViewportSize({ width: 360, height: 800 });
    await page.goto("/search?q=sample");
    await expect(titles(page).first()).toBeVisible();
    expect(await page.evaluate(() => document.documentElement.scrollWidth <= document.documentElement.clientWidth)).toBe(true);
  });
});
