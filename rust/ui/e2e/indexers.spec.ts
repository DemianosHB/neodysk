// Indexers are edited and tested in place, against the real server (#1133).

import { createServer } from "node:http";
import type { AddressInfo } from "node:net";
import type { Page } from "@playwright/test";
import { api, expect, test } from "./fixtures";
import { createAdmin, serverSettings } from "./helpers";
import { msg } from "./messages";

/** A Newznab API that accepts the key `good`. */
async function newznab() {
  const server = createServer((req, res) => {
    const params = new URL(req.url ?? "/", "http://x").searchParams;
    res.setHeader("content-type", "application/xml");
    if (params.get("t") === "caps") return res.end("<caps></caps>");
    if (params.get("apikey") !== "good") return res.end('<error code="100" description="Incorrect user credentials"/>');
    return res.end('<rss version="2.0"><channel></channel></rss>');
  });
  await new Promise<void>((done) => server.listen(0, "127.0.0.1", done));
  return { server, url: `http://127.0.0.1:${(server.address() as AddressInfo).port}` };
}

async function setUp(page: Page, url: string) {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: {
      revision: view.revision,
      changes: {
        indexers: { indexers: [{ name: "first", url, apiKey: "good", enabled: true, enableStrictMatching: true }] },
        profiles: { profiles: [{ token: "abc123", name: "Evening", indexerNames: ["first"] }] },
      },
    },
  });
  expect(patched.status).toBe(200);
  await page.goto("/settings/indexers");
}

test("an indexer is renamed with its profiles, and a failed test can be saved anyway", async ({ page }) => {
  const { server, url } = await newznab();
  try {
    await setUp(page, url);
    await page.getByRole("button", { name: msg("settings.indexers.edit", { name: "first" }) }).click();
    const sheet = page.getByRole("dialog");
    await sheet.getByLabel(msg("settings.indexers.field.name")).fill("renamed");
    await sheet.getByRole("button", { name: msg("common.save_changes") }).click();
    await expect(sheet).toHaveCount(0);
    let saved = await serverSettings(page);
    expect(saved.indexers.indexers[0]).toMatchObject({ name: "renamed", apiKey: "good", enableStrictMatching: true });
    expect(saved.profiles.profiles[0].indexerNames).toEqual(["renamed"]);

    await page.getByRole("button", { name: msg("settings.indexers.edit", { name: "renamed" }) }).click();
    await sheet.getByLabel(msg("settings.indexers.field.url")).fill("not a url");
    await sheet.getByRole("button", { name: msg("common.save_changes") }).click();
    await expect(sheet.getByText(msg("settings.indexers.editor.bad_url"))).toBeVisible();
    await sheet.getByLabel(msg("settings.indexers.field.url")).fill(url);
    await sheet.getByLabel(msg("settings.indexers.field.api_key"), { exact: true }).fill("wrong");
    await sheet.getByRole("button", { name: msg("common.save_changes") }).click();
    await expect(sheet.getByRole("alert")).toContainText(msg("settings.indexers.test.key_refused"));
    expect((await serverSettings(page)).indexers.indexers[0].apiKey).toBe("good");
    await sheet.getByRole("button", { name: msg("settings.indexers.editor.save_anyway") }).click();
    await expect(sheet).toHaveCount(0);
    expect((await serverSettings(page)).indexers.indexers[0].apiKey).toBe("wrong");

    // A number is stored as typed, or refused: clearing and retyping does not correct it.
    await page.getByRole("button", { name: msg("settings.indexers.edit", { name: "renamed" }) }).click();
    await sheet.getByRole("button", { name: msg("common.advanced_settings") }).click();
    const timeout = sheet.getByLabel(msg("settings.indexers.editor.timeout"));
    await timeout.pressSequentially("45");
    await timeout.fill("");
    await timeout.pressSequentially("30");
    await sheet.getByRole("button", { name: msg("common.save_changes") }).click();
    await expect(sheet.getByRole("alert")).toContainText(msg("settings.indexers.test.key_refused"));
    await sheet.getByRole("button", { name: msg("settings.indexers.editor.save_anyway") }).click();
    await expect(sheet).toHaveCount(0);
    saved = await serverSettings(page);
    expect(saved.indexers.indexers[0].timeoutSeconds).toBe(30);
  } finally {
    server.closeAllConnections();
    server.close();
  }
});

test("on a phone every row action of indexers and profiles is reachable", async ({ page }) => {
  await setUp(page, "http://127.0.0.1:1");
  await page.setViewportSize({ width: 360, height: 800 });
  for (const name of [msg("settings.indexers.edit", { name: "first" }), msg("settings.indexers.remove", { name: "first" })])
    await expect(page.getByRole("button", { name })).toBeInViewport({ ratio: 1 });
  await page.goto("/settings/profiles");
  for (const name of ["copy_manifest", "edit", "remove"])
    await expect(page.getByRole("button", { name: msg(`settings.profiles.${name}`, { name: "Evening" }) })).toBeInViewport({ ratio: 1 });
});

test("a feed and a watchlist are edited in place and keep their id and stored secrets", async ({ page }) => {
  await setUp(page, "http://127.0.0.1:1");
  const view = (await api(page).get("/api/v1/settings")).json<{ revision: string }>();
  const patched = await api(page).patch("/api/v1/settings", {
    data: {
      revision: view.revision,
      changes: {
        feeds: [{ id: "", category: "movies", url: "http://127.0.0.1:1/rss?apikey=k", poll_interval_minutes: 15, include_regex: "", exclude_regex: "" }],
        watchlists: [{ id: "", kind: "mdblist", name: "Mine", profile_token: "abc123", action: "preflight", enabled: false, poll_interval_minutes: 30, limit_per_run: 20, list: "user/list", mdblist_api_key: "stored" }],
      },
    },
  });
  expect(patched.status).toBe(200);
  const before = await serverSettings(page);

  await page.goto("/feeds");
  await page.getByRole("button", { name: msg("feeds.edit", { host: "127.0.0.1" }) }).click();
  const dialog = page.getByRole("dialog");
  const interval = dialog.getByLabel(msg("feeds.field.interval"));
  await interval.fill("");
  // Refused by the field itself: nothing is corrected and nothing is saved.
  await dialog.getByRole("button", { name: msg("common.save_changes") }).click();
  await expect(dialog).toBeVisible();
  await expect(interval).toHaveValue("");
  await interval.pressSequentially("60");
  await dialog.getByRole("button", { name: msg("common.save_changes") }).click();
  await expect(dialog).toHaveCount(0);

  await page.goto("/watchlists");
  await page.getByRole("button", { name: msg("watchlists.edit", { name: "Mine" }) }).click();
  await dialog.getByLabel(msg("watchlists.field.name")).fill("Renamed");
  await page.keyboard.press("Escape");
  await page.getByRole("button", { name: msg("common.discard.keep") }).click();
  await dialog.getByRole("button", { name: msg("common.save_changes") }).click();
  await expect(dialog).toHaveCount(0);

  const after = await serverSettings(page);
  expect(after.feeds).toEqual([{ ...before.feeds[0], poll_interval_minutes: 60 }]);
  expect(after.watchlists).toEqual([{ ...before.watchlists[0], name: "Renamed" }]);
});
