//! [`ForkContext`](infinidysk_forkapi::ForkContext) over the binary's `Auth`/`ConfigStore`/`SearchService`.
//!
//! Seam for the fork-API split: `infinidysk-forkapi` cannot depend on this binary
//! (dependencies point downward only), so the fork routes ask through the trait.
//! Once `auth`/`config` live in their own downstream crates, this impl is replaced
//! by direct crate dependencies.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::Extensions;
use std::time::Duration;

use crate::titles::TitleKind;
use infinidysk_forkapi::TitleTile;
use infinidysk_forkapi::{
    BoxFuture, CommitOk, CommitSync, ForkContext, NotifyKind, NzbFetchError, NzbFetchRequest,
    PlayView, PreflightCacheHitDto, ProviderUsage, ProwlarrSnapshot, SabFetch, SabFetched,
    SabProvider, SabStatsError, SabView, SabWarning, SearchView, SyncFailure, SyncStatus,
    VerdictDto, VerifyOutcomeDto, WardenView, WatchtowerView,
};
use infinidysk_indexer::sync;
use infinidysk_profiles::{SearchService, SearchSettings};
use infinidysk_stream::HealedGeometry;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::auth::Auth;
use crate::config::{ConfigStore, ImportStrategy, MASK, Provider, ProwlarrSyncStatus, Settings};
use crate::notifications::{EventKind, Notifier};
use crate::nzb_fetch::{FetchError, NzbFetchCoalescer};
use crate::preflight::{Orchestrator, Verdict};

const INDEXERS_INSTANCES: [&str; 2] = ["indexers", "indexers"];
const PROFILES_INSTANCES: [&str; 2] = ["profiles", "profiles"];

/// Binary-side [`ForkContext`]: the API-key gate delegates to
/// `search::api_key_allowed`; settings reads/writes go through `ConfigStore` and the
/// search push through the profiles `SearchService`.
pub struct AppForkContext {
    config: Arc<RwLock<ConfigStore>>,
    auth: Arc<Auth>,
    search: Arc<SearchService>,
    nzb_coalescer: Arc<NzbFetchCoalescer>,
    notifier: Arc<Notifier>,
    /// Set after the preflight orchestrator is built (it needs the warden, which needs
    /// this context); always `Some` before the app serves.
    preflight: std::sync::RwLock<Option<Arc<Orchestrator>>>,
    /// Set right after the warden is built (the warden itself needs this context).
    warden: std::sync::RwLock<Option<Arc<infinidysk_forkapi::warden::Warden>>>,
    /// The Arr probe registry the path middleware marks as arrived; set at boot, and a
    /// harness without one simply records no probes.
    arr_probes: std::sync::RwLock<Option<Arc<crate::arr::Probes>>>,
    /// Metrics history for the SAB API's `server_stats` windows and `status` rates; set
    /// at boot, and a harness without one reports no traffic instead of made-up zeroes.
    metrics: std::sync::RwLock<Option<Arc<crate::metrics::Metrics>>>,
    /// `mode=addurl`'s fetcher, built once on first use. Boot calls
    /// [`Self::warm_nzb_fetcher`] so a broken TLS setup still fails at start, as it did
    /// while the SAB module owned the fetcher.
    fetcher: std::sync::OnceLock<Result<crate::fetch::Fetcher, String>>,
    /// The metadata service of the addon's title catalog; set at boot, and a harness
    /// without one offers no such catalog.
    titles: std::sync::OnceLock<Arc<crate::titles::Titles>>,
    /// Where direct play reports what is opened through an access link (#1381); set at
    /// boot, and a harness without it reports nothing.
    scrobbling: std::sync::OnceLock<crate::scrobble::Scrobbling>,
}

