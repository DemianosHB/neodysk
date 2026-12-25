import type { Page } from "@playwright/test";
import { expect, test } from "./fixtures";
import { createAdmin } from "./helpers";
import { overflow } from "./routes";

// A read trace needs a real player, so the trace this page renders is answered here. The server,
// the UI build and the sign-in are real. The numbers are synthetic.
const SECOND = 1e9;
const GAP = 300 * SECOND;

/** 600 one-second samples with a five-minute gap after the first 300; the last one is the peak. */
const samples = Array.from({ length: 600 }, (_, i) => ({
  at_ns: (i + 1) * SECOND + (i >= 300 ? GAP : 0),
  type: "sample",
  in_flight: i === 599 ? 90 : 4,
  ready: i === 599 ? 30 : i === 123 ? 0 : 8,
  budget_free: 1_000_000,
  permits_free: 2,
  window: 128,
  connections: 10,
  idle_connections: 3,
}));

const header = {
  read: {
    id: 1,
    item_id: "item-1",
    path: "/content/synthetic/file.bin",
    delivery: "webdav",
    client: "synthetic-client",
    opened_at: Date.now() - 1_000_000,
    closed_at: Date.now(),
    size: 5_000_000_000,
    served: 2_000_000_000,
    position: 1,
    traced: true,
    pending: [],
    seeks: 0,
    short: false,
    stalls: 0,
    stall_ms: 0,
  },
  providers: [],
  summary: { events: 600, dropped: 0, first_byte_ns: null, stalls: 0, stall_ns: 0, longest_stall_ns: 0, causes: {}, served: 0, attempts: 0, failed: 0, hedges: 0, hedges_won: 0, queued_behind: 0, drained_bytes: 0, drained_ns: 0, stall_idle_ns: 0, cached: 0, seeks: 0, client_ns: 0 },
  dropped: 0,
};

async function open(page: Page, events: object[] = samples) {
  await createAdmin(page);
  await page.getByRole("button", { name: "Skip setup" }).click();
  await page.waitForURL(/overview/);
  await page.route(
    (url) => url.pathname === "/api/v1/traces/1",
    (route) => route.fulfill({ contentType: "application/x-ndjson", body: [header, ...events].map((l) => JSON.stringify(l)).join("\n") }),
  );
  await page.goto("/system/traces/1");
}

for (const width of [360, 1280]) {
  test(`the whole recording is shown and every sample is reachable by keyboard at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 });
    await open(page);

    const columns = page.locator("[data-sample-column]");
    await expect(columns.first()).toBeVisible();
    const count = await columns.count();
    expect(count).toBeGreaterThan(60);
    expect(count).toBeLessThanOrEqual(96);
    // The gap is empty columns, and the one sample with nothing ready stays visible.
    expect(await page.locator("[data-sample-column=gap]").count()).toBeGreaterThan(20);
    await expect(page.locator("[data-sample-column=empty-buffer]")).toHaveCount(1);

    const slider = page.getByRole("slider", { name: "Sample" });
    await slider.focus();
    await expect(slider).toHaveAttribute("aria-valuetext", /^1000 ms: 8 ready, 4 downloading/);
    await page.keyboard.press("End");
    // 600 s of samples and the 300 s gap: the last one, with its exact values.
    await expect(slider).toHaveAttribute("aria-valuetext", /: 30 ready, 90 downloading/);
    await expect(page.getByTestId("sample-detail")).toContainText("30 ready, 90 downloading");
    await page.getByRole("button", { name: "Previous sample" }).press("Enter");
    await expect(slider).toHaveAttribute("aria-valuenow", "598");
    await expect(page.getByRole("button", { name: "Next sample" })).toBeEnabled();
    expect(await overflow(page)).toBe(0);
  });
}

test("a continuous read with timing drift has no false gaps", async ({ page }) => {
  const drifting = samples.slice(0, 90).map((s, i) => ({ ...s, at_ns: Math.round((i + 1) * 1.004 * SECOND + (i % 7) * 30_000_000) }));
  await open(page, drifting);
  await expect(page.locator("[data-sample-column]").first()).toBeVisible();
  await expect(page.locator("[data-sample-column=gap]")).toHaveCount(0);
  await expect(page.getByTestId("sample-gaps")).toHaveCount(0);
});

for (const width of [360, 1280]) {
  test(`a gap in sampling is marked and counted at ${width}px`, async ({ page }) => {
    await page.setViewportSize({ width, height: 800 });
    // 3000 one-second samples with a ten-second gap, shorter than a column.
    const gapped = Array.from({ length: 3000 }, (_, i) => ({ ...samples[0]!, at_ns: (i + 1 + (i >= 1500 ? 10 : 0)) * SECOND }));
    await open(page, gapped);
    await expect(page.locator("[data-sample-gap=true]").first()).toBeVisible();
    await expect(page.getByTestId("sample-gaps")).toContainText("1 gap in sampling");
    await expect(page.getByTestId("sample-gaps")).toContainText("11.0 s");
    expect(await overflow(page)).toBe(0);
  });
}
