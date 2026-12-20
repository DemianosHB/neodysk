import type { MessageKey } from "../../i18n";
import { type Category, categoryDescriptions, categoryTitles, groupLabels } from "./model";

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