impl AppForkContext {
    #[must_use]
    pub fn new(
        config: Arc<RwLock<ConfigStore>>,
        auth: Arc<Auth>,
        search: Arc<SearchService>,
        nzb_coalescer: Arc<NzbFetchCoalescer>,
        notifier: Arc<Notifier>,
    ) -> Self {
        Self {
            config,
            auth,
            search,
            nzb_coalescer,
            notifier,
            preflight: std::sync::RwLock::new(None),
            warden: std::sync::RwLock::new(None),
            arr_probes: std::sync::RwLock::new(None),
            metrics: std::sync::RwLock::new(None),
            fetcher: std::sync::OnceLock::new(),
            titles: std::sync::OnceLock::new(),
            scrobbling: std::sync::OnceLock::new(),
        }
    }

    /// Wires the playback reporting (see field doc).
    pub fn set_scrobbling(&self, scrobbling: crate::scrobble::Scrobbling) {
        let _ = self.scrobbling.set(scrobbling);
    }

    /// Wires the title search (see field doc).
    pub fn set_titles(&self, titles: Arc<crate::titles::Titles>) {
        let _ = self.titles.set(titles);
    }

    /// The user's TMDB key, `None` while the title search is off.
    async fn tmdb_key(&self) -> Option<String> {
        let key = self
            .config
            .read()
            .await
            .settings()
            .search
            .tmdb_api_key
            .0
            .clone();
        let key = key.trim();
        (!key.is_empty()).then(|| key.to_owned())
    }

    /// Wires the warden service once it exists (see field doc).
    pub fn set_warden(&self, warden: Arc<infinidysk_forkapi::warden::Warden>) {
        *self
            .warden
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(warden);
    }

    fn warden_handle(&self) -> Option<Arc<infinidysk_forkapi::warden::Warden>> {
        self.warden.read().ok().and_then(|guard| guard.clone())
    }

    /// Wires the Arr probe registry the SAB routes mark (see field doc).
    pub fn set_arr_probes(&self, probes: Arc<crate::arr::Probes>) {
        *self
            .arr_probes
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(probes);
    }

    fn arr_probes_handle(&self) -> Option<Arc<crate::arr::Probes>> {
        self.arr_probes.read().ok().and_then(|guard| guard.clone())
    }

    /// Wires the metrics history the SAB API reports provider traffic from (see field doc).
    pub fn set_metrics(&self, metrics: Arc<crate::metrics::Metrics>) {
        *self
            .metrics
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(metrics);
    }

    fn metrics_handle(&self) -> Option<Arc<crate::metrics::Metrics>> {
        self.metrics.read().ok().and_then(|guard| guard.clone())
    }

    /// Builds the `mode=addurl` fetcher now, so a broken TLS setup fails at boot rather
    /// than on a download client's first URL grab. `Err` carries the reason.
    pub fn warm_nzb_fetcher(&self) -> Result<(), String> {
        self.fetcher().map(|_| ())
    }

    fn fetcher(&self) -> Result<&crate::fetch::Fetcher, String> {
        self.fetcher
            .get_or_init(|| crate::fetch::Fetcher::new().map_err(|error| format!("{error:#}")))
            .as_ref()
            .map_err(Clone::clone)
    }

    /// Wires the preflight orchestrator once it exists (see field doc).
    pub fn set_preflight(&self, preflight: Arc<Orchestrator>) {
        *self
            .preflight
            .write()
            .unwrap_or_else(std::sync::PoisonError::into_inner) = Some(preflight);
    }

    fn preflight_handle(&self) -> Option<Arc<Orchestrator>> {
        self.preflight.read().ok().and_then(|guard| guard.clone())
    }
}

impl From<Verdict> for VerdictDto {
    fn from(v: Verdict) -> Self {
        match v {
            Verdict::Available => Self::Available,
            Verdict::Dead => Self::Dead,
            Verdict::Timeout => Self::Timeout,
        }
    }
}

impl From<VerdictDto> for Verdict {
    fn from(v: VerdictDto) -> Self {
        match v {
            VerdictDto::Available => Self::Available,
            VerdictDto::Dead => Self::Dead,
            VerdictDto::Timeout => Self::Timeout,
        }
    }
}

