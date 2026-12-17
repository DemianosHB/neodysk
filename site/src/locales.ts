// The site's locales, mirrored from the `i18n` key in astro.config.mjs (Astro forbids
// also setting Starlight `locales`, and `Astro.locales` is not reliable inside components).
export const siteLocales = ["en", "de", "fr"] as const;
export type SiteLocale = (typeof siteLocales)[number];
export const defaultLocale: SiteLocale = "en";
