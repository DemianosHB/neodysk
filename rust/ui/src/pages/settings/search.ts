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

/**
 * The single settings every word of `query` is in: the label, the hint, the other words for it, the category's name
 * or the config key. Those whose label matches come first.
 */
export function findSettings(
  query: string,
  entries: readonly SettingEntry[],
  translate: readonly ((key: MessageKey) => string)[],
): readonly SettingEntry[] {
  const words = fold(query).split(/\s+/).filter(Boolean);
  if (words.length === 0) return [];
  const has = (text: string) => words.every((word) => text.includes(word));
  const said = (entry: SettingEntry) =>
    fold(
      translate
        .flatMap((t) => [
          t(entry.label),
          entry.hint ? t(entry.hint) : "",
          entry.keywords?.(t) ?? "",
          entry.slug ? t(categoryTitles[entry.slug]) : "",
        ])
        .join(" "),
    );
  const byLabel: SettingEntry[] = [];
  const byText: SettingEntry[] = [];
  for (const entry of entries) {
    if (has(fold(translate.map((t) => t(entry.label)).join(" ")))) byLabel.push(entry);
    else if (has(`${said(entry)} ${fold(entry.path ?? "")}`)) byText.push(entry);
  }
  return [...byLabel, ...byText];
}