/// `ProwlarrSyncStatus` as the seam's [`SyncStatus`]; the two types live in different crates
/// now, so this is a function, not a `From` impl (the orphan rule).
fn sync_status(s: &ProwlarrSyncStatus) -> SyncStatus {
    SyncStatus {
        last_attempt_at: s.last_attempt_at,
        last_success_at: s.last_success_at,
        last_error: s.last_error.clone(),
        remote_indexer_count: s.remote_indexer_count,
        added: s.added,
        updated: s.updated,
        removed: s.removed,
        skipped: s.skipped,
    }
}

/// One consistent Prowlarr-sync snapshot from the store.
fn snapshot_from_store(store: &ConfigStore) -> ProwlarrSnapshot {
    let s = store.settings();
    ProwlarrSnapshot {
        url: s.prowlarr.url.clone(),
        api_key: s.prowlarr.api_key.0.clone(),
        sync_enabled: s.prowlarr.sync_enabled,
        interval_minutes: s.prowlarr.sync_interval_minutes,
        status: s
            .prowlarr
            .sync_status
            .clone()
            .map_or_else(SyncStatus::default, |status| sync_status(&status)),
        indexers_env_managed: store.env_managed(INDEXERS_INSTANCES),
        profiles_env_managed: store.env_managed(PROFILES_INSTANCES),
    }
}

/// v1 `ConfigSecretMasker` for `indexers.instances`: every non-empty `apiKey` becomes MASK.
fn masked_indexers_json(s: &Settings) -> String {
    let mut value = serde_json::to_value(&s.indexers).unwrap_or(serde_json::Value::Null);
    if let Some(list) = value.get_mut("indexers").and_then(|a| a.as_array_mut()) {
        for item in list {
            if let Some(key) = item.get_mut("apiKey")
                && let Some(text) = key.as_str()
                && !text.is_empty()
            {
                *key = serde_json::Value::String(MASK.to_owned());
            }
        }
    }
    serde_json::to_string(&value).unwrap_or_default()
}

/// The SAB API's settings snapshot, including the handoff paths derived from the mount and
/// the import strategy and the permissions reported to clients. A function, not a `From`
/// impl: `Settings` and `SabView` now live in different crates (the orphan rule).
fn view_of(s: &Settings) -> SabView {
    let links_dir = format!("{}/completed-symlinks", s.mount.dir.trim_end_matches('/'));
    SabView {
        api_key: s.sab.api_key.0.clone(),
        unread_api_key: s.sab.unread_api_key.0.clone(),
        categories: s.sab.categories().map(str::to_owned).collect(),
        manual_category: s.sab.manual_category.clone(),
        completed_dir: match s.imports.strategy {
            // `both` hands the Arr the symlink folder; the STRM files go beside it.
            ImportStrategy::Symlinks | ImportStrategy::Both => links_dir.clone(),
            ImportStrategy::Strm => s.imports.strm_dir.trim_end_matches('/').to_owned(),
        },
        links_dir,
        permissions: s.imports.reported_permissions(),
        providers: s.providers.iter().map(sab_provider).collect(),
    }
}

/// One configured provider as the SAB view lists it; a function for the same reason.
fn sab_provider(p: &Provider) -> SabProvider {
    SabProvider {
        key: p.id.to_string(),
        name: p.name.clone(),
        hostname: p.hostname.clone(),
        enabled: p.enabled,
        priority: p.priority,
        tls: p.tls,
        max_connections: usize::from(p.max_connections),
    }
}

impl ForkContext for AppForkContext {
    fn auth(&self) -> &Auth {
        &self.auth
    }

