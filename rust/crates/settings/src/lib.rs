//! Settings section types shared between the binary's `config` module and the fork API
//! crates. `config.rs` re-exports them (`pub use infinidysk_settings::...`), so existing
//! `crate::config::Watchtower`-style paths keep working.
//!
//! `EventKind` lives here too: the notification settings list the kinds a webhook
//! subscribes to, so the enum is part of the config surface even though the notifier in
//! the binary is what emits it.

use serde::{Deserialize, Serialize};
use utoipa::ToSchema;

/// What happened. Serialized as the dotted name webhooks are subscribed to.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, ToSchema)]
pub enum EventKind {
    #[serde(rename = "health.failed")]
    HealthFailed,
    #[serde(rename = "health.repaired")]
    HealthRepaired,
    #[serde(rename = "par2.repair.succeeded")]
    Par2RepairSucceeded,
    #[serde(rename = "par2.repair.failed")]
    Par2RepairFailed,
    #[serde(rename = "watchtower.found")]
    WatchtowerFound,
    #[serde(rename = "watchtower.grab.failed")]
    WatchtowerGrabFailed,
    #[serde(rename = "queue.import.failed")]
    QueueImportFailed,
    /// An unstreamable NZB moved to the external SABnzbd (#571).
    #[serde(rename = "queue.forwarded")]
    QueueForwarded,
    /// An import finished and its files are in the library. Opt-in: a webhook with no
    /// event list does not receive it (it fires for every import); the media server
    /// scan (#568) reacts to it.
    #[serde(rename = "queue.import.completed")]
    QueueImportCompleted,
    /// A configured Plex, Jellyfin or Emby server did not accept the library scan.
    #[serde(rename = "media.scan.failed")]
    MediaScanFailed,
    /// A provider has been down for several minutes: its breaker is open, or it keeps
    /// failing to connect.
    #[serde(rename = "provider.unreachable")]
    ProviderUnreachable,
    /// A provider that was reported as unreachable connects again.
    #[serde(rename = "provider.recovered")]
    ProviderRecovered,
    #[serde(rename = "takedown")]
    Takedown,
    #[serde(rename = "write.rejected")]
    WriteRejected,
    /// A recommendation warning that was not open before (see the recommendations page).
    #[serde(rename = "recommendation.warning")]
    RecommendationWarning,
    /// The off-site copy of a backup could not be uploaded or rotated.
    #[serde(rename = "backup.remote.failed")]
    BackupRemoteFailed,
    /// An address was blocked after repeated failed sign-ins (#828).
    #[serde(rename = "ip.blocked")]
    IpBlocked,
    /// An admin lifted an address block.
    #[serde(rename = "ip.unblocked")]
    IpUnblocked,
    /// An account signed in from an address or browser it had not used before (#830).
    #[serde(rename = "login.new_device")]
    LoginNewDevice,
    /// An indexer refuses its key, or has not answered for a while (#1376).
    #[serde(rename = "indexer.failing")]
    IndexerFailing,
    /// A failing indexer answers again.
    #[serde(rename = "indexer.recovered")]
    IndexerRecovered,
    /// A subscription with an end date in the settings runs out soon.
    #[serde(rename = "subscription.expiring")]
    SubscriptionExpiring,
}

impl EventKind {
    /// Whether a webhook with an empty event list receives this kind. The ones that fire
    /// for every import or every scan are opt-in, so adding them does not flood a webhook
    /// that was set up to receive "everything".
    #[must_use]
    pub const fn in_default_set(self) -> bool {
        !matches!(self, Self::QueueImportCompleted)
    }

