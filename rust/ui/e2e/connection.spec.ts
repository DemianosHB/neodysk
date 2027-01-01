// What the page says when the server is away, and what it must not lose meanwhile.

import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { ADMIN, createAdmin } from "./helpers";
import { msg } from "./messages";
import { MAIN } from "./routes";

/** Longer than `PROBE_MS` in `src/connection.ts`, after which the page asks the server itself. */
const SILENCE_MS = 12_000;

test.beforeEach(async ({ page }) => {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
});

/**
 * Stands between the page and the server, as a reverse proxy does. `away` answers every API request with an error page,
 * `held` lets everything through but the events. The page's clock is a fake one, so a test does not wait for real.
 */
async function behindProxy(page: Page) {
  const proxy = { away: false, held: false };
  const sample = await (await api(page).get("/api/v1/live")).json();
  await page.clock.install();
  await page.route("**/api/v1/**", (route) => {
    if (proxy.away) return route.fulfill({ status: 502, contentType: "text/html", body: "<h1>502 Bad Gateway</h1>" });
    if (new URL(route.request().url()).pathname !== "/api/v1/events") return route.fallback();
    // Each answer ends, and the browser asks for the next one a second later.
    const event = proxy.held ? ": held back" : `event: live\ndata: ${JSON.stringify(sample)}`;
    return route.fulfill({ status: 200, contentType: "text/event-stream", body: `retry: 1000\n\n${event}\n\n` });
  });
  return proxy;
}

const notice = (page: Page) => page.getByText(msg("connection.lost.title"), { exact: true });
const FAULT = "the fixture fails";

/** Makes the page read everything again, as after a lost network, until `path` answers with `status`. */
async function readAgain(page: Page, path: string, status: number) {
  // More than once, because the page joins a request that is on its way already, and that one has the answer from before.
  await expect(async () => {
    const read = page.waitForResponse((response) => new URL(response.url()).pathname === path && response.status() === status, { timeout: 2_000 });
    await page.context().setOffline(true);
    await page.context().setOffline(false);
    await read;
  }).toPass();
}

/** Lets a read that worked fail from now on. Returns how to let it work again. */
async function failRefresh(page: Page, path: string, error = FAULT) {
  const at = (url: URL) => url.pathname === path;
  await page.route(at, (route) => route.fulfill({ status: 500, json: { error } }));
  await readAgain(page, path, 500);
  return () => page.unroute(at);
}

test("a proxy outage is named, and an unsaved setting survives until the server is back", async ({ page }) => {
  const proxy = await behindProxy(page);
  await page.goto("/settings/network");
  const field = page.locator("#public-url");
  await expect(field).toBeVisible();
  await field.fill("https://media.example.com");
  await expect(notice(page)).toHaveCount(0);

  proxy.away = true;
  await expect(async () => {
    await page.clock.runFor(SILENCE_MS);
    await expect(notice(page)).toBeVisible({ timeout: 500 });
  }).toPass();
  await expect(page.getByText(msg("connection.reconnecting"), { exact: true }).filter({ visible: true })).toBeVisible();
  await expect(field).toHaveValue("https://media.example.com");

  proxy.away = false;
  await page.getByRole("button", { name: msg("connection.lost.retry") }).click();
  await expect(notice(page)).toHaveCount(0);
  // The button is gone, and the focus is not lost with it.
  await expect(page.locator("#main")).toBeFocused();
  await expect(field).toHaveValue("https://media.example.com");
});

test("a server that answers without its events is polled, not called away", async ({ page }) => {
  const proxy = await behindProxy(page);
  proxy.held = true;
  await page.goto(MAIN.overview.path);
  await expect(page.getByRole("heading", { level: 1, name: msg("overview.title") })).toBeVisible();
  await expect(async () => {
    await page.clock.runFor(SILENCE_MS);
    await expect(page.getByText(msg("connection.polling", { seconds: "10" })).filter({ visible: true })).toBeVisible({ timeout: 500 });
  }).toPass();
  await expect(notice(page)).toHaveCount(0);
  await expect(page.getByText(msg("connection.reconnecting"), { exact: true })).toHaveCount(0);
});

