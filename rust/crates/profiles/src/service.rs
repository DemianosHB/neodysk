//! Profile-scoped search execution, ported from `backend/Services/SearchProfileService.cs`
//! (v1 fork): per-indexer paged Newznab queries (100/page, max 50 pages), per-indexer hit
//! limits + rate limiting, exclude patterns, dedupe by `NzbUrl`, quality/audio ordering,
//! strict identity matching, fallback text queries, IMDB/external-ID query building and the
//! free-text query behind the addon's searchable catalog (#318).
//!
//! Watchtower candidate warming, Warden dead-hiding and preflight start are hook-driven;
//! the corresponding hooks (`warmer`/`is_dead`/`on_preflight`) are optional and wired by
//! the app (Phase 3).

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Duration;

use futures_util::future::BoxFuture;
use infinidysk_db::Db;
use jiff::{Span, Timestamp};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;

use infinidysk_indexer::models::{ConnectionDetails, IndexerConfig};
use infinidysk_indexer::{NewznabClient, filter};
use infinidysk_search::audio;
use infinidysk_search::profile::{FallbackMode, Profile, ProfileConfig};
use infinidysk_search::result::SearchResult;
use infinidysk_search::sorter::{self, QualitySortMode};

use crate::access::{Access, AccessTokens};
use crate::cache::{Candidate, ResolutionCache};
use crate::exclude::{self, ParsedPattern};
use crate::filename;
use crate::filename::{Verdict, Wanted};
use crate::health::{self, IndexerHealth};
use crate::hits::{HitTracker, HitType};
use crate::identity::{self, ExpectedIdentity};
use crate::merge;
use crate::ratelimit::RateLimiter;
use crate::resolvers::{EpisodeInfo, Resolvers};
use crate::selection::AddonSelections;
use infinidysk_search::rules::{Arranged, Kind};

/// Newznab caps a single request at 100 results (v1 `SearchPageSize`).
const SEARCH_PAGE_SIZE: usize = 100;
/// Hard runaway guard for paging (v1 `MaxSearchPages`).
const MAX_SEARCH_PAGES: usize = 50;

/// Snapshot of the config the search service reads, replaced atomically on config change
/// (v1 reads `ConfigManager` per request).
#[derive(Debug, Clone, PartialEq, Eq)]
#[allow(clippy::struct_excessive_bools, reason = "independent user toggles")]
pub struct SearchSettings {
    pub profiles: ProfileConfig,
    pub indexers: IndexerConfig,
    /// Raw multi-line exclude patterns (`search.exclude-patterns`, falling back to
    /// `play.exclude-patterns` in v1 — the app resolves the fallback).
    pub exclude_patterns_raw: String,
    /// v1 `GetSearchUserAgent()` default `nzbdav/{version}`.
    pub search_user_agent: String,
    /// v1 `GetUserAgent()` default `SABnzbd/5.2.0`.
    pub user_agent: String,
    /// v1 `IsWatchtowerEnabled()` — gates the `warmer` candidate-warming hook.
    pub watchtower_enabled: bool,
    /// v1 `IsWardenHideDeadEnabled()` — gates the `is_dead` filter hook.
    pub warden_hide_dead: bool,
    /// `search.result_cache_seconds` (#761): how long [`SearchService::search`] reuses a
    /// result for the same profile, type, id and query. 0 turns the cache off.
    pub result_cache_seconds: u32,
    /// `addon.require_access_tokens` (#794): a search profile's own token no longer opens
    /// the addon, Newznab and play routes; only per-person access tokens do.
    pub require_access_tokens: bool,
    /// `search.merge_identical_releases` (#1375), see [`crate::merge`].
    pub merge_identical_releases: bool,
}

impl Default for SearchSettings {
    fn default() -> Self {
        Self {
            profiles: ProfileConfig::default().normalized(),
            indexers: IndexerConfig::default(),
            exclude_patterns_raw: String::new(),
            search_user_agent: format!("nzbdav/{}", env!("CARGO_PKG_VERSION")),
            user_agent: "SABnzbd/5.2.0".to_owned(),
            watchtower_enabled: false,
            warden_hide_dead: false,
            result_cache_seconds: 0,
            require_access_tokens: false,
            merge_identical_releases: true,
        }
    }
}

/// What a URL token resolves to: the profile it searches with and, for an access token,
/// who it is for.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Resolved {
    pub profile_token: String,
    /// The label of the access token; `None` for a bare profile token.
    pub label: Option<String>,
    /// The access token's id; `None` for a bare profile token.
    pub access_id: Option<uuid::Uuid>,
}

/// v1 `SearchProfileService.IndexerHit`.
#[derive(Debug, Clone)]
pub struct IndexerHit {
    pub indexer_name: String,
    pub indexer_user_agent: String,
    pub indexer_proxy_url: Option<String>,
    pub item: SearchResult,
}

/// v1 `SearchProfileService.SearchResult`.
#[derive(Debug, Clone)]
pub struct SearchOutcome {
    pub profile_token: String,
    pub r#type: String,
    pub id: String,
    pub candidates: Vec<Candidate>,
    pub play_tokens: Vec<String>,
}

/// Warden hook (Phase 3): fingerprint inputs (size, poster, `usenet_date`) → dead anywhere?
pub type IsDeadHook = Arc<dyn Fn(i64, Option<&str>, Option<Timestamp>) -> bool + Send + Sync>;
/// Preflight hook (Phase 3): called with the candidate list when a search starts one.
pub type PreflightHook = Arc<dyn Fn(&str, &str, &str, &[Candidate]) + Send + Sync>;
/// Watchtower hook (Phase 3): wanted-item key (`{type}:{id}` or `season:{imdb}:{season}`) →
/// the item's verified-available shortlist picks as warm candidates (v1 reads
/// `WantedItems.Shortlist` pointers with verdict `available`).
pub type WarmerHook = Arc<
    dyn for<'a> Fn(&'a str, &'a CancellationToken) -> BoxFuture<'a, Vec<Candidate>> + Send + Sync,
>;

pub struct SearchService {
    settings: RwLock<SearchSettings>,
    exclude: RwLock<Vec<ParsedPattern>>,
    rate_limiter: RateLimiter,
    hit_tracker: HitTracker,
    cache: ResolutionCache,
    /// The profile each Stremio addon installation searches with (#316).
    selections: AddonSelections,
    /// Per-person access tokens that stand for one profile each (#794).
    access: AccessTokens,
    resolvers: Resolvers,
    is_dead: std::sync::RwLock<Option<IsDeadHook>>,
    on_preflight: std::sync::RwLock<Option<PreflightHook>>,
    warmer: std::sync::RwLock<Option<WarmerHook>>,
    /// Short-lived search results (#761), see [`SearchService::search`].
    result_cache: std::sync::Mutex<HashMap<String, CachedSearch>>,
    indexer_health: IndexerHealth,
}

/// Upper bound of [`SearchService::result_cache`]; expired entries go first, then the oldest.
const RESULT_CACHE_MAX_ENTRIES: usize = 256;

struct CachedSearch {
    stored_at: std::time::Instant,
    outcome: Arc<SearchOutcome>,
    /// Whether the preflight hook already ran for this result's candidates.
    preflight_started: Arc<AtomicBool>,
    /// Kept past the TTL until then: a result prepared for later (#1259).
    held_until: Option<std::time::Instant>,
}

impl CachedSearch {
    fn is_fresh(&self, ttl: Duration) -> bool {
        self.stored_at.elapsed() < ttl
            || self
                .held_until
                .is_some_and(|until| until > std::time::Instant::now())
    }
}

/// Frees a place in a full result cache: what expired, else the oldest entry, a held one
/// only when all are held.
fn make_room(cache: &mut HashMap<String, CachedSearch>, ttl: Duration) {
    if cache.len() < RESULT_CACHE_MAX_ENTRIES {
        return;
    }
    cache.retain(|_, c| c.is_fresh(ttl));
    if cache.len() >= RESULT_CACHE_MAX_ENTRIES
        && let Some(oldest) = cache
            .iter()
            .min_by_key(|(_, c)| {
                let held = c
                    .held_until
                    .is_some_and(|until| until > std::time::Instant::now());
                (held, c.stored_at)
            })
            .map(|(k, _)| k.clone())
    {
        cache.remove(&oldest);
    }
}

impl SearchService {
    #[must_use]
    pub fn new(settings: SearchSettings, resolvers: Resolvers) -> Self {
        let exclude = exclude::compile_lines(&settings.exclude_patterns_raw);
        Self {
            settings: RwLock::new(settings),
            exclude: RwLock::new(exclude),
            rate_limiter: RateLimiter::new(),
            hit_tracker: HitTracker::new(),
            cache: ResolutionCache::new(),
            selections: AddonSelections::new(),
            access: AccessTokens::new(),
            resolvers,
            is_dead: std::sync::RwLock::new(None),
            on_preflight: std::sync::RwLock::new(None),
            warmer: std::sync::RwLock::new(None),
            result_cache: std::sync::Mutex::new(HashMap::new()),
            indexer_health: IndexerHealth::default(),
        }
    }

    #[must_use]
    pub fn with_hooks(
        self,
        is_dead: Option<IsDeadHook>,
        on_preflight: Option<PreflightHook>,
    ) -> Self {
        self.install_hooks(is_dead, on_preflight);
        self
    }

    /// Installs the Phase-3 hooks after construction (the app builds the orchestrator around
    /// this service, so hooks cannot be passed to the constructor).
    pub fn install_hooks(&self, is_dead: Option<IsDeadHook>, on_preflight: Option<PreflightHook>) {
        if let Ok(mut g) = self.is_dead.write() {
            *g = is_dead;
        }
        if let Ok(mut g) = self.on_preflight.write() {
            *g = on_preflight;
        }
    }

    /// Installs the watchtower warming hook (the app wires it once the DB-backed
    /// watchtower store exists).
    pub fn install_warmer(&self, warmer: Option<WarmerHook>) {
        if let Ok(mut g) = self.warmer.write() {
            *g = warmer;
        }
    }

    /// Replaces the config snapshot (and recompiles the exclude patterns) when it changed.
    pub async fn apply_settings(&self, settings: SearchSettings) {
        if *self.settings.read().await != settings {
            self.update_settings(settings).await;
        }
    }

    /// Replaces the config snapshot and recompiles the exclude patterns.
    pub async fn update_settings(&self, settings: SearchSettings) {
        let exclude = exclude::compile_lines(&settings.exclude_patterns_raw);
        *self.exclude.write().await = exclude;
        *self.settings.write().await = settings;
    }

    #[must_use]
    pub fn hit_tracker(&self) -> &HitTracker {
        &self.hit_tracker
    }

