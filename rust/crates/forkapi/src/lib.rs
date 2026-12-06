//! v1-fork API routes split out of the `infinidysk` binary crate.
//!
//! Each fork-phase router (search, play, Prowlarr sync, warden, watchdog,
//! watchtower) lives here as a module; the binary merges them in `app.rs`.
//! Dependencies point downward only, so these modules cannot import the
//! binary's `auth`/`config`/`search` internals — they work through the
//! [`ForkContext`] seam instead, implemented by the binary until `auth` and
//! `config` move into their own downstream crates, at which point the seam is
//! replaced by direct crate dependencies.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;

use axum::http::{Extensions, HeaderMap};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use infinidysk_indexer::ProwlarrIndexer;
use infinidysk_indexer::models::IndexerConfig;
use infinidysk_indexer::sync::MergeResult;
use infinidysk_profiles::{SearchService, SearchSettings};

pub mod prowlarr_sync;
pub mod search;
pub mod warden;
pub mod watchdog;

/// Boxed `Send` future so [`ForkContext`] stays object-safe (`Arc<dyn ForkContext>`).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// Seam between the fork API routes and the binary's `Auth`/`ConfigStore`/`SearchService`.
///
/// One instance backs all forkapi services the binary mounts; every method is
/// per-request or per-sync-call state so routes stay byte-identical to their
/// binary-crate originals. Secrets (API keys) cross this seam in memory only
/// and are never logged.
pub trait ForkContext: Send + Sync + 'static {
    /// v1 `ApiKeyValidator` gate for one request: exempt paths, session cookie,
    /// admin key, or the SAB-style `apikey` query param / `X-Api-Key` header.
    fn api_key_allowed<'a>(
        &'a self,
        headers: &'a HeaderMap,
        extensions: &'a Extensions,
        query: Option<&'a str>,
    ) -> BoxFuture<'a, bool>;

    /// Provider host (lowercased) to nickname map from the current settings (watchdog).
    fn provider_nicknames(&self) -> BoxFuture<'_, HashMap<String, String>>;

    /// Trimmed, non-empty hostnames of the configured providers (warden backbone scope).
    fn provider_hosts(&self) -> BoxFuture<'_, Vec<String>>;

    /// Warden-relevant settings snapshot.
    fn warden_view(&self) -> BoxFuture<'_, WardenView>;

    /// One consistent Prowlarr-sync snapshot for the routes and the background loop.
    fn prowlarr_snapshot(&self) -> BoxFuture<'_, ProwlarrSnapshot>;

    /// Atomically re-check the connection, merge the remote indexers into the current
    /// settings under the write lock, persist the sync status, save, and push the
    /// applied settings to the search service.
    fn prowlarr_commit(&self, req: CommitSync) -> BoxFuture<'_, Result<CommitOk, SyncFailure>>;

    /// Persist a failed sync attempt (attempt time + error, zeroed counters).
    fn prowlarr_fail(&self, attempted_at: i64, error: String) -> BoxFuture<'_, ProwlarrSnapshot>;

    /// Resolves on the next successful config save (v1 `OnConfigChanged`).
    fn config_changed(&self) -> BoxFuture<'_, ()>;

    /// Masked indexer config JSON and profile config JSON for the sync POST response.
    fn sync_payload_json(&self) -> BoxFuture<'_, (String, String)>;

    /// Settings slice the search routes read (indexers, default search UA, public URL).
    fn search_view(&self) -> BoxFuture<'_, SearchView>;

    /// Current [`SearchSettings`] snapshot for the search service.
    fn search_settings_snapshot(&self) -> BoxFuture<'_, SearchSettings>;

    /// The boot search service built from the current settings (with no hooks).
    fn boot_search_service(&self) -> BoxFuture<'_, SearchService>;

    /// Coalesced, bounded NZB fetch from a source indexer (v1 `NzbProxyController.Get`).
    /// `Ok(None)` means the source failed to return the NZB.
    fn nzb_fetch(
        &self,
        req: NzbFetchRequest,
        ct: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, NzbFetchError>>;
}

/// Settings slice the search routes read.
#[derive(Clone, Debug)]
pub struct SearchView {
    pub indexers: IndexerConfig,
    pub search_user_agent: String,
    pub public_url: String,
}

/// Input to [`ForkContext::nzb_fetch`].
#[derive(Clone, Debug)]
pub struct NzbFetchRequest {
    pub url: String,
    pub proxy_url: String,
    pub user_agent: String,
    pub skip_tls_verification: bool,
}

/// NZB fetch failure; mirrors the binary's `nzb_fetch::FetchError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NzbFetchError {
    Cancelled,
    Failed,
}

/// Settings slice the warden module reads.
#[derive(Clone, Debug)]
pub struct WardenView {
    pub hide_dead: bool,
    pub quorum: i64,
    pub backbone_scope: bool,
    pub max_source_entries: i64,
    pub max_response_bytes: u64,
}

/// Prowlarr connection + persisted status + env-managed flags, read consistently.
#[derive(Clone, Debug)]
pub struct ProwlarrSnapshot {
    pub url: String,
    pub api_key: String,
    pub sync_enabled: bool,
    pub interval_minutes: u32,
    pub status: SyncStatus,
    pub indexers_env_managed: bool,
    pub profiles_env_managed: bool,
}

/// Persisted last-sync outcome; mirrors the config's `ProwlarrSyncStatus`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase", default)]
pub struct SyncStatus {
    pub last_attempt_at: i64,
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
    pub remote_indexer_count: i32,
    pub added: i32,
    pub updated: i32,
    pub removed: i32,
    pub skipped: i32,
}

/// Input to [`ForkContext::prowlarr_commit`].
#[derive(Clone, Debug)]
pub struct CommitSync {
    pub remote: Vec<ProwlarrIndexer>,
    pub url: String,
    pub api_key: String,
    pub attempted_at: i64,
}

/// Successful [`ForkContext::prowlarr_commit`]: post-save snapshot plus the merge outcome.
#[derive(Clone, Debug)]
pub struct CommitOk {
    pub snapshot: ProwlarrSnapshot,
    pub merge: MergeResult,
}

/// Why a [`ForkContext::prowlarr_commit`] did not persist; the caller maps these to
/// the v1 error strings.
#[derive(Clone, Debug)]
pub enum SyncFailure {
    /// The Prowlarr connection changed while the sync was in flight.
    ConnectionChanged,
    /// Search profiles are env-managed but the merge would change them.
    ProfilesEnvManaged,
    /// Saving the settings failed; carries the formatted error.
    Save(String),
}
