import type { AdvancedResets } from "../../ui";
import { useSettingsForm } from "./form";
import { tuningDefaults } from "./settings-index";
import { at, same } from "./model";

/** The props of an "Advanced settings" section, from its control ids and the settings they edit. */
export function useTuning(fields: Record<string, keyof typeof tuningDefaults>) {
  const { draft, locked, patch, rejected } = useSettingsForm();
  const resets: AdvancedResets = {};
  let changed = 0;
  for (const [id, path] of Object.entries(fields)) {
    const value = tuningDefaults[path];
    if (same(at(draft, path), value)) continue;
    changed += 1;
    const [section, key] = path.split(".") as ["queue" | "health" | "mount" | "webdav", string];
    if (!locked(path)) resets[id] = () => patch(section, { [key]: value });
  }
  return {
    refused: Object.keys(fields).find((id) => rejected(fields[id]!)),
    anchors: Object.keys(fields),
    changed,
    keepOpen: Object.values(fields).some((path) => locked(path) || rejected(path)),
    resets,
  };
}