    #[must_use]
    pub fn rate_limiter(&self) -> &RateLimiter {
        &self.rate_limiter
    }

    #[must_use]
    pub fn cache(&self) -> &ResolutionCache {
        &self.cache
    }

    /// Keeps the cached result that issued `outcome`'s play tokens for `keep`, so a
    /// result searched ahead still answers when it is asked for (#1259). Nothing happens
    /// while the result cache is off.
    pub fn hold_result(&self, outcome: &SearchOutcome, keep: Duration) {
        let mut cache = self
            .result_cache
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        for cached in cache.values_mut() {
            if cached.outcome.play_tokens == outcome.play_tokens {
                cached.held_until = Some(std::time::Instant::now() + keep);
            }
        }
    }

    /// The profile picks of the Stremio addon installations (#316).
    #[must_use]
    pub fn selections(&self) -> &AddonSelections {
        &self.selections
    }

    /// Which indexers fail, judged by the searches and downloads made anyway.
    #[must_use]
    pub fn indexer_health(&self) -> &IndexerHealth {
        &self.indexer_health
    }

    /// Installs the database handle so the hit tracker, the play-token cache and the
    /// addon profile picks persist (#63, #316); `resolution_ttl` is the play-token
    /// retention window (`play.resolution-cache-ttl-hours`).
    pub fn install_db(&self, db: Db, resolution_ttl: Span) {
        self.hit_tracker.set_db(db.clone());
        self.cache.set_db(db.clone(), resolution_ttl);
        self.selections.set_db(db.clone());
        self.access.set_db(db);
    }

    /// Loads the persisted API hits, play-token groups and addon profile picks into memory
    /// after a restart (#63, #316). Returns `(hits loaded, groups loaded, selections
    /// loaded)`; failures are logged by the trackers.
    pub async fn hydrate_persistence(&self) -> (usize, usize, usize) {
        let hits = self.hit_tracker.hydrate().await;
        let groups = self.cache.hydrate(Timestamp::now()).await;
        let tokens: Vec<String> = self
            .settings
            .read()
            .await
            .profiles
            .profiles
            .iter()
            .map(|p| p.token.clone())
            .collect();
        let selections = self.selections.hydrate(&tokens).await;
        let access = self.access.hydrate().await;
        tracing::debug!(access, "loaded the addon access tokens");
        (hits, groups, selections)
    }

    /// Every configured search profile, for the addon's configure page (#316).
    pub async fn profiles(&self) -> Vec<Profile> {
        self.settings.read().await.profiles.profiles.clone()
    }

    /// The profile whose indexers, ordering and fallbacks serve `profile` (#316): the pick
    /// from the addon's configure page while that profile still exists, else `profile`
    /// itself. The token of the addon installation stays the profile token of everything it
    /// produces (play tokens, the NZB proxy, failover order), so only the search settings
    /// come from the selected profile.
    async fn serving_profile(&self, profile: Profile) -> Profile {
        let Some(selected) = self.selections.get(&profile.token) else {
            return profile;
        };
        let picked = self
            .settings
            .read()
            .await
            .profiles
            .find_by_token(&selected)
            .cloned();
        picked.unwrap_or(profile)
    }

    #[must_use]
    pub fn resolvers(&self) -> &Resolvers {
        &self.resolvers
    }

    /// The episode a series content id (`{id}:{season}:{episode}`, or
    /// `{anime provider}:{id}:{episode}`) asks for, in every form a release may name it.
    pub async fn wanted(&self, id: &str, ct: &CancellationToken) -> Option<Wanted> {
        let parts: Vec<&str> = id.split(':').collect();
        let number = |i: usize| parts.get(i).and_then(|p| p.parse::<i32>().ok());
        if let [provider @ ("kitsu" | "mal" | "anilist"), show, _] = parts.as_slice() {
            let episode = number(2)?;
            let season = match show.parse() {
                Ok(show) => self
                    .resolvers
                    .external
                    .resolve(provider, show, ct)
                    .await
                    .map_or(1, |m| m.season),
                Err(_) => 1,
            };
            let mut wanted = Wanted::new(season, episode);
            wanted.absolute = Some(episode);
            return Some(wanted);
        }
        let (season, episode) = match parts.len() {
            0..=2 => return None,
            n => (number(n - 2)?, number(n - 1)?),
        };
        let mut wanted = Wanted::new(season, episode);
        // The search resolves a `tmdb:` id to its IMDb id; playback takes the same one.
        let imdb = match parts.as_slice() {
            [provider @ "tmdb", show, _, _] => self
                .resolvers
                .imdb_for_external_id("series", &format!("{provider}:{show}"), ct)
                .await
                .and_then(|id| strip_imdb_prefix(&id)),
            _ => strip_imdb_prefix(parts[0]),
        };
        if let Some(imdb) = imdb {
            let info = self
                .resolvers
                .episodes
                .info(&imdb, season, episode, ct)
                .await;
            wanted.absolute = info.absolute.or(wanted.absolute);
            wanted.air_date = info.air_date;
        }
        Some(wanted)
    }

    /// The per-person access tokens (#794).
    #[must_use]
    pub fn access(&self) -> &AccessTokens {
        &self.access
    }

    /// The profile and person a URL token stands for under `settings`.
    fn pick(
        settings: &SearchSettings,
        access: Option<&Access>,
        url_token: &str,
    ) -> Option<(String, Option<String>)> {
        if let Some(access) = access {
            settings.profiles.find_by_token(&access.profile_token)?;
            return Some((access.profile_token.clone(), Some(access.label.clone())));
        }
        if settings.require_access_tokens {
            return None;
        }
        let profile = settings.profiles.find_by_token(url_token)?;
        Some((profile.token.clone(), None))
    }

    /// What a `{token}` URL segment of the addon, Newznab and play routes stands for (#794):
    /// an access token (its profile and who it is for), else a profile token while
    /// `addon.require_access_tokens` is off. `None` is an unknown token, a revoked one, a
    /// profile that no longer exists, or a bare profile token while access tokens are
    /// required; the route answers all of them with the same 404.
    pub async fn resolve(&self, url_token: &str) -> Option<Resolved> {
        let access = self.access.resolve(url_token);
        let (profile_token, label) =
            Self::pick(&*self.settings.read().await, access.as_ref(), url_token)?;
        let access_id = access.as_ref().map(|a| a.id);
        if let Some(access) = access {
            self.access.touch(access.id);
        }
        Some(Resolved {
            profile_token,
            label,
            access_id,
        })
    }

    /// The names of the enabled indexers the profile `token` asks, or `None` for an unknown token.
    pub async fn profile_indexers(&self, token: &str) -> Option<Vec<String>> {
        let s = self.settings.read().await;
        let profile = s.profiles.find_by_token(token)?;
        Some(
            selected_indexers(&s.indexers, profile)
                .into_iter()
                .map(|x| x.name)
                .collect(),
        )
    }

    /// `hits` as the profile `token` lists them: excluded names dropped, one entry per NZB
    /// or per release (#1375), in the profile's order, with what its rules leave out listed
    /// apart. The map counts the indexers of a merged release by the listed NZB URL.
    /// `None` for an unknown token.
    pub async fn arrange_for_profile(
        &self,
        token: &str,
        hits: &[Vec<IndexerHit>],
    ) -> Option<(Arranged<IndexerHit>, HashMap<String, usize>)> {
        let (profile, indexers) = {
            let s = self.settings.read().await;
            let profile = s.profiles.find_by_token(token)?.clone();
            let indexers = selected_indexers(&s.indexers, &profile);
            drop(s);
            (profile, indexers)
        };
        let exclude = self.exclude.read().await.clone();
        let prefer_downloaded = indexers.iter().any(|x| {
            x.filter
                .as_ref()
                .is_some_and(|f| f.enabled && f.prefer_downloaded)
        });
        let audio = audio::normalize_preferred(profile.preferred_audio_languages.as_deref());
        let sorted = dedupe_and_sort(
            hits,
            &exclude,
            profile.quality_sort,
            prefer_downloaded,
            &audio,
        )
        .await;
        let (sorted, indexers) = self.merge_hits(sorted).await;
        let arranged = profile.rules.apply(
            sorted,
            |h| h.item.title.as_str(),
            |h| h.item.size,
            |h| h.item.posted,
            |h| language_tier(&audio, h.item.language.as_deref(), &h.item.title),
            |h| h.item.grabs.unwrap_or(0),
            |h| Kind::of_name(&h.item.title),
        );
        Some((arranged, indexers))
    }

    /// One hit per release when `search.merge_identical_releases` is on, and by the NZB
    /// URL of each merged one how many indexers list it (#1375).
    pub async fn merge_hits(
        &self,
        hits: Vec<IndexerHit>,
    ) -> (Vec<IndexerHit>, HashMap<String, usize>) {
        let mut indexers = HashMap::new();
        let (merge_releases, configured) = {
            let settings = self.settings.read().await;
            (
                settings.merge_identical_releases,
                settings.indexers.indexers.clone(),
            )
        };
        if !merge_releases {
            return (hits, indexers);
        }
        let out = self.out_of_downloads(&configured, Timestamp::now()).await;
        let merged = merge::group(hits, release_of)
            .into_iter()
            .map(|mut members| {
                let names: HashSet<&str> = members.iter().map(source_of).collect();
                if names.len() > 1 {
                    indexers.insert(members[0].item.nzb_url.clone(), names.len());
                }
                let best = leading_hit(&members, &out);
                if best != 0
                    && let Some(count) = indexers.remove(&members[0].item.nzb_url)
                {
                    indexers.insert(members[best].item.nzb_url.clone(), count);
                }
                members.swap_remove(best)
            })
            .collect();
        (merged, indexers)
    }

    /// The indexers whose download limit is used up.
    async fn out_of_downloads(
        &self,
        indexers: &[ConnectionDetails],
        now: Timestamp,
    ) -> HashSet<String> {
        let mut out = HashSet::new();
        for x in indexers {
            let check = self
                .hit_tracker
                .check(
                    &x.name,
                    HitType::Download,
                    opt_i64(x.download_limit),
                    opt_i32(x.hit_limit_reset_time),
                    now,
                )
                .await;
            if check.is_some_and(|c| !c.allowed) {
                out.insert(x.name.clone());
            }
        }
        out
    }

    pub async fn get_profile(&self, token: &str) -> Option<Profile> {
        self.settings
            .read()
            .await
            .profiles
            .find_by_token(token)
            .cloned()
    }

