// The English text of a message, by its ID in the catalog the UI ships. A test names a
// control the way a component does, `msg("layout.nav.queue")`, so a wording fix in the
// catalog changes no test, and a removed or renamed key fails here with its name.

import { readFileSync } from "node:fs";
import { createInstance, type i18n } from "i18next";

const catalog = new URL("../src/locales/en/translation.json", import.meta.url);
const i18n: i18n = createInstance();
// With the resources given here, init is synchronous: the first msg() call may come from a
// fixture, before any await.
void i18n.init({
  lng: "en",
  resources: { en: { translation: JSON.parse(readFileSync(catalog, "utf8")) } },
  interpolation: { escapeValue: false },
});

export function msg(key: string, values: Record<string, unknown> = {}): string {
  if (!i18n.exists(key, values)) throw new Error(`no message "${key}" in the English catalog`);
  return i18n.t(key, values);
}