    pub const ALL: [Self; 22] = [
        Self::HealthFailed,
        Self::HealthRepaired,
        Self::Par2RepairSucceeded,
        Self::Par2RepairFailed,
        Self::WatchtowerFound,
        Self::WatchtowerGrabFailed,
        Self::QueueImportFailed,
        Self::QueueForwarded,
        Self::QueueImportCompleted,
        Self::MediaScanFailed,
        Self::ProviderUnreachable,
        Self::ProviderRecovered,
        Self::Takedown,
        Self::WriteRejected,
        Self::RecommendationWarning,
        Self::BackupRemoteFailed,
        Self::IpBlocked,
        Self::IpUnblocked,
        Self::LoginNewDevice,
        Self::IndexerFailing,
        Self::IndexerRecovered,
        Self::SubscriptionExpiring,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::HealthFailed => "health.failed",
            Self::HealthRepaired => "health.repaired",
            Self::Par2RepairSucceeded => "par2.repair.succeeded",
            Self::Par2RepairFailed => "par2.repair.failed",
            Self::WatchtowerFound => "watchtower.found",
            Self::WatchtowerGrabFailed => "watchtower.grab.failed",
            Self::QueueImportFailed => "queue.import.failed",
            Self::QueueForwarded => "queue.forwarded",
            Self::QueueImportCompleted => "queue.import.completed",
            Self::MediaScanFailed => "media.scan.failed",
            Self::ProviderUnreachable => "provider.unreachable",
            Self::ProviderRecovered => "provider.recovered",
            Self::Takedown => "takedown",
            Self::WriteRejected => "write.rejected",
            Self::RecommendationWarning => "recommendation.warning",
            Self::BackupRemoteFailed => "backup.remote.failed",
            Self::IpBlocked => "ip.blocked",
            Self::IpUnblocked => "ip.unblocked",
            Self::LoginNewDevice => "login.new_device",
            Self::IndexerFailing => "indexer.failing",
            Self::IndexerRecovered => "indexer.recovered",
            Self::SubscriptionExpiring => "subscription.expiring",
        }
    }

    /// SABnzbd's `WARNING` or `ERROR`, for the SAB API's `warnings` answer. A failure is
    /// an error; everything else is news the user should see.
    #[must_use]
    pub const fn severity(self) -> &'static str {
        match self {
            Self::HealthFailed
            | Self::Par2RepairFailed
            | Self::WatchtowerGrabFailed
            | Self::QueueImportFailed
            | Self::ProviderUnreachable
            | Self::BackupRemoteFailed
            | Self::Takedown
            | Self::IndexerFailing => "ERROR",
            Self::HealthRepaired
            | Self::Par2RepairSucceeded
            | Self::WatchtowerFound
            | Self::QueueForwarded
            | Self::QueueImportCompleted
            | Self::MediaScanFailed
            | Self::ProviderRecovered
            | Self::WriteRejected
            | Self::IpBlocked
            | Self::IpUnblocked
            | Self::LoginNewDevice
            | Self::RecommendationWarning
            | Self::IndexerRecovered
            | Self::SubscriptionExpiring => "WARNING",
        }
    }

    /// A short human title for the payload; the message carries the detail.
    #[must_use]
    pub const fn title(self) -> &'static str {
        match self {
            Self::HealthFailed => "Health check failed",
            Self::HealthRepaired => "File repaired",
            Self::Par2RepairSucceeded => "PAR2 repair succeeded",
            Self::Par2RepairFailed => "PAR2 repair failed",
            Self::WatchtowerFound => "Watchtower found a release",
            Self::WatchtowerGrabFailed => "Watchtower grab failed",
            Self::QueueImportFailed => "Import failed",
            Self::QueueForwarded => "Forwarded to SABnzbd",
            Self::QueueImportCompleted => "Import completed",
            Self::MediaScanFailed => "Media server scan failed",
            Self::ProviderUnreachable => "Provider unreachable",
            Self::ProviderRecovered => "Provider recovered",
            Self::Takedown => "Takedown detected",
            Self::WriteRejected => "Write rejected (read-only)",
            Self::RecommendationWarning => "New recommendation warning",
            Self::BackupRemoteFailed => "Off-site backup copy failed",
            Self::IpBlocked => "Address blocked after failed sign-ins",
            Self::IpUnblocked => "Address unblocked",
            Self::LoginNewDevice => "Sign-in from a new device",
            Self::IndexerFailing => "Indexer failing",
            Self::IndexerRecovered => "Indexer works again",
            Self::SubscriptionExpiring => "Subscription ending",
        }
    }
}

/// The experiment `webdav.client_delete` was, as earlier versions saved it or read it from
/// `INFINIDYSK_EXPERIMENTS`.
pub const CLIENT_DELETE_EXPERIMENT: &str = "client-delete";