    /// v1 `IsAdapterEnabled`: no/empty adapter list means all adapters are enabled.
    pub async fn is_adapter_enabled(&self, profile_token: &str, adapter: &str) -> bool {
        let Some(profile) = self.get_profile(profile_token).await else {
            return false;
        };
        profile.enabled_adapters.as_ref().is_none_or(Vec::is_empty)
            || profile
                .enabled_adapters
                .as_ref()
                .is_some_and(|list| list.iter().any(|a| a.eq_ignore_ascii_case(adapter)))
    }

    /// v1 `HasResolveHeadroomAsync`: true when at least one of the profile's indexers has
    /// both search and download hit budget left.
    pub async fn has_resolve_headroom(&self, profile_token: &str, _ct: &CancellationToken) -> bool {
        let Some(profile) = self.get_profile(profile_token).await else {
            return false;
        };
        let profile = self.serving_profile(profile).await;
        let indexer_cfg = self.settings.read().await.indexers.clone();
        let indexers = selected_indexers(&indexer_cfg, &profile);
        if indexers.is_empty() {
            return false;
        }
        let now = Timestamp::now();
        for x in &indexers {
            let search = self
                .hit_tracker
                .check(
                    &x.name,
                    HitType::Search,
                    opt_i64(x.hit_limit),
                    opt_i32(x.hit_limit_reset_time),
                    now,
                )
                .await;
            if search.is_some_and(|c| !c.allowed) {
                continue;
            }
            let download = self
                .hit_tracker
                .check(
                    &x.name,
                    HitType::Download,
                    opt_i64(x.download_limit),
                    opt_i32(x.hit_limit_reset_time),
                    now,
                )
                .await;
            if download.is_some_and(|c| !c.allowed) {
                continue;
            }
            return true;
        }
        false
    }

