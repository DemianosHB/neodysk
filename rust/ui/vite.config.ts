import tailwindcss from "@tailwindcss/vite";
import react from "@vitejs/plugin-react";
import { fileURLToPath } from "node:url";
import { defineConfig } from "vite";

const backend = process.env.BACKEND_URL ?? "http://127.0.0.1:3000";

export default defineConfig({
  // Relative, so the build runs under any `network.url_base`: the server rewrites the
  // `./` URLs in `index.html` to the base it serves, and chunks load relative to their importer.
  base: "./",
  plugins: [react(), tailwindcss()],
  resolve: { alias: { "@": fileURLToPath(new URL("./src", import.meta.url)) } },
  server: {
    proxy: {
      "/api": { target: backend, changeOrigin: false },
      "/view": { target: backend, changeOrigin: false },
      "/auth/oidc": { target: backend, changeOrigin: false },
    },
  },
});
