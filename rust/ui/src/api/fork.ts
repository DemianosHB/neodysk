// Typed helpers for the v1-fork API routes (watchtower, warden, watchdog, search,
// prowlarr). These routes are API-key/session gated like v1's `BaseApiController` and
// are not part of the generated OpenAPI document, so they are called with plain fetch.

import { withBase } from "../base";
import type { Schemas } from "./client";

export class ForkError extends Error {
  constructor(
    readonly status: number,
    message: string,
  ) {
    super(message);
    this.name = "ForkError";
  }
}

async function call<T>(path: string, init?: RequestInit): Promise<T> {
  const response = await fetch(withBase(path), {
    credentials: "same-origin",
    ...init,
    headers: { ...(typeof init?.body === "string" ? { "content-type": "application/json" } : {}), ...init?.headers },
  });
  const text = await response.text();
  let json: unknown = null;
  try {
    json = text ? JSON.parse(text) : null;
  } catch {
    json = null;
  }
  const fail = json as { status?: boolean; error?: string } | null;
  if (!response.ok || fail?.status === false) {
    throw new ForkError(response.status, fail?.error ?? response.statusText);
  }
  return json as T;
}

function form(fields: Record<string, string>): RequestInit {
  const body = new URLSearchParams();
  for (const [k, v] of Object.entries(fields)) body.set(k, v);
  return { method: "POST", body };
}

// --- Watchtower (`/api/get-watchtower`, `/api/watchtower-mutate`, `/api/watchtower-discover-catalogs`) ---

export type WtSource = {
  id: string;
  kind: string;
  name: string;
  url: string | null;
  enabled: boolean;
  cap: number;
  seriesScope: string | null;
  lastSyncedAtUnix: number | null;
  lastSyncError: string | null;
};

export type WtItem = {
  key: string;
  type: string;
  contentId: string;
  title: string;
  state: string;
  provenanceCount: number;
  expanderKey: string | null;
  childTotal?: number | null;
  childReady?: number | null;
  childUnavailable?: number | null;
  shortlistCount: number;
  winnerTitle: string | null;
  winnerSize: number;
  lastVerifiedAtUnix: number | null;
  nextCheckAtUnix: number | null;
  failReason: string | null;
};

export type WtStats = { total: number; ready: number; scouting: number; unavailable: number; parked: number; expanders: number };

export type WatchtowerData = {
  status: boolean;
  enabled: boolean;
  sources: WtSource[];
  items: WtItem[];
  shows: WtItem[];
  total: number;
  hasMore: boolean;
  stats: WtStats;
};

export function getWatchtower(params: {
  statsOnly?: boolean;
  offset?: number;
  limit?: number;
  state?: string;
  q?: string;
  sort?: string;
  expander?: string;
}): Promise<WatchtowerData> {
  const sp = new URLSearchParams();
  if (params.statsOnly) sp.set("statsOnly", "1");
  if (params.offset) sp.set("offset", String(params.offset));
  if (params.limit) sp.set("limit", String(params.limit));
  if (params.state) sp.set("state", params.state);
  if (params.q) sp.set("q", params.q);
  if (params.sort) sp.set("sort", params.sort);
  if (params.expander) sp.set("expander", params.expander);
  const qs = sp.toString();
  return call<WatchtowerData>(`/api/get-watchtower${qs ? `?${qs}` : ""}`);
}

export function watchtowerMutate(fields: Record<string, string>): Promise<{ status: boolean; error?: string }> {
  return call("/api/watchtower-mutate", form(fields));
}

export type DiscoveredCatalog = { type: string; id: string; name: string; url: string; extraRequired: string | null };

export function discoverCatalogs(url: string): Promise<{ status: boolean; addonName: string | null; catalogs: DiscoveredCatalog[]; error?: string }> {
  return call("/api/watchtower-discover-catalogs", form({ url }));
}

// --- Warden (`/api/get-warden`, `/api/warden-*`) ---