    fn provider_nicknames(&self) -> BoxFuture<'_, HashMap<String, String>> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            store
                .settings()
                .providers
                .iter()
                .filter(|p| !p.name.trim().is_empty())
                .map(|p| (p.hostname.to_lowercase(), p.name.clone()))
                .collect()
        })
    }

    fn provider_hosts(&self) -> BoxFuture<'_, Vec<String>> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            store
                .settings()
                .providers
                .iter()
                .filter_map(|p| {
                    let h = p.hostname.trim();
                    (!h.is_empty()).then(|| h.to_owned())
                })
                .collect()
        })
    }

    fn warden_view(&self) -> BoxFuture<'_, WardenView> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let s = store.settings();
            let view = WardenView {
                hide_dead: s.warden.hide_dead,
                quorum: s.warden.quorum(),
                backbone_scope: s.warden.backbone_scope,
                max_source_entries: s.warden.max_source_entries(),
                max_response_bytes: s.watchtower.list_source_max_response_bytes,
            };
            drop(store);
            view
        })
    }

    fn prowlarr_snapshot(&self) -> BoxFuture<'_, ProwlarrSnapshot> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let snap = snapshot_from_store(&store);
            drop(store);
            snap
        })
    }

    fn prowlarr_commit(&self, req: CommitSync) -> BoxFuture<'_, Result<CommitOk, SyncFailure>> {
        let config = Arc::clone(&self.config);
        let search = Arc::clone(&self.search);
        Box::pin(async move {
            let mut store = config.write().await;
            let settings = store.settings().clone();
            if settings.prowlarr.url != req.url || settings.prowlarr.api_key.0 != req.api_key {
                return Err(SyncFailure::ConnectionChanged);
            }
            let mut indexer_config = settings.indexers.clone();
            let mut profile_config = settings.profiles.clone().normalized();
            let merge = sync::merge(
                &mut indexer_config,
                &mut profile_config,
                &req.remote,
                &req.url,
                &req.api_key,
            );
            if merge.profiles_changed && store.env_managed(PROFILES_INSTANCES) {
                return Err(SyncFailure::ProfilesEnvManaged);
            }
            let count = |n: usize| i32::try_from(n).unwrap_or(i32::MAX);
            let status = ProwlarrSyncStatus {
                last_attempt_at: req.attempted_at,
                last_success_at: Some(req.attempted_at),
                last_error: None,
                remote_indexer_count: count(merge.remote_indexer_count),
                added: count(merge.added),
                updated: count(merge.updated),
                removed: count(merge.removed),
                skipped: count(merge.skipped),
            };
            let mut new_settings = settings.clone();
            new_settings.indexers = indexer_config;
            new_settings.profiles = profile_config;
            new_settings.prowlarr.sync_status = Some(status);
            if let Err(e) = store.save(new_settings).await {
                return Err(SyncFailure::Save(format!("{e:#}")));
            }
            let applied = store.settings().clone();
            let snapshot = snapshot_from_store(&store);
            drop(store);
            search
                .apply_settings(crate::search::search_settings(&applied))
                .await;
            Ok(CommitOk { snapshot, merge })
        })
    }

    fn prowlarr_fail(&self, attempted_at: i64, error: String) -> BoxFuture<'_, ProwlarrSnapshot> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let mut store = config.write().await;
            let mut settings = store.settings().clone();
            let mut status = settings.prowlarr.sync_status.clone().unwrap_or_default();
            status.last_attempt_at = attempted_at;
            status.last_error = Some(error);
            status.added = 0;
            status.updated = 0;
            status.removed = 0;
            status.skipped = 0;
            settings.prowlarr.sync_status = Some(status);
            if let Err(e) = store.save(settings).await {
                warn!(reason = %format!("{e:#}"), "could not persist the Prowlarr sync failure status");
            }
            let snap = snapshot_from_store(&store);
            drop(store);
            snap
        })
    }

    fn config_changed(&self) -> BoxFuture<'_, ()> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let notify = {
                let store = config.read().await;
                store.changed()
            };
            notify.notified().await;
        })
    }

    fn sync_payload_json(&self) -> BoxFuture<'_, (String, String)> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let s = store.settings();
            let payload = (
                masked_indexers_json(s),
                serde_json::to_string(&s.profiles).unwrap_or_default(),
            );
            drop(store);
            payload
        })
    }

    fn playback_opened(&self, playback: infinidysk_forkapi::Playback) {
        if let Some(scrobbling) = self.scrobbling.get() {
            scrobbling.opened(playback);
        }
    }

    fn titles_enabled(&self) -> BoxFuture<'_, bool> {
        Box::pin(async move { self.titles.get().is_some() && self.tmdb_key().await.is_some() })
    }

    fn title_search<'a>(
        &'a self,
        series: bool,
        query: &'a str,
        language: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<TitleTile>> {
        Box::pin(async move {
            let (Some(titles), Some(key)) = (self.titles.get(), self.tmdb_key().await) else {
                return Vec::new();
            };
            let kind = if series {
                TitleKind::Series
            } else {
                TitleKind::Movie
            };
            let wait = crate::titles::catalog::DEADLINE;
            crate::titles::catalog::lookup(titles, &key, kind, query, language, wait).await
        })
    }

    fn search_view(&self) -> BoxFuture<'_, SearchView> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let s = store.settings();
            let view = SearchView {
                indexers: s.indexers.clone(),
                search_user_agent: s.search.search_user_agent.clone(),
                public_url: s.network.public_url.clone(),
            };
            drop(store);
            view
        })
    }

    fn search_settings_snapshot(&self) -> BoxFuture<'_, SearchSettings> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let snap = crate::search::search_settings(store.settings());
            drop(store);
            snap
        })
    }

    fn boot_search_service(&self) -> BoxFuture<'_, SearchService> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let service = crate::search::service_from_settings(store.settings());
            drop(store);
            service
        })
    }

    fn nzb_fetch(
        &self,
        req: NzbFetchRequest,
        timeout: Duration,
        warn_oversized: bool,
        ct: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, NzbFetchError>> {
        let search = Arc::clone(&self.search);
        let coalescer = Arc::clone(&self.nzb_coalescer);
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let (policy, indexer_host) = {
                let store = config.read().await;
                let settings = store.settings();
                let fetch = (
                    crate::fetch::policy_from_settings(settings),
                    settings.indexers.host_of(&req.indexer_name),
                );
                drop(store);
                fetch
            };
            crate::search::fetch_nzb(
                search,
                &coalescer,
                &req,
                policy,
                indexer_host,
                &ct,
                timeout,
                warn_oversized,
            )
            .await
            .map_err(|e| match e {
                FetchError::Cancelled => NzbFetchError::Cancelled,
                FetchError::Failed(miss) => NzbFetchError::Failed(miss),
            })
        })
    }

    fn watchtower_view(&self) -> BoxFuture<'_, WatchtowerView> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let s = store.settings();
            let view = WatchtowerView {
                watchtower: s.watchtower.clone(),
                preflight: s.preflight.clone(),
                play: s.play.clone(),
                profiles: s.profiles.clone(),
                indexers: s.indexers.clone(),
            };
            drop(store);
            view
        })
    }

    fn preflight_is_failed(&self, nzb_url: &str, ttl: Duration) -> bool {
        self.preflight_handle()
            .is_some_and(|p| p.negative.is_failed(nzb_url, ttl))
    }

    fn preflight_mark_failed(&self, nzb_url: &str) {
        if let Some(p) = self.preflight_handle() {
            p.negative.mark_failed(nzb_url);
        }
    }

    fn preflight_is_uninspectable(&self, nzb_url: &str, ttl: Duration) -> bool {
        self.preflight_handle()
            .is_some_and(|p| p.negative.is_uninspectable(nzb_url, ttl))
    }

    fn preflight_mark_uninspectable(&self, nzb_url: &str) {
        if let Some(p) = self.preflight_handle() {
            p.negative.mark_uninspectable(nzb_url);
        }
    }

    fn preflight_set_verified(
        &self,
        nzb_url: &str,
        nzb_bytes: Option<Vec<u8>>,
        verdict: VerdictDto,
        responder_host: Option<String>,
        ttl: Duration,
    ) {
        if let Some(p) = self.preflight_handle() {
            p.cache
                .set_verified(nzb_url, nzb_bytes, verdict.into(), responder_host, ttl);
        }
    }

    fn preflight_verify<'a>(
        &'a self,
        nzb_bytes: &'a [u8],
        mode: &'a str,
        sample_count: u32,
        timeout: Duration,
        ct: &'a CancellationToken,
    ) -> BoxFuture<'a, VerifyOutcomeDto> {
        Box::pin(async move {
            match self.preflight_handle() {
                Some(p) => {
                    let o = p
                        .verifier
                        .verify(nzb_bytes, mode, sample_count, timeout, ct)
                        .await;
                    VerifyOutcomeDto {
                        verdict: o.verdict.into(),
                        responder_host: o.responder_host,
                    }
                }
                None => VerifyOutcomeDto {
                    verdict: VerdictDto::Timeout,
                    responder_host: None,
                },
            }
        })
    }

    fn preflight_measure_geometry<'a>(
        &'a self,
        nzb_bytes: &'a [u8],
        file_key: Option<&'a str>,
        timeout: Duration,
        ct: &'a CancellationToken,
    ) -> BoxFuture<'a, Option<(String, HealedGeometry)>> {
        Box::pin(async move {
            match self.preflight_handle() {
                Some(p) => {
                    p.verifier
                        .measure_geometry(nzb_bytes, file_key, timeout, ct)
                        .await
                }
                None => None,
            }
        })
    }

    fn geometry_key(&self, nzb_bytes: &[u8]) -> Option<String> {
        crate::preflight::geometry_key(nzb_bytes)
    }

    fn play_view(&self) -> BoxFuture<'_, PlayView> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let s = store.settings();
            let view = PlayView {
                play: s.play.clone(),
                indexers: s.indexers.clone(),
                manual_category: s.sab.manual_category.clone(),
                public_url: s.network.public_url.clone(),
                trusted_proxies: s
                    .network
                    .trusted_proxies
                    .iter()
                    .filter_map(|proxy| infinidysk_core::proxy::parse_proxy(proxy))
                    .collect(),
                stall_failover_enabled: s.grab.stall_failover_enabled,
                stall_failover_window_seconds: s.grab.stall_failover_window_seconds(),
                stall_failover_ceiling_seconds: s.grab.stall_failover_ceiling_seconds(),
                webdav_idle_timeout_seconds: s.webdav.idle_timeout_seconds,
                download_key: s.webdav.download_key.0.clone(),
                strm_key: s.imports.strm_key.0.clone(),
                stream_compressed: s.archives.stream_compressed(),
                warden_hide_dead: s.warden.hide_dead,
                availability: infinidysk_forkapi::availability::View {
                    read: s.search.availability_read,
                    report: s.search.availability_report,
                    api_key: s.search.availability_api_key.0.trim().to_owned(),
                    url: s
                        .search
                        .availability_url
                        .trim()
                        .trim_end_matches('/')
                        .to_owned(),
                },
                preflight_stream_wait: if s.preflight.mode() == "off" {
                    Duration::ZERO
                } else {
                    Duration::from_millis(u64::from(s.preflight.stream_wait_ms()))
                },
                preflight_stream_deadline: Duration::from_millis(u64::from(
                    s.preflight.stream_deadline_ms(),
                )),
            };
            drop(store);
            view
        })
    }

    fn preflight_cache_get(&self, nzb_url: &str) -> Option<PreflightCacheHitDto> {
        self.preflight_handle()
            .and_then(|p| p.cache.get(nzb_url))
            .map(|h| PreflightCacheHitDto {
                verdict: h.verdict.into(),
                nzb_bytes: h.nzb_bytes,
                responder_host: h.responder_host,
            })
    }

    fn preflight_is_stalled(&self, nzb_url: &str, ttl: Duration) -> bool {
        self.preflight_handle()
            .is_some_and(|p| p.negative.is_stalled(nzb_url, ttl))
    }

    fn preflight_mark_stalled(&self, nzb_url: &str) {
        if let Some(p) = self.preflight_handle() {
            p.negative.mark_stalled(nzb_url);
        }
    }

    fn preflight_note_abandoned(&self, nzb_url: &str, sessions: u32) -> bool {
        self.preflight_handle()
            .is_some_and(|p| p.negative.note_abandoned(nzb_url, sessions))
    }

    fn preflight_clear_abandoned(&self, nzb_url: &str) {
        if let Some(p) = self.preflight_handle() {
            p.negative.clear_abandoned(nzb_url);
        }
    }

    fn preflight_is_abandoned(&self, nzb_url: &str, ttl: Duration) -> bool {
        self.preflight_handle()
            .is_some_and(|p| p.negative.is_abandoned(nzb_url, ttl))
    }

    fn preflight_is_file_name_broken(&self, file_name: &str, ttl: Duration) -> bool {
        self.preflight_handle()
            .is_some_and(|p| p.negative.is_file_name_broken(file_name, ttl))
    }

    fn preflight_mark_file_name_broken(&self, file_name: &str) {
        if let Some(p) = self.preflight_handle() {
            p.negative.mark_file_name_broken(file_name);
        }
    }

    fn preflight_broken_history(&self, ttl: Duration) -> Vec<String> {
        self.preflight_handle()
            .map_or_else(Vec::new, |p| p.negative.snapshot_broken_history_items(ttl))
    }

    fn preflight_cancel_session(&self, profile_token: &str, r#type: &str, id: &str) {
        if let Some(p) = self.preflight_handle() {
            p.sessions.cancel(profile_token, r#type, id);
        }
    }

    fn preflight_wait_session<'a>(
        &'a self,
        profile_token: &'a str,
        r#type: &'a str,
        id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            match self.preflight_handle() {
                Some(p) => p.sessions.wait(profile_token, r#type, id, timeout).await,
                None => true,
            }
        })
    }

    fn warden(&self) -> Option<Arc<infinidysk_forkapi::warden::Warden>> {
        self.warden_handle()
    }

    fn notify(&self, kind: NotifyKind, message: String, item: Option<String>) {
        let kind = match kind {
            NotifyKind::WatchtowerFound => EventKind::WatchtowerFound,
            NotifyKind::WatchtowerGrabFailed => EventKind::WatchtowerGrabFailed,
        };
        self.notifier.emit(kind, message, item);
    }

    fn sab_view(&self) -> BoxFuture<'_, SabView> {
        let config = Arc::clone(&self.config);
        Box::pin(async move {
            let store = config.read().await;
            let view = view_of(store.settings());
            drop(store);
            view
        })
    }

    fn sab_fetch_nzb<'a>(&'a self, url: &'a str) -> BoxFuture<'a, SabFetch> {
        Box::pin(async move {
            // Policy and indexer attribution from one settings read, as v1 took them: a
            // Prowlarr sync in between must not let the fetch and the attribution see
            // different configurations. The clones keep the guard out of the fetch.
            let (agent, policy, indexers) = {
                let store = self.config.read().await;
                let settings = store.settings();
                let out = (
                    crate::fetch::user_agent(&settings.search.user_agent),
                    crate::fetch::policy_from_settings(settings),
                    settings.indexers.clone(),
                );
                drop(store);
                out
            };
            let indexer = indexers
                .match_enabled_by_host(url)
                .map(|matched| matched.name.clone());
            let nzb = match self.fetcher() {
                Ok(fetcher) => fetcher
                    .fetch(url, &agent, &policy, None)
                    .await
                    .map(|fetched| SabFetched {
                        names: fetched.names,
                        name_source: fetched.name_source,
                        body: fetched.body,
                    }),
                // A broken fetcher is a known failure: one reason, no backtrace.
                Err(reason) => Err(reason),
            };
            SabFetch { indexer, nzb }
        })
    }

    fn sab_provider_usage(
        &self,
        since_ms: i64,
    ) -> BoxFuture<'_, Result<ProviderUsage, SabStatsError>> {
        let metrics = self.metrics_handle();
        Box::pin(async move {
            let Some(metrics) = metrics else {
                return Ok(ProviderUsage::default());
            };
            metrics.provider_usage(since_ms).await.map_err(|error| {
                warn!(reason = %error, "SAB API request failed");
                SabStatsError
            })
        })
    }

    fn sab_provider_rates(&self) -> HashMap<String, u64> {
        self.metrics_handle()
            .map_or_else(HashMap::new, |metrics| metrics.provider_rates())
    }

    fn recent_warnings(&self) -> Vec<SabWarning> {
        self.notifier
            .recent()
            .into_iter()
            .map(|event| SabWarning {
                text: event.message,
                severity: event.kind.severity(),
                at_ms: event.timestamp_ms,
            })
            .collect()
    }

    fn clear_warnings(&self) {
        self.notifier.clear_recent();
    }

    fn sab_probe(&self, extensions: &Extensions) -> Option<String> {
        extensions
            .get::<crate::arr::Probe>()
            .map(|probe| probe.0.clone())
    }

    fn sab_probe_arrived(&self, nonce: &str) {
        if let Some(probes) = self.arr_probes_handle() {
            probes.arrived(nonce);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn provider(name: &str) -> Provider {
        Provider {
            id: uuid::Uuid::nil(),
            name: name.to_owned(),
            hostname: "news.example".to_owned(),
            max_connections: 8,
            ..Provider::default()
        }
    }

    #[test]
    fn the_sab_view_derives_the_categories_and_the_symlink_handoff_paths() {
        let settings = Settings::default();
        let view = view_of(&settings);
        assert_eq!(view.links_dir, "/mnt/infinidysk/completed-symlinks");
        assert_eq!(view.completed_dir, view.links_dir);
        assert_eq!(view.manual_category, "uncategorized");
        // The manual category comes first, with the configured ones behind it.
        assert_eq!(
            view.categories,
            ["uncategorized", "audio", "software", "tv", "movies"]
        );
        // Neither an exact mode nor a umask: the process umask decides.
        assert_eq!(view.permissions, "");
    }

    #[test]
    fn the_sab_view_reports_the_strm_folder_and_the_configured_modes() {
        let mut settings = Settings::default();
        settings.imports.strategy = ImportStrategy::Strm;
        settings.imports.strm_dir = "/data/strm/".to_owned();
        let view = view_of(&settings);
        assert_eq!(view.completed_dir, "/data/strm");
        // The symlink mirror stays where jobs without a stored path landed.
        assert_eq!(view.links_dir, "/mnt/infinidysk/completed-symlinks");
        // An exact mode wins over the umask, as SABnzbd reports it.
        settings.imports.handoff_permissions = Some("664".to_owned());
        assert_eq!(view_of(&settings).permissions, "664");
        settings.imports.handoff_permissions = None;
        settings.imports.umask = Some("002".to_owned());
        assert_eq!(view_of(&settings).permissions, "664");
    }

    #[test]
    fn the_sab_view_trims_categories_and_carries_every_configured_provider() {
        let mut settings = Settings::default();
        settings.sab.categories = vec![" tv ".to_owned(), String::new()];
        settings.providers = vec![provider("Eweka")];
        let view = view_of(&settings);
        assert_eq!(view.categories, ["uncategorized", "tv"]);
        assert_eq!(view.providers.len(), 1);
        let only = &view.providers[0];
        assert_eq!(
            (
                only.key.as_str(),
                only.name.as_str(),
                only.hostname.as_str()
            ),
            (
                "00000000-0000-0000-0000-000000000000",
                "Eweka",
                "news.example"
            )
        );
        assert_eq!(only.max_connections, 8);
    }
}
