import type { MessageKey } from "../../i18n";
import { type Category, categoryDescriptions, categoryTitles, groupLabels } from "./model";
import type { SettingEntry } from "./settings-index";

/** Lower case without accents, so "Wiedergabe" matches "wiedergabe" and "Vérification" matches "verification". */
export const fold = (text: string) => text.normalize("NFD").replace(/\p{M}/gu, "").toLowerCase();

/**
 * The categories whose title, description or group name contain every word of `query`. `translate` is asked for
 * each language the user may type in (the shown one and English), so "playback" finds the German page too.
 */
export function filterCategories(query: string, list: readonly Category[], translate: readonly ((key: MessageKey) => string)[]): readonly Category[] {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return list;
  return list.filter((c) => {
    const text = fold(
      translate.flatMap((t) => [t(categoryTitles[c.slug]), t(categoryDescriptions[c.slug]), t(groupLabels[c.group])]).join(" "),
    );
    return words.every((word) => text.includes(word));
  });
}

/** A setting that was found. `why` is shown under its name when the name does not say why it was found. */
export interface Found {
  entry: SettingEntry;
  why?: string;
}

/** Whether `word` stands on its own in `text`, so "port" is not found inside "import". Both are folded. */
const whole = (text: string, word: string) => text.split(/[^\p{L}\p{N}]+/u).includes(word);

/** The first sentence of the hint, or else the config key, that has a word the name lacks. */
function reason(entry: SettingEntry, words: readonly string[], name: string, translate: readonly ((key: MessageKey) => string)[]) {
  const missing = words.filter((word) => !name.includes(word));
  if (missing.length === 0) return undefined;
  const has = (text: string) => missing.some((word) => fold(text).includes(word));
  if (entry.hint) {
    for (const t of translate) {
      const sentence = t(entry.hint)
        .replace(/<[^>]*>/g, "")
        .split(/(?<=[.!?])\s+/)
        .find(has);
      if (sentence) return sentence;
    }
  }
  return entry.path && has(entry.path) ? entry.path : undefined;
}

/**
 * The single settings every word of `query` is in: the label, the hint, the other words for it, the category's name
 * or the config key. Whole words come before a match inside a word, but a match inside a name still comes before one
 * in the other text.
 */
export function findSettings(
  query: string,
  entries: readonly SettingEntry[],
  translate: readonly ((key: MessageKey) => string)[],
): readonly Found[] {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const has = (text: string) => words.every((word) => text.includes(word));
  const whollyIn = (text: string) => words.every((word) => whole(text, word));
  const said = (entry: SettingEntry) =>
    fold(
      translate
        .flatMap((t) => [
          t(entry.label),
          entry.hint ? t(entry.hint) : "",
          entry.keywords?.(t) ?? "",
          entry.slug ? t(categoryTitles[entry.slug]) : "",
        ])
        .concat(entry.path ?? "")
        .join(" "),
    );
  const tiers: Found[][] = [[], [], [], []];
  for (const entry of entries) {
    const name = fold(translate.map((t) => t(entry.label)).join(" "));
    const named = has(name);
    const text = named ? name : said(entry);
    if (!named && !has(text)) continue;
    const tier = (named ? 0 : 2) + (whollyIn(text) ? 0 : 1);
    tiers[tier]!.push({ entry, why: reason(entry, words, name, translate) });
  }
  return tiers.flat();
}
