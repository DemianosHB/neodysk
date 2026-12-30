// `browserLanguage()` reads only `navigator.languages`; the module's init also touches
// `localStorage`, so both are stubbed before the import.
import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import i18next from "i18next";

(globalThis as Record<string, unknown>).__globStub = () => ({});
(globalThis as Record<string, unknown>).document = { documentElement: { lang: "" } };
(globalThis as Record<string, unknown>).window = { location: { reload() {} } };
const store = new Map<string, string>();
(globalThis as Record<string, unknown>).localStorage = {
  getItem: (k: string) => store.get(k) ?? null,
  setItem: (k: string, v: string) => void store.set(k, v),
  removeItem: (k: string) => void store.delete(k),
};

function setBrowserLanguages(tags: string[]) {
  Object.defineProperty(globalThis, "navigator", {
    value: { languages: tags },
    configurable: true,
  });
}

const { browserLanguage, storedLanguage } = await import("../src/i18n.ts");

test("browserLanguage picks the first shipped browser language", () => {
  setBrowserLanguages(["fr-FR", "de-DE"]);
  assert.equal(browserLanguage(), "de");
});

test("browserLanguage matches a base language and ignores the stored choice", () => {
  setBrowserLanguages(["de-CH"]);
  store.set("language", "en");
  assert.equal(browserLanguage(), "de");
  assert.equal(storedLanguage(), "en");
});

test("browserLanguage falls back to English", () => {
  setBrowserLanguages(["ja-JP"]);
  assert.equal(browserLanguage(), "en");
  setBrowserLanguages([]);
  assert.equal(browserLanguage(), "en");
});

const { default: i18n, languages, MIN_COVERAGE } = await import("../src/i18n.ts");

test("a catalog that is not fully translated falls back to English per key", () => {
  const fallback = i18n.options.fallbackLng;
  assert.ok(fallback === "en" || (Array.isArray(fallback) && fallback.includes("en")), `fallbackLng: ${JSON.stringify(fallback)}`);
});

test("a language ships only at or above the coverage threshold, English always", () => {
  assert.ok(MIN_COVERAGE > 0 && MIN_COVERAGE <= 1);
  // The Node stub reports de complete and fr at 50 %, so only en and de ship.
  assert.deepEqual(
    languages.map((l) => l.tag),
    ["en", "de"],
  );
});

// Plural rules come from `Intl.PluralRules` inside i18next; these pin the catalog structure for the
// languages whose rules differ from English: French treats 0 and 1 as singular, Polish has
// one/few/many.
async function pluralForms(tag: string, forms: Record<string, string>) {
  const instance = i18next.createInstance();
  await instance.init({ lng: tag, resources: { [tag]: { translation: forms } } });
  return instance.t.bind(instance);
}

test("French plural: 0 and 1 are singular", async () => {
  const t = await pluralForms("fr", {
    files_open_one: "{{count, number}} fichier ouvert",
    files_open_other: "{{count, number}} fichiers ouverts",
  });
  assert.equal(t("files_open", { count: 0 }), "0 fichier ouvert");
  assert.equal(t("files_open", { count: 1 }), "1 fichier ouvert");
  assert.equal(t("files_open", { count: 2 }), "2 fichiers ouverts");
});

test("Polish plural: one, few and many", async () => {
  const t = await pluralForms("pl", {
    files_open_one: "{{count, number}} plik otwarty",
    files_open_few: "{{count, number}} pliki otwarte",
    files_open_many: "{{count, number}} plików otwartych",
  });
  assert.equal(t("files_open", { count: 1 }), "1 plik otwarty");
  assert.equal(t("files_open", { count: 2 }), "2 pliki otwarte");
  assert.equal(t("files_open", { count: 5 }), "5 plików otwartych");
});

// `i18next-cli extract` writes a key's own ID as its value when the code gives no text, and the check
// stays quiet: the screen would then show the ID.
test("no catalog shows a message ID instead of a text", () => {
  const ids: string[] = [];
  const walk = (node: object, prefix: string, tag: string) => {
    for (const [name, value] of Object.entries(node)) {
      const key = prefix + name;
      if (typeof value === "object") walk(value as object, key + ".", tag);
      else if (value === key || value === key.replace(/_(zero|one|two|few|many|other)$/, "")) ids.push(`${tag}: ${key}`);
    }
  };
  for (const tag of ["en", "de", "fr"]) {
    const file = new URL(`../src/locales/${tag}/translation.json`, import.meta.url);
    walk(JSON.parse(readFileSync(file, "utf8")) as object, "", tag);
  }
  assert.deepEqual(ids, []);
});

test("no catalog tags a link <link>, which the parser reads as an empty HTML element", () => {
  for (const tag of ["en", "de", "fr"]) {
    const file = new URL(`../src/locales/${tag}/translation.json`, import.meta.url);
    assert.doesNotMatch(readFileSync(file, "utf8"), /<\/?link>/, tag);
  }
});