export type WardenSource = {
  id: string;
  kind: string;
  name: string;
  url: string | null;
  enabled: boolean;
  trust: string;
  refreshHours: number;
  lastChecked: number;
  lastUpdated: number;
  status: string | null;
  count: number;
};

export type WardenData = {
  status: boolean;
  count: number;
  localCount: number;
  effectiveCount: number;
  hideDead: boolean;
  quorum: number;
  sources: WardenSource[];
};

export function getWarden(): Promise<WardenData> {
  return call("/api/get-warden");
}

export function wardenSourceAdd(body: { kind?: string; name?: string; url?: string; trust?: string; refreshHours?: number }): Promise<{ status: boolean; id?: string; error?: string }> {
  return call("/api/warden-source-add", { method: "POST", body: JSON.stringify(body) });
}

export function wardenSourceUpdate(body: { id: string; name?: string; url?: string; enabled?: boolean; trust?: string; refreshHours?: number }): Promise<{ status: boolean; error?: string }> {
  return call("/api/warden-source-update", { method: "POST", body: JSON.stringify(body) });
}

export function wardenSourceRemove(id: string): Promise<{ status: boolean; error?: string }> {
  return call("/api/warden-source-remove", { method: "POST", body: JSON.stringify({ id }) });
}

export function wardenExport(): Promise<unknown> {
  return call("/api/warden-export");
}

export function wardenImport(doc: unknown): Promise<{ status: boolean; error?: string }> {
  return call("/api/warden-import", { method: "POST", body: JSON.stringify(doc) });
}

export function wardenSourcesExport(): Promise<unknown> {
  return call("/api/warden-sources-export");
}

export function wardenSourcesImport(doc: unknown): Promise<{ status: boolean; error?: string }> {
  return call("/api/warden-sources-import", { method: "POST", body: JSON.stringify(doc) });
}

// --- Watchdog (`/api/get-watchdog-entries`, `/api/clear-watchdog-entries`) ---

export type WatchdogEntry = {
  /** The row id of the attempt: unique and stable, the key of an attempt. */
  attemptId: number;
  clickId: string;
  attemptedAtUnix: number;
  contentType: string;
  requestedTitle: string;
  candidateTitle: string;
  indexerName: string;
  size: number;
  rankIndex: number;
  outcome: string;
  failReason: string | null;
  durationMs: number;
  isWinner: boolean;
  providerHost: string | null;
  providerNickname: string | null;
};

export function getWatchdogEntries(limit = 200): Promise<{ status: boolean; entries: WatchdogEntry[] }> {
  return call(`/api/get-watchdog-entries?limit=${limit}`);
}

export function clearWatchdogEntries(): Promise<{ status: boolean; deleted: number }> {
  return call("/api/clear-watchdog-entries", { method: "POST", body: new URLSearchParams() });
}

// --- Search (`/api/search-indexers`, `/api/v1/queue/from-url`) ---

export type SearchResult = {
  indexer: string;
  title: string;
  nzbUrl: string;
  size: number;
  posted: string | null;
  sourceIndexer: string | null;
  /** How many indexers list this release, when more than one does. */
  indexers?: number;
  language: string | null;
  subs: string | null;
  infoHash: string | null;
  /** `available` when the preflight check recently confirmed the NZB. */
  availability: string | null;
  /** What the release name states; missing when it states none. */
  resolution?: string;
  /** Summed pattern score and the matching patterns, when the profile has patterns. */
  score?: number;
  matched?: string[];
};

export type SearchIndexersData = {
  status: boolean;
  results: SearchResult[];
  /** What the chosen profile's rules leave out. */
  leftOut?: (SearchResult & { reason: LeftOutReason })[];
  indexers: { name: string; ok: boolean; resultCount: number; error: string | null; elapsedMs: number }[];
};

export function searchIndexers(q: string, limit: number, profile?: string): Promise<SearchIndexersData> {
  const query = new URLSearchParams({ q, limit: String(limit), quality: "1" });
  if (profile) query.set("profile", profile);
  return call(`/api/search-indexers?${query}`);
}

