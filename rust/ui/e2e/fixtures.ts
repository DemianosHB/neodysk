import { test as base } from "@playwright/test";
import { type Stack, startStack } from "./stack";

export const test = base.extend<{ stack: Stack }>({
  // A fresh server per test: a flow that sets up an instance cannot leak into the next one.
  stack: async ({}, provide) => {
    const stack = await startStack();
    try {
      await provide(stack);
    } finally {
      await stack.stop();
    }
  },
  baseURL: async ({ stack }, provide) => {
    await provide(stack.url);
  },
});

export { expect } from "@playwright/test";
