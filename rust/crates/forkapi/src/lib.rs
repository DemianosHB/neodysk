//! v1-fork API routes split out of the `infinidysk` binary crate.
//!
//! Each router the binary mounts from here lives in a module: the SABnzbd API, the
//! search routes, play, Prowlarr sync, warden, watchdog and watchtower, plus play's
//! mid-stream failover driver; the binary merges them in `app.rs`.
//! Dependencies point downward only, so these modules cannot import the
//! binary's `auth`/`config`/`search` internals — they work through the
//! [`ForkContext`] seam instead, implemented by the binary until `auth` and
//! `config` move into their own downstream crates, at which point the seam is
//! replaced by direct crate dependencies.

use std::collections::HashMap;
use std::future::Future;
use std::pin::Pin;
use std::sync::Arc;
use std::time::Duration;

use axum::http::Extensions;
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use infinidysk_indexer::ProwlarrIndexer;
use infinidysk_indexer::models::IndexerConfig;
use infinidysk_indexer::sync::MergeResult;
use infinidysk_profiles::{SearchService, SearchSettings};
use infinidysk_search::profile::ProfileConfig;
use infinidysk_settings::{Play, Preflight, Watchtower};
use infinidysk_stream::HealedGeometry;

mod analyzed;
pub mod availability;
pub mod failover;
pub mod healthcheck;
pub mod play;
mod play_cache;
pub mod prowlarr_sync;
pub mod sab;
pub mod search;
mod timeline;
pub mod warden;
pub mod watchdog;
pub mod watchtower;

/// Boxed `Send` future so [`ForkContext`] stays object-safe (`Arc<dyn ForkContext>`).
pub type BoxFuture<'a, T> = Pin<Box<dyn Future<Output = T> + Send + 'a>>;

/// One movie or series of the addon's title catalog (#1378).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct TitleTile {
    /// The `tt` id a client loads the detail page and asks for streams with.
    pub imdb_id: String,
    pub name: String,
    pub year: Option<i32>,
    /// A public image URL.
    pub poster: Option<String>,
}

/// One open of a direct stream through an access link.
pub struct Playback {
    pub access_id: uuid::Uuid,
    /// `movie` or `series`.
    pub content_type: String,
    /// The id the title was asked by, such as `tt0000001:1:2`.
    pub content_id: String,
    pub session: Arc<infinidysk_vfs::Session>,
    pub meta: Arc<infinidysk_core::FileMeta>,
    pub name: String,
    pub geometry_key: Option<String>,
}