test("a page that cannot load says so and opens by itself", async ({ page }) => {
  const proxy = await behindProxy(page);
  proxy.away = true;
  await page.goto(MAIN.overview.path);
  await expect(page.getByText(msg("connection.unreachable.description"))).toBeVisible();
  proxy.away = false;
  await expect(async () => {
    await page.clock.runFor(2_000);
    await expect(page.getByRole("heading", { level: 1, name: msg("overview.title") })).toBeVisible({ timeout: 500 });
  }).toPass();
});

test("Overview names a check it could not make, and keeps its chart when a refresh fails", async ({ page }) => {
  await page.clock.install();
  // The history section is hidden on an unused install. This read is what the test exercises, not the provider setup.
  await page.route(
    (url) => url.pathname === "/api/v1/settings/checklist",
    (route) => route.fulfill({ json: { used: true, imported: false, items: [] } }),
  );
  let failing = ["/api/v1/health/summary"];
  await page.route("**/api/v1/**", (route) =>
    failing.includes(new URL(route.request().url()).pathname)
      ? route.fulfill({ status: 500, json: { error: FAULT } })
      : route.fallback(),
  );
  await page.goto(MAIN.overview.path);
  const unknown = page.getByText(msg("overview.attention.unknown.health"), { exact: true });
  await expect(unknown).toBeVisible();
  failing = ["/api/v1/overview"];
  await page.getByRole("listitem").filter({ has: unknown }).getByRole("button", { name: msg("common.try_again") }).click();
  await expect(unknown).toHaveCount(0);
  await expect(page.locator("#main")).toBeFocused();

  // The history loads again every minute. The reason is the server's own text.
  await expect(async () => {
    await page.clock.runFor(61_000);
    await expect(page.getByText(FAULT)).toBeVisible({ timeout: 500 });
  }).toPass();
  await expect(page.getByRole("heading", { name: msg("overview.activity.title") })).toBeVisible();
});

test("a failed refresh is told even where the last answer had nothing to show", async ({ page }) => {
  await page.goto(MAIN.explorer.path);
  await page.getByRole("radio", { name: msg("explorer.view.list"), exact: true }).click();
  const empty = page.getByText(msg("explorer.empty.title"), { exact: true });
  await expect(empty).toBeVisible();
  await failRefresh(page, "/api/v1/files");
  await expect(page.getByText(FAULT)).toBeVisible();
  await expect(empty).toBeVisible();

  // PAR2 repair is off, so Health leaves its section out.
  await page.goto(MAIN.health.path);
  await expect(page.getByRole("heading", { level: 1, name: msg("health.heading") })).toBeVisible();
  const repairs = page.getByRole("heading", { name: msg("par2.jobs.title"), exact: true });
  await expect(repairs).toHaveCount(0);
  await failRefresh(page, "/api/v1/health/par2");
  await expect(repairs).toBeVisible();
  await expect(page.getByText(FAULT)).toBeVisible();

  // Nothing needs attention, but only as far as the page knows.
  await page.goto(MAIN.overview.path);
  const unknown = page.getByText(msg("overview.attention.unknown.health"));
  await expect(unknown).toHaveCount(0);
  await failRefresh(page, "/api/v1/health/summary");
  await expect(unknown).toBeVisible();
});

