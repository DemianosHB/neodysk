import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { fileURLToPath } from "node:url";
import { defineConfig, type Plugin } from "vite";
import { languageCoverage } from "./scripts/i18n-coverage.mjs";

const backend = process.env.BACKEND_URL ?? "http://127.0.0.1:3000";

// Per-language catalog coverage, computed at build time so `i18n.ts` can hide a half-done catalog
// from the language picker. Stubbed for the Node tests in tests/resolve-ts.mjs.
const languageCoveragePlugin = (): Plugin => ({
  name: "language-coverage",
  resolveId(id) {
    if (id === "virtual:language-coverage") return "\0language-coverage";
  },
  load(id) {
    if (id === "\0language-coverage") return `export default ${JSON.stringify(languageCoverage())};`;
  },
});

export default defineConfig({
  // Relative, so the build runs under any `network.url_base`: the server rewrites the
  // `./` URLs in `index.html` to the base it serves, and chunks load relative to their importer.
  base: "./",
  plugins: [react(), tailwindcss(), languageCoveragePlugin()],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  server: {
    proxy: {
      "/api": { target: backend, changeOrigin: false },
      "/view": { target: backend, changeOrigin: false },
      "/auth/oidc": { target: backend, changeOrigin: false },
    },
  },
});
