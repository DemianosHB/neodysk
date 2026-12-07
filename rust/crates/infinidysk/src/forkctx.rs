//! [`ForkContext`](infinidysk_forkapi::ForkContext) over the binary's `Auth`/`ConfigStore`/`SearchService`.
//!
//! Seam for the fork-API split: `infinidysk-forkapi` cannot depend on this binary
//! (dependencies point downward only), so the fork routes ask through the trait.
//! Once `auth`/`config` live in their own downstream crates, this impl is replaced
//! by direct crate dependencies.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{Extensions, HeaderMap};
use std::time::Duration;

use infinidysk_forkapi::{
    BoxFuture, CommitOk, CommitSync, ForkContext, NotifyKind, NzbFetchError, NzbFetchRequest,
    PlayView, PreflightCacheHitDto, ProwlarrSnapshot, SearchView, SyncFailure, SyncStatus,
    VerdictDto, VerifyOutcomeDto, WardenView, WatchtowerView,
};
use infinidysk_indexer::sync;
use infinidysk_profiles::{SearchService, SearchSettings};
use infinidysk_stream::HealedGeometry;
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::auth::Auth;
use crate::config::{ConfigStore, MASK, ProwlarrSyncStatus, Settings};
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
        }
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

impl From<ProwlarrSyncStatus> for SyncStatus {
    fn from(s: ProwlarrSyncStatus) -> Self {
        Self {
            last_attempt_at: s.last_attempt_at,
            last_success_at: s.last_success_at,
            last_error: s.last_error,
            remote_indexer_count: s.remote_indexer_count,
            added: s.added,
            updated: s.updated,
            removed: s.removed,
            skipped: s.skipped,
        }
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
            .map_or_else(SyncStatus::default, SyncStatus::from),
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

impl ForkContext for AppForkContext {
    fn api_key_allowed<'a>(
        &'a self,
        headers: &'a HeaderMap,
        extensions: &'a Extensions,
        query: Option<&'a str>,
    ) -> BoxFuture<'a, bool> {
        Box::pin(async move {
            crate::search::api_key_allowed(&self.config, &self.auth, headers, extensions, query)
                .await
        })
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
        let coalescer = Arc::clone(&self.nzb_coalescer);
        Box::pin(async move {
            crate::search::fetch_nzb(&coalescer, &req, &ct, timeout, warn_oversized)
                .await
                .map_err(|e| match e {
                    FetchError::Cancelled => NzbFetchError::Cancelled,
                    FetchError::Failed => NzbFetchError::Failed,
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
        timeout: Duration,
        ct: &'a CancellationToken,
    ) -> BoxFuture<'a, Option<(String, HealedGeometry)>> {
        Box::pin(async move {
            match self.preflight_handle() {
                Some(p) => p.verifier.measure_geometry(nzb_bytes, timeout, ct).await,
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
                stall_failover_enabled: s.grab.stall_failover_enabled,
                stall_failover_window_seconds: s.grab.stall_failover_window_seconds(),
                stall_failover_ceiling_seconds: s.grab.stall_failover_ceiling_seconds(),
                webdav_idle_timeout_seconds: s.webdav.idle_timeout_seconds,
                download_key: s.webdav.download_key.0.clone(),
                strm_key: s.imports.strm_key.0.clone(),
                stream_compressed: s.archives.stream_compressed(),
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
}