/// Seam between the fork API routes and the binary's `Auth`/`ConfigStore`/`SearchService`.
///
/// One instance backs all forkapi services the binary mounts; every method is
/// per-request or per-sync-call state so routes stay byte-identical to their
/// binary-crate originals. Secrets (API keys) cross this seam in memory only
/// and are never logged.
pub trait ForkContext: Send + Sync + 'static {
    /// A direct stream of a title was opened through an access link (#1381). Called once
    /// per range request; must not wait.
    fn playback_opened(&self, _playback: Playback) {}

    /// The login/SSO state the fork routes gate on (`Auth::api_key_allowed`). It stays on
    /// the seam because the binary builds it at boot, before the routers.
    fn auth(&self) -> &infinidysk_auth::Auth;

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

    /// Whether the title search has a metadata service to ask (a TMDB key is set).
    fn titles_enabled(&self) -> BoxFuture<'_, bool>;

    /// The movies (or, with `series`, the series) whose name matches `query`. Answers
    /// within a few seconds; a failing service is logged and answers what it has.
    fn title_search<'a>(
        &'a self,
        series: bool,
        query: &'a str,
        language: Option<&'a str>,
    ) -> BoxFuture<'a, Vec<TitleTile>>;

    /// Settings slice the search routes read (indexers, default search UA, public URL).
    fn search_view(&self) -> BoxFuture<'_, SearchView>;

    /// Current [`SearchSettings`] snapshot for the search service.
    fn search_settings_snapshot(&self) -> BoxFuture<'_, SearchSettings>;

    /// The boot search service built from the current settings (with no hooks).
    fn boot_search_service(&self) -> BoxFuture<'_, SearchService>;

    /// Coalesced, bounded NZB fetch from a source indexer (v1 `NzbProxyController.Get` and
    /// the watchtower's NZB fetch). `Ok(None)` means the source failed to return the NZB.
    /// Every transfer counts as one download hit of `req.indexer_name`; callers record none.
    fn nzb_fetch(
        &self,
        req: NzbFetchRequest,
        timeout: Duration,
        warn_oversized: bool,
        ct: CancellationToken,
    ) -> BoxFuture<'_, Result<Option<Vec<u8>>, NzbFetchError>>;

    /// Settings sections the watchtower reads (watchtower/preflight/play + profiles + indexers).
    fn watchtower_view(&self) -> BoxFuture<'_, WatchtowerView>;

    /// Preflight negative cache: was this NZB URL recently failed?
    fn preflight_is_failed(&self, nzb_url: &str, ttl: Duration) -> bool;

    /// Preflight negative cache: mark an NZB URL failed.
    fn preflight_mark_failed(&self, nzb_url: &str);

    /// Preflight negative cache: did direct play's archive inspection recently find
    /// this NZB unstreamable-to-direct (#385)?
    fn preflight_is_uninspectable(&self, nzb_url: &str, ttl: Duration) -> bool;

    /// Preflight negative cache: record that direct play's archive inspection found
    /// this NZB unstreamable-to-direct (#385).
    fn preflight_mark_uninspectable(&self, nzb_url: &str);

    /// Preflight verified cache: record a verification outcome.
    #[allow(clippy::too_many_arguments)]
    fn preflight_set_verified(
        &self,
        nzb_url: &str,
        nzb_bytes: Option<Vec<u8>>,
        verdict: VerdictDto,
        responder_host: Option<String>,
        ttl: Duration,
    );

    /// Preflight fast verifier: probe sample segments of an NZB.
    fn preflight_verify<'a>(
        &'a self,
        nzb_bytes: &'a [u8],
        mode: &'a str,
        sample_count: u32,
        timeout: Duration,
        ct: &'a CancellationToken,
    ) -> BoxFuture<'a, VerifyOutcomeDto>;

    /// Preflight verifier's background geometry measurement (pre-healed play, #358/#360).
    /// `file_key` names the posted file to measure by its content hash; `None` measures the
    /// file direct play would stream when no episode is asked for.
    fn preflight_measure_geometry<'a>(
        &'a self,
        nzb_bytes: &'a [u8],
        file_key: Option<&'a str>,
        timeout: Duration,
        ct: &'a CancellationToken,
    ) -> BoxFuture<'a, Option<(String, HealedGeometry)>>;

    /// File content-hash key of an NZB's streamable file (preflight geometry key).
    fn geometry_key(&self, nzb_bytes: &[u8]) -> Option<String>;

    /// Settings slice the play routes read (play/grab/sab/webdav/network/imports/archives
    /// sections flattened, plus the indexer config).
    fn play_view(&self) -> BoxFuture<'_, PlayView>;

    /// Preflight verified-cache hit for an NZB URL (verdict + bytes + responder host).
    fn preflight_cache_get(&self, nzb_url: &str) -> Option<PreflightCacheHitDto>;

    /// Preflight negative cache: was this NZB URL recently stalled?
    fn preflight_is_stalled(&self, nzb_url: &str, ttl: Duration) -> bool;

    /// Preflight negative cache: mark an NZB URL stalled.
    fn preflight_mark_stalled(&self, nzb_url: &str);

    /// Preflight negative cache: a player gave up on this NZB URL after the head (#646).
    /// `true` when it just reached `sessions` such abandonments and is marked now.
    fn preflight_note_abandoned(&self, nzb_url: &str, sessions: u32) -> bool;

    /// Preflight negative cache: the player progressed on this NZB URL (#646).
    fn preflight_clear_abandoned(&self, nzb_url: &str);

    /// Preflight negative cache: did a player abandon this NZB URL after the head (#646)?
    fn preflight_is_abandoned(&self, nzb_url: &str, ttl: Duration) -> bool;

    /// Preflight negative cache: is this file name broken?
    fn preflight_is_file_name_broken(&self, file_name: &str, ttl: Duration) -> bool;

    /// Preflight negative cache: mark a file name broken.
    fn preflight_mark_file_name_broken(&self, file_name: &str);

    /// Preflight negative cache: broken history item ids (snapshot, play stream listing).
    fn preflight_broken_history(&self, ttl: Duration) -> Vec<String>;

    /// Preflight session registry: cancel an in-flight preflight for a profile request.
    fn preflight_cancel_session(&self, profile_token: &str, r#type: &str, id: &str);

    /// Preflight session registry: wait at most `timeout` for the running preflight of a
    /// profile request to end. `true` when none runs or it ended in time.
    fn preflight_wait_session<'a>(
        &'a self,
        profile_token: &'a str,
        r#type: &'a str,
        id: &'a str,
        timeout: Duration,
    ) -> BoxFuture<'a, bool>;

    /// The warden service shared with preflight and the watchtower; `None` before the
    /// binary wires it (late binding, like the preflight handle).
    fn warden(&self) -> Option<Arc<warden::Warden>>;

    /// Outbound event notification (v1 `Notifier.Emit`).
    fn notify(&self, kind: NotifyKind, message: String, item: Option<String>);

    /// Settings and derived handoff paths the SAB API answers from.
    fn sab_view(&self) -> BoxFuture<'_, SabView>;

    /// `mode=addurl`: fetch one NZB and attribute the grab to the indexer whose host
    /// serves the URL. The fetch policy and that attribution come from one settings read,
    /// so a Prowlarr sync in between cannot make them disagree. The error is a reason fit
    /// for history and never carries the URL.
    fn sab_fetch_nzb<'a>(&'a self, url: &'a str) -> BoxFuture<'a, SabFetch>;

    /// Each provider's traffic per hour since `since_ms` and its bytes since the history
    /// began, the numbers behind `mode=server_stats`; empty while the metrics history is
    /// off.
    fn sab_provider_usage(
        &self,
        since_ms: i64,
    ) -> BoxFuture<'_, Result<ProviderUsage, SabStatsError>>;

    /// Bytes per second each provider delivered at the last sample, by provider key.
    fn sab_provider_rates(&self) -> HashMap<String, u64>;

    /// The newest events `mode=warnings` reports, newest first.
    fn recent_warnings(&self) -> Vec<SabWarning>;

    /// Forgets the events [`Self::recent_warnings`] reports (`mode=warnings&name=clear`).
    fn clear_warnings(&self);

    /// The Arr probe nonce this request carries, if any: the binary's path middleware
    /// turns `…/infinidysk-probe-<nonce>/api` into `/api` and attaches the nonce.
    fn sab_probe(&self, extensions: &Extensions) -> Option<String>;

    /// Records that a probe's call arrived with this installation's API key.
    fn sab_probe_arrived(&self, nonce: &str);
}

