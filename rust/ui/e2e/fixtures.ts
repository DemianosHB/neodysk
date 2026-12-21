// The test fixtures of the browser tests.
//
// The browser of a test reaches its own server and nothing else (guard.ts): a context route
// stops a request to another origin, and a proxy that leads nowhere catches what a route
// does not see, a redirect hop. `api()` is the way to ask the server something with the
// page's session; `page.request` goes through the context's proxy and ends in the sink.
//
// A flaky test is fixed or put in quarantine, never retried until green (see `quarantine`).

import { expect } from "@playwright/test";
import { api, confined } from "./guard";
import { type Stack, startStack } from "./stack";

const DAY_MS = 86_400_000;
/** The longest a test may stay in quarantine. */
const QUARANTINE_DAYS = 14;

interface Fixtures {
  /** This test's own server, on an empty folder inside the test's output folder. */
  stack: Stack;
  quarantine: void;
}

export const test = confined.extend<Fixtures>({
  // A quarantined test carries two annotations: `issue` with the link and `quarantine-until`
  // with the end date. It is skipped until that date and fails after it.
  quarantine: [
    async ({}, provide, testInfo) => {
      const until = testInfo.annotations.find((annotation) => annotation.type === "quarantine-until")?.description;
      if (until !== undefined) {
        const issue = testInfo.annotations.find((annotation) => annotation.type === "issue")?.description;
        const end = /^\d{4}-\d{2}-\d{2}$/.test(until) ? Date.parse(`${until}T23:59:59Z`) : Number.NaN;
        if (Number.isNaN(end) || !issue?.startsWith("https://github.com/DemianosHB/neodysk/issues/")) {
          throw new Error("a quarantined test needs `quarantine-until` as YYYY-MM-DD and `issue` as a link to its issue");
        }
        if (end < Date.now()) throw new Error(`the quarantine ended on ${until}: fix the test or delete it (${issue})`);
        if (end > Date.now() + (QUARANTINE_DAYS + 1) * DAY_MS) throw new Error(`a quarantine lasts at most ${QUARANTINE_DAYS} days`);
        testInfo.skip(true, `in quarantine until ${until}: ${issue}`);
      }
      await provide();
    },
    { auto: true },
  ],

  // A fresh server per test: a flow that sets up an instance cannot leak into the next one.
  stack: [
    async ({}, provide, testInfo) => {
      const dir = testInfo.outputPath("server");
      const attachLog = () => testInfo.attach("server.log", { path: `${dir}/server.log`, contentType: "text/plain" });
      let stack: Stack;
      try {
        stack = await startStack(dir);
      } catch (error) {
        await attachLog().catch(() => {});
        throw error;
      }
      let problem: unknown;
      try {
        await provide(stack);
      } finally {
        try {
          await stack.stop();
        } catch (error) {
          problem = error;
        }
        if (problem || testInfo.status !== testInfo.expectedStatus) await attachLog().catch(() => {});
      }
      // A server that crashed or had to be killed fails the test.
      if (problem) throw problem;
    },
    // Longer than the limits in stack.ts, so a slow start is reported and cleaned up there.
    { timeout: 60_000 },
  ],

  // The browser may reach this test's server and nothing else (guard.ts).
  origin: async ({ stack }, provide) => {
    await provide(stack.url);
  },

  context: async ({ context, stack, origin, sink, strays }, provide) => {
    // `test.use({ origin })` in a spec would send the browser to another address.
    expect(origin, "a spec must not replace the origin").toBe(stack.url);
    await provide(context);
    expect(strays, "requests to another origin").toEqual([]);
    expect(sink.connections(), "connections that did not go to the test server").toBe(0);
  },
});

export { api, expect };