/// v1 `preflight.*` — background verification of search candidates (Phase 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct Preflight {
    /// `off` | `light` | `standard` | `full` (v1 `GetPreflightMode`, default off).
    pub mode: String,
    /// v1 default 20, clamp 1..=50.
    pub max_attempts: u32,
    /// v1 default 120, clamp 10..=1800.
    pub ttl_seconds: u32,
    /// v1 default 5, clamp 0..=120.
    pub indexer_max_wait_seconds: u32,
    /// Candidates verified side by side per round (default 3, clamp 1..=10). A round
    /// with no available candidate moves on to the next one, so dead releases near the
    /// top are found in one round instead of one after another.
    pub parallel_checks: u32,
    /// How long a stream list waits for the running verification before it answers, in
    /// milliseconds (default 2000, clamp 0..=5000; `0` answers at once).
    pub stream_wait_ms: u32,
    /// The latest a stream list answers, counted from the request's arrival, in
    /// milliseconds (default 4000, clamp 1000..=5500). It keeps the wait inside the
    /// time limit of addon hosts such as `AIOStreams` (6 s).
    pub stream_deadline_ms: u32,
}

impl Default for Preflight {
    fn default() -> Self {
        Self {
            mode: "off".to_owned(),
            max_attempts: 20,
            ttl_seconds: 120,
            indexer_max_wait_seconds: 5,
            parallel_checks: 3,
            stream_wait_ms: 2000,
            stream_deadline_ms: 4000,
        }
    }
}

impl Preflight {
    #[must_use]
    pub fn mode(&self) -> &str {
        match self.mode.as_str() {
            "light" | "standard" | "full" => &self.mode,
            _ => "off",
        }
    }
    #[must_use]
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts.clamp(1, 50)
    }
    #[must_use]
    pub fn ttl_seconds(&self) -> u32 {
        self.ttl_seconds.clamp(10, 1800)
    }
    #[must_use]
    pub fn indexer_max_wait_seconds(&self) -> u32 {
        self.indexer_max_wait_seconds.clamp(0, 120)
    }
    #[must_use]
    pub fn parallel_checks(&self) -> u32 {
        self.parallel_checks.clamp(1, 10)
    }
    #[must_use]
    pub fn stream_wait_ms(&self) -> u32 {
        self.stream_wait_ms.min(5000)
    }
    #[must_use]
    pub fn stream_deadline_ms(&self) -> u32 {
        self.stream_deadline_ms.clamp(1000, 5500)
    }
}

