// The Titles mode of the Search page (#1140): the real server, with TMDB and the releases stubbed.

import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { createAdmin } from "./helpers";
import { msg } from "./messages";

const release = (title: string) => ({
  indexer: "Alpha",
  title,
  nzbUrl: `http://indexer.invalid/${title}`,
  size: 1024 ** 3,
  posted: null,
  language: null,
  subs: null,
  availability: null,
  resolution: "1080p",
});

/** A set-up server; `key` sets the TMDB key, `down` makes TMDB fail. */
async function open(page: Page, { key = true, down = false } = {}) {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: {
      revision: view.revision,
      changes: {
        profiles: { profiles: [{ token: "tok", name: "Main" }] },
        ...(key ? { search: { tmdb_api_key: "k3y" } } : {}),
      },
    },
  });
  expect(patched.status).toBe(200);

  const asked: URLSearchParams[] = [];
  const queued: string[] = [];
  await page.route(
    (url) => url.pathname === "/api/v1/titles",
    (route) =>
      down
        ? route.fulfill({ status: 503, json: { error: "TMDB could not be reached" } })
        : route.fulfill({
            json: {
              titles: [
                { id: 7, kind: "movie", name: "Paper Harbor", year: 2031, poster: null },
                { id: 9, kind: "series", name: "Glass Meridian", year: 2029, poster: null },
              ],
            },
          }),
  );
  await page.route(
    (url) => url.pathname === "/api/v1/titles/releases",
    (route) => {
      const query = new URL(route.request().url()).searchParams;
      asked.push(query);
      return route.fulfill({ json: { results: [release(`sample-${query.get("kind")}`)] } });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/v1/queue/from-url",
    (route) => {
      queued.push(route.request().postData() ?? "");
      return route.fulfill({ status: 201, json: { ids: ["1"], rejected: [], error: null } });
    },
  );
  await page.goto("/search?mode=titles");
  return { asked, queued };
}

const find = async (page: Page, name: string) => {
  await page.getByRole("textbox", { name: msg("titles.aria") }).fill(name);
  await page.keyboard.press("Enter");
};

test("a movie is found by name and queued, by keyboard", async ({ page }) => {
  const { asked, queued } = await open(page);
  await expect(page.getByText(msg("titles.privacy"))).toBeVisible();
  await find(page, "paper");
  await page.getByRole("button", { name: /Paper Harbor/ }).press("Enter");
  await expect(page.getByRole("listitem").filter({ hasText: "sample-movie" })).toBeVisible();
  expect(Object.fromEntries(asked[0])).toEqual({ kind: "movie", id: "7", profile: "tok" });
  await page.getByRole("button", { name: msg("search.queue") }).press("Enter");
  await expect(page.getByText(msg("search.toast.queued"))).toBeVisible();
  expect(queued).toHaveLength(1);
});

test("an episode is picked by season and number on a phone", async ({ page }) => {
  await page.setViewportSize({ width: 360, height: 800 });
  const { asked } = await open(page);
  await find(page, "glass");
  await page.getByRole("button", { name: /Glass Meridian/ }).click();
  await page.getByRole("spinbutton", { name: msg("titles.season") }).fill("2");
  await page.getByRole("spinbutton", { name: msg("titles.episode") }).fill("3");
  await page.getByRole("button", { name: msg("titles.show_releases") }).click();
  await expect(page.getByRole("listitem").filter({ hasText: "sample-series" })).toBeVisible();
  expect(Object.fromEntries(asked[0])).toEqual({ kind: "series", id: "9", season: "2", episode: "3", profile: "tok" });
  const overflow = await page.evaluate(() => document.documentElement.scrollWidth - window.innerWidth);
  expect(overflow).toBeLessThanOrEqual(0);
});

test("with TMDB down the page says so and the release search still works", async ({ page }) => {
  await open(page, { down: true });
  await find(page, "paper");
  await expect(page.getByText("TMDB could not be reached")).toBeVisible();
  await page.getByRole("radio", { name: msg("titles.mode.releases") }).click();
  await expect(page.getByRole("textbox", { name: msg("search.aria") })).toBeVisible();
});

test("without a key the mode explains how to turn it on", async ({ page }) => {
  await open(page, { key: false });
  await expect(page.getByText(msg("titles.off.title"))).toBeVisible();
  await expect(page.getByRole("textbox", { name: msg("titles.aria") })).toHaveCount(0);
});
