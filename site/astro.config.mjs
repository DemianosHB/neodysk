import { readFileSync, existsSync } from "node:fs";
import { defineConfig } from "astro/config";
import starlight from "@astrojs/starlight";

// Written by scripts/sync-docs.mjs from rust/docs/_Sidebar.md.
const sidebarFile = new URL("./src/sidebar.json", import.meta.url);
const sidebar = existsSync(sidebarFile)
  ? JSON.parse(readFileSync(sidebarFile, "utf8"))
  : [];

export default defineConfig({
  site: "https://neodysk.stream",
  trailingSlash: "always",
  integrations: [
    starlight({
      title: "neodysk",
      description:
        "neodysk streams your Usenet media library to Plex, Jellyfin and Emby without downloading it first.",
      logo: { src: "./src/assets/mark.svg", alt: "neodysk" },
      favicon: "/favicon.svg",
      social: [
        {
          icon: "github",
          label: "GitHub",
          href: "https://github.com/DemianosHB/neodysk",
        },
      ],
      customCss: [
        "@fontsource-variable/geist",
        "@fontsource-variable/geist-mono",
        "./src/styles/theme.css",
      ],
      head: [
        {
          tag: "script",
          attrs: {
            "data-goatcounter": "https://demianoshb.goatcounter.com/count",
            async: true,
            src: "//gc.zgo.at/count.js",
          },
        },
      ],
      sidebar,
    }),
  ],
});