/// v1 `play.*` — the play/failover path (Phase 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", default)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "the play.* keys are independent switches, like the watchtower.* ones"
)]
pub struct Play {
    /// How often an hour a failing library file may search for another release of the same
    /// size to continue in the open reader (#1257). 0 turns it off.
    pub library_failover_per_hour: u32,
    /// `direct` | `queue` — `direct` streams the winning candidate on demand from the
    /// play URL without queueing a download first (default); `queue` downloads the
    /// release completely and redirects to the library file (v1 behavior).
    pub stream_mode: String,
    /// `stat` | `body` | `none` (v1 `GetPlayVerifyMode`, default none).
    pub verify_mode: String,
    /// v1 default 3, clamp 1..=10.
    pub verify_sample_count: u32,
    /// v1 default 30, clamp 3..=180.
    pub total_budget_seconds: u32,
    /// Cap for the on-the-fly archive header inspection in `direct` mode, default 20,
    /// clamp 5..=600. Scales up with `archive_inspect_timeout_seconds_per_gb` and never
    /// outlives `total_budget_seconds`.
    pub archive_inspect_timeout_seconds: u32,
    /// Extra archive inspect time per declared GB of the NZB, default 2, clamp 0..=60.
    pub archive_inspect_timeout_seconds_per_gb: u32,
    /// Fork (#687): how long the play path waits for a candidate's NZB from the indexer
    /// (proxy hop, redirect and download together), default 30, clamp 3..=120. The play path
    /// caps it at `total_budget_seconds` minus 5 s.
    pub nzb_fetch_timeout_seconds: u32,
    /// v1 default 3, clamp 1..=30.
    pub hedge_delay_seconds: u32,
    /// v1 default 3, clamp 1..=10.
    pub max_candidates: u32,
    /// v1 default 10, clamp 1..=200.
    pub max_attempts: u32,
    /// v1 default true.
    pub prefer_subtitles: bool,
    /// v1 default true.
    pub watchdog_enabled: bool,
    /// Fork stall negative marking, default false.
    pub stall_negative_marking_enabled: bool,
    /// v1 default 15 min, clamp 1..=1440.
    pub stall_negative_marking_minutes: u32,
    /// Fork (#646): a player that reads only the head of a direct stream and gives up, twice
    /// in a row, marks the release for `stall_negative_marking_minutes`, so the next click
    /// serves the next candidate. Default true; the mark is advisory and fails open.
    pub abandon_marking_enabled: bool,
    /// v1 default 5 min, clamp 1..=1440.
    pub candidate_negative_cache_minutes: u32,
    /// v1 default 168 h, clamp 1..=720.
    pub resolution_cache_ttl_hours: u32,
    /// Fork: how long a posted geometry a provider quorum measured stays cached per file
    /// for direct play (#358, #360), default 3600 s, clamp 60..=86400.
    pub geometry_cache_ttl_seconds: u32,
    /// v1 `play.exclude-patterns`, fallback `search.exclude-patterns`.
    pub exclude_patterns: String,
    /// Fork (#193): external base URL for addon stream/play URLs, used only when
    /// `network.public_url` is empty. Empty by default.
    pub base_url: String,
    /// Fork (#315): also list an `nzbUrl` stream variant per candidate, for clients
    /// with a native NNTP engine. Off by default, because such clients need their own
    /// provider access and every existing client must keep working unchanged.
    pub emit_nzb_url: bool,
    /// Fork (#315): where the `nzbUrl` variant points. `server` (default) serves the NZB
    /// from this app (`/api/search/{token}/nzb/{playToken}.nzb`), so the indexer API key
    /// stays here; `indexer` passes the candidate's indexer URL through unchanged and
    /// saves the one request, at the cost of handing the client the indexer key.
    pub nzb_url_source: String,
    /// Fork (#569): connections one playback session (an open file) may use at once, on top
    /// of the global pool. 0 (default) is unlimited, which keeps the old behavior. Read-ahead
    /// stays inside the cap and a cap of 1 still streams.
    pub max_connections_per_stream: u32,
    /// Fork (#1259): late in a direct play of an episode, search the next one and check its
    /// release, so its stream list and click are answered at once. Off by default.
    pub prepare_next_episode: bool,
    /// Fork (#1377): what the `bingeGroup` of a stream is made of, so the player starts the
    /// next episode alike: `resolution` (default), `release_group` or `indexer`.
    pub binge_group: String,
}

impl Default for Play {
    fn default() -> Self {
        Self {
            stream_mode: "direct".to_owned(),
            verify_mode: "none".to_owned(),
            verify_sample_count: 3,
            total_budget_seconds: 30,
            archive_inspect_timeout_seconds: 20,
            archive_inspect_timeout_seconds_per_gb: 2,
            nzb_fetch_timeout_seconds: 30,
            hedge_delay_seconds: 3,
            max_candidates: 3,
            max_attempts: 10,
            prefer_subtitles: true,
            watchdog_enabled: true,
            library_failover_per_hour: 0,
            stall_negative_marking_enabled: false,
            stall_negative_marking_minutes: 15,
            abandon_marking_enabled: true,
            candidate_negative_cache_minutes: 5,
            resolution_cache_ttl_hours: 168,
            geometry_cache_ttl_seconds: 3600,
            exclude_patterns: String::new(),
            base_url: String::new(),
            emit_nzb_url: false,
            nzb_url_source: "server".to_owned(),
            max_connections_per_stream: 0,
            prepare_next_episode: false,
            binge_group: "resolution".to_owned(),
        }
    }
}