    /// v1 `BuildImdbQueryAsync`.
    pub async fn build_imdb_query(
        &self,
        r#type: &str,
        id: &str,
        ct: &CancellationToken,
    ) -> Option<Vec<(String, String)>> {
        if is_tvdb_id(id) {
            return build_tvdb_query(r#type, id);
        }
        let rewritten;
        let id = if is_tmdb_id(id) {
            rewritten = self.rewrite_tmdb_to_imdb(r#type, id, ct).await?;
            rewritten.as_str()
        } else {
            id
        };
        let external_provider = external_provider(id);

        if r#type == "movie" {
            if let Some(provider) = external_provider {
                return self.build_external_movie_query(provider, id, ct).await;
            }
            let imdb = strip_imdb_prefix(id)?;
            return Some(vec![
                ("t".into(), "movie".into()),
                ("imdbid".into(), imdb),
                ("cat".into(), "2000".into()),
            ]);
        }
        if r#type == "season" {
            let parts: Vec<&str> = id.split(':').collect();
            if parts.len() < 2 {
                return None;
            }
            let season_imdb = strip_imdb_prefix(parts[0])?;
            let season_num: i32 = parts[1].parse().ok()?;
            let mut dict = vec![
                ("t".into(), "tvsearch".into()),
                ("season".into(), season_num.to_string()),
                ("cat".into(), "5000".into()),
            ];
            let tvdb = self.resolvers.tvdb.get_tvdb_id(&season_imdb, ct).await;
            if let Some(tvdb) = tvdb {
                dict.push(("tvdbid".into(), tvdb.to_string()));
            } else {
                dict.push(("imdbid".into(), season_imdb));
            }
            return Some(dict);
        }
        if r#type == "series" {
            if let Some(provider) = external_provider {
                return self.build_external_series_query(provider, id, ct).await;
            }
            let parts: Vec<&str> = id.split(':').collect();
            if parts.len() < 3 {
                return None;
            }
            let imdb = strip_imdb_prefix(parts[0])?;
            let season: i32 = parts[1].parse().ok()?;
            let episode: i32 = parts[2].parse().ok()?;
            let mut dict = vec![
                ("t".into(), "tvsearch".into()),
                ("season".into(), season.to_string()),
                ("ep".into(), episode.to_string()),
                ("cat".into(), "5000".into()),
            ];
            let tvdb = self.resolvers.tvdb.get_tvdb_id(&imdb, ct).await;
            if let Some(tvdb) = tvdb {
                dict.push(("tvdbid".into(), tvdb.to_string()));
            } else {
                dict.push(("imdbid".into(), imdb));
            }
            return Some(dict);
        }
        None
    }

    async fn build_external_movie_query(
        &self,
        provider: &str,
        id: &str,
        ct: &CancellationToken,
    ) -> Option<Vec<(String, String)>> {
        let parts: Vec<&str> = id.split(':').collect();
        if parts.len() < 2 {
            return None;
        }
        let external_id: i64 = parts[1].parse().ok()?;
        let mapping = self
            .resolvers
            .external
            .resolve(provider, external_id, ct)
            .await?;
        let imdb = mapping.imdb_id.as_deref().and_then(strip_imdb_prefix);
        if let Some(imdb) = imdb {
            return Some(vec![
                ("t".into(), "movie".into()),
                ("imdbid".into(), imdb),
                ("cat".into(), "2000,2070".into()),
            ]);
        }
        // Last resort: no cross-id anywhere, search by the anime's title.
        if let Some(title) = mapping.title.filter(|t| !t.trim().is_empty()) {
            return Some(vec![
                ("t".into(), "movie".into()),
                ("q".into(), title),
                ("cat".into(), "2000,2070".into()),
            ]);
        }
        None
    }

    async fn build_external_series_query(
        &self,
        provider: &str,
        id: &str,
        ct: &CancellationToken,
    ) -> Option<Vec<(String, String)>> {
        let parts: Vec<&str> = id.split(':').collect();
        if parts.len() < 2 {
            return None;
        }
        let external_id: i64 = parts[1].parse().ok()?;
        let mapping = self
            .resolvers
            .external
            .resolve(provider, external_id, ct)
            .await?;

        // <provider>:ID, <provider>:ID:EP, <provider>:ID:SEASON:EP
        let mut season = mapping.season;
        let mut episode: Option<i32> = None;
        if parts.len() == 3
            && let Ok(ep) = parts[2].parse::<i32>()
        {
            episode = Some(ep);
        } else if parts.len() >= 4
            && let (Ok(s), Ok(ep)) = (parts[2].parse::<i32>(), parts[3].parse::<i32>())
        {
            if s > 0 {
                season = s;
            }
            episode = Some(ep);
        }

        // Films sometimes arrive on the series endpoint — treat as movies regardless of any episode component.
        if mapping.is_movie {
            let imdb = mapping.imdb_id.as_deref().and_then(strip_imdb_prefix);
            if let Some(imdb) = imdb {
                return Some(vec![
                    ("t".into(), "movie".into()),
                    ("imdbid".into(), imdb),
                    ("cat".into(), "2000,2070".into()),
                ]);
            }
            if let Some(title) = mapping.title.filter(|t| !t.trim().is_empty()) {
                return Some(vec![
                    ("t".into(), "movie".into()),
                    ("q".into(), title),
                    ("cat".into(), "2000,2070".into()),
                ]);
            }
            return None;
        }

        let episode = episode?;
        let mut dict = vec![
            ("t".into(), "tvsearch".into()),
            ("season".into(), season.to_string()),
            ("ep".into(), episode.to_string()),
            ("cat".into(), "5000,5070".into()),
        ];
        if let Some(tvdb) = mapping.tvdb_id {
            dict.push(("tvdbid".into(), tvdb.to_string()));
        } else if let Some(imdb) = mapping.imdb_id.as_deref().and_then(strip_imdb_prefix) {
            dict.push(("imdbid".into(), imdb));
        } else {
            let title = mapping.title.filter(|t| !t.trim().is_empty())?;
            dict.push(("q".into(), title));
        }
        Some(dict)
    }

    async fn rewrite_tmdb_to_imdb(
        &self,
        r#type: &str,
        id: &str,
        ct: &CancellationToken,
    ) -> Option<String> {
        let parts: Vec<&str> = id[4..].trim_start_matches(['-', ':']).split(':').collect();
        if parts.first().is_none_or(|p| p.trim().is_empty()) {
            return None;
        }
        // TMDB knows a season's show as a `tv` id, like the series.
        let lookup = if r#type == "season" { "series" } else { r#type };
        let imdb = self
            .resolvers
            .tmdb
            .get_imdb_id(lookup, parts[0], ct)
            .await?;
        with_imdb(r#type, &imdb, &parts)
    }

    /// v1 `SearchByImdbAsync`.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the v1 SearchByImdbAsync signature"
    )]
    pub async fn search_by_imdb(
        &self,
        profile_token: &str,
        r#type: &str,
        id: &str,
        ct: &CancellationToken,
        client_query: Option<&str>,
        verify_identity: bool,
        start_preflight: bool,
    ) -> Option<SearchOutcome> {
        // v1: a null query map yields an empty (not missing) result.
        let Some(query_params) = self.build_imdb_query(r#type, id, ct).await else {
            return Some(empty_outcome(profile_token, r#type, id));
        };
        self.search(
            profile_token,
            r#type,
            id,
            &query_params,
            ct,
            client_query,
            verify_identity,
            start_preflight,
        )
        .await
    }

    /// Fork addition (#318): a free-text search for the addon's `catalog` resource. The
    /// user's search string takes the place of the external id, so the query carries `q`
    /// and the type's category; `episode` adds the season/episode the addon was asked for.
    #[expect(
        clippy::too_many_arguments,
        reason = "search()'s request shape, with the free-text query and its episode"
    )]
    pub async fn search_text(
        &self,
        profile_token: &str,
        r#type: &str,
        id: &str,
        query: &str,
        episode: Option<(i32, i32)>,
        ct: &CancellationToken,
        start_preflight: bool,
    ) -> Option<SearchOutcome> {
        let Some(query_params) = text_query(r#type, query, episode) else {
            return Some(empty_outcome(profile_token, r#type, id));
        };
        self.search(
            profile_token,
            r#type,
            id,
            &query_params,
            ct,
            Some(query.trim()),
            false,
            start_preflight,
        )
        .await
    }

    /// v1 `SearchAsync`, behind a short shared result cache (#761): a repeat of the same
    /// profile, type, id and query within `search.result_cache_seconds` reuses the earlier
    /// outcome, with the same candidate group and play tokens, instead of querying every
    /// indexer again. Expiry is by TTL only, so a changed indexer selection or quality sort
    /// shows up after at most that long.
    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the v1 SearchAsync signature"
    )]
    pub async fn search(
        &self,
        profile_token: &str,
        r#type: &str,
        id: &str,
        query_params: &[(String, String)],
        ct: &CancellationToken,
        client_query: Option<&str>,
        verify_identity: bool,
        start_preflight: bool,
    ) -> Option<SearchOutcome> {
        let ttl = Duration::from_secs(u64::from(self.settings.read().await.result_cache_seconds));
        if ttl.is_zero() {
            return self
                .search_uncached(
                    profile_token,
                    r#type,
                    id,
                    query_params,
                    ct,
                    client_query,
                    verify_identity,
                    start_preflight,
                )
                .await;
        }
        // The installation's profile pick decides which indexers answer, so it is part of
        // the key: picking another profile takes effect on the next request, not after the TTL.
        let serving_token = match self.get_profile(profile_token).await {
            Some(profile) => self.serving_profile(profile).await.token,
            None => profile_token.to_owned(),
        };
        let key = result_cache_key(
            profile_token,
            &serving_token,
            r#type,
            id,
            query_params,
            client_query,
            verify_identity,
        );
        let hit = {
            let mut cache = self
                .result_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            cache
                .get_mut(&key)
                .filter(|c| c.is_fresh(ttl))
                .map(|c| (Arc::clone(&c.outcome), Arc::clone(&c.preflight_started)))
        };
        if let Some((outcome, preflight_started)) = hit {
            tracing::debug!(
                "Search result cache hit {}/{} for profile {profile_token} ({} candidate(s))",
                r#type,
                id,
                outcome.candidates.len()
            );
            // The flag is set only when the hook ran, so a hook installed later still gets
            // its turn on the next hit.
            if start_preflight
                && !outcome.candidates.is_empty()
                && !preflight_started.load(Ordering::Relaxed)
                && let Ok(g) = self.on_preflight.read()
                && let Some(on_preflight) = g.as_ref()
            {
                on_preflight(profile_token, r#type, id, &listed(&outcome.candidates));
                preflight_started.store(true, Ordering::Relaxed);
            }
            return Some(outcome.as_ref().clone());
        }
        let outcome = self
            .search_uncached(
                profile_token,
                r#type,
                id,
                query_params,
                ct,
                client_query,
                verify_identity,
                start_preflight,
            )
            .await?;
        let preflight_hook_installed = self.on_preflight.read().is_ok_and(|g| g.is_some());
        // A cancelled search degrades to partial results; do not keep those.
        if !ct.is_cancelled() {
            let mut cache = self
                .result_cache
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            make_room(&mut cache, ttl);
            cache.insert(
                key,
                CachedSearch {
                    stored_at: std::time::Instant::now(),
                    outcome: Arc::new(outcome.clone()),
                    preflight_started: Arc::new(AtomicBool::new(
                        start_preflight && preflight_hook_installed,
                    )),
                    held_until: None,
                },
            );
        }
        Some(outcome)
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "mirrors the v1 SearchAsync signature"
    )]
    async fn search_uncached(
        &self,
        profile_token: &str,
        r#type: &str,
        id: &str,
        query_params: &[(String, String)],
        ct: &CancellationToken,
        client_query: Option<&str>,
        verify_identity: bool,
        start_preflight: bool,
    ) -> Option<SearchOutcome> {
        let (profile, indexer_cfg, watchtower_enabled, warden_hide_dead, merge_releases) = {
            let s = self.settings.read().await;
            (
                s.profiles.find_by_token(profile_token).cloned(),
                s.indexers.clone(),
                s.watchtower_enabled,
                s.warden_hide_dead,
                s.merge_identical_releases,
            )
        };
        let profile = self.serving_profile(profile?).await;
        let indexers = selected_indexers(&indexer_cfg, &profile);
        let global_proxy = indexer_cfg.proxy_url.clone();
        if indexers.is_empty() {
            return Some(empty_outcome(profile_token, r#type, id));
        }

        let now = Timestamp::now();
        let exclude = self.exclude.read().await.clone();
        let any_prefer_downloaded = indexers.iter().any(|x| {
            x.filter
                .as_ref()
                .is_some_and(|f| f.enabled && f.prefer_downloaded)
        });
        let preferred_audio =
            audio::normalize_preferred(profile.preferred_audio_languages.as_deref());

        let per_indexer = self
            .run_per_indexer_query(
                &indexers,
                query_params,
                &indexer_cfg,
                global_proxy.as_deref(),
                now,
                ct,
            )
            .await;

        let mut deduped = dedupe_and_sort(
            &per_indexer,
            &exclude,
            profile.quality_sort,
            any_prefer_downloaded,
            &preferred_audio,
        )
        .await;

        let strict_indexers: HashSet<String> = indexers
            .iter()
            // An account's search is by relevance, so its hits are always checked.
            .filter(|x| x.enable_strict_matching || x.account().is_some())
            .map(|x| x.name.clone())
            .collect();
        let strict_identity = if strict_indexers.is_empty() {
            ExpectedIdentity::default()
        } else {
            let mut identity = self.build_expected_identity(r#type, query_params, ct).await;
            if !identity.normalized_titles.is_empty() {
                let aliases = self
                    .aliases(r#type, query_params, id, &preferred_audio, client_query, ct)
                    .await;
                identity
                    .normalized_titles
                    .extend(aliases.iter().map(|a| filename::normalize_title(Some(a))));
            }
            identity
        };
        deduped = apply_strict_matching_logged(
            &deduped,
            &strict_indexers,
            &strict_identity,
            r#type == "movie",
            r#type,
            id,
        );

        let fallback_mode = if r#type == "movie" {
            profile.movie_fallback
        } else {
            profile.tv_fallback
        };
        let fallback_threshold = (if r#type == "movie" {
            profile.movie_fallback_min_results
        } else {
            profile.tv_fallback_min_results
        })
        .max(1) as usize;
        let req_season = param(query_params, "season").and_then(|s| s.parse::<i32>().ok());
        let req_episode = param(query_params, "ep").and_then(|s| s.parse::<i32>().ok());
        let episode_ok = |h: &IndexerHit| {
            r#type != "series"
                || (req_season.is_none() && req_episode.is_none())
                || filename::episode_compatible(Some(&h.item.title), req_season, req_episode)
        };

        // A free-text query (#318, the addon's catalog) is already the broadest form the
        // fallback would produce, so repeating it would only spend indexer API hits.
        let already_textual = param(query_params, "q").is_some()
            && param(query_params, "imdbid").is_none()
            && param(query_params, "tvdbid").is_none();
        let out = if merge_releases {
            self.out_of_downloads(&indexers, now).await
        } else {
            HashSet::new()
        };
        // How many of the hits the profile would list: rules and the cap per resolution.
        let kept = |hits: &mut dyn Iterator<Item = &IndexerHit>| {
            let mut releases: Vec<&IndexerHit> = hits.collect();
            if merge_releases {
                releases = merge::group(releases, |h| release_of(h))
                    .into_iter()
                    .map(|g| g[leading_hit(&g, &out)])
                    .collect();
            }
            profile.rules.count_kept(
                releases,
                |h| h.item.title.as_str(),
                |h| h.item.size,
                |h| kind_for(r#type, &h.item.title),
            )
        };
        if !already_textual
            && fallback_mode != FallbackMode::Off
            && kept(&mut deduped.iter()) < fallback_threshold
        {
            let variants = self
                .build_fallback_queries(r#type, id, query_params, client_query, fallback_mode, ct)
                .await;
            let mut variants = variants;
            if !variants.is_empty() {
                let aliases = self
                    .aliases(r#type, query_params, id, &preferred_audio, client_query, ct)
                    .await;
                add_alias_variants(&mut variants, &aliases);
            }
            if !variants.is_empty() {
                tracing::info!(
                    "Profile {} {}/{}: only {} result(s) (< {fallback_threshold}); running {fallback_mode:?} text-query fallback ({} variant(s))",
                    profile.name,
                    r#type,
                    id,
                    deduped.len(),
                    variants.len()
                );
                let mut combined: Vec<IndexerHit> = per_indexer.iter().flatten().cloned().collect();
                // Once the episode's other forms are known, a name saying another one is out.
                let wanted = variants.iter().find_map(|v| match v.keep {
                    Keep::Named(wanted) => Some(wanted),
                    _ => None,
                });
                let episode_ok = |h: &IndexerHit| {
                    episode_ok(h)
                        && wanted
                            .is_none_or(|w| filename::judge(&h.item.title, &w) != Verdict::Mismatch)
                };
                // Escalate through variants (targeted -> broad), stopping as soon as we clear
                // the threshold so a broad title-only query only runs when needed.
                for variant in &variants {
                    let variant_per_indexer = self
                        .run_per_indexer_query(
                            &indexers,
                            &variant.params,
                            &indexer_cfg,
                            global_proxy.as_deref(),
                            now,
                            ct,
                        )
                        .await;
                    let found = variant_per_indexer.into_iter().flatten();
                    let before = combined.len();
                    combined.extend(found.filter(|h| match variant.keep {
                        Keep::All => true,
                        Keep::PackOrEpisode => {
                            pack_or_episode(&h.item.title, req_season, req_episode)
                        }
                        Keep::Named(wanted) => {
                            filename::judge(&h.item.title, &wanted) == Verdict::Match
                        }
                    }));
                    tracing::info!(
                        "Profile {} {type}/{id}: {} variant kept {} result(s)",
                        profile.name,
                        variant.name,
                        combined.len() - before
                    );
                    let mut distinct = HashMap::new();
                    for h in &combined {
                        if h.item.nzb_url.trim().is_empty()
                            || exclude::matches_any(Some(&h.item.title), &exclude).await
                            || !episode_ok(h)
                        {
                            continue;
                        }
                        distinct.entry(h.item.nzb_url.as_str()).or_insert(h);
                    }
                    if kept(&mut distinct.values().copied()) >= fallback_threshold {
                        break;
                    }
                }
                let mut grouped: HashMap<String, IndexerHit> = HashMap::new();
                for h in combined {
                    if h.item.nzb_url.trim().is_empty()
                        || exclude::matches_any(Some(&h.item.title), &exclude).await
                        || !episode_ok(&h)
                    {
                        continue;
                    }
                    grouped.entry(h.item.nzb_url.clone()).or_insert(h);
                }
                let grouped = grouped.into_values().collect::<Vec<_>>();
                deduped = sort_hits(
                    &grouped,
                    profile.quality_sort,
                    any_prefer_downloaded,
                    &preferred_audio,
                );
                deduped = apply_strict_matching_logged(
                    &deduped,
                    &strict_indexers,
                    &strict_identity,
                    r#type == "movie",
                    r#type,
                    id,
                );
            }
        }

        if verify_identity && (r#type == "series" || r#type == "season") {
            // tvdbid-anchored queries are already identity-scoped by the indexer, so only
            // guard queries that are not anchored to a tvdbid.
            if param(query_params, "tvdbid").is_some() {
                tracing::info!("Identity guard {type}/{id}: skipped, query is tvdbid-anchored");
            } else {
                let expected = self.build_expected_titles(r#type, query_params, ct).await;
                if expected.is_empty() {
                    tracing::debug!(
                        "Identity guard {type}/{id}: no canonical title resolved; not filtering"
                    );
                } else {
                    let before = deduped.len();
                    deduped = deduped
                        .into_iter()
                        .filter(|h| episode_ok(h))
                        .filter(|h| filename::title_matches(&expected, Some(&h.item.title)))
                        .collect();
                    if deduped.len() != before {
                        tracing::info!(
                            "Identity guard {type}/{id}: kept {}/{before} result(s)",
                            deduped.len()
                        );
                    }
                }
            }
        }

        let mut candidates: Vec<Candidate> = deduped
            .iter()
            .map(|h| Candidate {
                indexer_name: h.indexer_name.clone(),
                indexer_user_agent: h.indexer_user_agent.clone(),
                nzb_url: h.item.nzb_url.clone(),
                title: h.item.title.clone(),
                size: h.item.size,
                posted: h.item.posted,
                usenet_date: h.item.usenet_date,
                poster: h.item.poster.clone(),
                grabs: h.item.grabs,
                password: h.item.password,
                proxy_url: h.indexer_proxy_url.clone(),
                source_indexer_name: h.item.source_indexer_name.clone(),
                language: h.item.language.clone(),
                subs: h.item.subs.clone(),
                info_hash: h.item.info_hash.clone(),
                verified_available: false,
                details_url: public_details_url(&h.item.guid),
                copy_of: None,
            })
            .collect();

        // Clone the hook out of the lock so no guard is held across the awaits below.
        let warmer = if watchtower_enabled {
            self.warmer.read().ok().and_then(|g| g.clone())
        } else {
            None
        };
        if let Some(warmer) = warmer {
            add_warmed_exact(&mut candidates, r#type, id, &warmer, ct).await;
            add_warmed_season_bundle(&mut candidates, r#type, id, &warmer, ct).await;
        }

        // One release on several indexers: the rules order and cap releases, and the copies
        // of a kept one follow it (#1375).
        let (releases, copies) = if merge_releases {
            let out = self.out_of_downloads(&indexers, now).await;
            merge::split_copies(candidates, &out)
        } else {
            (candidates, HashMap::new())
        };

        // The warmed (verified) picks stay ahead of whatever the rules order.
        candidates = profile
            .rules
            .apply(
                releases,
                |c| c.title.as_str(),
                |c| c.size,
                |c| c.posted,
                |c| {
                    if c.verified_available {
                        0
                    } else {
                        1 + language_tier(&preferred_audio, c.language.as_deref(), &c.title)
                    }
                },
                |c| c.grabs.unwrap_or(0),
                |c| kind_for(r#type, &c.title),
            )
            .kept;
        candidates = merge::with_copies(candidates, copies);

        if candidates.is_empty() {
            return Some(empty_outcome(profile_token, r#type, id));
        }

        if warden_hide_dead
            && let Ok(g) = self.is_dead.read()
            && let Some(is_dead) = g.as_ref()
        {
            let alive: Vec<Candidate> = candidates
                .iter()
                .filter(|c| !is_dead(c.size, c.poster.as_deref(), c.usenet_date))
                .cloned()
                .collect();
            if !alive.is_empty() {
                candidates = alive;
                merge::promote_copies(&mut candidates);
            }
        }

        let play_tokens = self
            .cache
            .add_group(candidates.clone(), r#type, profile_token, id, now);
        // #63: persist the group so the play tokens survive a restart.
        self.cache
            .persist_group(&play_tokens, &candidates, r#type, profile_token, id, now)
            .await;
        if start_preflight
            && let Ok(g) = self.on_preflight.read()
            && let Some(on_preflight) = g.as_ref()
        {
            on_preflight(profile_token, r#type, id, &listed(&candidates));
        }

        Some(SearchOutcome {
            profile_token: profile_token.to_owned(),
            r#type: r#type.to_owned(),
            id: id.to_owned(),
            candidates,
            play_tokens,
        })
    }

    /// v1 `RunPerIndexerQueryAsync`: one paged query per indexer, concurrently; per-indexer
    /// failures (transport/timeout/cancel/protocol) degrade to an empty result, never fail
    /// the whole search.
    async fn run_per_indexer_query(
        &self,
        indexers: &[ConnectionDetails],
        query_params: &[(String, String)],
        indexer_config: &IndexerConfig,
        global_proxy: Option<&str>,
        now: Timestamp,
        ct: &CancellationToken,
    ) -> Vec<Vec<IndexerHit>> {
        let settings = self.settings.read().await;
        let search_ua_default = settings.search_user_agent.clone();
        let retrieve_ua_default = settings.user_agent.clone();
        drop(settings);
        let futures = indexers.iter().map(|x| {
            self.run_one_indexer(
                x,
                query_params,
                indexer_config,
                global_proxy,
                &search_ua_default,
                &retrieve_ua_default,
                now,
                ct,
            )
        });
        futures_util::future::join_all(futures).await
    }

    #[expect(
        clippy::too_many_arguments,
        reason = "per-indexer query context, mirroring v1 RunPerIndexerQueryAsync's closure captures"
    )]
    async fn run_one_indexer(
        &self,
        x: &ConnectionDetails,
        query_params: &[(String, String)],
        indexer_config: &IndexerConfig,
        global_proxy: Option<&str>,
        search_ua_default: &str,
        retrieve_ua_default: &str,
        now: Timestamp,
        ct: &CancellationToken,
    ) -> Vec<IndexerHit> {
        let check = self
            .hit_tracker
            .check(
                &x.name,
                HitType::Search,
                opt_i64(x.hit_limit),
                opt_i32(x.hit_limit_reset_time),
                Timestamp::now(),
            )
            .await;
        if let Some(c) = &check
            && !c.allowed
        {
            tracing::info!(
                "Indexer {} skipped: {}",
                x.name,
                HitTracker::format_skip_reason(c, HitType::Search, Timestamp::now())
            );
            return Vec::new();
        }

        let search_ua = IndexerConfig::per_indexer_search_user_agent(x)
            .unwrap_or_else(|| search_ua_default.to_owned());
        let retrieve_ua = IndexerConfig::per_indexer_retrieve_user_agent(x)
            .unwrap_or_else(|| retrieve_ua_default.to_owned());
        let proxy = if x.proxy_url.as_deref().is_none_or(|p| p.trim().is_empty()) {
            global_proxy.map(str::to_owned)
        } else {
            x.proxy_url.clone()
        };
        let timeout = Duration::from_secs(indexer_config.effective_timeout_seconds(x));
        let target = indexer_config.effective_search_result_limit(x) as usize;
        let max_bytes = indexer_config.effective_max_response_bytes(x);
        let client = match NewznabClient::with_options(
            &x.url,
            &x.api_key,
            max_bytes,
            &search_ua,
            timeout,
            x.skip_tls_verification,
        ) {
            Ok(c) => c
                .with_proxy(proxy.clone())
                .with_account(&x.url, x.account()),
            Err(e) => {
                tracing::warn!("Indexer {} search failed: {e}", x.name);
                return Vec::new();
            }
        };
        let mut base_query = apply_indexer_category_overrides(query_params, x);
        if x.account().is_some() && !self.name_the_title(&mut base_query, ct).await {
            tracing::info!(
                "Indexer {} skipped: no title is known for the requested id",
                x.name
            );
            return Vec::new();
        }

        // Page through the indexer (offset += 100) until we've gathered `target` results,
        // the indexer runs dry (a short page), or we hit the safety cap.
        let mut collected: Vec<SearchResult> = Vec::new();
        let max_pages = target.div_ceil(SEARCH_PAGE_SIZE);
        let max_pages = max_pages.min(MAX_SEARCH_PAGES);
        for page in 0..max_pages {
            // Re-check the hit budget before each extra page so paging never overruns a
            // configured API-hit limit (the first page was already cleared above).
            if page > 0 {
                let page_check = self
                    .hit_tracker
                    .check(
                        &x.name,
                        HitType::Search,
                        opt_i64(x.hit_limit),
                        opt_i32(x.hit_limit_reset_time),
                        Timestamp::now(),
                    )
                    .await;
                if page_check.is_some_and(|c| !c.allowed) {
                    break;
                }
            }
            if self
                .rate_limiter
                .wait(&x.name, x.max_requests_per_minute, ct)
                .await
                .is_err()
            {
                return Vec::new();
            }
            let mut page_query = base_query.clone();
            set_param(&mut page_query, "limit", &SEARCH_PAGE_SIZE.to_string());
            set_param(
                &mut page_query,
                "offset",
                &(page * SEARCH_PAGE_SIZE).to_string(),
            );
            let pairs: Vec<(&str, &str)> = page_query
                .iter()
                .map(|(k, v)| (k.as_str(), v.as_str()))
                .collect();
            let fingerprint = health::fingerprint(&x.url, &x.api_key);
            let page_items = match client.query(&pairs, ct).await {
                Ok(items) => {
                    self.indexer_health.succeeded(&x.name, fingerprint);
                    items
                }
                Err(e) => {
                    if let Some(failure) = health::classify(&e) {
                        self.indexer_health.failed(
                            &x.name,
                            Some(fingerprint),
                            failure,
                            Timestamp::now(),
                        );
                    }
                    if !matches!(e, infinidysk_indexer::Error::Cancelled) {
                        tracing::warn!("Indexer {} search failed: {e}", x.name);
                    }
                    return Vec::new();
                }
            };
            self.hit_tracker
                .record(&x.name, HitType::Search, Timestamp::now())
                .await;
            let page_len = page_items.len();
            collected.extend(page_items);
            if page_len < SEARCH_PAGE_SIZE {
                break; // indexer has no more results
            }
            if collected.len() >= target {
                break; // gathered enough
            }
        }

        let limited: Vec<SearchResult> = collected.into_iter().take(target).collect();
        let filtered = filter::apply(&limited, x.filter.as_ref(), now);
        filtered
            .into_iter()
            .map(|item| IndexerHit {
                indexer_name: x.name.clone(),
                indexer_user_agent: retrieve_ua.clone(),
                indexer_proxy_url: proxy.clone(),
                item,
            })
            .collect()
    }

    /// v1 `BuildFallbackQueriesAsync`.
    /// Easynews knows no ids, so an id query gets the title as its text. False when no
    /// title is known.
    async fn name_the_title(
        &self,
        query: &mut Vec<(String, String)>,
        ct: &CancellationToken,
    ) -> bool {
        if param(query, "q").is_some() {
            return true;
        }
        let kind = if param(query, "t") == Some("movie") {
            "movie"
        } else {
            "series"
        };
        let imdb = param(query, "imdbid").map(str::to_owned);
        let tvdb = param(query, "tvdbid").and_then(|s| s.parse::<i32>().ok());
        let found = self
            .resolvers
            .title
            .get_metadata(kind, imdb.as_deref(), tvdb, ct)
            .await;
        let Some(found) = found.filter(|m| !m.title.trim().is_empty()) else {
            return false;
        };
        let text = match found.year.filter(|_| kind == "movie") {
            Some(year) => format!("{} {year}", found.title),
            None => found.title,
        };
        query.push(("q".into(), text));
        true
    }

    /// The searches by the forms releases use instead of season and episode: the absolute
    /// number of an anime episode, the air date of a daily show.
    async fn numbering_variants(
        &self,
        original_params: &[(String, String)],
        content_id: &str,
        title: &str,
        ct: &CancellationToken,
    ) -> Vec<Variant> {
        let number = |key| param(original_params, key).and_then(|s| s.parse::<i32>().ok());
        let (Some(season), Some(episode)) = (number("season"), number("ep")) else {
            return Vec::new();
        };
        // An anime provider numbers over all seasons; the search is by another id then.
        let parts: Vec<&str> = content_id.split(':').collect();
        let info = if let ["kitsu" | "mal" | "anilist", _, absolute] = parts.as_slice() {
            EpisodeInfo {
                absolute: absolute.parse().ok(),
                air_date: None,
            }
        } else {
            let Some(imdb) = param(original_params, "imdbid") else {
                return Vec::new();
            };
            let imdb = imdb.strip_prefix("tt").unwrap_or(imdb);
            self.resolvers
                .episodes
                .info(imdb, season, episode, ct)
                .await
        };
        let mut wanted = Wanted::new(season, episode);
        wanted.absolute = info.absolute.or(wanted.absolute);
        wanted.air_date = info.air_date;
        let text = |q: String| Variant {
            params: vec![
                ("t".into(), "tvsearch".into()),
                ("q".into(), q),
                ("cat".into(), "5000".into()),
            ],
            name: "numbering",
            keep: Keep::Named(wanted),
        };
        let mut variants = Vec::new();
        if let Some(absolute) = info.absolute {
            variants.push(text(format!("{title} {absolute:02}")));
        }
        if let Some((year, month, day)) = info.air_date {
            // Newznab's form of a daily episode.
            let mut params = original_params.to_vec();
            remove_param(&mut params, "season");
            remove_param(&mut params, "ep");
            params.push(("season".into(), year.to_string()));
            params.push(("ep".into(), format!("{month:02}/{day:02}")));
            variants.push(Variant {
                params,
                name: "air-date",
                keep: Keep::Named(wanted),
            });
            variants.push(text(format!("{title} {year} {month:02} {day:02}")));
        }
        variants
    }

    /// Up to [`MAX_ALIASES`] other titles of what the query asks for by id, none of them
    /// the same name as its own title or one another.
    async fn aliases(
        &self,
        r#type: &str,
        query_params: &[(String, String)],
        content_id: &str,
        languages: &[String],
        client_query: Option<&str>,
        ct: &CancellationToken,
    ) -> Vec<String> {
        let imdb = param(query_params, "imdbid").map(|s| s.strip_prefix("tt").unwrap_or(s));
        let tvdb = param(query_params, "tvdbid").and_then(|s| s.parse::<i32>().ok());
        let title = self.resolvers.title.get_title(r#type, imdb, tvdb, ct).await;
        // The client's own title is the one the other queries ask under.
        let mut seen = HashSet::from([
            filename::normalize_title(title.as_deref()),
            filename::normalize_title(client_query),
        ]);
        let mut aliases = self
            .resolvers
            .aliases
            .aliases(r#type, imdb, content_id, languages, ct)
            .await;
        aliases.retain(|a| {
            let name = filename::normalize_title(Some(a));
            !name.is_empty() && seen.insert(name)
        });
        aliases.truncate(MAX_ALIASES);
        aliases
    }

    async fn build_fallback_queries(
        &self,
        r#type: &str,
        content_id: &str,
        original_params: &[(String, String)],
        client_query: Option<&str>,
        mode: FallbackMode,
        ct: &CancellationToken,
    ) -> Vec<Variant> {
        let imdb = param(original_params, "imdbid");
        let tvdb_id = param(original_params, "tvdbid").and_then(|s| s.parse::<i32>().ok());
        let title = match client_query {
            Some(q) if !q.trim().is_empty() => Some(q.trim().to_owned()),
            _ => {
                self.resolvers
                    .title
                    .get_title(r#type, imdb, tvdb_id, ct)
                    .await
            }
        };
        let Some(title) = title else {
            return Vec::new();
        };
        if title.trim().is_empty() {
            return Vec::new();
        }

        let plain = |params| Variant {
            params,
            name: "text",
            keep: Keep::All,
        };
        if r#type == "movie" {
            return vec![plain(vec![
                ("t".into(), "movie".into()),
                ("q".into(), title),
                ("cat".into(), "2000".into()),
            ])];
        }
        if r#type == "series" {
            let mut variants = Vec::new();
            // Targeted: title + structured season/ep.
            let mut targeted = vec![
                ("t".into(), "tvsearch".into()),
                ("q".into(), title.clone()),
                ("cat".into(), "5000".into()),
            ];
            if let Some(s) = param(original_params, "season") {
                targeted.push(("season".into(), s.to_owned()));
            }
            if let Some(e) = param(original_params, "ep") {
                targeted.push(("ep".into(), e.to_owned()));
            }
            let has_se = targeted.iter().any(|(k, _)| k == "season" || k == "ep");
            // The season alone, by id where the search has one: packs carry no episode.
            let season_pack = (param(original_params, "season").is_some()
                && param(original_params, "ep").is_some())
            .then(|| {
                let by_id = ["imdbid", "tvdbid", "tmdbid", "tvmazeid"]
                    .iter()
                    .any(|key| param(original_params, key).is_some());
                let mut params = if by_id {
                    original_params.to_vec()
                } else {
                    targeted.clone()
                };
                remove_param(&mut params, "ep");
                Variant {
                    params,
                    name: "season-pack",
                    keep: Keep::PackOrEpisode,
                }
            });
            variants.push(plain(targeted));
            variants.extend(season_pack);
            variants.extend(
                self.numbering_variants(original_params, content_id, &title, ct)
                    .await,
            );
            // Broad: title only — catches flat/special releases without episode metadata.
            if mode == FallbackMode::Broad && has_se {
                variants.push(plain(vec![
                    ("t".into(), "tvsearch".into()),
                    ("q".into(), title),
                    ("cat".into(), "5000".into()),
                ]));
            }
            return variants;
        }
        Vec::new()
    }

    async fn build_expected_titles(
        &self,
        r#type: &str,
        query_params: &[(String, String)],
        ct: &CancellationToken,
    ) -> HashSet<String> {
        self.build_expected_identity(r#type, query_params, ct)
            .await
            .normalized_titles
    }

    async fn build_expected_identity(
        &self,
        r#type: &str,
        query_params: &[(String, String)],
        ct: &CancellationToken,
    ) -> ExpectedIdentity {
        let imdb = param(query_params, "imdbid");
        let tvdb_id = param(query_params, "tvdbid").and_then(|s| s.parse::<i32>().ok());
        if imdb.is_none() && tvdb_id.is_none() {
            return ExpectedIdentity::default();
        }
        let title_type = if r#type == "movie" { "movie" } else { "series" };
        let metadata = self
            .resolvers
            .title
            .get_metadata(title_type, imdb, tvdb_id, ct)
            .await;
        let mut set = HashSet::new();
        let norm = filename::normalize_title(metadata.as_ref().map(|m| m.title.as_str()));
        if !norm.is_empty() {
            set.insert(norm);
        }
        let year = if r#type == "movie" {
            metadata.and_then(|m| m.year)
        } else {
            None
        };
        ExpectedIdentity::new(set, year)
    }
}

fn selected_indexers(indexer_config: &IndexerConfig, profile: &Profile) -> Vec<ConnectionDetails> {
    let all: Vec<&ConnectionDetails> = indexer_config
        .indexers
        .iter()
        .filter(|x| x.enabled)
        .collect();
    if profile.indexer_names.is_empty() {
        all.into_iter().cloned().collect()
    } else {
        all.into_iter()
            .filter(|x| profile.indexer_names.contains(&x.name))
            .cloned()
            .collect()
    }
}

/// v1 `AddWarmedExactAsync`: verified-available picks from the `{type}:{id}` wanted item are
/// flagged in place (or injected) and boosted to the top of the candidate list.
async fn add_warmed_exact(
    candidates: &mut Vec<Candidate>,
    r#type: &str,
    id: &str,
    warmer: &WarmerHook,
    ct: &CancellationToken,
) {
    if r#type != "series" && r#type != "movie" {
        return;
    }
    let verified = warmer(&format!("{type}:{id}"), ct).await;
    let verified: Vec<Candidate> = verified
        .into_iter()
        .filter(|c| !c.nzb_url.trim().is_empty())
        .collect();
    if verified.is_empty() {
        return;
    }
    for p in &verified {
        if let Some(existing) = candidates.iter_mut().find(|c| c.nzb_url == p.nzb_url) {
            existing.verified_available = true;
        }
    }
    let mut ordered = Vec::with_capacity(candidates.len() + verified.len());
    let mut seen: HashSet<String> = HashSet::new();
    let mut boosted = 0_usize;
    for mut p in verified {
        if !seen.insert(p.nzb_url.clone()) {
            continue;
        }
        boosted += 1;
        if let Some(pos) = candidates.iter().position(|c| c.nzb_url == p.nzb_url) {
            ordered.push(candidates.remove(pos));
        } else {
            p.verified_available = true;
            ordered.push(p);
        }
    }
    for c in std::mem::take(candidates) {
        if seen.insert(c.nzb_url.clone()) {
            ordered.push(c);
        }
    }
    tracing::debug!("watchtower: boosted {boosted} verified pick(s) to top for {type}/{id}");
    *candidates = ordered;
}

/// v1 `AddWarmedSeasonBundleAsync`: verified-available picks from the `season:{imdb}:{season}`
/// wanted item are flagged in place or appended (no reordering).
async fn add_warmed_season_bundle(
    candidates: &mut Vec<Candidate>,
    r#type: &str,
    id: &str,
    warmer: &WarmerHook,
    ct: &CancellationToken,
) {
    if r#type != "series" {
        return;
    }
    let parts: Vec<&str> = id.split(':').collect();
    if parts.len() < 3 {
        return;
    }
    let Ok(season) = parts[parts.len() - 2].parse::<i32>() else {
        return;
    };
    let imdb = parts[0];
    if !imdb.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("tt")) {
        return;
    }
    let verified = warmer(&format!("season:{imdb}:{season}"), ct).await;
    for mut p in verified {
        if p.nzb_url.trim().is_empty() {
            continue;
        }
        if let Some(existing) = candidates.iter_mut().find(|c| c.nzb_url == p.nzb_url) {
            existing.verified_available = true;
        } else {
            p.verified_available = true;
            candidates.push(p);
        }
    }
}

/// The Newznab parameters of a free-text search (#318): the query plus the type's
/// category, and the season/episode when the addon asked for one. `None` for a type the
/// addon does not catalog or for an empty query.
fn text_query(
    r#type: &str,
    query: &str,
    episode: Option<(i32, i32)>,
) -> Option<Vec<(String, String)>> {
    let query = query.trim();
    if query.is_empty() {
        return None;
    }
    let (t, cat) = match r#type {
        "movie" => ("movie", "2000"),
        "series" => ("tvsearch", "5000"),
        _ => return None,
    };
    let mut params = vec![
        ("t".to_owned(), t.to_owned()),
        ("q".to_owned(), query.to_owned()),
        ("cat".to_owned(), cat.to_owned()),
    ];
    if r#type == "series"
        && let Some((season, episode)) = episode
    {
        params.push(("season".to_owned(), season.to_string()));
        params.push(("ep".to_owned(), episode.to_string()));
    }
    Some(params)
}

/// Cache key of a search: everything that shapes its result.
fn result_cache_key(
    profile_token: &str,
    serving_token: &str,
    r#type: &str,
    id: &str,
    query_params: &[(String, String)],
    client_query: Option<&str>,
    verify_identity: bool,
) -> String {
    let mut key = format!(
        "{profile_token}\u{1f}{serving_token}\u{1f}{type}\u{1f}{id}\u{1f}{verify_identity}\u{1f}{}",
        client_query.unwrap_or_default()
    );
    for (k, v) in query_params {
        key.push('\u{1f}');
        key.push_str(k);
        key.push('=');
        key.push_str(v);
    }
    key
}

fn empty_outcome(profile_token: &str, r#type: &str, id: &str) -> SearchOutcome {
    SearchOutcome {
        profile_token: profile_token.to_owned(),
        r#type: r#type.to_owned(),
        id: id.to_owned(),
        candidates: Vec::new(),
        play_tokens: Vec::new(),
    }
}

fn opt_i64(v: Option<u32>) -> Option<i64> {
    v.map(i64::from)
}

fn opt_i32(v: Option<u32>) -> Option<i32> {
    v.and_then(|x| i32::try_from(x).ok())
}

/// Case-insensitive param lookup (v1 dictionaries for these keys are `OrdinalIgnoreCase`).
fn param<'a>(params: &'a [(String, String)], key: &str) -> Option<&'a str> {
    params
        .iter()
        .find(|(k, _)| k.eq_ignore_ascii_case(key))
        .map(|(_, v)| v.as_str())
}

fn set_param(params: &mut Vec<(String, String)>, key: &str, value: &str) {
    if let Some((_, v)) = params.iter_mut().find(|(k, _)| k.eq_ignore_ascii_case(key)) {
        value.clone_into(v);
    } else {
        params.push((key.to_owned(), value.to_owned()));
    }
}

fn remove_param(params: &mut Vec<(String, String)>, key: &str) {
    params.retain(|(k, _)| !k.eq_ignore_ascii_case(key));
}

/// v1 `SearchProfileService.ApplyIndexerCategoryOverrides`.
fn apply_indexer_category_overrides(
    query_params: &[(String, String)],
    indexer: &ConnectionDetails,
) -> Vec<(String, String)> {
    let needs_cat_change = indexer.ignore_category_filter
        || indexer
            .extra_movie_categories
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty())
        || indexer
            .extra_tv_categories
            .as_deref()
            .is_some_and(|s| !s.trim().is_empty());
    if !needs_cat_change {
        return query_params.to_vec();
    }
    let mut copy = query_params.to_vec();
    if indexer.ignore_category_filter {
        remove_param(&mut copy, "cat");
        return copy;
    }
    let t = param(&copy, "t").map(str::to_owned);
    let extras = match t.as_deref() {
        Some("movie") => indexer.extra_movie_categories.as_deref(),
        Some("tvsearch") => indexer.extra_tv_categories.as_deref(),
        _ => None,
    };
    let Some(extras) = extras.filter(|s| !s.trim().is_empty()) else {
        return copy;
    };
    let existing = param(&copy, "cat").map(str::to_owned);
    let merged = merge_category_list(existing.as_deref(), extras);
    set_param(&mut copy, "cat", &merged);
    copy
}

/// v1 `MergeCategoryList`: comma-separated union, deduped, base first.
fn merge_category_list(base_list: Option<&str>, extras: &str) -> String {
    let mut seen: HashSet<String> = HashSet::new();
    let mut result: Vec<String> = Vec::new();
    let mut add_all = |raw: Option<&str>| {
        let Some(raw) = raw else { return };
        if raw.trim().is_empty() {
            return;
        }
        for v in raw.split(',').map(str::trim).filter(|v| !v.is_empty()) {
            if seen.insert(v.to_owned()) {
                result.push(v.to_owned());
            }
        }
    };
    add_all(base_list);
    add_all(Some(extras));
    result.join(",")
}

/// The preferred-audio rank of one release; `0` when the profile states no preference.
fn language_tier(preferred: &[String], language: Option<&str>, title: &str) -> usize {
    if preferred.is_empty() {
        0
    } else {
        audio::rank(preferred, language, Some(title))
    }
}

/// One extra search of the fallback.
#[derive(Clone)]
struct Variant {
    params: Vec<(String, String)>,
    /// What the log calls it.
    name: &'static str,
    keep: Keep,
}

/// The most other titles one search asks under, and the most fallback variants it runs.
const MAX_ALIASES: usize = 2;
const MAX_VARIANTS: usize = 6;

/// Asks under each alias as the first searches did: by season and episode and for the season
/// pack. The search by title alone stays last.
fn add_alias_variants(variants: &mut Vec<Variant>, aliases: &[String]) {
    let broad = (variants.len() > 1
        && variants.last().is_some_and(|v| {
            v.name == "text" && !v.params.iter().any(|(k, _)| k == "season" || k == "ep")
        }))
    .then(|| variants.pop())
    .flatten();
    // The season-pack search by id ignores the title.
    let templates: Vec<Variant> = variants
        .iter()
        .filter(|v| {
            matches!(v.name, "text" | "season-pack") && v.params.iter().any(|(k, _)| k == "q")
        })
        .cloned()
        .collect();
    for template in templates {
        for alias in aliases {
            let mut variant = template.clone();
            remove_param(&mut variant.params, "q");
            variant.params.push(("q".into(), alias.clone()));
            variants.push(variant);
        }
    }
    variants.truncate(MAX_VARIANTS - usize::from(broad.is_some()));
    variants.extend(broad);
}

/// Which results of a fallback variant count.
#[derive(Clone, Copy)]
enum Keep {
    All,
    /// A pack of the season, or the episode itself.
    PackOrEpisode,
    /// Only names that say it is the episode.
    Named(Wanted),
}

/// Whether the season search's `title` is a season pack or names the wanted episode.
fn pack_or_episode(title: &str, season: Option<i32>, episode: Option<i32>) -> bool {
    let (Some(season), Some(episode)) = (season, episode) else {
        return false;
    };
    match filename::judge(title, &filename::Wanted::new(season, episode)) {
        filename::Verdict::Match => true,
        filename::Verdict::Mismatch => false,
        filename::Verdict::Unknown => Kind::of_name(title) == Kind::SeasonPack,
    }
}

/// The size limits a release falls under in a search of `type`.
fn kind_for(r#type: &str, title: &str) -> Kind {
    match (r#type, Kind::of_name(title)) {
        ("movie", _) => Kind::Movie,
        // Absolute numbering (`Title - 05`) is still one episode of a series.
        ("series", Kind::Movie) => Kind::Episode,
        (_, kind) => kind,
    }
}

/// The candidates that are listed: not another indexer's copy of one (#1375).
fn listed(candidates: &[Candidate]) -> Vec<Candidate> {
    candidates
        .iter()
        .filter(|c| c.copy_of.is_none())
        .cloned()
        .collect()
}

/// Which of a release's hits is listed: the first of an indexer with downloads left, else
/// the first.
fn leading_hit<H: std::borrow::Borrow<IndexerHit>>(members: &[H], out: &HashSet<String>) -> usize {
    members
        .iter()
        .position(|h| !out.contains(&h.borrow().indexer_name))
        .unwrap_or(0)
}

/// The indexer a hit comes from: behind an aggregator, the one the aggregator names.
fn source_of(h: &IndexerHit) -> &str {
    h.item
        .source_indexer_name
        .as_deref()
        .unwrap_or(&h.indexer_name)
}

fn release_of(h: &IndexerHit) -> merge::Release<'_> {
    merge::Release {
        title: &h.item.title,
        size: h.item.size,
        poster: h.item.poster.as_deref(),
        usenet_date: h.item.usenet_date,
    }
}

/// v1 `DedupeAndSort`: drop blank `NzbUrl` + exclude-pattern matches, group by `NzbUrl`
/// (first wins), then sort.
async fn dedupe_and_sort(
    per_indexer: &[Vec<IndexerHit>],
    exclude: &[ParsedPattern],
    quality_sort: QualitySortMode,
    any_prefer_downloaded: bool,
    preferred_audio: &[String],
) -> Vec<IndexerHit> {
    let mut seen: HashSet<String> = HashSet::new();
    let mut out: Vec<IndexerHit> = Vec::new();
    for hit in per_indexer.iter().flatten() {
        if hit.item.nzb_url.trim().is_empty() {
            continue;
        }
        if exclude::matches_any(Some(&hit.item.title), exclude).await {
            continue;
        }
        if seen.insert(hit.item.nzb_url.clone()) {
            out.push(hit.clone());
        }
    }
    sort_hits(&out, quality_sort, any_prefer_downloaded, preferred_audio)
}

/// v1 `SortHits` via `ProfileResultSorter.Sort`.
fn sort_hits(
    items: &[IndexerHit],
    quality_sort: QualitySortMode,
    prefer_downloaded: bool,
    preferred_audio: &[String],
) -> Vec<IndexerHit> {
    sorter::sort(
        items.iter().cloned(),
        &|h: &IndexerHit| Some(h.item.title.as_str()),
        &|h: &IndexerHit| h.item.grabs,
        &|h: &IndexerHit| h.item.size,
        &|h: &IndexerHit| h.item.posted,
        quality_sort,
        prefer_downloaded,
        Some(&|h: &IndexerHit| h.item.language.as_deref()),
        preferred_audio,
    )
}

fn apply_strict_matching_logged(
    items: &[IndexerHit],
    strict_indexers: &HashSet<String>,
    identity: &ExpectedIdentity,
    apply_movie_year: bool,
    r#type: &str,
    id: &str,
) -> Vec<IndexerHit> {
    let before = items.len();
    let filtered = identity::apply_strict_matching(
        items,
        |h| h.indexer_name.as_str(),
        |h| Some(h.item.title.as_str()),
        strict_indexers,
        identity,
        apply_movie_year,
    );
    if filtered.len() != before {
        tracing::info!(
            "Strict matching {type}/{id}: kept {}/{before} result(s)",
            filtered.len()
        );
    }
    filtered
}

fn is_tvdb_id(id: &str) -> bool {
    id.get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("tvdb-") || p.eq_ignore_ascii_case("tvdb:"))
}

fn is_tmdb_id(id: &str) -> bool {
    id.get(..5)
        .is_some_and(|p| p.eq_ignore_ascii_case("tmdb:") || p.eq_ignore_ascii_case("tmdb-"))
}

fn external_provider(id: &str) -> Option<&'static str> {
    let lower = id.to_ascii_lowercase();
    if lower.starts_with("kitsu:") {
        Some("kitsu")
    } else if lower.starts_with("mal:") {
        Some("mal")
    } else if lower.starts_with("anilist:") {
        Some("anilist")
    } else {
        None
    }
}

/// The `IMDb` form of a `tmdb:` id once its show or movie is known as `imdb`: the movie id
/// alone, `{imdb}:{season}` for a season and `{imdb}:{season}:{episode}` for an episode.
fn with_imdb(r#type: &str, imdb: &str, parts: &[&str]) -> Option<String> {
    match (r#type, parts) {
        ("movie", _) => Some(imdb.to_owned()),
        ("season", [_, season, ..]) => Some(format!("{imdb}:{season}")),
        ("series", [_, season, episode, ..]) => Some(format!("{imdb}:{season}:{episode}")),
        _ => None,
    }
}

/// v1 `BuildTvdbQuery`, plus seasons: `tvdb:ID:S:E` (series) → `t=tvsearch&tvdbid&season&ep`
/// and `tvdb:ID:S` (season, #901) → `t=tvsearch&tvdbid&season`, both in `cat=5000`.
fn build_tvdb_query(r#type: &str, id: &str) -> Option<Vec<(String, String)>> {
    let rest = id[4..].trim_start_matches(['-', ':']);
    let parts: Vec<&str> = rest.split(':').collect();
    let tvdb: i32 = parts.first()?.parse().ok()?;
    let season: i32 = parts.get(1)?.parse().ok()?;
    let mut dict = vec![
        ("t".into(), "tvsearch".into()),
        ("tvdbid".into(), tvdb.to_string()),
        ("season".into(), season.to_string()),
    ];
    match r#type {
        "series" => {
            let episode: i32 = parts.get(2)?.parse().ok()?;
            dict.push(("ep".into(), episode.to_string()));
        }
        "season" => {}
        _ => return None,
    }
    dict.push(("cat".into(), "5000".into()));
    Some(dict)
}

/// v1 `StripImdbPrefix`: "tt" + digits → digits.
fn strip_imdb_prefix(id: &str) -> Option<String> {
    if !id.get(..2).is_some_and(|p| p.eq_ignore_ascii_case("tt")) {
        return None;
    }
    let digits = &id[2..];
    if digits.chars().all(|c| c.is_ascii_digit()) {
        Some(digits.to_owned())
    } else {
        None
    }
}

/// A newznab `guid` that is a public details page without any credential in it: http(s),
/// no user info, and no query but the ones naming the item.
#[must_use]
pub fn public_details_url(guid: &str) -> Option<String> {
    let url = reqwest::Url::parse(guid.trim()).ok()?;
    let plain = matches!(url.scheme(), "http" | "https")
        && url.username().is_empty()
        && url.password().is_none()
        && url.host_str().is_some()
        && url
            .query_pairs()
            .all(|(k, _)| matches!(k.as_ref(), "t" | "id" | "guid"));
    plain.then(|| url.to_string())
}

#[cfg(test)]
mod query_tests {
    #[test]
    fn only_a_details_page_without_credentials_is_kept() {
        let kept = |g: &str| super::public_details_url(g).is_some();
        assert!(kept("https://indexer.example/details/abc"));
        assert!(kept("https://indexer.example/api?t=details&id=abc"));
        assert!(!kept("https://indexer.example/getnzb?id=abc&apikey=x"));
        assert!(!kept("https://indexer.example/details/abc?r=x"));
        assert!(!kept("https://user:pw@indexer.example/details/abc"));
        assert!(!kept("abc123"));
    }

    use super::*;

    fn pairs(query: &[(String, String)]) -> Vec<(&str, &str)> {
        query
            .iter()
            .map(|(k, v)| (k.as_str(), v.as_str()))
            .collect()
    }

    #[test]
    fn a_tvdb_id_is_searched_by_episode_or_by_season() {
        let episode = build_tvdb_query("series", "tvdb:3:2:5").unwrap();
        assert_eq!(
            pairs(&episode),
            [
                ("t", "tvsearch"),
                ("tvdbid", "3"),
                ("season", "2"),
                ("ep", "5"),
                ("cat", "5000")
            ]
        );
        let season = build_tvdb_query("season", "tvdb:3:2").unwrap();
        assert_eq!(
            pairs(&season),
            [
                ("t", "tvsearch"),
                ("tvdbid", "3"),
                ("season", "2"),
                ("cat", "5000")
            ]
        );
        assert!(build_tvdb_query("series", "tvdb:3:2").is_none());
        assert!(build_tvdb_query("season", "tvdb:3").is_none());
        assert!(build_tvdb_query("season", "tvdb:x:1").is_none());
        assert!(build_tvdb_query("movie", "tvdb:3:2").is_none());
    }

    #[test]
    fn a_tmdb_id_keeps_its_season_and_episode_on_the_imdb_id() {
        assert_eq!(with_imdb("movie", "tt9", &["1"]).as_deref(), Some("tt9"));
        assert_eq!(
            with_imdb("season", "tt9", &["1", "2"]).as_deref(),
            Some("tt9:2")
        );
        assert_eq!(
            with_imdb("series", "tt9", &["1", "2", "3"]).as_deref(),
            Some("tt9:2:3")
        );
        assert_eq!(with_imdb("season", "tt9", &["1"]), None);
        assert_eq!(with_imdb("series", "tt9", &["1", "2"]), None);
        assert_eq!(with_imdb("anime", "tt9", &["1", "2"]), None);
    }

    #[tokio::test]
    async fn a_season_search_by_tvdb_id_needs_no_resolver() {
        let service = SearchService::new(
            SearchSettings::default(),
            Resolvers::new(crate::ResolverConfig::default()),
        );
        let query = service
            .build_imdb_query("season", "tvdb:3:2", &CancellationToken::new())
            .await
            .unwrap();
        assert!(query.contains(&("tvdbid".to_owned(), "3".to_owned())));
        assert!(!query.iter().any(|(k, _)| k == "ep"));
    }
}

#[cfg(test)]
mod resolve_tests {
    use super::*;

    fn service(require_access_tokens: bool) -> SearchService {
        let mut settings = SearchSettings::default();
        settings.profiles.profiles = vec![Profile {
            token: "shared".to_owned(),
            name: "Family".to_owned(),
            ..Profile::default()
        }];
        settings.require_access_tokens = require_access_tokens;
        SearchService::new(settings, Resolvers::new(crate::ResolverConfig::default()))
    }

    #[tokio::test]
    async fn a_url_token_is_an_access_token_first_then_a_profile_token() {
        let service = service(false);
        let (row, secret) = service.access().create("Anna", "shared", 1).await.unwrap();
        assert_eq!(
            service.resolve(&secret).await,
            Some(Resolved {
                profile_token: "shared".to_owned(),
                label: Some("Anna".to_owned()),
                access_id: Some(row.id)
            })
        );
        // A bare profile token still works by default, with nobody to attribute it to.
        assert_eq!(
            service.resolve("shared").await,
            Some(Resolved {
                profile_token: "shared".to_owned(),
                label: None,
                access_id: None
            })
        );
        assert_eq!(service.resolve("unknown").await, None);
    }

    #[tokio::test]
    async fn a_revoked_or_orphaned_access_token_is_unknown() {
        let service = service(false);
        let (anna, a) = service.access().create("Anna", "shared", 1).await.unwrap();
        let (_, b) = service.access().create("Ben", "shared", 2).await.unwrap();
        let (_, lost) = service.access().create("Cy", "removed", 3).await.unwrap();
        assert!(service.access().revoke(anna.id, 4).await.unwrap());
        assert_eq!(service.resolve(&a).await, None);
        assert!(service.resolve(&b).await.is_some(), "Ben keeps working");
        assert_eq!(service.resolve(&lost).await, None, "its profile is gone");
    }

    #[tokio::test]
    async fn requiring_access_tokens_refuses_the_bare_profile_token_only() {
        let service = service(true);
        let (_, secret) = service.access().create("Anna", "shared", 1).await.unwrap();
        assert_eq!(service.resolve("shared").await, None);
        assert!(service.resolve(&secret).await.is_some());
    }
}

#[cfg(test)]
mod cache_tests {
    use super::*;

    /// A held result (#1259) outlives newer unheld ones in a full cache.
    #[test]
    fn a_full_cache_evicts_an_unheld_entry_before_a_held_one() {
        let start = std::time::Instant::now();
        let entry = |at: u64, held: bool| CachedSearch {
            stored_at: start + Duration::from_secs(at),
            outcome: Arc::new(empty_outcome("tok", "series", "id")),
            preflight_started: Arc::new(AtomicBool::new(false)),
            held_until: held.then(|| start + Duration::from_mins(45)),
        };
        let mut cache: HashMap<String, CachedSearch> = (0..RESULT_CACHE_MAX_ENTRIES - 2)
            .map(|i| (i.to_string(), entry(30, false)))
            .collect();
        cache.insert("held".to_owned(), entry(1, true));
        cache.insert("old".to_owned(), entry(10, false));
        make_room(&mut cache, Duration::from_mins(1));
        assert!(cache.contains_key("held"));
        assert!(!cache.contains_key("old"));
    }
}