/// Settings sections the watchtower reads.
#[derive(Clone, Debug)]
pub struct WatchtowerView {
    pub watchtower: Watchtower,
    pub preflight: Preflight,
    pub play: Play,
    pub profiles: ProfileConfig,
    pub indexers: IndexerConfig,
}

/// Mirrors `preflight::Verdict`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum VerdictDto {
    Available,
    Dead,
    Timeout,
}

/// Settings slice the play routes read.
#[derive(Clone, Debug, Default)]
pub struct PlayView {
    pub play: Play,
    pub indexers: IndexerConfig,
    pub manual_category: String,
    pub public_url: String,
    /// Peers whose forwarding headers may name the client in read history.
    pub trusted_proxies: Vec<infinidysk_core::proxy::IpNet>,
    pub stall_failover_enabled: bool,
    pub stall_failover_window_seconds: u32,
    pub stall_failover_ceiling_seconds: u32,
    pub webdav_idle_timeout_seconds: u32,
    pub download_key: String,
    pub strm_key: String,
    pub stream_compressed: bool,
    /// `warden.hide_dead`: the stream list leaves out releases Warden knows as dead.
    pub warden_hide_dead: bool,
    /// The shared availability service (#1258).
    pub availability: crate::availability::View,
    /// `preflight.stream_wait_ms`, clamped; zero when `preflight.mode` is `off`, since
    /// then no preflight runs that a stream list could wait for.
    pub preflight_stream_wait: Duration,
    /// `preflight.stream_deadline_ms`, clamped.
    pub preflight_stream_deadline: Duration,
}

/// Mirrors `preflight::CacheHit`.
#[derive(Clone, Debug)]
pub struct PreflightCacheHitDto {
    pub verdict: VerdictDto,
    pub nzb_bytes: Option<Arc<Vec<u8>>>,
    pub responder_host: Option<String>,
}

/// Mirrors `preflight::VerifyOutcome`.
#[derive(Clone, Debug)]
pub struct VerifyOutcomeDto {
    pub verdict: VerdictDto,
    pub responder_host: Option<String>,
}