test("the history still follows its filter when the queue above it cannot be read", async ({ page }) => {
  const job = (status: "completed" | "failed") => ({
    id: `00000000-0000-4000-8000-00000000000${status === "failed" ? 2 : 1}`,
    name: `<release-name> ${status}`,
    file_name: "<release-name>",
    status,
    category: "",
    created_at: Date.now() - 60_000,
    total_bytes: 1_000_000,
    download_seconds: 1,
    forwarded: false,
  });
  await page.route((url) => url.pathname === "/api/v1/history", (route) =>
    route.fulfill({ json: [job(new URL(route.request().url()).searchParams.get("status") === "failed" ? "failed" : "completed")] }),
  );
  await page.goto(MAIN.queue.path);
  await expect(page.getByText(job("completed").name)).toBeVisible();
  const restore = await failRefresh(page, "/api/v1/queue");
  await expect(page.getByText(FAULT)).toBeVisible();
  await page.getByRole("combobox", { name: msg("queue.filter.label") }).click();
  await page.getByRole("option", { name: msg("queue.status.failed") }).click();
  await expect(page.getByText(job("failed").name)).toBeVisible();
  await expect(page.getByText(job("completed").name)).toHaveCount(0);

  // The page has one notice for both reads, with both reasons, and its button asks for both.
  const restoreHistory = await failRefresh(page, "/api/v1/history", "so does another one");
  await expect(page.getByText(FAULT)).toHaveCount(1);
  await expect(page.getByText(`${FAULT} · so does another one`, { exact: true })).toBeVisible();
  await restore();
  await restoreHistory();
  await page.getByRole("button", { name: msg("common.try_again") }).click();
  await expect(page.getByText(FAULT)).toHaveCount(0);
  await expect(page.locator("#main")).toBeFocused();
});

test("signing out leaves nothing on screen when the server goes away, and says when it failed", async ({ page }) => {
  await page.goto(MAIN.overview.path);
  const overview = page.getByRole("heading", { level: 1, name: msg("overview.title") });
  await expect(overview).toBeVisible();
  const signOut = async () => {
    await page.getByRole("button", { name: `${ADMIN.username}, theme and language` }).click();
    await page.getByRole("menuitem", { name: msg("layout.account.sign_out") }).click();
  };
  const at = (path: string) => (url: URL) => url.pathname === path;
  const away = { status: 502, json: { error: FAULT } };

  await page.route(at("/api/v1/auth/logout"), (route) => route.fulfill(away));
  await signOut();
  await expect(page.getByText(msg("layout.account.sign_out_failed"))).toBeVisible();
  await expect(overview).toBeVisible();

  // The session ends, and the next read finds no server.
  await page.unrouteAll();
  await page.reload();
  await expect(overview).toBeVisible();
  await page.route(at("/api/v1/auth"), (route) => route.fulfill(away));
  await signOut();
  await expect(page.getByText(msg("connection.unreachable.description"))).toBeVisible();
  await expect(overview).toHaveCount(0);
});

test("nothing that fails offline runs later", async ({ page }) => {
  await page.goto(MAIN.overview.path);
  await expect(page.getByRole("heading", { level: 1, name: msg("overview.title") })).toBeVisible();
  const sent: string[] = [];
  page.on("response", (response) => {
    if (response.request().method() !== "GET") sent.push(new URL(response.url()).pathname);
  });
  await page.context().setOffline(true);
  await page.getByRole("button", { name: `${ADMIN.username}, theme and language` }).click();
  await page.getByRole("menuitem", { name: msg("layout.account.sign_out") }).click();
  await expect(page.getByText(msg("layout.account.sign_out_failed"))).toBeVisible();
  const back = page.waitForResponse((response) => new URL(response.url()).pathname === "/api/v1/auth");
  await page.context().setOffline(false);
  await back;
  expect(sent).toEqual([]);
});

test("the queue button shows the state the server took, and says when it cannot read it", async ({ page }) => {
  await page.goto(MAIN.queue.path);
  await expect(page.getByRole("button", { name: msg("queue.pause_queue") })).toBeVisible();
  await page.route((url) => url.pathname === "/api/v1/queue/paused", (route) =>
    route.request().method() === "GET" ? route.fulfill({ status: 500, json: { error: FAULT } }) : route.fallback(),
  );
  await page.getByRole("button", { name: msg("queue.pause_queue") }).click();
  await expect(page.getByRole("button", { name: msg("queue.resume_queue") })).toBeVisible();
  await expect(page.getByText(FAULT)).toBeVisible();
});

/** The Overview's requests per second, which is the rate of a sample. */
const requestRate = (page: Page) =>
  page
    .locator("dl > div")
    .filter({ has: page.getByRole("term").filter({ hasText: msg("overview.now.requests") }) })
    .getByRole("definition")
    .first();

