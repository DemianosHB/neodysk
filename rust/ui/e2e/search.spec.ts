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
