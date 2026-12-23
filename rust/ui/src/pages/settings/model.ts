import type { MessageKey } from "../../i18n";
import type { PreviewKind } from "../../library";

export const inlineLink = "hover:text-foreground relative underline underline-offset-4 after:absolute after:-inset-y-1 after:inset-x-0";

export const isObject = (v: unknown): v is Record<string, unknown> => typeof v === "object" && v !== null && !Array.isArray(v);
export const same = (a: unknown, b: unknown) => JSON.stringify(a) === JSON.stringify(b);
/** The value at a dotted settings path, like `sab.api_key`. */
export const at = (doc: unknown, path: string): unknown => path.split(".").reduce((v, k) => (isObject(v) ? v[k] : undefined), doc);

/**
 * Moves `draft` onto `next`: takes the server's value wherever the draft matches every one of `bases`, the documents
 * the user saw or sent. A value put back after it was sent differs from what was sent, so it stays.
 */
export function rebase(draft: unknown, bases: unknown[], next: unknown): unknown {
  if (bases.every((base) => same(draft, base))) return next;
  if (!isObject(draft) || !isObject(next) || !bases.every(isObject)) return draft;
  return Object.fromEntries(Object.keys(next).map((k) => [k, rebase(draft[k], bases.map((base) => base[k]), next[k])]));
}

export type Group = "platform" | "automation" | "streaming" | "extras" | "system";

/** The shown name of each group. The group ID, not its name, keys and filters the lists. */
export const groupLabels: Record<Group, MessageKey> = {
  platform: "settings.group.platform",
  automation: "settings.group.automation",
  streaming: "settings.group.streaming",
  extras: "settings.group.extras",
  system: "settings.group.system",
};

export const categories = [
  { group: "platform", slug: "providers" },
  { group: "platform", slug: "webdav" },
  { group: "platform", slug: "mount" },
  { group: "platform", slug: "performance" },
  { group: "automation", slug: "arr" },
  { group: "automation", slug: "library" },
  { group: "automation", slug: "imports" },
  { group: "automation", slug: "health" },
  { group: "automation", slug: "download-client" },
  // What happens while a stream plays or fails: the pre-checks, the playback rules, the failover and the read-ahead
  // repair of a file that is being read. Repairs sit here, not with Health monitoring, because its window repairs the
  // stream in front of the player; the scheduled checks and PAR2 jobs it also touches are on Health and Experiments.
  { group: "streaming", slug: "play" },
  { group: "streaming", slug: "preflight" },
  { group: "streaming", slug: "grab" },
  { group: "streaming", slug: "repair" },
  { group: "extras", slug: "watchtower" },
  { group: "extras", slug: "indexers" },
  { group: "extras", slug: "profiles" },
  { group: "extras", slug: "prowlarr" },
  { group: "extras", slug: "warden" },
  { group: "extras", slug: "nntp" },
  { group: "extras", slug: "notifications" },
  { group: "extras", slug: "search" },
  { group: "system", slug: "access" },
  { group: "system", slug: "network" },
  { group: "system", slug: "tls" },
  { group: "system", slug: "database" },
  { group: "system", slug: "backups" },
  { group: "system", slug: "maintenance" },
  { group: "system", slug: "experiments" },
] as const satisfies readonly { group: Group; slug: string }[];

export type Slug = (typeof categories)[number]["slug"];