for (const late of ["a sample of the stream", "the first read"] as const) {
  test(`${late} that arrives late does not replace a newer answer`, async ({ page }) => {
    const live = (await api(page).get("/api/v1/live")).json<Record<string, unknown> & { at: number }>();
    const older = { ...live, requests_minute: 60 };
    const newer = { ...live, at: live.at + 10_000, requests_minute: 120 };
    let release!: () => void;
    const released = new Promise<void>((resolve) => {
      release = resolve;
    });
    let requests = 0;
    await page.clock.install();
    await page.route("**/api/v1/events", async (route) => {
      await released;
      const event = late === "the first read" ? ": held back" : `event: live\ndata: ${JSON.stringify(older)}`;
      return route.fulfill({ status: 200, contentType: "text/event-stream", body: `retry: 60000\n\n${event}\n\n` });
    });
    await page.route("**/api/v1/live", async (route) => {
      const first = ++requests === 1;
      if (first && late === "the first read") await released;
      return route.fulfill({ json: first ? older : newer });
    });
    await page.goto(MAIN.overview.path);
    await expect(async () => {
      await page.clock.runFor(SILENCE_MS);
      await expect(requestRate(page)).toHaveText("2.0", { timeout: 500 });
    }).toPass();
    const arrived = page.waitForResponse((response) => response.url().endsWith(late === "the first read" ? "/live" : "/events"));
    release();
    await arrived;
    await page.clock.runFor(1_000);
    await expect(requestRate(page)).toHaveText("2.0");
  });
}

test("a read that fails after the outage it began in gets one more try", async ({ page }) => {
  const gate = () => {
    let open!: () => void;
    return {
      opened: new Promise<void>((resolve) => {
        open = resolve;
      }),
      open: () => open(),
    };
  };
  const stream = gate();
  const failure = gate();
  let requests = 0;
  await page.clock.install();
  // The server's own stream, which opens once and stays open. One that breaks makes the page load what failed anyway.
  await page.route("**/api/v1/events", async (route) => {
    await stream.opened;
    return route.fallback();
  });
  await page.route("**/api/v1/live", (route) => route.fulfill({ status: 502, json: { error: "away" } }));
  await page.route("**/api/v1/settings", async (route) => {
    if (++requests > 1) return route.fallback();
    await failure.opened;
    return route.fulfill({ status: 502, json: { error: FAULT } });
  });
  await page.goto("/settings/network");
  await expect.poll(() => requests).toBe(1);
  await expect(async () => {
    await page.clock.runFor(SILENCE_MS);
    await expect(notice(page)).toBeVisible({ timeout: 500 });
  }).toPass();
  await page.unroute("**/api/v1/live");
  stream.open();
  await expect(notice(page)).toHaveCount(0);
  failure.open();
  await expect(page.locator("#public-url")).toBeVisible();
});

test("a failed section of Library health keeps its error and the page below while it tries again", async ({ page }) => {
  let hold = false;
  let release = () => {};
  const held = new Promise<void>((resolve) => (release = resolve));
  await page.route(
    (url) => url.pathname === "/api/v1/health/rejected",
    async (route) => {
      if (hold) await held;
      await route.fulfill({ status: 500, json: { error: FAULT } });
    },
  );
  await page.goto("/health");
  const below = page.getByRole("heading", { name: msg("health.schedule.title") });
  const retry = page.getByRole("button", { name: msg("common.try_again") });
  await expect(page.getByText(FAULT)).toBeVisible();
  await expect(below).toBeVisible();

  hold = true;
  // A failed first read offers no button of its own, so it is read again as after a lost network.
  const asked = page.waitForRequest((request) => new URL(request.url()).pathname === "/api/v1/health/rejected");
  await page.context().setOffline(true);
  await page.context().setOffline(false);
  await asked;
  // The retry is on its way: nothing goes back to a placeholder.
  await expect(page.getByText(FAULT)).toBeVisible();
  await expect(below).toBeVisible();
  await expect(retry).toHaveCount(0);
  release();
});
