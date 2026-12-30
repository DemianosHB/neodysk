// Every single setting the search can jump to. `anchor` is the field's DOM id; a field that only shows while a switch
// is on is indexed by that switch. `ui/e2e/settings-search.spec.ts` opens each category and checks every anchor.
import type { MessageKey } from "../../i18n";
import { at, type Slug } from "./model";

export interface SettingEntry {
  /** The category it is on. Absent for what is looked for in Settings but lives elsewhere. */
  slug?: Slug;
  elsewhere?: "account";
  anchor?: string;
  label: MessageKey;
  hint?: MessageKey;
  /** The config key, so it can be pasted into the search. */
  path?: string;
  /** Other words for it, translated: a synonym is a message, never a literal. */
  keywords?: Words;
}

/** Other words people use for a setting. A function each, so the extractor sees the message asked for by name. */
type Words = (t: (key: MessageKey) => string) => string;
const words = {
  api_key: (t) => t("settings.find.api_key"),
  cache: (t) => t("settings.find.cache"),
  category: (t) => t("settings.find.category"),
  connections: (t) => t("settings.find.connections"),
  fallback: (t) => t("settings.find.fallback"),
  language: (t) => t("settings.find.language"),
  media_server: (t) => t("settings.find.media_server"),
  password: (t) => t("settings.find.password"),
  permissions: (t) => t("settings.find.permissions"),
  providers: (t) => t("settings.find.providers"),
  proxy: (t) => t("settings.find.proxy"),
  public_url: (t) => t("settings.find.public_url"),
  rate_limit: (t) => t("settings.find.rate_limit"),
  regex: (t) => t("settings.find.regex"),
  retention: (t) => t("settings.find.retention"),
  strategy: (t) => t("settings.find.strategy"),
  theme: (t) => t("settings.find.theme"),
  timeout: (t) => t("settings.find.timeout"),
  two_factor: (t) => t("settings.find.two_factor"),
} satisfies Record<string, Words>;