/** The shown name of each category. */
export const categoryTitles: Record<Slug, MessageKey> = {
  providers: "settings.category.providers.title",
  webdav: "settings.category.webdav.title",
  mount: "settings.category.mount.title",
  performance: "settings.category.performance.title",
  arr: "settings.category.arr.title",
  library: "settings.category.library.title",
  imports: "settings.category.imports.title",
  health: "settings.category.health.title",
  "download-client": "settings.category.download_client.title",
  watchtower: "settings.category.watchtower.title",
  indexers: "settings.category.indexers.title",
  profiles: "settings.category.profiles.title",
  prowlarr: "settings.category.prowlarr.title",
  warden: "settings.category.warden.title",
  nntp: "settings.category.nntp.title",
  notifications: "settings.category.notifications.title",
  repair: "settings.category.repair.title",
  search: "settings.category.search.title",
  preflight: "settings.category.preflight.title",
  play: "settings.category.play.title",
  grab: "settings.category.grab.title",
  access: "settings.category.access.title",
  network: "settings.category.network.title",
  tls: "settings.category.tls.title",
  database: "settings.category.database.title",
  backups: "settings.category.backups.title",
  maintenance: "settings.category.maintenance.title",
  experiments: "settings.category.experiments.title",
};

/** The line under each category name. */
export const categoryDescriptions: Record<Slug, MessageKey> = {
  providers: "settings.category.providers.description",
  webdav: "settings.category.webdav.description",
  mount: "settings.category.mount.description",
  performance: "settings.category.performance.description",
  arr: "settings.category.arr.description",
  library: "settings.category.library.description",
  imports: "settings.category.imports.description",
  health: "settings.category.health.description",
  "download-client": "settings.category.download_client.description",
  watchtower: "settings.category.watchtower.description",
  indexers: "settings.category.indexers.description",
  profiles: "settings.category.profiles.description",
  prowlarr: "settings.category.prowlarr.description",
  warden: "settings.category.warden.description",
  nntp: "settings.category.nntp.description",
  notifications: "settings.category.notifications.description",
  repair: "settings.category.repair.description",
  search: "settings.category.search.description",
  preflight: "settings.category.preflight.description",
  play: "settings.category.play.description",
  grab: "settings.category.grab.description",
  access: "settings.category.access.description",
  network: "settings.category.network.description",
  tls: "settings.category.tls.description",
  database: "settings.category.database.description",
  backups: "settings.category.backups.description",
  maintenance: "settings.category.maintenance.description",
  experiments: "settings.category.experiments.overview",
};

/** The discard dialog of each category, one whole message each, because a category name is not inserted into a sentence. */
export const categoryDiscards: Record<Slug, MessageKey> = {
  providers: "settings.category.providers.discard",
  webdav: "settings.category.webdav.discard",
  mount: "settings.category.mount.discard",
  performance: "settings.category.performance.discard",
  arr: "settings.category.arr.discard",
  library: "settings.category.library.discard",
  imports: "settings.category.imports.discard",
  health: "settings.category.health.discard",
  "download-client": "settings.category.download_client.discard",
  watchtower: "settings.category.watchtower.discard",
  indexers: "settings.category.indexers.discard",
  profiles: "settings.category.profiles.discard",
  prowlarr: "settings.category.prowlarr.discard",
  warden: "settings.category.warden.discard",
  nntp: "settings.category.nntp.discard",
  notifications: "settings.category.notifications.discard",
  repair: "settings.category.repair.discard",
  search: "settings.category.search.discard",
  preflight: "settings.category.preflight.discard",
  play: "settings.category.play.discard",
  grab: "settings.category.grab.discard",
  access: "settings.category.access.discard",
  network: "settings.category.network.discard",
  tls: "settings.category.tls.discard",
  database: "settings.category.database.discard",
  backups: "settings.category.backups.discard",
  maintenance: "settings.category.maintenance.discard",
  experiments: "settings.category.experiments.discard",
};

export const groups = [...new Set(categories.map((c) => c.group))];

export type Category = (typeof categories)[number];

/** The end of "Save or discard your changes first, then …", one whole message per preview. */
export const refusedMessages: Record<PreviewKind, MessageKey> = {
  symlinks: "settings.save.refused.symlinks",
  strm: "settings.save.refused.strm",
  new_key: "settings.save.refused.new_key",
  public_url: "settings.save.refused.public_url",
  mount_dir: "settings.save.refused.mount_dir",
  saved: "settings.save.refused.saved",
};
