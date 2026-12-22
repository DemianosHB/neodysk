import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";

// The queue, history and action answers are mocked (a fresh server has none); the server, the UI
// build and the sign-in are real. The names are synthetic.
const failed = (n: number) => ({
  id: `00000000-0000-4000-8000-0000000000${10 + n}`,
  name: `synthetic-failed-${n}`,
  file_name: `synthetic-failed-${n}.nzb`,
  status: "failed",
  path: null,
  fail_message: "synthetic reason",
  total_bytes: 1_000_000,
  created_at: Date.now() - n * 60_000,
  category: "tv",
  download_seconds: 1,
  forwarded: false,
  storage: null,
});

let history: ReturnType<typeof failed>[] = [];
let sent: { url: string; body: { action?: string; ids: string[] } }[] = [];

test.beforeEach(async ({ page }) => {
  history = [failed(1), failed(2), failed(3)];
  sent = [];
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route(
    (url) => url.pathname === "/api/v1/history",
    async (route) => {
      const limit = Number(new URL(route.request().url()).searchParams.get("limit") ?? "50");
      await route.fulfill({ json: history.slice(0, limit) });
    },
  );
  await page.route(
    (url) => url.pathname === "/api/v1/queue/actions" || url.pathname === "/api/v1/history/remove",
    async (route) => {
      const body = route.request().postDataJSON();
      sent.push({ url: new URL(route.request().url()).pathname, body });
      await route.fulfill({ json: { applied: body.ids.length, failed: [] } });
    },
  );
  await page.goto("/queue");
});

const box = (page: import("@playwright/test").Page, name: string) => page.getByRole("checkbox", { name: `Select ${name}` });

test("a selection survives a refresh and acts only on what is still there", async ({ page }) => {
  await page.clock.install();
  await page.reload();
  await box(page, "synthetic-failed-1").click();
  await box(page, "synthetic-failed-2").click();
  await expect(page.getByRole("button", { name: "Retry (2)" })).toBeVisible();
  // The first entry goes away and a new one arrives; the unfiltered history reads again every minute.
  history = [failed(4), failed(2), failed(3)];
  await page.clock.fastForward(61_000);
  await expect(page.getByText("synthetic-failed-4").first()).toBeVisible();
  await expect(box(page, "synthetic-failed-2")).toBeChecked();
  await expect(box(page, "synthetic-failed-4")).not.toBeChecked();
  await page.getByRole("button", { name: "Retry (1)" }).click();
  await expect(page.getByText("1 import queued again")).toBeVisible();
  expect(sent).toEqual([{ url: "/api/v1/queue/actions", body: { action: "retry", ids: [failed(2).id] } }]);
});

test("removing asks first and says that imported files stay", async ({ page }) => {
  await page.getByRole("checkbox", { name: "Select every entry on this page" }).click();
  await page.getByRole("button", { name: "Remove (3)" }).click();
  const dialog = page.getByRole("alertdialog");
  await expect(dialog).toContainText("3 history entries go; imported files stay in place.");
  expect(sent).toEqual([]);
  await dialog.getByRole("button", { name: "Remove" }).click();
  await expect(page.getByText("3 entries removed")).toBeVisible();
  expect(sent.map((s) => s.url)).toEqual(["/api/v1/history/remove"]);
});

test("every failed import of the filter is retried with two clicks", async ({ page }) => {
  history = Array.from({ length: 70 }, (_, i) => failed(i));
  await page.getByRole("button", { name: "Retry all failed" }).click();
  const dialog = page.getByRole("alertdialog", { name: "Retry 70 failed imports?" });
  await dialog.getByRole("button", { name: "Retry" }).click();
  await expect(page.getByText("70 imports queued again")).toBeVisible();
  expect(sent[0]?.body.ids).toHaveLength(70);
});

/** Drags a synthetic transfer over the page and drops it. */
async function drag(page: import("@playwright/test").Page, names: string[], text?: string) {
  const data = await page.evaluateHandle(
    ({ names, text }) => {
      const transfer = new DataTransfer();
      for (const name of names) transfer.items.add(new File(["<nzb/>"], name));
      if (text) transfer.setData("text/plain", text);
      return transfer;
    },
    { names, text },
  );
  await page.dispatchEvent("main", "dragenter", { dataTransfer: data });
  return () => page.dispatchEvent("main", "drop", { dataTransfer: data });
}

test("dropped NZBs and archives are uploaded and other files are named", async ({ page }) => {
  const uploads: string[] = [];
  await page.route(
    (url) => url.pathname === "/api/v1/queue",
    async (route) => {
      if (route.request().method() !== "POST") return route.fallback();
      uploads.push(/filename="([^"]+)"/.exec(route.request().postData() ?? "")?.[1] ?? "?");
      await route.fulfill({ status: 201, json: { ids: ["x"], rejected: [], error: null } });
    },
  );
  await expect(page.getByRole("button", { name: "Add NZB" })).toBeEnabled();
  const drop = await drag(page, ["a.nzb", "b.zip", "notes.txt"]);
  await expect(page.getByText(/Drop to add to the category/)).toBeVisible();
  await drop();
  await expect(page.getByText(/Ignored, not an NZB or archive: notes\.txt/)).toBeVisible();
  await expect.poll(() => uploads).toEqual(["a.nzb", "b.zip"]);
  await expect(page.getByText(/Drop to add/)).toHaveCount(0);
});

test("dragging text does nothing", async ({ page }) => {
  await expect(page.getByRole("button", { name: "Add NZB" })).toBeEnabled();
  await drag(page, [], "https://example.invalid/");
  await expect(page.getByText(/Drop to add/)).toHaveCount(0);
});
