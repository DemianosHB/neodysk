/// <reference types="vite/client" />

// Computed at build time by the language-coverage plugin in vite.config.ts; stubbed in tests/resolve-ts.mjs.
declare module "virtual:language-coverage" {
  const coverage: Record<string, { total: number; translated: number; percent: number; missing: string[] }>;
  export default coverage;
}
