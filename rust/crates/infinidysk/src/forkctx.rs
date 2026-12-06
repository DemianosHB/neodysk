//! [`ForkContext`](infinidysk_forkapi::ForkContext) over the binary's `Auth`/`ConfigStore`/`SearchService`.
//!
//! Seam for the fork-API split: `infinidysk-forkapi` cannot depend on this binary
//! (dependencies point downward only), so the fork routes ask through the trait.
//! Once `auth`/`config` live in their own downstream crates, this impl is replaced
//! by direct crate dependencies.

use std::collections::HashMap;
use std::sync::Arc;

use axum::http::{Extensions, HeaderMap};
use infinidysk_forkapi::{
    BoxFuture, CommitOk, CommitSync, ForkContext, NzbFetchError, NzbFetchRequest, ProwlarrSnapshot,
    SearchView, SyncFailure, SyncStatus, WardenView,
};
use infinidysk_indexer::sync;
use infinidysk_profiles::{SearchService, SearchSettings};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::warn;

use crate::auth::Auth;
use crate::config::{ConfigStore, MASK, ProwlarrSyncStatus, Settings};
use crate::nzb_fetch::{FetchError, NzbFetchCoalescer};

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
}

impl AppForkContext {
    #[must_use]
    pub fn new(
        config: Arc<RwLock<ConfigStore>>,
        auth: Arc<Auth>,
        search: Arc<SearchService>,
        nzb_coalescer: Arc<NzbFetchCoalescer>,
    ) -> Self {
        Self {
            config,
            auth,
            search,
            nzb_coalescer,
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
        ct: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, NzbFetchError>> {
        let coalescer = Arc::clone(&self.nzb_coalescer);
        Box::pin(async move {
            crate::search::fetch_nzb(&coalescer, &req, &ct)
                .await
                .map_err(|e| match e {
                    FetchError::Cancelled => NzbFetchError::Cancelled,
                    FetchError::Failed => NzbFetchError::Failed,
                })
        })
    }
}