/** A fetch that failed is recorded as a failed job: `ids` is empty and `error` says why. */
export function enqueueFromUrl(url: string, name: string, category?: string): Promise<Schemas["Queued"]> {
  return call("/api/v1/queue/from-url", form({ url, nzbname: name, ...(category ? { category } : {}) }));
}

// --- Title search (`/api/v1/titles`) ---

export function findTitles(q: string, language: string): Promise<Schemas["TitlesAnswer"]> {
  return call(`/api/v1/titles?${new URLSearchParams({ q, language })}`);
}

export function titleReleases(query: Record<string, string>): Promise<{ results: SearchResult[] }> {
  return call(`/api/v1/titles/releases?${new URLSearchParams(query)}`);
}

// --- Prowlarr (`/api/prowlarr-sync`) ---

export type ProwlarrSyncStatus = {
  status: boolean;
  error: string | null;
  configured: boolean;
  syncEnabled: boolean;
  indexersEnvironmentManaged: boolean;
  profilesEnvironmentManaged: boolean;
  lastAttemptAt: number | null;
  lastSuccessAt: number | null;
  remoteIndexerCount: number;
  added: number;
  updated: number;
  removed: number;
  skipped: number;
  indexerConfigJson?: string | null;
  profileConfigJson?: string | null;
};

export function getProwlarrSync(): Promise<ProwlarrSyncStatus> {
  return call("/api/prowlarr-sync");
}

export function syncProwlarrNow(): Promise<ProwlarrSyncStatus> {
  return call("/api/prowlarr-sync", { method: "POST", body: new URLSearchParams() });
}

// --- Fork settings sections (part of `/api/v1/settings`, not in the generated schema yet) ---

export type ForkSettings = {
  watchtower: {
    enabled: boolean;
    profileToken: string;
    ranking: string;
    sizeFloorBytes: number;
    sizeCeilingBytes: number;
    minGrabs: number;
    shortlistDepth: number;
    grabCapPerResolve: number;
    verifySampleCount: number;
    verifyTimeoutSeconds: number;
    activeSetCap: number;
    resolveConcurrency: number;
    dailyResolveBudget: number;
    syncIntervalSeconds: number;
    listSourceMaxResponseBytes: number;
    keepfreshBaseSeconds: number;
    keepfreshMaxSeconds: number;
    seriesRecentCount: number;
    seriesMaxEpisodes: number;
    seriesCapKeep: string;
    seasonBundles: boolean;
    seasonBundleFallback: boolean;
    seasonBundleFallbackScope: string;
    seasonBundleFallbackRecentCount: number;
    seasonBundleFallbackMaxEpisodes: number;
    autoThroughput: boolean;
    verboseLogging: boolean;
    seriesScope: string;
    unavailableRetrySeconds: number;
  };
  warden: { quorum: number; hideDead: boolean; backboneScope: boolean; maxSourceEntries: number };
};

/** The fork sections of the settings document, typed locally until the schema is regenerated. */
export function forkSettings(settings: unknown): ForkSettings {
  return (settings as { watchtower: ForkSettings["watchtower"]; warden: ForkSettings["warden"] });
}

// --- Full fork sections of the settings document (`/api/v1/settings`) ---
/** The release rules of one search profile. */
export type ProfileRules = Schemas["Rules"];

export type LeftOutReason =
  | { rule: "excluded"; field: string; value: string }
  | { rule: "notRequired"; field: string }
  | { rule: "tooSmall" | "tooLarge" | "overLimit" }
  | { rule: "belowScore"; score: number };

// Casing mirrors each Rust struct's serde attribute: `watchtower`/`warden`/`indexers`/
// `profiles` are camelCase, `prowlarr` is snake_case.

export type ForkIndexer = {
  name: string;
  url: string;
  apiKey: string;
  enabled: boolean;
  userAgent?: string | null;
  searchUserAgent?: string | null;
  skipTlsVerification?: boolean;
  maxRequestsPerMinute?: number;
  timeoutSeconds?: number | null;
  searchResultLimit?: number | null;
  maxResponseBytes?: number | null;
  hitLimit?: number | null;
  hitLimitResetTime?: number | null;
  proxyUrl?: string | null;
  extraMovieCategories?: string | null;
  extraTvCategories?: string | null;
  prowlarrIndexerId?: number | null;
};