export const settingsIndex: readonly SettingEntry[] = [
  { elsewhere: "account", label: "layout.theme.label", keywords: words.theme },
  { elsewhere: "account", label: "layout.language.label", keywords: words.language },
  { slug: "providers", label: "settings.category.providers.title", hint: "settings.category.providers.description", keywords: words.providers },
  { slug: "webdav", anchor: "dav-address", label: "settings.webdav.address" },
  { slug: "webdav", anchor: "dav-user", label: "settings.webdav.user", path: "webdav.user" },
  { slug: "webdav", anchor: "dav-password", label: "settings.webdav.password", path: "webdav.password", keywords: words.password },
  { slug: "webdav", anchor: "dav-ro-user", label: "settings.webdav.read_only.panel", hint: "settings.webdav.read_only.user_hint", path: "webdav.read_only_user" },
  { slug: "webdav", anchor: "dav-download-key", label: "settings.webdav.download_key", hint: "settings.webdav.download_key_hint", path: "webdav.download_key" },
  { slug: "webdav", anchor: "dav-idle-timeout", label: "settings.webdav.idle_timeout", hint: "settings.webdav.idle_timeout_hint", path: "webdav.idle_timeout_seconds", keywords: words.timeout },
  { slug: "webdav", anchor: "dav-client-delete", label: "settings.webdav.client_delete", hint: "settings.webdav.client_delete_hint", path: "webdav.client_delete" },
  { slug: "webdav", anchor: "rclone-rc-enabled", label: "settings.webdav.rclone_notify", hint: "settings.webdav.rclone_notify_hint", path: "rclone_rc.enabled", keywords: words.cache },
  { slug: "mount", anchor: "mount-fuse", label: "settings.mount.fuse", hint: "settings.mount.fuse_hint", path: "mount.fuse" },
  { slug: "mount", anchor: "mount-dir", label: "settings.mount.dir", hint: "settings.mount.dir_hint", path: "mount.dir" },
  { slug: "mount", anchor: "mount-epoch-times", label: "settings.mount.epoch", path: "mount.epoch_times" },
  { slug: "performance", anchor: "performance-preset", label: "performance.preset.label", path: "performance.preset" },
  { slug: "performance", anchor: "read-ahead", label: "performance.read_ahead.label", path: "performance.read_ahead_mb", keywords: words.cache },
  { slug: "performance", anchor: "memory-cache", label: "performance.memory_cache.label", hint: "performance.memory_cache.hint", path: "performance.memory_cache_enabled", keywords: words.cache },
  { slug: "performance", anchor: "disk-cache", label: "performance.disk_cache.label", hint: "performance.disk_cache.hint", path: "performance.disk_cache_enabled", keywords: words.cache },
  { slug: "performance", anchor: "download-limit", label: "performance.download.limit", hint: "performance.download_limit.hint", path: "network.download_limit_mb_per_s", keywords: words.rate_limit },
  { slug: "performance", anchor: "connection-cap", label: "performance.connections.enable", hint: "performance.connections.hint", path: "network.max_connections", keywords: words.connections },
  { slug: "performance", anchor: "read-ahead-memory", label: "performance.advanced.read_ahead_memory", hint: "performance.advanced.read_ahead_memory_hint", path: "performance.read_ahead_memory_mb", keywords: words.cache },
  { slug: "performance", anchor: "meta-cache-size", label: "performance.metadata.label", path: "performance.meta_cache_mb", keywords: words.cache },
  { slug: "performance", anchor: "read-ahead-races", label: "performance.advanced.read_ahead_hedges", hint: "performance.advanced.read_ahead_hedges_hint", path: "performance.read_ahead_hedges" },
  { slug: "performance", anchor: "fuse-readahead", label: "performance.advanced.fuse_readahead", hint: "performance.advanced.fuse_readahead_hint", path: "performance.fuse_max_readahead_kb" },
  { slug: "performance", anchor: "fuse-background", label: "performance.advanced.fuse_background", hint: "performance.advanced.fuse_background_hint", path: "performance.fuse_max_background", keywords: words.connections },
  { slug: "library", anchor: "import-strategy", label: "settings.library.strategy.label", keywords: words.strategy },
  { slug: "library", anchor: "library-dirs", label: "settings.library.dirs.label", hint: "settings.library.dirs.hint", path: "imports.library_dirs" },
  { slug: "library", anchor: "season-pack-split", label: "settings.library.season_packs.split", hint: "settings.library.season_packs.split_hint", path: "imports.season_pack_split" },
  { slug: "library", anchor: "imports-umask", label: "settings.library.permissions.umask", hint: "settings.library.permissions.umask_hint", path: "imports.umask", keywords: words.permissions },
  { slug: "library", anchor: "import-strategy", label: "settings.library.strm.panel", hint: "settings.library.strm.dir_hint", path: "imports.strm_dir", keywords: words.strategy },
  { slug: "imports", anchor: "queue-concurrency", label: "settings.imports.concurrency", path: "queue.concurrency" },
  { slug: "imports", anchor: "health-import-percent", label: "settings.imports.sample", path: "health.import_check_percent" },
  { slug: "imports", anchor: "queue-verify-offsets", label: "settings.imports.verify_offsets", hint: "settings.imports.verify_offsets_hint", path: "queue.verify_article_offsets" },
  { slug: "imports", anchor: "queue-blocklist", label: "settings.imports.blocklist", path: "queue.extra_blocklist" },
  { slug: "imports", anchor: "queue-retention", label: "settings.imports.retention", hint: "settings.imports.retention_hint", path: "queue.nzb_retention_days", keywords: words.retention },
  { slug: "imports", anchor: "queue-history-retention", label: "settings.imports.history_retention", path: "queue.history_retention_days", keywords: words.retention },
  { slug: "imports", anchor: "queue-management", label: "settings.imports.clear_stuck", path: "arr.queue_management" },
  { slug: "imports", anchor: "remove-unimportable", label: "settings.imports.remove_unimportable", path: "arr.remove_unimportable" },
  { slug: "health", anchor: "health-enabled", label: "settings.health.routine", hint: "settings.health.routine_hint", path: "health.enabled" },
  { slug: "health", anchor: "health-percent", label: "settings.health.sample", hint: "settings.health.sample_hint", path: "health.check_percent" },
  { slug: "health", anchor: "health-media", label: "settings.health.media", hint: "settings.health.media_hint", path: "health.media_probe" },
  { slug: "health", anchor: "health-categories", label: "settings.health.categories.title", hint: "settings.health.categories.hint", path: "health.categories" },
  { slug: "health", anchor: "health-repair", label: "settings.health.auto_repair", hint: "settings.health.auto_repair_hint", path: "health.auto_repair" },
  { slug: "health", anchor: "health-tolerance", label: "settings.health.tolerance", hint: "settings.health.tolerance_hint", path: "health.degraded_tolerance" },
  { slug: "download-client", anchor: "sab-host", label: "settings.sab.host" },
  { slug: "download-client", anchor: "sab-key", label: "settings.sab.api_key", path: "sab.api_key", keywords: words.api_key },
  { slug: "download-client", anchor: "categories", label: "settings.sab.categories_available", path: "sab.categories", keywords: words.category },
  { slug: "download-client", anchor: "manual-category", label: "settings.sab.default_category", path: "sab.manual_category", keywords: words.category },
  { slug: "download-client", anchor: "fallback-url", label: "settings.sab_fallback.title", path: "sab_fallback.url", keywords: words.fallback },
  { slug: "download-client", anchor: "fallback-categories", label: "settings.sab_fallback.categories", path: "sab_fallback.categories", keywords: words.category },
  { slug: "play", anchor: "play-stream-mode", label: "settings.play.stream_mode.label", hint: "settings.play.stream_mode.hint", path: "play.streamMode" },
  { slug: "play", anchor: "play-verify-mode", label: "settings.play.verify.label", hint: "settings.play.verify.hint", path: "play.verifyMode" },
  { slug: "play", anchor: "play-max-connections", label: "settings.play.max_connections_per_stream.label", hint: "settings.play.max_connections_per_stream.hint", path: "play.maxConnectionsPerStream", keywords: words.connections },
  { slug: "play", anchor: "play-prefer-subtitles", label: "settings.play.subtitles.label", hint: "settings.play.subtitles.hint", path: "play.preferSubtitles" },
  { slug: "play", anchor: "play-watchdog", label: "settings.play.watchdog.label", hint: "settings.play.watchdog.hint", path: "play.watchdogEnabled", keywords: words.fallback },
  { slug: "play", anchor: "play-next-episode", label: "settings.play.next_episode.label", hint: "settings.play.next_episode.hint", path: "play.prepareNextEpisode" },
  { slug: "play", anchor: "play-emit-nzb-url", label: "settings.play.native_nzb.label", hint: "settings.play.native_nzb.hint", path: "play.emitNzbUrl" },
  { slug: "play", anchor: "play-exclude", label: "settings.play.exclude.label", hint: "settings.play.exclude.hint", path: "play.excludePatterns", keywords: words.regex },
  { slug: "play", anchor: "play-verify-samples", label: "settings.play.samples.label", hint: "settings.play.samples.hint_v2", path: "play.verifySampleCount" },
  { slug: "play", anchor: "play-budget", label: "settings.play.budget.label", hint: "settings.play.budget.hint_v2", path: "play.totalBudgetSeconds", keywords: words.timeout },
  { slug: "play", anchor: "play-inspect-timeout", label: "settings.play.inspect.label", hint: "settings.play.inspect.hint", path: "play.archiveInspectTimeoutSeconds", keywords: words.timeout },
  { slug: "play", anchor: "play-inspect-per-gb", label: "settings.play.inspect_per_gb.label", hint: "settings.play.inspect_per_gb.hint", path: "play.archiveInspectTimeoutSecondsPerGb", keywords: words.timeout },
  { slug: "play", anchor: "play-nzb-fetch", label: "settings.play.nzb_fetch.label", hint: "settings.play.nzb_fetch.hint", path: "play.nzbFetchTimeoutSeconds", keywords: words.timeout },
  { slug: "play", anchor: "play-hedge", label: "settings.play.hedge.label", hint: "settings.play.hedge.hint", path: "play.hedgeDelaySeconds" },
  { slug: "play", anchor: "play-max-candidates", label: "settings.play.max_candidates.label", hint: "settings.play.max_candidates.hint_v2", path: "play.maxCandidates" },
  { slug: "play", anchor: "play-library-failover", label: "settings.play.library_failover.label", hint: "settings.play.library_failover.hint", path: "play.libraryFailoverPerHour", keywords: words.fallback },
  { slug: "play", anchor: "play-max-attempts", label: "settings.play.max_attempts.label", hint: "settings.play.max_attempts.hint_v2", path: "play.maxAttempts", keywords: words.fallback },
  { slug: "play", anchor: "play-stall-marking", label: "settings.play.stall_marking.label", hint: "settings.play.stall_marking.hint", path: "play.stallNegativeMarkingEnabled" },
  { slug: "play", anchor: "play-abandon-marking", label: "settings.play.abandon_marking.label", hint: "settings.play.abandon_marking.hint", path: "play.abandonMarkingEnabled" },
  { slug: "play", anchor: "play-stall-minutes", label: "settings.play.stall_marking_lifetime.label", hint: "settings.play.stall_marking_lifetime.hint_v2", path: "play.stallNegativeMarkingMinutes" },
  { slug: "play", anchor: "play-neg-cache", label: "settings.play.negative_cache.label", hint: "settings.play.negative_cache.hint_v2", path: "play.candidateNegativeCacheMinutes", keywords: words.cache },
  { slug: "play", anchor: "play-res-cache", label: "settings.play.resolution_cache.label", hint: "settings.play.resolution_cache.hint_v2", path: "play.resolutionCacheTtlHours", keywords: words.cache },
  { slug: "preflight", anchor: "preflight-mode", label: "settings.preflight.mode.label", hint: "settings.preflight.mode.hint", path: "preflight.mode" },
  { slug: "preflight", anchor: "preflight-max-attempts", label: "settings.preflight.max_attempts.label", hint: "settings.preflight.max_attempts.hint_v2", path: "preflight.maxAttempts" },
  { slug: "preflight", anchor: "preflight-parallel-checks", label: "settings.preflight.parallel_checks.label", hint: "settings.preflight.parallel_checks.hint", path: "preflight.parallelChecks", keywords: words.connections },
  { slug: "preflight", anchor: "preflight-ttl", label: "settings.preflight.ttl.label", hint: "settings.preflight.ttl.hint", path: "preflight.ttlSeconds", keywords: words.cache },
  { slug: "preflight", anchor: "preflight-indexer-wait", label: "settings.preflight.indexer_wait.label", hint: "settings.preflight.indexer_wait.hint", path: "preflight.indexerMaxWaitSeconds", keywords: words.timeout },
  { slug: "preflight", anchor: "preflight-stream-wait", label: "settings.preflight.stream_wait.label", hint: "settings.preflight.stream_wait.hint", path: "preflight.streamWaitMs", keywords: words.timeout },
  { slug: "preflight", anchor: "preflight-stream-deadline", label: "settings.preflight.stream_deadline.label", hint: "settings.preflight.stream_deadline.hint", path: "preflight.streamDeadlineMs", keywords: words.timeout },
  { slug: "grab", anchor: "grab-stall-failover", label: "settings.grab.stall_failover.label", hint: "settings.grab.stall_failover.hint", path: "grab.stallFailoverEnabled", keywords: words.fallback },
  { slug: "grab", anchor: "grab-window", label: "settings.grab.window.label", hint: "settings.grab.window.hint", path: "grab.stallFailoverWindowSeconds", keywords: words.timeout },
  { slug: "grab", anchor: "grab-ceiling", label: "settings.grab.ceiling.label", hint: "settings.grab.ceiling.hint", path: "grab.stallFailoverCeilingSeconds" },
  { slug: "repair", anchor: "repair-readahead", label: "settings.repair.readahead.label", hint: "settings.repair.readahead.hint", path: "repair.readahead_enabled" },
  { slug: "repair", anchor: "repair-readahead-window", label: "settings.repair.window.label", hint: "settings.repair.window.hint", path: "repair.readahead_window_seconds" },
  { slug: "search", anchor: "search-exclude", label: "settings.search.exclude.label", hint: "settings.search.exclude.hint", path: "search.exclude_patterns", keywords: words.regex },
  { slug: "search", anchor: "search-user-agent", label: "settings.search.retrieval_agent.label", hint: "settings.search.retrieval_agent.hint", path: "search.user_agent" },
  { slug: "search", anchor: "search-search-user-agent", label: "settings.search.search_agent.label", hint: "settings.search.search_agent.hint", path: "search.search_user_agent" },
  { slug: "search", anchor: "search-resolvers", label: "settings.search.resolvers.label", hint: "settings.search.resolvers.hint", path: "search.resolvers_enabled" },
  { slug: "search", anchor: "search-tmdb-key", label: "settings.search.tmdb_key.label", hint: "settings.search.tmdb_key.hint", path: "search.tmdb_api_key", keywords: words.api_key },
  { slug: "search", anchor: "search-availability-read", label: "settings.search.availability_read.label", hint: "settings.search.availability_read.hint", path: "search.availability_read" },
  { slug: "search", anchor: "search-availability-report", label: "settings.search.availability_report.label", hint: "settings.search.availability_report.hint", path: "search.availability_report" },
  { slug: "search", anchor: "search-availability-key", label: "settings.search.availability_key.label", hint: "settings.search.availability_key.hint", path: "search.availability_api_key", keywords: words.api_key },
  { slug: "search", anchor: "search-availability-url", label: "settings.search.availability_url.label", hint: "settings.search.availability_url.hint", path: "search.availability_url" },
  { slug: "search", anchor: "search-result-cache", label: "settings.search.result_cache.label", hint: "settings.search.result_cache.hint", path: "search.result_cache_seconds", keywords: words.cache },
  { slug: "watchtower", anchor: "wt-enabled", label: "settings.watchtower.enabled", hint: "settings.watchtower.enabled_hint", path: "watchtower.enabled" },
  { slug: "watchtower", anchor: "wt-profile", label: "settings.watchtower.search_profile.label", hint: "settings.watchtower.search_profile.hint", path: "watchtower.profileToken" },
  { slug: "watchtower", anchor: "wt-fallback", label: "settings.watchtower.episode_fallback.label", hint: "settings.watchtower.episode_fallback.hint", path: "watchtower.seasonBundleFallback", keywords: words.fallback },
  { slug: "nntp", anchor: "nntp-enabled", label: "settings.nntp_listener.enabled", path: "nntp_listener.enabled", keywords: words.connections },
  { slug: "notifications", label: "settings.category.notifications.title", hint: "settings.category.notifications.description", keywords: words.media_server },
  { slug: "access", anchor: "auth-mode", label: "settings.access.mode.label", path: "auth.mode" },
  { slug: "access", anchor: "password-change", label: "settings.access.password.label", hint: "settings.access.password.hint", keywords: words.password },
  { slug: "access", anchor: "two-factor", label: "settings.access.totp.label", hint: "settings.access.totp.hint", keywords: words.two_factor },
  { slug: "access", anchor: "passkeys", label: "settings.access.passkeys.label", keywords: words.two_factor },
  { slug: "access", anchor: "ip-block-enabled", label: "settings.access.ip_block.enabled", hint: "settings.access.ip_block.enabled_hint", path: "auth.ip_block.enabled", keywords: words.rate_limit },
  { slug: "access", anchor: "login-alert-enabled", label: "settings.access.login_alert.enabled", hint: "settings.access.login_alert.enabled_hint", path: "auth.login_alert.enabled" },
  { slug: "access", anchor: "oidc-issuer", label: "settings.access.sso.issuer", hint: "settings.access.sso.issuer_hint", path: "auth.oidc.issuer" },
  { slug: "access", anchor: "oidc-scopes", label: "settings.access.sso.scopes", path: "auth.oidc.scopes" },
  { slug: "access", anchor: "oidc-role-claim", label: "settings.access.sso.role_claim", hint: "settings.access.sso.role_claim_hint", path: "auth.oidc.role_claim" },
  { slug: "access", anchor: "admin-key", label: "settings.access.api.key", hint: "settings.access.api.key_hint", path: "auth.api_key", keywords: words.api_key },
  { slug: "access", anchor: "prometheus", label: "settings.access.prometheus", path: "metrics.prometheus" },
  { slug: "network", anchor: "public-url", label: "settings.network.public_url", hint: "settings.network.public_url_hint", path: "network.public_url", keywords: words.public_url },
  { slug: "network", anchor: "url-base", label: "settings.network.url_base", hint: "settings.network.url_base_hint", path: "network.url_base", keywords: words.proxy },
  { slug: "network", anchor: "trusted-proxies", label: "settings.network.proxies", path: "network.trusted_proxies", keywords: words.proxy },
  { slug: "network", anchor: "proxy-socks5", label: "settings.network.socks5", hint: "settings.network.socks5_hint", path: "proxy.socks5" },
  { slug: "network", anchor: "fetch-allow-private", label: "settings.network.fetch_allow_private", hint: "settings.network.fetch_allow_private_hint_v2", path: "network.fetch_allow_private" },
  { slug: "network", anchor: "security-headers", label: "settings.network.security_headers.label", hint: "settings.network.security_headers.hint", path: "network.security_headers" },
  { slug: "network", anchor: "fetch-allowlist", label: "settings.network.fetch_allowlist", hint: "settings.network.fetch_allowlist_hint", path: "network.fetch_allowlist_enabled" },
  { slug: "tls", anchor: "tls-https", label: "settings.tls.https", path: "tls.https_enabled" },
  { slug: "tls", anchor: "tls-port", label: "settings.tls.port", path: "tls.https_port" },
  { slug: "tls", anchor: "tls-cert", label: "settings.tls.cert_file", path: "tls.cert_file" },
];