impl Play {
    /// Connections one playback session may use at once; 0 is unlimited.
    #[must_use]
    pub const fn max_connections_per_stream(&self) -> u32 {
        self.max_connections_per_stream
    }
    #[must_use]
    pub fn stream_mode(&self) -> &str {
        match self.stream_mode.as_str() {
            "queue" => "queue",
            _ => "direct",
        }
    }
    #[must_use]
    pub fn verify_mode(&self) -> &str {
        match self.verify_mode.as_str() {
            "body" | "stat" | "none" => &self.verify_mode,
            _ => "none",
        }
    }
    #[must_use]
    pub fn verify_sample_count(&self) -> u32 {
        self.verify_sample_count.clamp(1, 10)
    }
    #[must_use]
    pub fn total_budget_seconds(&self) -> u32 {
        self.total_budget_seconds.clamp(3, 180)
    }
    #[must_use]
    pub fn archive_inspect_timeout_seconds(&self) -> u32 {
        self.archive_inspect_timeout_seconds.clamp(5, 600)
    }
    #[must_use]
    pub fn archive_inspect_timeout_seconds_per_gb(&self) -> u32 {
        self.archive_inspect_timeout_seconds_per_gb.clamp(0, 60)
    }
    #[must_use]
    pub fn nzb_fetch_timeout_seconds(&self) -> u32 {
        self.nzb_fetch_timeout_seconds.clamp(3, 120)
    }
    #[must_use]
    pub fn hedge_delay_seconds(&self) -> u32 {
        self.hedge_delay_seconds.clamp(1, 30)
    }
    #[must_use]
    pub fn max_candidates(&self) -> u32 {
        self.max_candidates.clamp(1, 10)
    }
    #[must_use]
    pub fn max_attempts(&self) -> u32 {
        self.max_attempts.clamp(1, 200)
    }
    #[must_use]
    pub fn stall_negative_marking_ttl_minutes(&self) -> u32 {
        self.stall_negative_marking_minutes.clamp(1, 1440)
    }
    #[must_use]
    pub fn candidate_negative_cache_ttl_minutes(&self) -> u32 {
        self.candidate_negative_cache_minutes.clamp(1, 1440)
    }
    #[must_use]
    pub fn resolution_cache_ttl_hours(&self) -> u32 {
        self.resolution_cache_ttl_hours.clamp(1, 720)
    }
    #[must_use]
    pub fn geometry_cache_ttl_seconds(&self) -> u32 {
        self.geometry_cache_ttl_seconds.clamp(60, 86_400)
    }
    /// `server` | `indexer`; anything else falls back to `server`, which keeps the
    /// indexer API key on this side.
    #[must_use]
    pub fn nzb_url_source(&self) -> &str {
        match self.nzb_url_source.as_str() {
            "indexer" => "indexer",
            _ => "server",
        }
    }
    /// `resolution` | `release_group` | `indexer`; anything else falls back to `resolution`.
    #[must_use]
    pub fn binge_group(&self) -> &str {
        match self.binge_group.as_str() {
            "release_group" => "release_group",
            "indexer" => "indexer",
            _ => "resolution",
        }
    }
}

/// v1 `watchtower.*` — automatic series/movie grabs (Phase 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[expect(
    clippy::struct_excessive_bools,
    reason = "v1 watchtower.* keys map 1:1 onto these fields"
)]
#[serde(rename_all = "camelCase", default)]
pub struct Watchtower {
    pub enabled: bool,
    pub profile_token: String,
    /// `watchdog` (default) | `largest`.
    pub ranking: String,
    /// v1 default 524288000 (500 MiB).
    pub size_floor_bytes: i64,
    /// v1 default 0 = no ceiling.
    pub size_ceiling_bytes: i64,
    pub min_grabs: u32,
    /// v1 default 2, clamp 1..=5.
    pub shortlist_depth: u32,
    /// v1 default 3, clamp 1..=10.
    pub grab_cap_per_resolve: u32,
    /// v1 default 3, clamp 1..=20.
    pub verify_sample_count: u32,
    /// v1 default 10, clamp 2..=120.
    pub verify_timeout_seconds: u32,
    /// v1 default 100, clamp 1..=100000.
    pub active_set_cap: u32,
    /// v1 default 3, clamp 1..=16.
    pub resolve_concurrency: u32,
    /// v1 default 60.
    pub daily_resolve_budget: u32,
    /// v1 default 3600, clamp 60..=86400.
    pub sync_interval_seconds: u32,
    /// v1 default: watchtower list source byte cap.
    pub list_source_max_response_bytes: u64,
    /// v1 keep-fresh bounds.
    pub keepfresh_base_seconds: u32,
    pub keepfresh_max_seconds: u32,
    /// v1 default 3, clamp 1..=100.
    pub series_recent_count: u32,
    /// v1 default 50, clamp 0..=1000.
    pub series_max_episodes: u32,
    /// `newest` (default) | `oldest`.
    pub series_cap_keep: String,
    pub season_bundles: bool,
    pub season_bundle_fallback: bool,
    pub season_bundle_fallback_scope: String,
    pub season_bundle_fallback_recent_count: u32,
    pub season_bundle_fallback_max_episodes: u32,
    pub auto_throughput: bool,
    pub verbose_logging: bool,
    /// Global series scope: `latest-season` (default) | `all-aired` | `first-season` | `recent` | `off`.
    pub series_scope: String,
    /// v1 default 21600 (6 h), clamp 600..=604800.
    pub unavailable_retry_seconds: u32,
}

