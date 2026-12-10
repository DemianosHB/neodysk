// `browserLanguage()` reads only `navigator.languages`; the module's init also touches
// `localStorage`, so both are stubbed before the import.
import assert from "node:assert/strict";
import { test } from "node:test";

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