export type ForkDoc = {
  watchtower: ForkSettings["watchtower"];
  watchlists: Schemas["WatchlistSource"][];
  warden: ForkSettings["warden"];
  indexers: {
    proxyUrl: string | null;
    timeoutSeconds: number | null;
    searchResultLimit: number | null;
    maxResponseBytes: number | null;
    indexers: ForkIndexer[];
  };
  profiles: {
    profiles: {
      token: string;
      name: string;
      indexerNames: string[];
      enabledAdapters: string[] | null;
      qualitySort: string;
      preferredAudioLanguages: string[] | null;
      movieFallback: string;
      tvFallback: string;
      movieFallbackMinResults: number;
      tvFallbackMinResults: number;
      requireAddonConfiguration: boolean;
      rules: ProfileRules;
      streamNameTemplate?: string;
      streamDescriptionTemplate?: string;
    }[];
  };
  proxy: {
    socks5: string;
    socks5_bypass: string;
  };
  prowlarr: {
    url: string;
    api_key: string;
    sync_enabled: boolean;
    sync_interval_minutes: number;
  };
  repair: {
    readahead_enabled: boolean;
    readahead_window_seconds: number;
  };
  search: {
    exclude_patterns: string;
    user_agent: string;
    search_user_agent: string;
    resolvers_enabled: boolean;
    result_cache_seconds: number;
    merge_identical_releases: boolean;
  };
  preflight: {
    mode: string;
    maxAttempts: number;
    ttlSeconds: number;
    indexerMaxWaitSeconds: number;
    parallelChecks: number;
    streamWaitMs: number;
    streamDeadlineMs: number;
  };
  play: {
    streamMode: string;
    verifyMode: string;
    verifySampleCount: number;
    totalBudgetSeconds: number;
    archiveInspectTimeoutSeconds: number;
    archiveInspectTimeoutSecondsPerGb: number;
    nzbFetchTimeoutSeconds: number;
    hedgeDelaySeconds: number;
    maxCandidates: number;
    maxConnectionsPerStream: number;
    maxAttempts: number;
    preferSubtitles: boolean;
    watchdogEnabled: boolean;
    stallNegativeMarkingEnabled: boolean;
    stallNegativeMarkingMinutes: number;
    abandonMarkingEnabled: boolean;
    candidateNegativeCacheMinutes: number;
    resolutionCacheTtlHours: number;
    libraryFailoverPerHour: number;
    excludePatterns: string;
    emitNzbUrl: boolean;
    nzbUrlSource: string;
    bingeGroup: string;
  };
  archives: {
    stream_compressed: boolean;
  };
  grab: {
    stallFailoverEnabled: boolean;
    stallFailoverWindowSeconds: number;
    stallFailoverCeilingSeconds: number;
  };
  notifications: {
    webhooks: import("./notifications").NotificationWebhook[];
  };
};

// --- The addon configure page (`/adapters/addon/{token}/configure`, #316) ---
// The token in the addon URL is the credential, so these routes need no session and the
// page works in the browser Stremio opens while installing the addon.

export type ConfigureProfile = {
  token: string;
  name: string;
  indexerNames: string[];
};

export type ConfigureData = {
  /** The profile the installation searches with; `null` means its own profile. */
  selected: string | null;
  profiles: ConfigureProfile[];
};

export function configureProfiles(token: string): Promise<ConfigureData> {
  return call<ConfigureData>(`/adapters/addon/${encodeURIComponent(token)}/configure/profiles`);
}

/** Stores the pick; `null` makes the installation search with its own profile again. */
export function saveConfigureSelection(
  token: string,
  selected: string | null,
): Promise<{ selected: string | null }> {
  return call(`/adapters/addon/${encodeURIComponent(token)}/configure/selection`, {
    method: "PUT",
    body: JSON.stringify({ token: selected }),
  });
}