/// Watchtower notification kinds (mapped to `notifications::EventKind` by the binary).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NotifyKind {
    WatchtowerFound,
    WatchtowerGrabFailed,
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
    /// The indexer the link came from. Its own host may be private.
    pub indexer_name: String,
    pub proxy_url: String,
    pub user_agent: String,
    pub skip_tls_verification: bool,
}

/// NZB fetch failure; mirrors the binary's `nzb_fetch::FetchError`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NzbFetchError {
    Cancelled,
    Failed(NzbMiss),
}

/// Why an indexer fetch ended without an NZB. Not a verdict on the release: it tells the
/// person reading the log what to look at (#914).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NzbMiss {
    /// The indexer answered, but not with an NZB: an error status, an empty or an oversized body.
    NoNzb,
    /// The network safety policy refused the address, or the target of a redirect.
    Refused,
    /// The fetch did not finish within its time budget.
    TimedOut,
    /// The connection failed (DNS, connect, TLS, or while the body was read).
    Transport,
    /// More redirects than allowed, or a redirect without a usable location.
    Redirect,
}

impl NzbMiss {
    /// The machine-readable reason in log lines.
    #[must_use]
    pub const fn reason(self) -> &'static str {
        match self {
            Self::NoNzb => "indexer_answered_without_an_nzb",
            Self::Refused => "fetch_refused_by_network_policy",
            Self::TimedOut => "fetch_timed_out",
            Self::Transport => "connection_failed",
            Self::Redirect => "bad_or_too_many_redirects",
        }
    }

    /// The plain-language cause, for the human-readable part of the log message.
    #[must_use]
    pub const fn hint(self) -> &'static str {
        match self {
            Self::NoNzb => {
                "the indexer answered without an NZB: an error status, an empty or an oversized body"
            }
            Self::Refused => {
                "the network safety policy refused the address or a redirect target; see the setting Fetch NZBs from local addresses (network.fetch_allow_private)"
            }
            Self::TimedOut => "the fetch did not finish in time",
            Self::Transport => "the connection to the indexer failed",
            Self::Redirect => "the indexer redirected too many times or to an invalid location",
        }
    }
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

/// Settings and derived handoff paths the SAB API answers from.
///
/// The two keys never leave this struct's masked `Debug` output: the view crosses into
/// `infinidysk-forkapi` and may end up in a log or a bug report.
#[derive(Clone)]
pub struct SabView {
    /// The key Arrs and other download clients send.
    pub api_key: String,
    /// The optional key that opts a client's URL submissions into unread cleanup.
    pub unread_api_key: String,
    /// Categories offered to download clients: the manual category first, trimmed.
    pub categories: Vec<String>,
    /// Category for NZBs submitted without one, or with `*`.
    pub manual_category: String,
    /// Where the current import strategy hands jobs off (`status.completedir`).
    pub completed_dir: String,
    /// `/completed-symlinks` in the mount, where jobs without a stored path were handed off.
    pub links_dir: String,
    /// SABnzbd's `misc.permissions`: the configured handoff chmod, else what the configured
    /// umask leaves of a file, empty when the process umask decides.
    pub permissions: String,
    /// Every configured provider, enabled or not: SABnzbd lists disabled servers too.
    pub providers: Vec<SabProvider>,
}

impl std::fmt::Debug for SabView {
    /// Masks both keys, as `config::MASK` does outside the process; everything else stays
    /// readable so a bug report still shows the setup.
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("SabView")
            .field("api_key", &masked(&self.api_key))
            .field("unread_api_key", &masked(&self.unread_api_key))
            .field("categories", &self.categories)
            .field("manual_category", &self.manual_category)
            .field("completed_dir", &self.completed_dir)
            .field("links_dir", &self.links_dir)
            .field("permissions", &self.permissions)
            .field("providers", &self.providers)
            .finish()
    }
}

/// What every non-empty secret looks like in a debug line, matching `config::MASK`.
const MASK: &str = "********";

/// [`MASK`] for a set secret, empty for an unset one.
fn masked(secret: &str) -> &'static str {
    if secret.is_empty() { "" } else { MASK }
}