/** The defaults of the settings behind "Advanced settings", to say how many differ. Checked against the reference. */
export const advancedDefaults = {
  "play.verifySampleCount": 3,
  "play.totalBudgetSeconds": 30,
  "play.archiveInspectTimeoutSeconds": 20,
  "play.archiveInspectTimeoutSecondsPerGb": 2,
  "play.nzbFetchTimeoutSeconds": 30,
  "play.hedgeDelaySeconds": 3,
  "play.maxCandidates": 3,
  "play.maxAttempts": 10,
  "play.libraryFailoverPerHour": 0,
  "play.stallNegativeMarkingEnabled": false,
  "play.abandonMarkingEnabled": true,
  "play.stallNegativeMarkingMinutes": 15,
  "play.candidateNegativeCacheMinutes": 5,
  "play.resolutionCacheTtlHours": 168,
  "preflight.ttlSeconds": 120,
  "preflight.indexerMaxWaitSeconds": 5,
  "preflight.streamWaitMs": 2000,
  "preflight.streamDeadlineMs": 4000,
  "auth.login_alert.min_interval_seconds": 300,
} as const;

/** The same for single sign-on, which the reference documents as one object. */
export const ssoDefaults = {
  "auth.oidc.redirect_uri": "",
  "auth.oidc.scopes": "openid profile email",
  "auth.oidc.username_claim": "preferred_username",
  "auth.oidc.role_claim": "",
  "auth.oidc.admin_role": "",
  "auth.oidc.user_role": "",
} as const;

/** The factory values of the advanced imports, health and mount fields. */
export const tuningDefaults = {
  "health.import_check_percent": 5,
  "queue.verify_article_offsets": false,
  "queue.history_retention_days": 30,
  "queue.nzb_retention_days": 30,
  "health.check_percent": 5,
  "health.par2_repair": false,
  "mount.epoch_times": false,
  "webdav.client_delete": false,
} as const;

/** How many of the settings under `prefix` are not at their default. */
export function changedFrom(defaults: Readonly<Record<string, unknown>>, settings: unknown, prefix: string): number {
  return Object.entries(defaults).filter(([path, value]) => path.startsWith(prefix) && at(settings, path) !== value).length;
}