impl Default for Watchtower {
    fn default() -> Self {
        Self {
            enabled: false,
            profile_token: String::new(),
            ranking: "watchdog".to_owned(),
            size_floor_bytes: 524_288_000,
            size_ceiling_bytes: 0,
            min_grabs: 0,
            shortlist_depth: 2,
            grab_cap_per_resolve: 3,
            verify_sample_count: 3,
            verify_timeout_seconds: 10,
            active_set_cap: 100,
            resolve_concurrency: 3,
            daily_resolve_budget: 60,
            sync_interval_seconds: 3600,
            list_source_max_response_bytes: 16 * 1024 * 1024,
            keepfresh_base_seconds: 3600,
            keepfresh_max_seconds: 86400,
            series_recent_count: 3,
            series_max_episodes: 50,
            series_cap_keep: "newest".to_owned(),
            season_bundles: true,
            season_bundle_fallback: false,
            season_bundle_fallback_scope: "recent".to_owned(),
            season_bundle_fallback_recent_count: 2,
            season_bundle_fallback_max_episodes: 50,
            auto_throughput: false,
            verbose_logging: false,
            series_scope: "latest-season".to_owned(),
            unavailable_retry_seconds: 21_600,
        }
    }
}

impl Watchtower {
    #[must_use]
    pub fn ranking(&self) -> &str {
        if self.ranking == "largest" {
            "largest"
        } else {
            "watchdog"
        }
    }
    #[must_use]
    pub fn shortlist_depth(&self) -> u32 {
        self.shortlist_depth.clamp(1, 5)
    }
    #[must_use]
    pub fn grab_cap_per_resolve(&self) -> u32 {
        self.grab_cap_per_resolve.clamp(1, 10)
    }
    #[must_use]
    pub fn verify_sample_count(&self) -> u32 {
        self.verify_sample_count.clamp(1, 20)
    }
    #[must_use]
    pub fn verify_timeout_seconds(&self) -> u32 {
        self.verify_timeout_seconds.clamp(2, 120)
    }
    #[must_use]
    pub fn active_set_cap(&self) -> u32 {
        self.active_set_cap.clamp(1, 100_000)
    }
    #[must_use]
    pub fn resolve_concurrency(&self) -> u32 {
        self.resolve_concurrency.clamp(1, 16)
    }
    #[must_use]
    pub fn sync_interval_seconds(&self) -> u32 {
        self.sync_interval_seconds.clamp(60, 86_400)
    }
    #[must_use]
    pub fn series_recent_count(&self) -> u32 {
        self.series_recent_count.clamp(1, 100)
    }
    #[must_use]
    pub fn series_max_episodes(&self) -> u32 {
        self.series_max_episodes.clamp(0, 1000)
    }
    #[must_use]
    pub fn series_cap_keep(&self) -> &str {
        if self.series_cap_keep == "oldest" {
            "oldest"
        } else {
            "newest"
        }
    }
    #[must_use]
    pub fn season_bundle_fallback_recent_count(&self) -> u32 {
        self.season_bundle_fallback_recent_count.clamp(1, 100)
    }
    #[must_use]
    pub fn season_bundle_fallback_max_episodes(&self) -> u32 {
        self.season_bundle_fallback_max_episodes.clamp(1, 1000)
    }
    #[must_use]
    pub fn series_scope(&self) -> &str {
        match self.series_scope.as_str() {
            "all-aired" | "first-season" | "recent" | "latest-season" | "off" => &self.series_scope,
            _ => "latest-season",
        }
    }
    #[must_use]
    pub fn unavailable_retry_seconds(&self) -> u32 {
        self.unavailable_retry_seconds.clamp(600, 604_800)
    }
    #[must_use]
    pub fn season_bundle_fallback_scope(&self) -> &str {
        match self.season_bundle_fallback_scope.as_str() {
            "all" | "recent" | "unwatched" => &self.season_bundle_fallback_scope,
            _ => "recent",
        }
    }
}