/// One configured provider as the SAB API reads it.
#[derive(Clone, Debug)]
pub struct SabProvider {
    /// The settings id as a string; the key the client and the metrics history use.
    pub key: String,
    /// The display name, or empty when the provider has none.
    pub name: String,
    pub hostname: String,
    pub enabled: bool,
    pub priority: u32,
    pub tls: bool,
    pub max_connections: usize,
}

/// One `mode=addurl` fetch: the indexer the grab belongs to, and the NZB itself.
#[derive(Clone)]
pub struct SabFetch {
    /// The enabled indexer whose host serves the URL, read together with the fetch policy;
    /// `None` when no configured indexer serves it.
    pub indexer: Option<String>,
    /// The fetched NZB, or the history-ready reason the fetch failed.
    pub nzb: Result<SabFetched, String>,
}

/// One fetched NZB.
#[derive(Clone)]
pub struct SabFetched {
    /// Job names the response suggests, best first.
    pub names: Vec<String>,
    /// Whether any of them may be shown in a notification.
    pub name_source: infinidysk_queue::SubmissionName,
    pub body: Vec<u8>,
}

/// One provider's traffic in one hour of the metrics history. `mode=server_stats` sums
/// these into its day, week and month windows in the server's local time, so the hour
/// is the finest unit that stays exact in every time zone with a whole-hour offset.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ProviderHour {
    /// The provider's settings id, as a string.
    pub provider: String,
    /// The hour's start in Unix milliseconds.
    pub hour_ms: i64,
    pub bytes: u64,
    /// Articles asked for, not counting requests the caller cancelled.
    pub tried: u64,
    /// Of those, the ones the provider did not deliver.
    pub failed: u64,
}

/// What the metrics history knows about the providers' traffic.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderUsage {
    pub hours: Vec<ProviderHour>,
    /// Bytes per provider since the history began; survives a restart. A provider that
    /// has no entry has fetched nothing, or the history is off.
    pub lifetime_bytes: HashMap<String, u64>,
}

/// The metrics history could not answer `mode=server_stats`. The binary logs the reason
/// (a known failure, one warning with a `reason` field), so this carries no detail.
#[derive(Clone, Copy, Debug)]
pub struct SabStatsError;

/// One event `mode=warnings` reports.
#[derive(Clone, Debug)]
pub struct SabWarning {
    pub text: String,
    /// SABnzbd's `WARNING`, or `ERROR` for a failure.
    pub severity: &'static str,
    /// Unix milliseconds.
    pub at_ms: i64,
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_nzb_miss_has_its_own_reason_and_a_plain_cause() {
        let all = [
            NzbMiss::NoNzb,
            NzbMiss::Refused,
            NzbMiss::TimedOut,
            NzbMiss::Transport,
            NzbMiss::Redirect,
        ];
        let reasons: std::collections::HashSet<_> = all.iter().map(|m| m.reason()).collect();
        assert_eq!(reasons.len(), all.len(), "one reason per cause");
        assert!(
            NzbMiss::Refused
                .hint()
                .contains("network.fetch_allow_private")
        );
    }

    /// A view carrying keys, as the binary builds one.
    fn view() -> SabView {
        SabView {
            api_key: "sab-secret-key".to_owned(),
            unread_api_key: "unread-secret-key".to_owned(),
            categories: ["uncategorized".to_owned()].into(),
            manual_category: "uncategorized".to_owned(),
            completed_dir: "/mnt/x/completed-symlinks".to_owned(),
            links_dir: "/mnt/x/completed-symlinks".to_owned(),
            permissions: "664".to_owned(),
            providers: Vec::new(),
        }
    }

    #[test]
    fn the_sab_view_never_prints_a_key() {
        let printed = format!("{:?}", view());
        assert!(!printed.contains("sab-secret-key"), "{printed}");
        assert!(!printed.contains("unread-secret-key"), "{printed}");
        // Masked like `config::MASK`, so a debug line shows that a key is set.
        assert!(printed.contains(MASK), "{printed}");
        // The rest stays readable for a bug report.
        assert!(printed.contains("/mnt/x/completed-symlinks"), "{printed}");
        assert!(printed.contains("664"), "{printed}");
    }

    #[test]
    fn an_unset_key_stays_empty_in_the_debug_output() {
        let mut view = view();
        view.api_key.clear();
        view.unread_api_key.clear();
        let printed = format!("{view:?}");
        assert!(!printed.contains(MASK), "{printed}");
        assert!(printed.contains("permissions: \"664\""), "{printed}");
    }
}
