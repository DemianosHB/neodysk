import { defineRouteMiddleware } from "@astrojs/starlight/route-data";
import { docsSeo } from "../scripts/seo.mjs";
import { pageSlug } from "../scripts/wiki.mjs";

const SITE = "https://neodysk.stream";
const OG_LOCALE: Record<string, string> = { en: "en_US", de: "de_DE", fr: "fr_FR" };

// Search titles by docs slug ("" is the docs home, "quick-start" a page).
const titles = new Map(
  Object.entries(docsSeo).map(([name, seo]) => [pageSlug(name), seo.title] as const),
);

// The /de/docs/ and /fr/docs/ pages carry the same English text as /docs/. They stay
// reachable for the language picker, but search engines index only the English copy.
export const onRequest = defineRouteMiddleware((context) => {
  const route = context.locals.starlightRoute;
  const locale = route.locale ?? "en";
  const isCopy = locale !== "en";
  const slug = route.id.replace(/^(de|fr)\//, "").replace(/^docs\/?/, "").replace(/\/index$/, "");

  const head = route.head.filter((entry) => {
    const hreflang = entry.tag === "link" && entry.attrs?.hreflang !== undefined;
    const ogLocale = entry.tag === "meta" && entry.attrs?.property === "og:locale";
    return !hreflang && !ogLocale;
  });

  const title = titles.get(slug);
  if (title) {
    const entry = head.find((e) => e.tag === "title");
    if (entry) entry.content = title;
  }
  if (isCopy) head.push({ tag: "meta", attrs: { name: "robots", content: "noindex, follow" } });

  const hasImage = head.some((e) => e.tag === "meta" && e.attrs?.property === "og:image");
  if (!hasImage) {
    head.push(
      { tag: "meta", attrs: { property: "og:image", content: `${SITE}/og.png` } },
      { tag: "meta", attrs: { property: "og:image:width", content: "1200" } },
      { tag: "meta", attrs: { property: "og:image:height", content: "630" } },
      { tag: "meta", attrs: { property: "og:image:alt", content: "neodysk: stream your Usenet media library, no download" } },
      { tag: "meta", attrs: { name: "twitter:image", content: `${SITE}/og.png` } },
    );
  }
  head.push({ tag: "meta", attrs: { property: "og:locale", content: OG_LOCALE[locale] ?? "en_US" } });
  route.head = head;
});
