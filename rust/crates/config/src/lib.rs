//! Settings: defaults, overlaid by values stored in the database, overlaid by
//! `INFINIDYSK__<SECTION>__<KEY>` environment variables. The environment layer is
//! authoritative and never written back; only differences from the defaults are stored.
//!
//! The binary re-exports this crate as its `config` module, so `crate::config::…` keeps
//! every path it had before the split (#394).

use std::collections::HashSet;
use std::fmt;
use std::ops::RangeInclusive;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use infinidysk_core::url::secure;
use infinidysk_db::Db;
use infinidysk_indexer::models::IndexerConfig;
use infinidysk_nntp::catalog;
use infinidysk_search::profile::ProfileConfig;
use infinidysk_settings::EventKind;
use nix::sys::stat::Mode;
use serde::{Deserialize, Serialize};
use serde_json::{Map, Value};
use utoipa::ToSchema;
use uuid::Uuid;

pub mod modes;
mod par2_bucket;

pub use infinidysk_settings::{Play, Preflight, Watchtower};
/// The file and folder modes a write applies (`imports.handoff_permissions`/`imports.umask`).
pub use modes::Modes;
pub use par2_bucket::{Destination, Par2Bucket};

/// What every non-empty secret looks like outside the process. Saving it back keeps the
/// stored secret.
pub const MASK: &str = "********";
const ENV_PREFIX: &str = "INFINIDYSK__";
/// The disk cache folder when none is saved, for callers that know no config folder.
pub const DEFAULT_CACHE_DIR: &str = "/config/cache";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("config storage failed")]
    Db(#[from] infinidysk_db::Error),
    #[error("config is malformed")]
    Json(#[from] serde_json::Error),
    #[error("{message}")]
    Invalid {
        /// The dotted setting path, like `mount.dir`.
        path: &'static str,
        message: String,
    },
    #[error("{0} is set by an environment variable and cannot be changed here")]
    Locked(String),
}

impl Error {
    /// The dotted setting path the error is about.
    #[must_use]
    pub fn path(&self) -> Option<&str> {
        match self {
            Self::Invalid { path, .. } => Some(path),
            Self::Locked(path) => Some(path),
            Self::Db(_) | Self::Json(_) => None,
        }
    }
}

fn invalid(path: &'static str, message: String) -> Error {
    Error::Invalid { path, message }
}

/// The lowercased bare host `entry` names, without scheme, port, path or IPv6 brackets:
/// a saved allowlist matches hosts, so a pasted `https://host:9696/x` keeps only `host`.
/// `None` when `entry` names no host.
fn bare_host(entry: &str) -> Option<String> {
    let entry = entry.trim();
    if entry.is_empty() {
        return None;
    }
    if let Ok(ip) = entry.parse::<std::net::IpAddr>() {
        return Some(ip.to_string());
    }
    let candidate = if entry.contains("://") {
        entry.to_owned()
    } else {
        format!("http://{entry}")
    };
    let url = reqwest::Url::parse(&candidate).ok()?;
    let host = url.host_str()?;
    Some(
        host.trim_start_matches('[')
            .trim_end_matches(']')
            .to_ascii_lowercase(),
    )
}

const CHECK_PERCENT: RangeInclusive<u8> = 5..=100;
const QUEUE_CONCURRENCY: RangeInclusive<u8> = 1..=10;
const NZB_RETENTION_DAYS: RangeInclusive<u32> = 0..=3650;
const HISTORY_RETENTION_DAYS: RangeInclusive<u32> = 1..=3650;
const READ_AHEAD_MB: RangeInclusive<u32> = 1..=16_000;
const MEMORY_CACHE_MB: RangeInclusive<u32> = 16..=65_536;
const META_CACHE_MB: RangeInclusive<u32> = 16..=65_536;
const DISK_CACHE_GB: RangeInclusive<u32> = 1..=100_000;
const DISK_CACHE_MAX_AGE_HOURS: RangeInclusive<u32> = 1..=8760;
/// 0: pinned files share the disk cache's whole size limit.
const PIN_CACHE_GB: RangeInclusive<u32> = 0..=100_000;
/// 0: off. Part of the disk cache, never more than it (#1379).
const EDGE_CACHE_GB: RangeInclusive<u32> = 0..=100_000;
const READ_AHEAD_MEMORY_MB: RangeInclusive<u32> = 64..=65_536;
const FUSE_MAX_READAHEAD_KB: RangeInclusive<u32> = 128..=65_536;
const FUSE_MAX_BACKGROUND: RangeInclusive<u16> = 1..=1024;
const MAX_CONNECTIONS: RangeInclusive<u16> = 1..=u16::MAX;
const PIPELINE_DEPTH: RangeInclusive<u8> = 1..=16;
const PORT: RangeInclusive<u16> = 1..=u16::MAX;
const QUOTA_GB: RangeInclusive<u32> = 1..=u32::MAX;
const RESET_DAY: RangeInclusive<u8> = 1..=31;
/// Up to 100 Gbit/s.
const DOWNLOAD_LIMIT_MB_PER_S: RangeInclusive<u32> = 1..=12_500;
/// v1 `usenet.streaming-write-timeout-seconds`: 0 disables the timeout.
const WEBDAV_IDLE_TIMEOUT_SECONDS: RangeInclusive<u32> = 0..=600;

fn check<T: PartialOrd + fmt::Display + Copy>(
    path: &'static str,
    what: &str,
    value: T,
    range: &RangeInclusive<T>,
) -> Result<(), Error> {
    if range.contains(&value) {
        Ok(())
    } else {
        Err(invalid(
            path,
            format!("{what} must be {}-{}", range.start(), range.end()),
        ))
    }
}

/// `value` trimmed and checked as 3-4 octal digits no wider than `07777`; unset stays
/// unset, which keeps the process umask's behavior.
fn octal_mode(
    path: &'static str,
    what: &str,
    example: &str,
    value: Option<String>,
) -> Result<Option<String>, Error> {
    let Some(value) = value else {
        return Ok(None);
    };
    let trimmed = value.trim();
    let valid = (3..=4).contains(&trimmed.len())
        && trimmed.bytes().all(|b| b.is_ascii_digit() && b <= b'7')
        && u32::from_str_radix(trimmed, 8).is_ok_and(|m| m <= 0o7777);
    if valid {
        Ok(Some(trimmed.to_owned()))
    } else {
        Err(invalid(
            path,
            format!("{what} {value:?} must be 3-4 octal digits (e.g. {example:?})"),
        ))
    }
}

fn reset<T: PartialOrd + fmt::Display>(
    field: &str,
    value: &mut T,
    range: &RangeInclusive<T>,
    default: T,
) {
    if !range.contains(value) {
        reset_warning(field, &*value, &default);
        *value = default;
    }
}

/// An override outside `range` falls back to the preset's value.
fn reset_override<T: PartialOrd + fmt::Display + Copy>(
    field: &str,
    value: &mut Option<T>,
    range: &RangeInclusive<T>,
    preset: T,
) {
    if let Some(v) = *value
        && !range.contains(&v)
    {
        reset_warning(field, &v, &preset);
        *value = None;
    }
}

fn reset_warning(field: &str, value: &dyn fmt::Display, default: &dyn fmt::Display) {
    tracing::warn!(
        field,
        %value,
        %default,
        "stored setting is out of range; using the default"
    );
}

/// A password or key. `Debug` never prints it.
#[derive(Clone, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(transparent)]
pub struct Secret(pub String);

impl Secret {
    fn masked(&self) -> Self {
        if self.0.is_empty() {
            Self::default()
        } else {
            Self(MASK.to_owned())
        }
    }

    pub fn restore(&mut self, current: &Self) {
        if self.0 == MASK {
            self.0.clone_from(&current.0);
        }
    }
}

impl fmt::Debug for Secret {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        fmt::Debug::fmt(&self.masked().0, f)
    }
}

/// v1-fork search settings: `search.exclude-patterns` and the `api.*-user-agent` values,
/// plus the master switch for the external-ID resolvers.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools, reason = "independent user toggles")]
pub struct Search {
    /// One exclude regex per line (bare .NET body or `/body/flags`); matching titles drop.
    pub exclude_patterns: String,
    /// User-Agent for NZB retrieval (v1 `api.user-agent`), added URLs and provider speed
    /// tests included; default `SABnzbd/5.2.0`.
    pub user_agent: String,
    /// User-Agent for indexer search requests (v1 `api.search-user-agent`).
    pub search_user_agent: String,
    /// Master switch for the external-ID resolvers (TVmaze/Wikidata/Kitsu/anime-lists).
    pub resolvers_enabled: bool,
    /// Seconds a stream-route search result is reused for the same profile, type and id
    /// (#761), default 30, clamp 0..=300; 0 turns the cache off. Server-side only.
    pub result_cache_seconds: u32,
    /// The user's TMDB key (API key or read access token) for the title search (#1140).
    /// Empty turns the title search off, and nothing is sent to TMDB.
    pub tmdb_api_key: Secret,
    /// Ask the shared availability service `AvailNZB` about a title and use the answer to
    /// order stream lists (#1258). Off by default.
    pub availability_read: bool,
    /// Tell that service which releases were complete or dead. Off by default.
    pub availability_report: bool,
    /// The service key; it asks for one to read and to report.
    pub availability_api_key: Secret,
    /// The address of the service.
    pub availability_url: String,
    /// List a release that several indexers have only once; the other NZBs stay behind it
    /// as its copies, which playback tries first (#1375). On by default.
    pub merge_identical_releases: bool,
}

/// `search.result_cache_seconds` default and clamp (#761).
pub const DEFAULT_SEARCH_RESULT_CACHE_SECONDS: u32 = 30;
pub const SEARCH_RESULT_CACHE_SECONDS: RangeInclusive<u32> = 0..=300;

impl Search {
    /// `result_cache_seconds` clamped to 0..=300.
    #[must_use]
    pub fn effective_result_cache_seconds(&self) -> u32 {
        self.result_cache_seconds.clamp(
            *SEARCH_RESULT_CACHE_SECONDS.start(),
            *SEARCH_RESULT_CACHE_SECONDS.end(),
        )
    }
}

impl Default for Search {
    fn default() -> Self {
        Self {
            exclude_patterns: String::new(),
            user_agent: "SABnzbd/5.2.0".to_owned(),
            search_user_agent: format!("nzbdav/{}", env!("CARGO_PKG_VERSION")),
            resolvers_enabled: true,
            result_cache_seconds: DEFAULT_SEARCH_RESULT_CACHE_SECONDS,
            tmdb_api_key: Secret::default(),
            availability_read: false,
            availability_report: false,
            availability_api_key: Secret::default(),
            availability_url: "https://snzb.stream".to_owned(),
            merge_identical_releases: true,
        }
    }
}

/// v1 `prowlarr.*`: pull-sync connection, interval and persisted last-sync status.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Prowlarr {
    pub url: String,
    pub api_key: Secret,
    pub sync_enabled: bool,
    /// Minutes between automatic syncs; clamped to [`PROWLARR_SYNC_INTERVAL_MINUTES`].
    pub sync_interval_minutes: u32,
    pub sync_status: Option<ProwlarrSyncStatus>,
}

/// v1 `prowlarr.sync-interval-minutes` clamp (5..=10080, default 60).
pub const PROWLARR_SYNC_INTERVAL_MINUTES: RangeInclusive<u32> = 5..=10080;
pub const DEFAULT_PROWLARR_SYNC_INTERVAL_MINUTES: u32 = 60;

impl Default for Prowlarr {
    fn default() -> Self {
        Self {
            url: String::new(),
            api_key: Secret::default(),
            sync_enabled: false,
            sync_interval_minutes: DEFAULT_PROWLARR_SYNC_INTERVAL_MINUTES,
            sync_status: None,
        }
    }
}

/// Fork `sab_fallback.*`: forwards unstreamable NZBs of opted-in categories to an external
/// SABnzbd and imports the result from its completed folder.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct SabFallback {
    /// Base URL of the external SABnzbd, e.g. `http://sabnzbd:8080`. Empty turns the feature off.
    pub url: String,
    pub api_key: Secret,
    /// Categories whose unstreamable jobs are forwarded. Empty by default.
    pub categories: Vec<String>,
    /// The external SABnzbd's completed folder as it reports it (the prefix of `storage`).
    pub completed_dir_remote: String,
    /// The same folder as this host sees it.
    pub completed_dir_local: String,
    /// Seconds between polls of the external SABnzbd; [`SAB_FALLBACK_POLL_INTERVAL_S`].
    pub poll_interval_s: u32,
}

/// Seconds between polls of the external SABnzbd.
pub const SAB_FALLBACK_POLL_INTERVAL_S: RangeInclusive<u32> = 10..=300;
pub const DEFAULT_SAB_FALLBACK_POLL_INTERVAL_S: u32 = 30;

impl Default for SabFallback {
    fn default() -> Self {
        Self {
            url: String::new(),
            api_key: Secret::default(),
            categories: Vec::new(),
            completed_dir_remote: String::new(),
            completed_dir_local: String::new(),
            poll_interval_s: DEFAULT_SAB_FALLBACK_POLL_INTERVAL_S,
        }
    }
}

impl SabFallback {
    /// Whether forwarding is configured at all.
    pub fn enabled(&self) -> bool {
        !self.url.trim().is_empty()
    }

    /// Trims the fields and checks them against the SAB categories. Errors never carry
    /// the URL or the key.
    fn validate(&mut self, sab: &Sab) -> Result<(), Error> {
        check(
            "sab_fallback.poll_interval_s",
            "Poll interval seconds",
            self.poll_interval_s,
            &SAB_FALLBACK_POLL_INTERVAL_S,
        )?;
        self.url = self.url.trim().trim_end_matches('/').to_owned();
        self.api_key = Secret(self.api_key.0.trim().to_owned());
        let trim_dir = |dir: &str| match dir.trim() {
            "/" => "/".to_owned(),
            dir => dir.trim_end_matches('/').to_owned(),
        };
        self.completed_dir_remote = trim_dir(&self.completed_dir_remote);
        self.completed_dir_local = trim_dir(&self.completed_dir_local);
        for name in &mut self.categories {
            *name = name.trim().to_owned();
        }
        self.categories.retain(|name| !name.is_empty());
        let mut seen = std::collections::HashSet::new();
        self.categories
            .retain(|name| seen.insert(name.to_lowercase()));
        if !self.url.is_empty()
            && !reqwest::Url::parse(&self.url)
                .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        {
            return Err(invalid(
                "sab_fallback.url",
                "SABnzbd URL must be an http or https address".to_owned(),
            ));
        }
        if !self.completed_dir_local.is_empty() && !self.completed_dir_local.starts_with('/') {
            return Err(invalid(
                "sab_fallback.completed_dir_local",
                format!(
                    "Local completed folder {:?} must be an absolute path",
                    self.completed_dir_local
                ),
            ));
        }
        if self.categories.is_empty() {
            return Ok(());
        }
        for (path, what, empty) in [
            ("sab_fallback.url", "SABnzbd URL", self.url.is_empty()),
            (
                "sab_fallback.api_key",
                "SABnzbd API key",
                self.api_key.0.is_empty(),
            ),
            (
                "sab_fallback.completed_dir_remote",
                "Remote completed folder",
                self.completed_dir_remote.is_empty(),
            ),
            (
                "sab_fallback.completed_dir_local",
                "Local completed folder",
                self.completed_dir_local.is_empty(),
            ),
        ] {
            if empty {
                return Err(invalid(
                    path,
                    format!("{what} is required while categories are selected"),
                ));
            }
        }
        for name in &self.categories {
            if !sab.categories().any(|c| c.eq_ignore_ascii_case(name)) {
                return Err(invalid(
                    "sab_fallback.categories",
                    format!("Category {name:?} is not one of the SAB categories"),
                ));
            }
        }
        Ok(())
    }
}

/// One indexer RSS or Atom feed to watch for a category (#580). Phase 1 only lists the
/// matching releases; nothing downloads by itself.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct FeedSource {
    /// Stable identity, made by the server when empty. A save that sends the URL masked
    /// finds the stored one by it.
    pub id: String,
    /// One of the SAB categories; an enqueue from this feed goes into it.
    pub category: String,
    /// The feed address, with the indexer's API key in it when it needs one. Masked like
    /// the other secrets in the settings document.
    pub url: Secret,
    /// Minutes between polls; [`FEED_POLL_INTERVAL_MINUTES`].
    pub poll_interval_minutes: u32,
    /// Only releases whose title matches this regular expression are listed. Empty: all.
    pub include_regex: String,
    /// Releases whose title matches this regular expression are never listed.
    pub exclude_regex: String,
}

/// Minutes between polls of one feed. Indexers rate-limit, so five is the floor.
pub const FEED_POLL_INTERVAL_MINUTES: RangeInclusive<u32> = 5..=1440;
pub const DEFAULT_FEED_POLL_INTERVAL_MINUTES: u32 = 15;
/// The most feeds that can be configured.
pub const MAX_FEEDS: usize = 50;

impl Default for FeedSource {
    fn default() -> Self {
        Self {
            id: String::new(),
            category: String::new(),
            url: Secret::default(),
            poll_interval_minutes: DEFAULT_FEED_POLL_INTERVAL_MINUTES,
            include_regex: String::new(),
            exclude_regex: String::new(),
        }
    }
}

impl FeedSource {
    /// Trims the fields and checks them against the SAB categories. Errors never carry
    /// the URL, which can hold an API key.
    fn validate(&mut self, sab: &Sab) -> Result<(), Error> {
        self.category = self.category.trim().to_owned();
        self.url = Secret(self.url.0.trim().to_owned());
        if self.id.trim().is_empty() {
            self.id = uuid::Uuid::new_v4().to_string();
        }
        self.include_regex = self.include_regex.trim().to_owned();
        self.exclude_regex = self.exclude_regex.trim().to_owned();
        check(
            "feeds.poll_interval_minutes",
            "Poll interval minutes",
            self.poll_interval_minutes,
            &FEED_POLL_INTERVAL_MINUTES,
        )?;
        let Some(known) = sab
            .categories()
            .find(|c| c.eq_ignore_ascii_case(&self.category))
        else {
            return Err(invalid(
                "feeds.category",
                format!(
                    "Category {:?} is not one of the SAB categories",
                    self.category
                ),
            ));
        };
        self.category = known.to_owned();
        if !reqwest::Url::parse(&self.url.0)
            .is_ok_and(|url| matches!(url.scheme(), "http" | "https") && url.has_host())
        {
            return Err(invalid(
                "feeds.url",
                "Feed URL must be an http or https address".to_owned(),
            ));
        }
        infinidysk_indexer::feed::Filter::new(&self.include_regex, &self.exclude_regex)
            .map(drop)
            .map_err(|message| {
                let path = if message.contains("include") {
                    "feeds.include_regex"
                } else {
                    "feeds.exclude_regex"
                };
                invalid(path, message)
            })
    }
}

/// Checks every feed and drops repeats of the same category and URL.
fn validate_feeds(feeds: &mut Vec<FeedSource>, sab: &Sab) -> Result<(), Error> {
    if feeds.len() > MAX_FEEDS {
        return Err(invalid(
            "feeds",
            format!("At most {MAX_FEEDS} feeds can be configured"),
        ));
    }
    for feed in feeds.iter_mut() {
        feed.validate(sab)?;
    }
    let mut seen = std::collections::HashSet::new();
    feeds.retain(|f| seen.insert((f.category.to_lowercase(), f.url.0.clone())));
    Ok(())
}

/// Where a watchlist source reads its list from (#800).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchlistKind {
    /// A Trakt watchlist or user list, through the user's own Trakt app.
    #[default]
    Trakt,
    /// An `MDBList` list, with the user's API key.
    Mdblist,
    /// The watchlist of a Plex account, after a PIN login at plex.tv.
    Plex,
    /// The approved requests of an Overseerr, Jellyseerr or Seerr instance (#901), read with
    /// its API key; its webhook can wake the source between runs.
    Seerr,
    /// The "Plan to Watch" list of a Simkl account, through the user's own Simkl app.
    Simkl,
    /// The public "Planning" anime list of an `AniList` user.
    Anilist,
}

/// What a watchlist source does with each new item.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum WatchlistAction {
    /// Search with the profile and check the best candidates, so the addon shows them as
    /// ready. Nothing is downloaded or added to the library.
    #[default]
    Preflight,
    /// Queue the best hit into the library, like the Search page does.
    Enqueue,
}

/// Which search profile the requests of one Overseerr/Jellyseerr user are searched with
/// (#909).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct SeerrUserProfile {
    /// The user's id in Overseerr/Jellyseerr (`requestedBy.id`).
    pub user_id: u64,
    /// The search profile (its URL token) for that user's requests.
    pub profile_token: String,
}

/// A list watched for titles to prepare or queue (#800). Fork-only, no v1 mapping.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct WatchlistSource {
    /// Stable identity, made by the server when empty.
    pub id: String,
    pub kind: WatchlistKind,
    /// What the list is called in the UI.
    pub name: String,
    /// The search profile (its URL token) used to find releases.
    pub profile_token: String,
    /// Seerr: the search profile for 4K requests (`is4k`). Empty: 4K requests are skipped,
    /// because one profile cannot tell a 4K copy from a normal one (#906).
    pub profile_token_4k: String,
    /// Seerr: the profile of each mapped user's requests; the requests of any other user
    /// use `profile_token` (#909). A 4K request uses `profile_token_4k` whoever asked.
    pub seerr_user_profiles: Vec<SeerrUserProfile>,
    /// Seerr: decline a request in Overseerr/Jellyseerr once every title of it was given up
    /// for lack of a release (#907). Off by default: the requester sees a decline, and
    /// neodysk cannot undo it.
    pub decline_given_up: bool,
    pub action: WatchlistAction,
    pub enabled: bool,
    /// Minutes between runs; [`WATCHLIST_INTERVAL_MINUTES`].
    pub poll_interval_minutes: u32,
    /// The most items looked at per run; [`WATCHLIST_LIMIT`].
    pub limit_per_run: u32,
    /// The SAB category an `enqueue` goes into; empty is the manual category.
    pub category: String,
    /// Also handle the titles already on the list when it is first read. Off: only titles
    /// added afterwards, so connecting a long list does not start work unannounced.
    pub backlog: bool,
    /// The list: Trakt `watchlist` (or empty) or a user list slug; `MDBList` `user/slug` or
    /// a list id; `AniList` the user name.
    pub list: String,
    /// Trakt: the client id of the user's own Trakt app.
    pub trakt_client_id: String,
    /// Trakt: the client secret of that app. Masked like the other secrets.
    pub trakt_client_secret: Secret,
    /// `MDBList`: the account's API key. Masked like the other secrets.
    pub mdblist_api_key: Secret,
    /// Simkl: the client id of the user's own Simkl app.
    pub simkl_client_id: String,
    /// Seerr: the address of the Overseerr, Jellyseerr or Seerr instance.
    pub seerr_url: String,
    /// Seerr: its API key (Settings → General). Masked like the other secrets.
    pub seerr_api_key: Secret,
    /// Seerr: the token its webhook sends in the `Authorization` header. Made by the server
    /// when empty, so clearing it makes a new one. Masked like the other secrets.
    pub hook_token: Secret,
}

/// Minutes between runs of one watchlist source. Lists change slowly and indexers
/// rate-limit, so fifteen is the floor.
pub const WATCHLIST_INTERVAL_MINUTES: RangeInclusive<u32> = 15..=1440;
pub const DEFAULT_WATCHLIST_INTERVAL_MINUTES: u32 = 30;
/// Items looked at per run of one source.
pub const WATCHLIST_LIMIT: RangeInclusive<u32> = 1..=100;
pub const DEFAULT_WATCHLIST_LIMIT: u32 = 20;
/// The most watchlist sources that can be configured.
pub const MAX_WATCHLISTS: usize = 10;
/// The most users one Overseerr/Jellyseerr watchlist maps to a profile.
pub const MAX_SEERR_USER_PROFILES: usize = 100;

impl Default for WatchlistSource {
    fn default() -> Self {
        Self {
            id: String::new(),
            kind: WatchlistKind::default(),
            name: String::new(),
            profile_token: String::new(),
            profile_token_4k: String::new(),
            seerr_user_profiles: Vec::new(),
            decline_given_up: false,
            action: WatchlistAction::default(),
            enabled: true,
            poll_interval_minutes: DEFAULT_WATCHLIST_INTERVAL_MINUTES,
            limit_per_run: DEFAULT_WATCHLIST_LIMIT,
            category: String::new(),
            backlog: false,
            list: String::new(),
            trakt_client_id: String::new(),
            trakt_client_secret: Secret::default(),
            mdblist_api_key: Secret::default(),
            simkl_client_id: String::new(),
            seerr_url: String::new(),
            seerr_api_key: Secret::default(),
            hook_token: Secret::default(),
        }
    }
}

impl WatchlistSource {
    /// Trims the fields and checks them. Errors never carry a key or secret.
    fn validate(&mut self, sab: &Sab) -> Result<(), Error> {
        if self.id.trim().is_empty() {
            self.id = uuid::Uuid::new_v4().to_string();
        }
        self.name = self.name.trim().to_owned();
        self.profile_token = self.profile_token.trim().to_owned();
        self.profile_token_4k = self.profile_token_4k.trim().to_owned();
        self.list = self.list.trim().to_owned();
        self.trakt_client_id = self.trakt_client_id.trim().to_owned();
        self.trakt_client_secret = Secret(self.trakt_client_secret.0.trim().to_owned());
        self.mdblist_api_key = Secret(self.mdblist_api_key.0.trim().to_owned());
        self.simkl_client_id = self.simkl_client_id.trim().to_owned();
        self.seerr_url = self.seerr_url.trim().trim_end_matches('/').to_owned();
        self.seerr_api_key = Secret(self.seerr_api_key.0.trim().to_owned());
        self.hook_token = Secret(self.hook_token.0.trim().to_owned());
        if self.name.is_empty() || self.name.chars().count() > 64 {
            return Err(invalid(
                "watchlists.name",
                "Name must be 1-64 characters".to_owned(),
            ));
        }
        if self.profile_token.is_empty() {
            return Err(invalid(
                "watchlists.profile_token",
                "Pick the search profile that finds the releases".to_owned(),
            ));
        }
        if !self.profile_token_4k.is_empty() && self.kind != WatchlistKind::Seerr {
            return Err(invalid(
                "watchlists.profile_token_4k",
                "Only an Overseerr or Jellyseerr watchlist has a 4K profile".to_owned(),
            ));
        }
        if self.decline_given_up && self.kind != WatchlistKind::Seerr {
            return Err(invalid(
                "watchlists.decline_given_up",
                "Only an Overseerr or Jellyseerr watchlist can decline requests".to_owned(),
            ));
        }
        if !self.seerr_user_profiles.is_empty() && self.kind != WatchlistKind::Seerr {
            return Err(invalid(
                "watchlists.seerr_user_profiles",
                "Only an Overseerr or Jellyseerr watchlist maps users to profiles".to_owned(),
            ));
        }
        if self.seerr_user_profiles.len() > MAX_SEERR_USER_PROFILES {
            return Err(invalid(
                "watchlists.seerr_user_profiles",
                format!("At most {MAX_SEERR_USER_PROFILES} users can be mapped to a profile"),
            ));
        }
        let mut mapped = std::collections::HashSet::new();
        for mapping in &mut self.seerr_user_profiles {
            mapping.profile_token = mapping.profile_token.trim().to_owned();
            if mapping.user_id == 0 || mapping.profile_token.is_empty() {
                return Err(invalid(
                    "watchlists.seerr_user_profiles",
                    "Each mapped user needs an id and a search profile".to_owned(),
                ));
            }
            if !mapped.insert(mapping.user_id) {
                return Err(invalid(
                    "watchlists.seerr_user_profiles",
                    "A user is mapped to a profile twice".to_owned(),
                ));
            }
        }
        check(
            "watchlists.poll_interval_minutes",
            "Poll interval minutes",
            self.poll_interval_minutes,
            &WATCHLIST_INTERVAL_MINUTES,
        )?;
        check(
            "watchlists.limit_per_run",
            "Items per run",
            self.limit_per_run,
            &WATCHLIST_LIMIT,
        )?;
        self.category = self.category.trim().to_owned();
        if !self.category.is_empty() {
            let Some(known) = sab
                .categories()
                .find(|c| c.eq_ignore_ascii_case(&self.category))
            else {
                return Err(invalid(
                    "watchlists.category",
                    format!(
                        "Category {:?} is not one of the SAB categories",
                        self.category
                    ),
                ));
            };
            self.category = known.to_owned();
        }
        if self.list.chars().count() > 128 || self.list.chars().any(char::is_control) {
            return Err(invalid(
                "watchlists.list",
                "List must be at most 128 characters".to_owned(),
            ));
        }
        match self.kind {
            WatchlistKind::Trakt => {
                if self.trakt_client_id.is_empty() {
                    return Err(invalid(
                        "watchlists.trakt_client_id",
                        "Trakt needs the client id of your own Trakt app".to_owned(),
                    ));
                }
                if self.trakt_client_secret.0.is_empty() {
                    return Err(invalid(
                        "watchlists.trakt_client_secret",
                        "Trakt needs the client secret of your own Trakt app".to_owned(),
                    ));
                }
            }
            // Nothing to enter: the PIN login on the page does the rest.
            WatchlistKind::Plex => {}
            WatchlistKind::Simkl => {
                if self.simkl_client_id.is_empty() {
                    return Err(invalid(
                        "watchlists.simkl_client_id",
                        "Simkl needs the client id of your own Simkl app".to_owned(),
                    ));
                }
            }
            WatchlistKind::Anilist => {
                if self.list.is_empty() {
                    return Err(invalid(
                        "watchlists.list",
                        "AniList needs the user name whose list is read".to_owned(),
                    ));
                }
            }
            WatchlistKind::Mdblist => {
                if self.mdblist_api_key.0.is_empty() {
                    return Err(invalid(
                        "watchlists.mdblist_api_key",
                        "MDBList needs your API key".to_owned(),
                    ));
                }
                if self.list.is_empty() {
                    return Err(invalid(
                        "watchlists.list",
                        "MDBList needs the list, as user/name or its id".to_owned(),
                    ));
                }
            }
            WatchlistKind::Seerr => {
                let parsed = reqwest::Url::parse(&self.seerr_url).ok();
                if !parsed.as_ref().is_some_and(|u| {
                    matches!(u.scheme(), "http" | "https") && u.host_str().is_some()
                }) {
                    return Err(invalid(
                        "watchlists.seerr_url",
                        "Enter the address of Overseerr or Jellyseerr, like http://host:5055"
                            .to_owned(),
                    ));
                }
                if self.seerr_api_key.0.is_empty() {
                    return Err(invalid(
                        "watchlists.seerr_api_key",
                        "Overseerr and Jellyseerr need their API key".to_owned(),
                    ));
                }
                if self.hook_token.0.is_empty() {
                    self.hook_token = Secret(uuid::Uuid::new_v4().simple().to_string());
                }
            }
        }
        Ok(())
    }
}

/// Checks every watchlist source; the ids stay unique.
fn validate_watchlists(
    sources: &mut [WatchlistSource],
    sab: &Sab,
    profiles: &ProfileConfig,
) -> Result<(), Error> {
    if sources.len() > MAX_WATCHLISTS {
        return Err(invalid(
            "watchlists",
            format!("At most {MAX_WATCHLISTS} watchlists can be configured"),
        ));
    }
    for source in sources.iter_mut() {
        source.validate(sab)?;
        if !source.profile_token_4k.is_empty()
            && !profiles
                .profiles
                .iter()
                .any(|p| p.token == source.profile_token_4k)
        {
            return Err(invalid(
                "watchlists.profile_token_4k",
                "The 4K search profile does not exist".to_owned(),
            ));
        }
        if source
            .seerr_user_profiles
            .iter()
            .any(|m| !profiles.profiles.iter().any(|p| p.token == m.profile_token))
        {
            return Err(invalid(
                "watchlists.seerr_user_profiles",
                "A search profile a user is mapped to does not exist".to_owned(),
            ));
        }
    }
    let mut seen = std::collections::HashSet::new();
    if !sources.iter().all(|s| seen.insert(s.id.clone())) {
        return Err(invalid(
            "watchlists",
            "Two watchlists share one id".to_owned(),
        ));
    }
    Ok(())
}

/// v1 `prowlarr.sync-status` (persisted last sync outcome).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct ProwlarrSyncStatus {
    pub last_attempt_at: i64,
    pub last_success_at: Option<i64>,
    pub last_error: Option<String>,
    pub remote_indexer_count: i32,
    pub added: i32,
    pub updated: i32,
    pub removed: i32,
    pub skipped: i32,
}

/// Fork `archives.*` — streaming of archive-packed releases.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct Archives {
    /// Whether compressed archive members (ZIP deflate today) may stream on demand.
    /// When off, they fail the import with the stored-only reason. Default true.
    pub stream_compressed: bool,
}

impl Default for Archives {
    fn default() -> Self {
        Self {
            stream_compressed: true,
        }
    }
}

impl Archives {
    #[must_use]
    pub fn stream_compressed(&self) -> bool {
        self.stream_compressed
    }
}

/// v1 `grab.stall-failover-*` — abort a stalled play candidate and try the next one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct Grab {
    /// v1 default true.
    pub stall_failover_enabled: bool,
    /// v1 default 2, clamp 2..=60.
    pub stall_failover_window_seconds: u32,
    /// v1 default 5, clamp 5..=120.
    pub stall_failover_ceiling_seconds: u32,
}

impl Default for Grab {
    fn default() -> Self {
        Self {
            stall_failover_enabled: true,
            stall_failover_window_seconds: 2,
            stall_failover_ceiling_seconds: 5,
        }
    }
}

impl Grab {
    #[must_use]
    pub fn stall_failover_window_seconds(&self) -> u32 {
        self.stall_failover_window_seconds.clamp(2, 60)
    }
    #[must_use]
    pub fn stall_failover_ceiling_seconds(&self) -> u32 {
        self.stall_failover_ceiling_seconds.clamp(5, 120)
    }
}

/// Fork `addon.*` — how the addon and the Newznab adapter are addressed (#794).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Addon {
    /// Refuse a search profile's own token on the addon, Newznab and play routes, so only
    /// per-person access tokens open them. Off by default: every existing install keeps
    /// working, and a profile token stays the way to install without creating tokens.
    pub require_access_tokens: bool,
    /// The client id of the user's own Trakt app (#1381). With the secret it enables
    /// connecting an access token to a Trakt account, so its playback is reported there.
    pub trakt_client_id: String,
    /// The client secret of that app. Masked like the other secrets.
    pub trakt_client_secret: Secret,
    /// The client id of the user's own Simkl app (#1381), which enables connecting an access
    /// token to Simkl. Its device login needs no secret.
    pub simkl_client_id: String,
}

/// v1 `warden.*` — the dead-release list (Phase 3).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "camelCase", default)]
pub struct Warden {
    /// v1 default 2 (>= 1).
    pub quorum: u32,
    /// v1 default true.
    pub hide_dead: bool,
    /// v1 default true.
    pub backbone_scope: bool,
    /// v1 default 2,000,000 (> 0).
    pub max_source_entries: u32,
}

impl Default for Warden {
    fn default() -> Self {
        Self {
            quorum: 2,
            hide_dead: true,
            backbone_scope: true,
            max_source_entries: 2_000_000,
        }
    }
}

impl Warden {
    #[must_use]
    pub fn quorum(&self) -> i64 {
        i64::from(self.quorum.max(1))
    }
    #[must_use]
    pub fn max_source_entries(&self) -> i64 {
        i64::from(self.max_source_entries.max(1))
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Settings {
    pub sab: Sab,
    pub auth: Auth,
    pub webdav: WebDav,
    pub rclone_rc: RcloneRc,
    pub mount: Mount,
    pub performance: Performance,
    pub providers: Vec<Provider>,
    pub arr_instances: Vec<ArrInstance>,
    pub arr: ArrOptions,
    pub health: Health,
    pub queue: Queue,
    pub imports: Imports,
    /// Library view options (`library.*`).
    pub library: Library,
    pub metrics: Metrics,
    pub network: Network,
    /// The TLS certificate shared by the HTTPS web interface and the NNTP listener, and
    /// whether the web interface is served over HTTPS (#570).
    pub tls: Tls,
    /// The reader-only NNTP listener that serves articles to downstream clients with
    /// scoped tokens (#570). Off by default.
    pub nntp_listener: NntpListener,
    pub proxy: Proxy,
    pub repair: Repair,
    pub maintenance: Maintenance,
    /// v1-fork search settings: exclude patterns and user agents (`search.*`, `api.*-user-agent`).
    pub search: Search,
    /// v1 `indexers.instances` — the Newznab/Prowlarr indexer list.
    pub indexers: IndexerConfig,
    /// v1 `profiles.instances` — token-addressable search profiles.
    pub profiles: ProfileConfig,
    /// v1 `prowlarr.*` — Prowlarr pull-sync connection and status.
    pub prowlarr: Prowlarr,
    /// Fork `sab_fallback.*` — unstreamable NZBs forwarded to an external SABnzbd.
    pub sab_fallback: SabFallback,
    /// Indexer RSS/Atom feeds watched per category (#580); fork-only, no v1 mapping.
    pub feeds: Vec<FeedSource>,
    /// Watchlists (Trakt, `MDBList`) whose new titles are prepared or queued (#800);
    /// fork-only, no v1 mapping.
    pub watchlists: Vec<WatchlistSource>,
    /// v1 `preflight.*` — background candidate verification.
    pub preflight: Preflight,
    /// v1 `play.*` — play/failover path.
    pub play: Play,
    /// Fork `archives.*` — streaming of archive-packed releases.
    pub archives: Archives,
    /// v1 `grab.stall-failover-*` — stalled-candidate failover during play.
    pub grab: Grab,
    /// v1 `warden.*` — dead-release list.
    pub warden: Warden,
    /// Fork `addon.*` — addressing of the addon and the Newznab adapter.
    pub addon: Addon,
    /// v1 `watchtower.*` — automatic grabs.
    pub watchtower: Watchtower,
    /// Outbound notification webhooks (`notifications.webhooks`), with env overrides
    /// `INFINIDYSK__NOTIFICATIONS__*`.
    pub notifications: Notifications,
    /// The S3-compatible bucket that keeps PAR2 repairs (`par2-bucket` experiment).
    pub par2_bucket: Par2Bucket,
    /// Experiments switched on, by name; they apply after a restart.
    #[serde(deserialize_with = "known_experiments")]
    pub experiments: Vec<String>,
}

/// Outbound notification endpoints. Empty by default: nothing is sent until a webhook
/// is configured.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Notifications {
    pub webhooks: Vec<Webhook>,
    /// Plex, Jellyfin and Emby servers asked to rescan their libraries after an import
    /// (#568). Empty by default: no server is contacted.
    pub media_servers: Vec<MediaServer>,
}

/// One media server that is told to rescan after an import completes.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct MediaServer {
    /// Stable id, generated when the server is added; used by the test action.
    pub id: String,
    /// Free-form label shown in the UI.
    pub name: String,
    /// `plex`, `jellyfin` or `emby`.
    #[serde(rename = "type")]
    pub kind: MediaServerKind,
    /// Base URL of the server, like `http://plex:32400`.
    pub url: String,
    /// Plex token or Jellyfin/Emby API key. Never logged.
    pub token: Secret,
    /// What an import makes this server scan: everything, or only the folder it wrote.
    pub scan_mode: ScanMode,
    /// How this server sees our folders, for `scan_mode = paths`: the first entry whose
    /// `from` is a folder prefix of a path rewrites that prefix to `to`. Empty: paths go
    /// to the server as they are.
    pub path_map: Vec<PathMap>,
}

/// What an import makes a media server scan (#801).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ScanMode {
    /// Every library, once per import window of 10 minutes; the behavior before #801.
    #[default]
    Full,
    /// Only the folders an Arr imported into (and the folder we handed off), within 30 seconds.
    Paths,
}

/// One folder prefix as we see it and as a media server sees it.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct PathMap {
    /// The prefix in our paths, like `/data/media`.
    pub from: String,
    /// The same folder as the media server sees it, like `/media`.
    pub to: String,
}

/// Which media server software a [`MediaServer`] runs; it decides the scan request.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum MediaServerKind {
    #[default]
    Plex,
    Jellyfin,
    Emby,
}

/// One outbound notification endpoint and the events it is subscribed to.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Webhook {
    /// Stable id, generated when the webhook is added; used to match delivery status.
    pub id: String,
    /// Free-form label shown in the UI.
    pub name: String,
    /// Endpoint URL. For `gotify` the message URL including its token, for `ntfy` the
    /// topic URL; a `secret` is never put in the URL. For `discord`, `slack` and `telegram`
    /// the URL is the secret (its path holds the token): the API shows it masked.
    pub url: String,
    pub format: WebhookFormat,
    pub enabled: bool,
    /// Events this webhook receives; empty means all events except the opt-in ones
    /// ([`EventKind::in_default_set`]).
    pub events: Vec<EventKind>,
    /// Signs generic payloads as `X-Signature: sha256=HMAC(secret, body)`; for `ntfy`
    /// it is sent as `Authorization: Bearer`; for `pushover` it is the application token.
    /// Never included in payloads or logs.
    pub secret: Option<Secret>,
    /// Who receives the message, for the formats that address one: the chat id for
    /// `telegram`, the user key for `pushover`. Empty for the others.
    pub recipient: String,
}

impl Default for Webhook {
    fn default() -> Self {
        Self {
            id: String::new(),
            name: String::new(),
            url: String::new(),
            format: WebhookFormat::default(),
            enabled: true,
            events: Vec::new(),
            secret: None,
            recipient: String::new(),
        }
    }
}

impl Webhook {
    /// Rejects an enabled `telegram` webhook without a chat id and an enabled `pushover`
    /// webhook without its user key or application token, naming the field. A disabled
    /// webhook may stay a draft. A value that is only [`MASK`] counts as missing: it is what
    /// a format switch leaves behind when the old secret cannot carry over.
    pub fn validate(&self) -> Result<(), Error> {
        const W: &str = "notifications.webhooks";
        if !self.enabled {
            return Ok(());
        }
        let missing = |v: &str| v.trim().is_empty() || v == MASK;
        let secret_missing = self.secret.as_ref().is_none_or(|s| missing(&s.0));
        let label = &self.name;
        match self.format {
            WebhookFormat::Telegram if missing(&self.recipient) => Err(invalid(
                W,
                format!("Webhook {label}: a Telegram webhook needs a chat id (recipient)"),
            )),
            WebhookFormat::Pushover if missing(&self.recipient) => Err(invalid(
                W,
                format!("Webhook {label}: a Pushover webhook needs a user key (recipient)"),
            )),
            WebhookFormat::Pushover if secret_missing => Err(invalid(
                W,
                format!("Webhook {label}: a Pushover webhook needs an application token (secret)"),
            )),
            _ => Ok(()),
        }
    }

    /// The URL as the API shows it: a chat service's URL holds its token, so it is [`MASK`]
    /// like every other secret. Other formats keep their URL.
    #[must_use]
    pub fn masked_url(&self) -> String {
        if self.format.url_is_secret() && !self.url.is_empty() {
            MASK.to_owned()
        } else {
            self.url.clone()
        }
    }

    /// The recipient as the API shows it: a Pushover user key identifies the account that
    /// receives the messages, so it is [`MASK`]. A Telegram chat id is not a credential.
    #[must_use]
    pub fn masked_recipient(&self) -> String {
        if self.format.recipient_is_secret() && !self.recipient.is_empty() {
            MASK.to_owned()
        } else {
            self.recipient.clone()
        }
    }
}

/// The payload shape a webhook endpoint expects.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum WebhookFormat {
    /// A generic JSON receiver: `{event, title, message, timestamp, item?}`.
    #[default]
    Generic,
    /// A Gotify `message` endpoint: `{title, message, priority}`.
    Gotify,
    /// An ntfy topic: the message as plain text with a `Title` header.
    Ntfy,
    /// A Discord webhook: one embed, red for errors and amber otherwise.
    Discord,
    /// A Slack (or Mattermost) incoming webhook: `{text}` with the title in bold.
    Slack,
    /// A Telegram bot's `sendMessage`: the URL holds the bot token, `recipient` the chat id.
    Telegram,
    /// Pushover's messages API: `secret` is the application token, `recipient` the user key.
    Pushover,
}

impl WebhookFormat {
    /// Whether the URL of this format carries the credential, so the API must not show it.
    #[must_use]
    pub const fn url_is_secret(self) -> bool {
        matches!(self, Self::Discord | Self::Slack | Self::Telegram)
    }

    /// Whether the recipient of this format is a credential: a Pushover user key is.
    #[must_use]
    pub const fn recipient_is_secret(self) -> bool {
        matches!(self, Self::Pushover)
    }
}

/// An unfinished change users may switch on while it is measured.
#[derive(Debug, Serialize, ToSchema)]
pub struct Experiment {
    pub name: &'static str,
    pub title: &'static str,
    pub description: &'static str,
}

/// The former experiment's name: still the switch the process runs on, and what earlier
/// versions saved or read from `INFINIDYSK_EXPERIMENTS`.
pub const PAR2_REPAIR: &str = "par2-repair";

pub const EXPERIMENTS: [Experiment; 2] = [
    Experiment {
        name: "par2-bucket",
        title: "Keep PAR2 repairs in S3-compatible storage",
        description: "After a restart, connect and test your S3-compatible bucket under Settings → Health monitoring → PAR2 storage. Every bucket option stays off until you turn it on, and neodysk never deletes objects in the bucket. Storage, requests and downloads may cost money with your provider.",
    },
    Experiment {
        name: "weight-large",
        title: "Large articles use a whole connection",
        description: "Articles of 2.1 MB or more count as a full connection's pipeline, so a deep pipeline cannot stack them on one connection. Matters most with a high pipeline depth.",
    },
];

/// Whether `name` was an experiment and is a setting now.
#[must_use]
pub fn promoted_experiment(name: &str) -> bool {
    name == PAR2_REPAIR || name == infinidysk_settings::CLIENT_DELETE_EXPERIMENT
}

/// Keeps names from [`EXPERIMENTS`] once each; others (retired, or a typo) are dropped.
fn known_experiments<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<String>, D::Error> {
    let names = Vec::<String>::deserialize(d)?;
    Ok(EXPERIMENTS
        .iter()
        .filter(|e| names.iter().any(|n| n == e.name))
        .map(|e| e.name.to_owned())
        .collect())
}

/// Maintenance jobs and the daily window they run in (`infinidysk-lab:docs/maintenance-policy.md`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Maintenance {
    pub window: MaintenanceWindow,
    /// Jobs that run in the window, once each per window.
    #[serde(deserialize_with = "known_jobs")]
    pub scheduled: Vec<MaintenanceJob>,
    pub backup: BackupSettings,
    /// Optional collection only. A zero allowance prevents new Usenet downloads.
    pub recovery_download_mb: u32,
    /// Remove unread downloads: a download goes once none of its files was read through
    /// FUSE or `WebDAV` for this many days.
    pub unread_days: u16,
    /// Remove unread downloads: the category folders under `/content` it may remove from,
    /// matched case-insensitively as literal folder names; empty means every eligible folder.
    pub unread_categories: Vec<String>,
}

impl Default for Maintenance {
    fn default() -> Self {
        Self {
            window: MaintenanceWindow::default(),
            scheduled: vec![MaintenanceJob::RemoveDeadLinks],
            backup: BackupSettings::default(),
            recovery_download_mb: 0,
            unread_days: 30,
            unread_categories: Vec::new(),
        }
    }
}

/// A run must be able to reserve one large Usenet article. Zero disables downloads.
pub const MIN_RECOVERY_MB: u64 = infinidysk_nntp::RunBudget::RESERVE.div_ceil(1_000_000);

impl Maintenance {
    const fn insufficient_budget(&self) -> bool {
        self.recovery_download_mb != 0 && (self.recovery_download_mb as u64) < MIN_RECOVERY_MB
    }
}

pub const UNREAD_DAYS: RangeInclusive<u16> = 7..=u16::MAX;

/// Where backups go and how many the backup job keeps.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct BackupSettings {
    /// Absolute folder; empty means `backups` beside the database, or in the config folder
    /// on PostgreSQL.
    pub dir: String,
    /// Scheduled and manual backups kept; pinned, uploaded and added ones are extra.
    pub keep: u16,
    /// How PostgreSQL backups are taken; only PostgreSQL reads this.
    pub postgres: PostgresBackupMode,
    /// Encrypts every new backup with this passphrase (`age`, scrypt). Empty writes them
    /// as plain files. The passphrase itself is never stored in a backup.
    pub passphrase: Secret,
    /// The one remote target every backup is also copied to.
    pub remote: RemoteBackup,
}

impl Default for BackupSettings {
    fn default() -> Self {
        Self {
            dir: String::new(),
            keep: 3,
            postgres: PostgresBackupMode::default(),
            passphrase: Secret::default(),
            remote: RemoteBackup::default(),
        }
    }
}

/// The shortest passphrase a backup may be encrypted with.
pub const PASSPHRASE_MIN: usize = 8;

/// Where a copy of every backup is sent besides the backup folder.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct RemoteBackup {
    /// `off` keeps the copy local only.
    pub kind: RemoteKind,
    /// Read only when `kind` is `s3`.
    pub s3: S3Backup,
    /// Read only when `kind` is `webdav`.
    pub webdav: WebDavBackup,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum RemoteKind {
    #[default]
    Off,
    S3,
    WebDav,
}

/// An S3-compatible bucket (`s3`, `minio`, `backblaze`, …) reached with `SigV4`.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct S3Backup {
    /// Base URL of the service, e.g. `https://s3.eu-central-1.amazonaws.com`.
    pub endpoint: String,
    /// Signing region, e.g. `eu-central-1`; `us-east-1` for most compatible services.
    pub region: String,
    pub bucket: String,
    /// Folder inside the bucket; empty puts the files at its root.
    pub prefix: String,
    /// Access key id; not a secret on its own.
    pub access_key: String,
    /// Secret access key.
    pub secret_key: Secret,
}

/// A `WebDAV` folder (`PUT` and `PROPFIND`), for a NAS share or a hosted DAV service.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct WebDavBackup {
    /// The folder that receives the files, e.g. `https://nas.example/backups`.
    pub url: String,
    pub username: String,
    pub password: Secret,
}

/// How a PostgreSQL database is backed up. SQLite backups are always built in.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum PostgresBackupMode {
    /// `pg_dump` (and `psql` for restore) from the image; each backup is the dump plus a
    /// copy of the `repairs/` folder as a matched pair.
    #[default]
    PgDump,
    /// Off: the manual `pg_dump` steps in the wiki's Updates and backups page apply.
    Off,
}

impl BackupSettings {
    /// Trims the text fields (not the passphrase), fills the S3 signing region and checks the passphrase and the
    /// remote target. A remote target without a passphrase is allowed: the recommendations
    /// page warns about it instead of refusing the save.
    fn validate(&mut self) -> Result<(), Error> {
        // The passphrase is used exactly as typed: spaces may be part of it.
        let passphrase = &self.passphrase.0;
        if !passphrase.is_empty() && passphrase.chars().count() < PASSPHRASE_MIN {
            return Err(invalid(
                "maintenance.backup.passphrase",
                format!("The backup passphrase needs at least {PASSPHRASE_MIN} characters"),
            ));
        }
        let s3 = &mut self.remote.s3;
        s3.endpoint = s3.endpoint.trim().trim_end_matches('/').to_owned();
        s3.region = s3.region.trim().to_owned();
        s3.bucket = s3.bucket.trim().to_owned();
        s3.prefix = s3.prefix.trim().trim_matches('/').to_owned();
        s3.access_key = s3.access_key.trim().to_owned();
        let webdav = &mut self.remote.webdav;
        webdav.url = webdav.url.trim().trim_end_matches('/').to_owned();
        webdav.username = webdav.username.trim().to_owned();
        match self.remote.kind {
            RemoteKind::Off => {}
            RemoteKind::S3 => {
                if !absolute_http(&s3.endpoint) {
                    return Err(invalid(
                        "maintenance.backup.remote.s3.endpoint",
                        "The S3 endpoint must start with http:// or https://".to_owned(),
                    ));
                }
                if s3.bucket.is_empty() {
                    return Err(invalid(
                        "maintenance.backup.remote.s3.bucket",
                        "An S3 target needs a bucket".to_owned(),
                    ));
                }
                if s3.access_key.is_empty() || s3.secret_key.0.is_empty() {
                    return Err(invalid(
                        "maintenance.backup.remote.s3.access_key",
                        "An S3 target needs an access key and a secret key".to_owned(),
                    ));
                }
                if s3.region.is_empty() {
                    "us-east-1".clone_into(&mut s3.region);
                }
            }
            RemoteKind::WebDav => {
                if !absolute_http(&webdav.url) {
                    return Err(invalid(
                        "maintenance.backup.remote.webdav.url",
                        "The WebDAV folder must start with http:// or https://".to_owned(),
                    ));
                }
                if !webdav.username.is_empty() && webdav.password.0.is_empty() {
                    return Err(invalid(
                        "maintenance.backup.remote.webdav.password",
                        "The WebDAV folder needs a password when it has a user name".to_owned(),
                    ));
                }
            }
        }
        Ok(())
    }
}

fn absolute_http(url: &str) -> bool {
    url.starts_with("http://") || url.starts_with("https://")
}

pub const BACKUP_KEEP: RangeInclusive<u16> = 1..=100;

/// Daily, in server time, as `HH:MM`. An end at or before the start ends the next day.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct MaintenanceWindow {
    pub start: String,
    pub end: String,
}

impl Default for MaintenanceWindow {
    fn default() -> Self {
        Self {
            start: "03:00".to_owned(),
            end: "06:00".to_owned(),
        }
    }
}

impl MaintenanceWindow {
    /// `(start, end)` in minutes after midnight; `None` when either is not `HH:MM` or
    /// they are equal.
    #[must_use]
    pub fn minutes(&self) -> Option<(u16, u16)> {
        let parse = |s: &str| {
            let (h, m) = s.split_once(':')?;
            if h.len() != 2 || m.len() != 2 {
                return None;
            }
            let (h, m): (u16, u16) = (h.parse().ok()?, m.parse().ok()?);
            (h < 24 && m < 60).then_some(h * 60 + m)
        };
        let (start, end) = (parse(&self.start)?, parse(&self.end)?);
        (start != end).then_some((start, end))
    }
}

/// A maintenance job, in the order the window runs them.
#[derive(
    Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Hash, Serialize, Deserialize, ToSchema,
)]
#[serde(rename_all = "kebab-case")]
pub enum MaintenanceJob {
    /// Writes a checked copy of the SQLite library database and prunes old copies.
    BackupDatabase,
    /// Deletes downloads nothing in the library folders points to.
    RemoveUnlinked,
    /// Deletes eligible downloads whose files nobody read during the retention window.
    RemoveUnreadDownloads,
    /// Removes library links and STRM files whose download is gone, and has the Arr
    /// search for it again.
    RemoveDeadLinks,
    /// Rewrites the SQLite databases without their unused space; always scheduled.
    CompactDatabase,
    /// Fetches useful PAR2 packets into the private bucket. Always runs last.
    FetchRecoveryData,
}

impl MaintenanceJob {
    pub const ALL: [Self; 6] = [
        Self::BackupDatabase,
        Self::RemoveUnlinked,
        Self::RemoveUnreadDownloads,
        Self::RemoveDeadLinks,
        Self::CompactDatabase,
        Self::FetchRecoveryData,
    ];

    #[must_use]
    pub const fn id(self) -> &'static str {
        match self {
            Self::BackupDatabase => "backup-database",
            Self::RemoveUnlinked => "remove-unlinked",
            Self::RemoveUnreadDownloads => "remove-unread-downloads",
            Self::RemoveDeadLinks => "remove-dead-links",
            Self::CompactDatabase => "compact-database",
            Self::FetchRecoveryData => "fetch-recovery-data",
        }
    }

    /// Runs in every window; not part of the `scheduled` setting.
    #[must_use]
    pub const fn always_scheduled(self) -> bool {
        matches!(self, Self::CompactDatabase)
    }

    #[must_use]
    pub const fn has_dry_run(self) -> bool {
        matches!(
            self,
            Self::RemoveUnlinked
                | Self::RemoveUnreadDownloads
                | Self::RemoveDeadLinks
                | Self::FetchRecoveryData
        )
    }
}

/// Drops job ids this build does not know (stored by a newer one) and jobs that are
/// always scheduled.
fn known_jobs<'de, D: serde::Deserializer<'de>>(d: D) -> Result<Vec<MaintenanceJob>, D::Error> {
    let ids = Vec::<Value>::deserialize(d)?;
    Ok(ids
        .into_iter()
        .filter_map(|id| serde_json::from_value::<MaintenanceJob>(id).ok())
        .filter(|job| !job.always_scheduled())
        .collect())
}

/// How finished jobs reach the Arrs (`infinidysk-lab:docs/strm-support-proposal.md` §4).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Imports {
    pub strategy: ImportStrategy,
    /// STRM mode: where each job's STRM files are written for the Arrs to import.
    pub strm_dir: String,
    /// Signs STRM playback URLs, one key per item.
    pub strm_key: Secret,
    /// Analyze each STRM import with ffprobe once it completes, and write the media
    /// server's `.nfo` beside the STRM (`imports.strm_probe`).
    pub strm_probe: bool,
    /// Name each file of a season pack after its `SxxExx` tag, in Sonarr's
    /// `<series>/Season NN` folders (`imports.season_pack_split`).
    pub season_pack_split: bool,
    /// Folders holding the Arrs' libraries, walked when pointers change form.
    pub library_dirs: Vec<LibraryDir>,
    /// Exact chmod for handoff files and the folders made for them, as 3-4 octal digits
    /// (e.g. `"664"`, `"2775"`). Unset: the process umask decides, as 1.x did. Reported
    /// to SAB clients as `misc.permissions`.
    pub handoff_permissions: Option<String>,
    /// Permission bits neodysk's own writes leave out, as 3-4 octal digits (e.g. `"022"`),
    /// applied to handoff files, the folders made for them and cached segments. Unset: the
    /// process umask decides alone, as 1.x did.
    pub umask: Option<String>,
}

/// Library view options (`library.*`).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Library {
    /// Expose embedded subtitle tracks (MKV/WebM) and sidecar subs as separate files next
    /// to the video on the WebDAV/FUSE mount (`library.subtitles`).
    pub subtitles: bool,
}

impl Default for Library {
    fn default() -> Self {
        Self { subtitles: true }
    }
}

impl Imports {
    /// [`Self::handoff_permissions`] parsed as an octal mode, `None` when unset or invalid.
    /// Parsed straight into `mode_t`, which is `u16` on macOS and `u32` elsewhere.
    #[must_use]
    pub fn handoff_mode(&self) -> Option<Mode> {
        nix::libc::mode_t::from_str_radix(self.handoff_permissions.as_deref()?.trim(), 8)
            .ok()
            .map(Mode::from_bits_truncate)
    }

    /// Trims and checks [`Self::handoff_permissions`] and [`Self::umask`]. The settings page
    /// probes a new STRM folder before it saves, and a folder made by that probe keeps the
    /// mode it got, so these run before the probe too.
    pub fn check_modes(&mut self) -> Result<(), Error> {
        self.handoff_permissions = octal_mode(
            "imports.handoff_permissions",
            "Handoff permissions",
            "664",
            self.handoff_permissions.take(),
        )?;
        self.umask = octal_mode("imports.umask", "Umask", "022", self.umask.take())?;
        Ok(())
    }

    /// [`Self::umask`] parsed as an octal mask, `None` when unset or invalid.
    #[must_use]
    pub fn umask_mode(&self) -> Option<Mode> {
        nix::libc::mode_t::from_str_radix(self.umask.as_deref()?.trim(), 8)
            .ok()
            .map(Mode::from_bits_truncate)
    }

    /// How a handoff write chmods what it creates: [`Self::handoff_permissions`] exactly
    /// when set, else the fixed `0666` file and `0777` folder modes less [`Self::umask`],
    /// else nothing, so the process umask decides alone.
    #[must_use]
    pub fn write_modes(&self) -> Modes {
        match (self.handoff_mode(), self.umask_mode()) {
            (Some(exact), _) => Modes::exact(exact),
            (None, Some(mask)) => Modes::masked_by(mask),
            (None, None) => Modes::default(),
        }
    }

    /// The mode a cached segment gets: the fixed `0666` less [`Self::umask`], `None` when
    /// unset, so the process umask decides alone. Read in `u32`, which is what the disk
    /// tier's own mode type takes on every platform.
    #[must_use]
    pub fn cache_mode(&self) -> Option<u32> {
        let mask = u32::from_str_radix(self.umask.as_deref()?.trim(), 8).ok()?;
        Some(0o666 & !mask)
    }

    /// What SAB clients read as `misc.permissions`: the exact handoff chmod, else what
    /// [`Self::umask`] leaves of a file, else empty, the process umask deciding.
    #[must_use]
    pub fn reported_permissions(&self) -> String {
        if let Some(exact) = &self.handoff_permissions {
            return exact.clone();
        }
        self.write_modes()
            .file()
            .map_or_else(String::new, |mode| format!("{:03o}", mode.bits() & 0o777))
    }
}

/// A folder of an Arr's library.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(from = "StoredLibraryDir")]
pub struct LibraryDir {
    /// As seen from here.
    pub path: String,
    /// As the Arrs see it; empty when that is `path`.
    pub arr_path: String,
}

/// Builds before `arr_path` stored a bare path string.
#[derive(Deserialize)]
#[serde(untagged)]
enum StoredLibraryDir {
    Path(String),
    Dir {
        #[serde(default)]
        path: String,
        #[serde(default)]
        arr_path: String,
    },
}

impl From<StoredLibraryDir> for LibraryDir {
    fn from(stored: StoredLibraryDir) -> Self {
        match stored {
            StoredLibraryDir::Path(path) => Self {
                path,
                arr_path: String::new(),
            },
            StoredLibraryDir::Dir { path, arr_path } => Self { path, arr_path },
        }
    }
}

impl LibraryDir {
    #[must_use]
    pub fn arr_path(&self) -> &str {
        if self.arr_path.is_empty() {
            &self.path
        } else {
            &self.arr_path
        }
    }
}

impl Default for Imports {
    fn default() -> Self {
        Self {
            strategy: ImportStrategy::default(),
            strm_dir: "/data/completed-downloads".to_owned(),
            strm_key: Secret::default(),
            strm_probe: false,
            season_pack_split: true,
            library_dirs: Vec::new(),
            handoff_permissions: None,
            umask: None,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ImportStrategy {
    /// Symlinks into the mount, for Plex and anything else on the mount host.
    #[default]
    Symlinks,
    /// STRM files with playback URLs, for Emby, Jellyfin and Kodi without the mount.
    Strm,
    /// Both at once: the Arr is handed the symlink folder in the mount as with `symlinks`,
    /// and the job's STRM files are written to `imports.strm_dir` as well, for a media
    /// server that reads them directly.
    Both,
}

impl ImportStrategy {
    /// Whether imports write STRM files (`strm` and `both`).
    #[must_use]
    pub const fn writes_strm(self) -> bool {
        matches!(self, Self::Strm | Self::Both)
    }

    /// The form an Arr library holds its pointers in: one library cannot hold both, so
    /// `both` keeps the symlinks the Arr is handed.
    #[must_use]
    pub const fn library_form(self) -> Self {
        match self {
            Self::Both => Self::Symlinks,
            other => other,
        }
    }
}

/// Import queue choices; everything else is fixed by `infinidysk-lab:docs/import-policy.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Queue {
    /// Jobs importing at once, 1 to 10.
    pub concurrency: u8,
    /// Filename globs (`*`, `?`) dropped from imports on top of the built-in list.
    pub extra_blocklist: Vec<String>,
    /// Days an NZB is kept after nothing uses it anymore; 0 deletes it at once.
    pub nzb_retention_days: u32,
    /// Days a finished history entry is kept; `None` keeps the history forever.
    pub history_retention_days: Option<u32>,
    /// Read whole files during import to verify each article's decoded offset.
    pub verify_article_offsets: bool,
}

impl Default for Queue {
    fn default() -> Self {
        Self {
            concurrency: 2,
            extra_blocklist: Vec::new(),
            nzb_retention_days: 30,
            history_retention_days: Some(30),
            verify_article_offsets: false,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Network {
    /// Reverse proxies (addresses or CIDR ranges) whose `X-Forwarded-For` names the
    /// client; every local range by default.
    pub trusted_proxies: Vec<String>,
    /// URL Arrs and browsers use to reach this app, such as the reverse-proxy address;
    /// empty when not set.
    pub public_url: String,
    /// The path every route is served under, for a reverse proxy that serves this app in
    /// a subfolder (`/neodysk/`). Starts and ends with a slash; `/` serves from the root.
    /// The UI, the REST API, `WebDAV`, the SAB API and the addon and play URLs all move
    /// under it. A restart applies a change.
    pub url_base: String,
    /// Cap on the total download speed from all providers together; `None` for no
    /// limit. Serving files to players is not limited.
    pub download_limit_mb_per_s: Option<u32>,
    /// Cap on the total provider connections across all providers together; `None`
    /// for no global cap. Each provider's own `max_connections` still applies on top.
    pub max_connections: Option<u16>,
    /// Server-side NZB fetches (`addurl`, queue-from-URL) refuse loopback, private and
    /// other non-public addresses unless this is on — the opt-in for indexer proxies on
    /// the LAN. Link-local and cloud-metadata addresses are always refused.
    pub fetch_allow_private: bool,
    /// Server-side NZB fetches (`addurl`, queue-from-URL) only go to hosts on the fetch
    /// allowlist while this is on: the manual `fetch_allow_hosts` entries plus the hosts
    /// of every enabled indexer. Off by default, so a submitted address reaches any host
    /// the address rules allow.
    pub fetch_allowlist_enabled: bool,
    /// Bare host names the fetch allowlist accepts, such as `indexer.example.com`; a
    /// pasted URL is reduced to its host. Hosts of enabled indexers are added on top and
    /// are not stored here.
    pub fetch_allow_hosts: Vec<String>,
    /// The HTTP security headers every response carries (#829): `off`, `baseline` or
    /// `strict`. Applies at once.
    pub security_headers: SecurityHeaders,
}

/// How many HTTP security headers the server adds itself, for setups without a hardened
/// reverse proxy.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum SecurityHeaders {
    /// None; the reverse proxy sets them. The UI keeps its own `Content-Security-Policy`.
    Off,
    /// `X-Content-Type-Options`, `Referrer-Policy`, `Cross-Origin-Opener-Policy` and
    /// `Permissions-Policy` on every response; a `Content-Security-Policy` and
    /// `X-Frame-Options` on pages and JSON answers; `Strict-Transport-Security` on HTTPS.
    #[default]
    Baseline,
    /// Baseline, plus `Cross-Origin-Resource-Policy` on pages and JSON answers and the
    /// `preload` flag on `Strict-Transport-Security`.
    Strict,
}

impl Network {
    /// [`Self::url_base`] without its trailing slash: empty at the root, else `/neodysk`.
    #[must_use]
    pub fn base_path(&self) -> &str {
        infinidysk_core::url::base_path(&self.url_base)
    }

    /// The address clients reach this app at, [`Self::public_url`] with the URL base below
    /// it; empty when no public URL is set.
    #[must_use]
    pub fn public_address(&self) -> String {
        infinidysk_core::url::with_base(&self.public_url, &self.url_base)
    }
}

impl Default for Network {
    fn default() -> Self {
        Self {
            trusted_proxies: [
                "127.0.0.0/8",
                "10.0.0.0/8",
                "172.16.0.0/12",
                "192.168.0.0/16",
                "169.254.0.0/16",
                "::1/128",
                "fc00::/7",
                "fe80::/10",
            ]
            .map(str::to_owned)
            .into(),
            public_url: String::new(),
            url_base: "/".to_owned(),
            download_limit_mb_per_s: None,
            max_connections: None,
            fetch_allow_private: false,
            fetch_allowlist_enabled: false,
            fetch_allow_hosts: Vec::new(),
            security_headers: SecurityHeaders::default(),
        }
    }
}

/// One TLS certificate for everything neodysk serves over TLS: the HTTPS web interface and
/// the NNTP listener. Without `cert_file` and `key_file` neodysk generates and keeps a
/// self-signed certificate in its config folder; a certificate from a CA replaces it by
/// naming the two PEM files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Tls {
    /// Also serve the web interface, API and `WebDAV` over HTTPS, on `https_port`, next to
    /// the plain HTTP port. Off by default; saved changes apply after a restart.
    pub https_enabled: bool,
    /// The HTTPS port, default 3443.
    pub https_port: u16,
    /// PEM file with the certificate chain, leaf first. Empty uses the generated
    /// self-signed certificate. Read again when the file changes.
    pub cert_file: String,
    /// PEM file with the private key for `cert_file`. Both are set or both are empty.
    pub key_file: String,
    /// Extra host names and addresses the generated certificate covers, next to
    /// `localhost`, the loopback addresses and the host of
    /// `network.public_url`. Ignored with `cert_file`.
    pub names: Vec<String>,
}

impl Default for Tls {
    fn default() -> Self {
        Self {
            https_enabled: false,
            https_port: 3443,
            cert_file: String::new(),
            key_file: String::new(),
            names: Vec::new(),
        }
    }
}

/// The NNTP listener (`nntp_listener.*`): downstream clients such as `SABnzbd` sign in with
/// a scoped token and fetch articles through the provider pool. Bind changes apply after
/// a restart.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct NntpListener {
    /// Serve the listener. Off by default.
    pub enabled: bool,
    /// The port clients connect to; they may upgrade with `STARTTLS`. Default 1119.
    pub port: u16,
    /// A second port where every connection starts encrypted (NNTPS, usually 563).
    /// 0 leaves it off.
    pub tls_port: u16,
    /// Let clients sign in on a connection that is not encrypted. Off: they must use
    /// `STARTTLS` or `tls_port`, because the token would cross the network in clear text.
    pub allow_plaintext: bool,
    /// Most connections open at once across all tokens, counted separately from the
    /// providers' connection limits.
    pub max_connections: u16,
    /// Seconds a connection may sit idle before it is closed.
    pub idle_timeout_seconds: u32,
}

impl Default for NntpListener {
    fn default() -> Self {
        Self {
            enabled: false,
            port: 1119,
            tls_port: 0,
            allow_plaintext: false,
            max_connections: 20,
            idle_timeout_seconds: 120,
        }
    }
}

/// The process-wide outbound SOCKS5 proxy, ported from the v1 fork's
/// `general.socks5-proxy` / `general.socks5-proxy-bypass` settings. All non-local outbound
/// traffic — NNTP provider connections and HTTP — is tunneled through it; loopback
/// addresses, single-label Docker service names and the bypass entries always connect
/// directly. Read per connection, so saving applies to new connections.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Proxy {
    /// `socks5://host:port` (`socks5h://` is accepted and normalized); empty disables the
    /// proxy.
    pub socks5: String,
    /// Comma/whitespace-separated exceptions that connect directly: `*`, a host name (also
    /// covering its subdomains), a domain suffix (`.lan` or `*.lan`), an IP address, or a
    /// CIDR range.
    pub socks5_bypass: String,
}

/// Read-ahead PAR2 repair, ported from the v1 fork's `repair.readahead.*` settings. When
/// enabled (and the `par2-repair` experiment is on), an active stream widens its prefetch
/// window to measured-bitrate × window ahead of the read head — capped by the in-flight
/// article RAM budget — so missing or corrupt articles are discovered and repaired before
/// playback reaches them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Repair {
    /// Widen the prefetch window of active streams for ahead-of-playback repair.
    pub readahead_enabled: bool,
    /// Read-ahead window in seconds.
    pub readahead_window_seconds: u32,
}

impl Default for Repair {
    fn default() -> Self {
        Self {
            readahead_enabled: false,
            readahead_window_seconds: infinidysk_stream::readahead::DEFAULT_WINDOW_SECONDS,
        }
    }
}

/// Health monitoring choices; everything else is fixed by `infinidysk-lab:docs/health-policy.md`.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
#[allow(clippy::struct_excessive_bools, reason = "independent user toggles")]
pub struct Health {
    /// Run routine checks. Rechecks, playback reports and repairs run regardless.
    pub enabled: bool,
    /// Share of segments each health check probes, 5 to 100; at least 5 segments.
    pub check_percent: u8,
    /// Share of segments an import probes, 5 to 100; at least 5 segments.
    pub import_check_percent: u8,
    /// Ask the Arr that imported a broken file for a replacement.
    pub auto_repair: bool,
    /// Keep serving files with a few small gaps instead of replacing them.
    pub degraded_tolerance: bool,
    /// What happens to a broken file not imported by an Arr.
    pub unowned_action: UnownedAction,
    /// Analyze each good media file with ffprobe, when it is installed, and again as it ages.
    pub media_probe: bool,
    /// Repair damaged files with their PAR2 recovery data when no replacement is found.
    /// Applies after a restart.
    pub par2_repair: bool,
    /// What single categories do differently (#1263); the first entry of a name counts.
    pub categories: Vec<CategoryHealth>,
}

/// The health choices of one category; an unset field follows [`Health`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct CategoryHealth {
    /// The category name, compared without case.
    pub category: String,
    /// Share of segments a health check probes, 5 to 100.
    pub check_percent: Option<u8>,
    /// Ask the Arr for a replacement, or delete a file none imported. Off only reports.
    pub auto_repair: Option<bool>,
    /// `false` turns PAR2 repair off; a category cannot turn it on.
    pub par2_repair: Option<bool>,
    /// What happens to a broken file not imported by an Arr.
    pub unowned_action: Option<UnownedAction>,
    /// Days until a healthy file is checked again, instead of by its age.
    pub recheck_days: Option<u32>,
}

impl Default for Health {
    fn default() -> Self {
        Self {
            enabled: true,
            check_percent: infinidysk_core::media::SAMPLE_PERCENT,
            import_check_percent: infinidysk_core::media::SAMPLE_PERCENT,
            auto_repair: true,
            degraded_tolerance: true,
            unowned_action: UnownedAction::Delete,
            media_probe: true,
            par2_repair: false,
            categories: Vec::new(),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum UnownedAction {
    #[default]
    Delete,
    ActionNeeded,
}

/// How we work with the Arr instances; the rules are fixed by `infinidysk-lab:docs/import-policy.md` §10.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct ArrOptions {
    /// Clear downloads whose import is stuck for a known reason from the Arr queues.
    pub queue_management: bool,
    /// Also clear downloads of an Arr queue the Arr will never import by itself, such as a
    /// release it cannot match to an item; these are removed without a blocklist.
    pub remove_unimportable: bool,
}

impl Default for ArrOptions {
    fn default() -> Self {
        Self {
            queue_management: true,
            remove_unimportable: false,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Metrics {
    /// Serve Prometheus metrics at `/metrics`, behind the admin API key
    /// (`Authorization: Bearer <key>`).
    pub prometheus: bool,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Sab {
    pub api_key: Secret,
    /// Optional, distinct key for clients that opt their URL submissions into unread cleanup.
    pub unread_api_key: Secret,
    pub categories: Vec<String>,
    /// Category for NZBs submitted without one, or with `*`.
    pub manual_category: String,
}

impl Default for Sab {
    fn default() -> Self {
        Self {
            api_key: Secret::default(),
            unread_api_key: Secret::default(),
            categories: ["audio", "software", "tv", "movies"]
                .map(str::to_owned)
                .into(),
            manual_category: "uncategorized".to_owned(),
        }
    }
}

impl Sab {
    /// Categories offered to download clients: the manual category first.
    pub fn categories(&self) -> impl Iterator<Item = &str> {
        std::iter::once(self.manual_category.as_str())
            .chain(self.categories.iter().map(String::as_str))
            .map(str::trim)
            .filter(|c| !c.is_empty())
    }
}

/// Sign-in choices and admin API secrets; the admin login itself lives in the accounts table.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Auth {
    /// `X-Api-Key` for scripts calling the admin API; separate from the SAB key.
    pub api_key: Secret,
    /// Signs UI session cookies; changing it logs everyone out.
    pub session_key: Secret,
    /// Who must sign in to the web UI and admin API.
    pub mode: AuthMode,
    /// With `mode = local`: the address ranges (CIDR or single addresses) that skip sign-in.
    /// Empty means every loopback, private and link-local address, which in Docker includes
    /// every container on the same bridge network.
    pub local_networks: Vec<String>,
    /// Sign in with the admin username and password. Turning it off takes effect only
    /// while SSO is set up.
    pub local_login: bool,
    /// Single sign-on through one OIDC provider.
    pub oidc: Oidc,
    /// The persistent block list behind the sign-in throttle (#828).
    pub ip_block: IpBlock,
    /// The alert for a sign-in from a new address or browser (#830).
    pub login_alert: LoginAlert,
}

/// Tells the admin when an account signs in from an address or browser it has not used
/// before. The alert is a `login.new_device` notification event; failed sign-ins never
/// raise it (the address block list covers those).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct LoginAlert {
    /// Turns the alert off; devices are then not remembered either.
    pub enabled: bool,
    /// Alert only for an address the account has not used before, not for a new browser
    /// on a known address.
    pub known_ip_only: bool,
    /// Watch the admin account only; off also watches the other accounts.
    pub admins_only: bool,
    /// At most one alert per account in this many seconds (0..=86400; `0` is no limit), so
    /// a scanner with a valid password cannot flood the channels.
    pub min_interval_seconds: u32,
}

impl Default for LoginAlert {
    fn default() -> Self {
        Self {
            enabled: true,
            known_ip_only: false,
            admins_only: true,
            min_interval_seconds: 300,
        }
    }
}

/// Addresses that keep failing to sign in are blocked for a while, across restarts. The
/// sign-in throttle stays the first line; this is the second, slow one (`fail2ban` and
/// `CrowdSec` read the same failures from the log).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct IpBlock {
    /// Turns the block list off; failed sign-ins are still logged.
    pub enabled: bool,
    /// Failed sign-ins from one address within `window_minutes` that block it (1..=10000).
    pub threshold: u32,
    /// The window the failures are counted in, in minutes (1..=10080).
    pub window_minutes: u32,
    /// How long a block lasts, in minutes; `0` blocks until an admin lifts it.
    pub duration_minutes: u32,
}

impl Default for IpBlock {
    fn default() -> Self {
        Self {
            enabled: true,
            threshold: 20,
            window_minutes: 60,
            duration_minutes: 1440,
        }
    }
}

impl Default for Auth {
    fn default() -> Self {
        Self {
            api_key: Secret::default(),
            session_key: Secret::default(),
            mode: AuthMode::default(),
            local_networks: Vec::new(),
            local_login: true,
            oidc: Oidc::default(),
            ip_block: IpBlock::default(),
            login_alert: LoginAlert::default(),
        }
    }
}

impl Auth {
    /// Username and password sign-in is accepted; always while SSO is off.
    #[must_use]
    pub fn password_login(&self) -> bool {
        self.local_login || !self.oidc.enabled()
    }
}

/// SSO through one OIDC provider; on while `issuer` is set.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Oidc {
    /// Issuer URL exactly as the provider publishes it; empty turns SSO off.
    pub issuer: String,
    pub client_id: String,
    pub client_secret: Secret,
    /// Callback registered at the provider. Empty means `network.public_url`, else the
    /// address the browser used, plus `/auth/oidc/callback`.
    pub redirect_uri: String,
    /// Space-separated; `openid` is always requested.
    pub scopes: String,
    /// ID-token claim shown as the username; then `preferred_username`, `email`, `sub`.
    pub username_claim: String,
    /// ID-token claim that decides the role: a string or a list of strings matching
    /// `admin_role` signs in as admin. Empty, or no match, signs in read-only (fail closed).
    pub role_claim: String,
    /// The `role_claim` value that means admin.
    pub admin_role: String,
    /// The `role_claim` value that means a `user` account: it may search, queue and fix
    /// content but not change settings. Empty turns the mapping off. `admin_role` wins when
    /// both match.
    pub user_role: String,
    /// Shown on the sign-in page as "Sign in with <name>"; empty shows `SSO`.
    pub display_name: String,
}

impl Default for Oidc {
    fn default() -> Self {
        Self {
            issuer: String::new(),
            client_id: String::new(),
            client_secret: Secret::default(),
            redirect_uri: String::new(),
            scopes: "openid profile email".to_owned(),
            username_claim: "preferred_username".to_owned(),
            role_claim: String::new(),
            admin_role: String::new(),
            user_role: String::new(),
            display_name: String::new(),
        }
    }
}

impl Oidc {
    #[must_use]
    pub fn enabled(&self) -> bool {
        !self.issuer.is_empty()
    }

    /// The provider name the sign-in page shows.
    #[must_use]
    pub fn display_name(&self) -> &str {
        if self.display_name.is_empty() {
            "SSO"
        } else {
            &self.display_name
        }
    }

    /// Trims the fields; checks them only while SSO is on, so clearing the issuer alone
    /// always turns SSO off.
    pub fn validate(&mut self) -> Result<(), Error> {
        self.issuer = self.issuer.trim().to_owned();
        self.client_id = self.client_id.trim().to_owned();
        self.redirect_uri = self.redirect_uri.trim().to_owned();
        self.username_claim = self.username_claim.trim().to_owned();
        self.role_claim = self.role_claim.trim().to_owned();
        self.admin_role = self.admin_role.trim().to_owned();
        self.user_role = self.user_role.trim().to_owned();
        self.display_name = self
            .display_name
            .split_whitespace()
            .collect::<Vec<_>>()
            .join(" ");
        self.scopes = self.scopes.split_whitespace().collect::<Vec<_>>().join(" ");
        if self.display_name.chars().count() > MAX_DISPLAY_NAME
            || self.display_name.chars().any(char::is_control)
        {
            return Err(invalid(
                "auth.oidc.display_name",
                format!("Display name must be plain text of at most {MAX_DISPLAY_NAME} characters"),
            ));
        }
        if !self.enabled() {
            return Ok(());
        }
        if !issuer_ok(&self.issuer) {
            return Err(invalid(
                "auth.oidc.issuer",
                format!(
                    "Issuer {:?} must be an https:// address without a query (http:// only on this machine)",
                    self.issuer
                ),
            ));
        }
        if self.client_id.is_empty() {
            return Err(invalid(
                "auth.oidc.client_id",
                "SSO needs the client ID from your identity provider".to_owned(),
            ));
        }
        if self.client_secret.0.is_empty() {
            return Err(invalid(
                "auth.oidc.client_secret",
                "SSO needs the client secret from your identity provider".to_owned(),
            ));
        }
        if !self.redirect_uri.is_empty() && !redirect_ok(&self.redirect_uri) {
            return Err(invalid(
                "auth.oidc.redirect_uri",
                format!(
                    "Redirect URI {:?} must be an http:// or https:// address without a fragment",
                    self.redirect_uri
                ),
            ));
        }
        Ok(())
    }
}

/// Fits the sign-in button on a phone screen.
const MAX_DISPLAY_NAME: usize = 40;

/// `https://`, or `http://` to this machine ([`infinidysk_core::url::secure`]), with no
/// query or fragment. The trailing slash stays: discovery compares the issuer exactly.
fn issuer_ok(issuer: &str) -> bool {
    reqwest::Url::parse(issuer).is_ok_and(|u| {
        secure(u.scheme(), u.host_str().unwrap_or_default())
            && u.query().is_none()
            && u.fragment().is_none()
    })
}

fn redirect_ok(uri: &str) -> bool {
    reqwest::Url::parse(uri).is_ok_and(|u| {
        matches!(u.scheme(), "http" | "https") && u.host_str().is_some() && u.fragment().is_none()
    })
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum AuthMode {
    #[default]
    Required,
    /// Clients on loopback, private or link-local addresses skip sign-in; `auth.local_networks`
    /// narrows that to chosen ranges. In Docker every container on the bridge counts as local.
    Local,
    Disabled,
}

/// `WebDAV` login, separate from the UI login.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct WebDav {
    pub user: String,
    pub password: Secret,
    /// Second, read-only login accepted only on the `WebDAV` router: it may browse and
    /// stream but never `PUT`/`DELETE`. Empty user turns it off.
    pub read_only_user: String,
    pub read_only_password: Secret,
    /// Key of the HMAC the two passwords are stored as; made on first start.
    pub hash_key: Secret,
    /// `downloadKey` that `/view` links must carry.
    pub download_key: Secret,
    /// Allow permanent deletes over `WebDAV` and FUSE in categories no Arr uses.
    /// Takes effect after a restart.
    pub client_delete: bool,
    /// Seconds an HTTP response (`WebDAV`, `/view`, play streams) may go unconsumed
    /// before the connection closes and its read leaves the active reads; 0 disables.
    /// Must exceed how long a player may pause reading with a full buffer (mobile and
    /// web players buffer 60-180 s of low-bitrate video). v1
    /// `usenet.streaming-write-timeout-seconds`.
    pub idle_timeout_seconds: u32,
}

impl Default for WebDav {
    fn default() -> Self {
        Self {
            user: "admin".to_owned(),
            password: Secret::default(),
            read_only_user: String::new(),
            read_only_password: Secret::default(),
            hash_key: Secret::default(),
            download_key: Secret::default(),
            client_delete: false,
            idle_timeout_seconds: 300,
        }
    }
}

/// The RC server of an external rclone mount of the `WebDAV` root, told to forget cached
/// directory listings when they change. Applies after a restart.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct RcloneRc {
    pub enabled: bool,
    /// Base URL of the RC server: `https://`, or `http://` on loopback.
    pub url: String,
    /// The mounted VFS as rclone names it (e.g. `library:`); empty when it serves one.
    pub fs: String,
    pub user: String,
    pub password: Secret,
}

impl RcloneRc {
    /// The `vfs/forget` endpoint below [`Self::url`].
    pub fn forget_url(&self) -> Result<reqwest::Url, Error> {
        let bad = || {
            invalid(
                "rclone_rc.url",
                "Enter the RC base URL: HTTPS, or HTTP on loopback, without credentials, \
                 query, or fragment"
                    .to_owned(),
            )
        };
        let mut url = reqwest::Url::parse(&self.url).map_err(|_| bad())?;
        let host = url.host_str().ok_or_else(bad)?;
        if !secure(url.scheme(), host)
            || !url.username().is_empty()
            || url.password().is_some()
            || url.query().is_some()
            || url.fragment().is_some()
        {
            return Err(bad());
        }
        url.path_segments_mut()
            .map_err(|()| bad())?
            .pop_if_empty()
            .push("vfs")
            .push("forget");
        Ok(url)
    }

    fn validate(&mut self) -> Result<(), Error> {
        for field in [&mut self.url, &mut self.fs, &mut self.user] {
            *field = field.trim().to_owned();
        }
        if !self.url.is_empty() {
            self.forget_url()?;
        }
        if !self.enabled {
            return Ok(());
        }
        if self.url.is_empty() {
            self.forget_url()?;
        }
        if self.user.contains(':') {
            return Err(invalid(
                "rclone_rc.user",
                "RC username must not contain a colon".to_owned(),
            ));
        }
        if self.user.is_empty() != self.password.0.is_empty() {
            let path = if self.user.is_empty() {
                "rclone_rc.user"
            } else {
                "rclone_rc.password"
            };
            return Err(invalid(
                path,
                "Enter both an RC username and password, or neither".to_owned(),
            ));
        }
        Ok(())
    }

    /// Scheme, host and port of a parseable RC URL.
    fn origin(url: &str) -> Option<reqwest::Url> {
        let mut url = reqwest::Url::parse(url.trim()).ok()?;
        url.set_path("");
        url.set_query(None);
        url.set_fragment(None);
        Some(url)
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Mount {
    /// Where the tree is mounted, as Sonarr/Radarr see it; completed downloads are reported
    /// under `<dir>/completed-symlinks`.
    pub dir: String,
    /// Serve the built-in FUSE mount at `dir`. Off leaves `dir` to an external mount.
    pub fuse: bool,
    /// Media files on the mount report 1970 dates, matching an rclone mount that used
    /// `--no-modtime`, so media servers that stored those dates do not rescan.
    pub epoch_times: bool,
}

impl Default for Mount {
    fn default() -> Self {
        Self {
            dir: "/mnt/infinidysk".to_owned(),
            fuse: true,
            epoch_times: false,
        }
    }
}

/// Streaming and cache tuning: a preset, plus overrides (`None` takes the preset's value).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Performance {
    pub preset: Preset,
    /// Bytes each open file fetches ahead of the reader.
    pub read_ahead_mb: Option<u32>,
    pub memory_cache_enabled: Option<bool>,
    pub memory_cache_mb: Option<u32>,
    /// Decoded metadata of recently opened files, so reopening skips the refetch.
    pub meta_cache_mb: Option<u32>,
    pub disk_cache_enabled: Option<bool>,
    pub disk_cache_dir: Option<String>,
    pub disk_cache_gb: Option<u32>,
    pub disk_cache_max_age_hours: Option<u32>,
    /// Bytes pinned files may hold in the disk cache; 0 for no separate limit.
    pub pin_cache_gb: Option<u32>,
    pub edge_cache_gb: Option<u32>,
    /// Decoded bytes all open files together may hold in flight.
    pub read_ahead_memory_mb: Option<u32>,
    /// Segments ahead of the reader whose stalled provider reply is raced by a second
    /// request; 0 turns the races off.
    pub read_ahead_hedges: Option<u32>,
    pub fuse_max_readahead_kb: Option<u32>,
    pub fuse_max_background: Option<u16>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum Preset {
    #[default]
    Balanced,
    MaxPlayback,
    LowResources,
}

/// Concrete performance values: a preset with its overrides applied.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, ToSchema)]
pub struct Tuning {
    pub read_ahead_mb: u32,
    pub memory_cache_enabled: bool,
    pub memory_cache_mb: u32,
    pub meta_cache_mb: u32,
    pub disk_cache_enabled: bool,
    pub disk_cache_dir: String,
    pub disk_cache_gb: u32,
    pub disk_cache_max_age_hours: u32,
    pub pin_cache_gb: u32,
    pub edge_cache_gb: u32,
    pub read_ahead_memory_mb: u32,
    pub read_ahead_hedges: u32,
    pub fuse_max_readahead_kb: u32,
    pub fuse_max_background: u16,
}

impl Preset {
    pub const ALL: [Self; 3] = [Self::Balanced, Self::MaxPlayback, Self::LowResources];

    /// Stable name for logs and the memory-budget warning.
    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Balanced => "balanced",
            Self::MaxPlayback => "max_playback",
            Self::LowResources => "low_resources",
        }
    }

    #[must_use]
    pub fn tuning(self) -> Tuning {
        // Read-ahead memory = read-ahead x streams at full depth (10, ~13, 5).
        // Balanced: 256 FUSE requests keep kernel read-ahead on for 16 streams at full speed
        // (upstream #2403) (#353).
        let (
            read_ahead_mb,
            memory_cache_mb,
            meta_cache_mb,
            read_ahead_memory_mb,
            read_ahead_hedges,
            fuse_kb,
            fuse_background,
        ) = match self {
            Self::Balanced => (60, 600, 64, 600, 2, 5000, 256),
            Self::MaxPlayback => (150, 1250, 256, 2000, 3, 10_000, 128),
            Self::LowResources => (20, 150, 32, 100, 1, 1250, 32),
        };
        Tuning {
            read_ahead_mb,
            memory_cache_enabled: true,
            memory_cache_mb,
            meta_cache_mb,
            disk_cache_enabled: false,
            disk_cache_dir: DEFAULT_CACHE_DIR.to_owned(),
            disk_cache_gb: 25,
            disk_cache_max_age_hours: 168,
            pin_cache_gb: 0,
            edge_cache_gb: 0,
            read_ahead_memory_mb,
            read_ahead_hedges,
            fuse_max_readahead_kb: fuse_kb,
            fuse_max_background: fuse_background,
        }
    }
}

impl Performance {
    #[must_use]
    pub fn effective(&self) -> Tuning {
        let base = self.preset.tuning();
        Tuning {
            read_ahead_mb: self.read_ahead_mb.unwrap_or(base.read_ahead_mb),
            memory_cache_enabled: self
                .memory_cache_enabled
                .unwrap_or(base.memory_cache_enabled),
            memory_cache_mb: self.memory_cache_mb.unwrap_or(base.memory_cache_mb),
            meta_cache_mb: self.meta_cache_mb.unwrap_or(base.meta_cache_mb),
            disk_cache_enabled: self.disk_cache_enabled.unwrap_or(base.disk_cache_enabled),
            disk_cache_dir: self.disk_cache_dir.clone().unwrap_or(base.disk_cache_dir),
            disk_cache_gb: self.disk_cache_gb.unwrap_or(base.disk_cache_gb),
            disk_cache_max_age_hours: self
                .disk_cache_max_age_hours
                .unwrap_or(base.disk_cache_max_age_hours),
            pin_cache_gb: self.pin_cache_gb.unwrap_or(base.pin_cache_gb),
            edge_cache_gb: self.edge_cache_gb.unwrap_or(base.edge_cache_gb),
            read_ahead_memory_mb: self
                .read_ahead_memory_mb
                .unwrap_or(base.read_ahead_memory_mb),
            read_ahead_hedges: self.read_ahead_hedges.unwrap_or(base.read_ahead_hedges),
            fuse_max_readahead_kb: self
                .fuse_max_readahead_kb
                .unwrap_or(base.fuse_max_readahead_kb),
            fuse_max_background: self.fuse_max_background.unwrap_or(base.fuse_max_background),
        }
    }

    fn reset_invalid(&mut self) {
        let p = self.preset.tuning();
        reset_override(
            "performance.read_ahead_mb",
            &mut self.read_ahead_mb,
            &READ_AHEAD_MB,
            p.read_ahead_mb,
        );
        reset_override(
            "performance.memory_cache_mb",
            &mut self.memory_cache_mb,
            &MEMORY_CACHE_MB,
            p.memory_cache_mb,
        );
        reset_override(
            "performance.meta_cache_mb",
            &mut self.meta_cache_mb,
            &META_CACHE_MB,
            p.meta_cache_mb,
        );
        reset_override(
            "performance.disk_cache_gb",
            &mut self.disk_cache_gb,
            &DISK_CACHE_GB,
            p.disk_cache_gb,
        );
        reset_override(
            "performance.disk_cache_max_age_hours",
            &mut self.disk_cache_max_age_hours,
            &DISK_CACHE_MAX_AGE_HOURS,
            p.disk_cache_max_age_hours,
        );
        reset_override(
            "performance.pin_cache_gb",
            &mut self.pin_cache_gb,
            &PIN_CACHE_GB,
            p.pin_cache_gb,
        );
        reset_override(
            "performance.edge_cache_gb",
            &mut self.edge_cache_gb,
            &EDGE_CACHE_GB,
            p.edge_cache_gb,
        );
        reset_override(
            "performance.read_ahead_memory_mb",
            &mut self.read_ahead_memory_mb,
            &READ_AHEAD_MEMORY_MB,
            p.read_ahead_memory_mb,
        );
        reset_override(
            "performance.read_ahead_hedges",
            &mut self.read_ahead_hedges,
            &infinidysk_stream::READ_AHEAD_HEDGES_RANGE,
            p.read_ahead_hedges,
        );
        reset_override(
            "performance.fuse_max_readahead_kb",
            &mut self.fuse_max_readahead_kb,
            &FUSE_MAX_READAHEAD_KB,
            p.fuse_max_readahead_kb,
        );
        reset_override(
            "performance.fuse_max_background",
            &mut self.fuse_max_background,
            &FUSE_MAX_BACKGROUND,
            p.fuse_max_background,
        );
    }

    fn validate(&self, mount_dir: &str, default_cache_dir: &str) -> Result<(), Error> {
        let t = self.effective();
        check(
            "performance.read_ahead_mb",
            "Read-ahead",
            t.read_ahead_mb,
            &READ_AHEAD_MB,
        )?;
        check(
            "performance.memory_cache_mb",
            "Memory cache size",
            t.memory_cache_mb,
            &MEMORY_CACHE_MB,
        )?;
        check(
            "performance.meta_cache_mb",
            "Metadata cache size",
            t.meta_cache_mb,
            &META_CACHE_MB,
        )?;
        check(
            "performance.disk_cache_gb",
            "Disk cache size",
            t.disk_cache_gb,
            &DISK_CACHE_GB,
        )?;
        check(
            "performance.disk_cache_max_age_hours",
            "Disk cache max age",
            t.disk_cache_max_age_hours,
            &DISK_CACHE_MAX_AGE_HOURS,
        )?;
        check(
            "performance.pin_cache_gb",
            "Pinned cache size",
            t.pin_cache_gb,
            &PIN_CACHE_GB,
        )?;
        check(
            "performance.edge_cache_gb",
            "Edge cache size",
            t.edge_cache_gb,
            &EDGE_CACHE_GB,
        )?;
        if t.edge_cache_gb > t.disk_cache_gb {
            return Err(invalid(
                "performance.edge_cache_gb",
                "Edge cache size is part of the disk cache and cannot exceed it".to_owned(),
            ));
        }
        check(
            "performance.read_ahead_memory_mb",
            "Read-ahead memory",
            t.read_ahead_memory_mb,
            &READ_AHEAD_MEMORY_MB,
        )?;
        check(
            "performance.read_ahead_hedges",
            "Read-ahead races",
            t.read_ahead_hedges,
            &infinidysk_stream::READ_AHEAD_HEDGES_RANGE,
        )?;
        check(
            "performance.fuse_max_readahead_kb",
            "FUSE max readahead",
            t.fuse_max_readahead_kb,
            &FUSE_MAX_READAHEAD_KB,
        )?;
        check(
            "performance.fuse_max_background",
            "FUSE max background",
            t.fuse_max_background,
            &FUSE_MAX_BACKGROUND,
        )?;
        let cache_dir = self.disk_cache_dir.as_deref().unwrap_or(default_cache_dir);
        let dir = std::path::Path::new(cache_dir);
        if !dir.is_absolute() {
            return Err(invalid(
                "performance.disk_cache_dir",
                format!("Disk cache dir {cache_dir:?} must be an absolute path"),
            ));
        }
        if dir.starts_with(mount_dir) {
            return Err(invalid(
                "performance.disk_cache_dir",
                format!("Disk cache dir {cache_dir:?} must be outside the mount dir"),
            ));
        }
        Ok(())
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(default)]
pub struct Provider {
    /// Stable across edits, so masked secrets can be matched back.
    pub id: Uuid,
    pub name: String,
    /// Catalog profile id. When set, `port` and `backbone` come from the profile server
    /// named by `hostname` (its first server when empty).
    pub profile: Option<String>,
    pub hostname: String,
    pub port: u16,
    pub tls: bool,
    pub username: String,
    pub password: Secret,
    pub max_connections: u16,
    /// BODY requests in flight per connection, `1..=16`; Auto-Tune Pipeline sets it.
    pub pipeline_depth: u8,
    /// Same number = one pool; higher numbers are asked only after lower ones miss.
    pub priority: u32,
    /// Catalog backbone id; a custom provider without one is its own group.
    pub backbone: Option<String>,
    /// Download cap; once used up, requests go to other providers until it resets.
    pub quota: Option<Quota>,
    pub enabled: bool,
    /// When the subscription ends (`YYYY-MM-DD`), for a reminder before it does.
    #[schema(value_type = Option<String>, format = Date)]
    pub expires_on: Option<jiff::civil::Date>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct Quota {
    /// Decimal gigabytes (10^9 bytes), as providers sell them.
    pub gb: u32,
    pub period: QuotaPeriod,
    /// Monthly: the day of the month usage resets, `1..=31`, at 00:00 UTC; shorter
    /// months reset on their last day.
    #[serde(default = "first_day")]
    pub reset_day: u8,
}

const fn first_day() -> u8 {
    1
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum QuotaPeriod {
    Monthly,
    /// A prepaid block: resets only by hand.
    Block,
}

impl Default for Provider {
    fn default() -> Self {
        Self {
            id: Uuid::now_v7(),
            name: String::new(),
            profile: None,
            hostname: String::new(),
            port: 563,
            tls: true,
            username: String::new(),
            password: Secret::default(),
            max_connections: 10,
            pipeline_depth: 4,
            priority: 0,
            backbone: None,
            quota: None,
            enabled: true,
            expires_on: None,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
pub struct ArrInstance {
    #[serde(default = "Uuid::now_v7")]
    pub id: Uuid,
    pub name: String,
    pub profile: ArrProfile,
    pub url: String,
    pub api_key: Secret,
    #[serde(default = "enabled")]
    pub enabled: bool,
}

const fn enabled() -> bool {
    true
}

/// Arr-specific behavior hangs off this, so new Arr types are additive.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "lowercase")]
pub enum ArrProfile {
    Sonarr,
    Radarr,
    Lidarr,
    Chaptarr,
    Whisparr,
    Sportarr,
    HolyArrs,
}

impl Settings {
    /// The hosts an NZB fetch may use while `network.fetch_allowlist_enabled` is on: the
    /// manual `network.fetch_allow_hosts` entries plus the host of every enabled indexer,
    /// lowercased and deduped. Indexer hosts are computed live, so disabling an indexer
    /// takes its host off the allowlist at once.
    #[must_use]
    pub fn effective_fetch_allow_hosts(&self) -> Vec<String> {
        let mut hosts: Vec<String> = Vec::new();
        let entries = self
            .indexers
            .enabled_hosts()
            .into_iter()
            .chain(self.network.fetch_allow_hosts.iter().cloned());
        for host in entries {
            let host = host.to_ascii_lowercase();
            if !host.is_empty() && !hosts.contains(&host) {
                hosts.push(host);
            }
        }
        hosts
    }

    /// A copy safe to return from the API or log: every non-empty secret is [`MASK`].
    #[must_use]
    pub fn masked(&self) -> Self {
        let mut out = self.clone();
        out.sab.unread_api_key = out.sab.unread_api_key.masked();
        out.sab.api_key = out.sab.api_key.masked();
        out.auth.api_key = out.auth.api_key.masked();
        out.auth.session_key = out.auth.session_key.masked();
        out.auth.oidc.client_secret = out.auth.oidc.client_secret.masked();
        out.webdav.password = out.webdav.password.masked();
        out.webdav.read_only_password = out.webdav.read_only_password.masked();
        out.webdav.hash_key = out.webdav.hash_key.masked();
        out.webdav.download_key = out.webdav.download_key.masked();
        out.rclone_rc.password = out.rclone_rc.password.masked();
        out.imports.strm_key = out.imports.strm_key.masked();
        out.maintenance.backup.passphrase = out.maintenance.backup.passphrase.masked();
        out.maintenance.backup.remote.s3.secret_key =
            out.maintenance.backup.remote.s3.secret_key.masked();
        out.maintenance.backup.remote.webdav.password =
            out.maintenance.backup.remote.webdav.password.masked();
        out.par2_bucket.mask();
        out.prowlarr.api_key = out.prowlarr.api_key.masked();
        out.sab_fallback.api_key = out.sab_fallback.api_key.masked();
        for p in &mut out.providers {
            p.password = p.password.masked();
        }
        // An Easynews password is a login like a provider's; indexer keys stay readable.
        for x in &mut out.indexers.indexers {
            if x.account().is_some() && !x.api_key.is_empty() {
                MASK.clone_into(&mut x.api_key);
            }
        }
        for a in &mut out.arr_instances {
            a.api_key = a.api_key.masked();
        }
        for w in &mut out.notifications.webhooks {
            if let Some(secret) = &mut w.secret {
                *secret = secret.masked();
            }
            w.url = w.masked_url();
            w.recipient = w.masked_recipient();
        }
        for m in &mut out.notifications.media_servers {
            m.token = m.token.masked();
        }
        for f in &mut out.feeds {
            f.url = f.url.masked();
        }
        out.search.tmdb_api_key = out.search.tmdb_api_key.masked();
        out.addon.trakt_client_secret = out.addon.trakt_client_secret.masked();
        out.search.availability_api_key = out.search.availability_api_key.masked();
        for w in &mut out.watchlists {
            w.trakt_client_secret = w.trakt_client_secret.masked();
            w.mdblist_api_key = w.mdblist_api_key.masked();
            w.seerr_api_key = w.seerr_api_key.masked();
            w.hook_token = w.hook_token.masked();
        }
        out
    }

    /// Every secret value in these settings, found by what [`Self::masked`] hides, so a
    /// field cannot be masked in the API and still missed by the support pack's redaction.
    #[must_use]
    pub fn secrets(&self) -> Vec<String> {
        fn walk(plain: &Value, masked: &Value, out: &mut Vec<String>) {
            match (plain, masked) {
                (Value::Object(a), Value::Object(b)) => {
                    for (key, a) in a {
                        if let Some(b) = b.get(key) {
                            walk(a, b, out);
                        }
                    }
                }
                (Value::Array(a), Value::Array(b)) => {
                    for (a, b) in a.iter().zip(b) {
                        walk(a, b, out);
                    }
                }
                (Value::String(a), Value::String(b)) if a != b && b == MASK => {
                    out.push(a.clone());
                }
                _ => {}
            }
        }
        let (Ok(plain), Ok(masked)) = (
            serde_json::to_value(self),
            serde_json::to_value(self.masked()),
        ) else {
            return Vec::new();
        };
        let mut out = Vec::new();
        walk(&plain, &masked, &mut out);
        out
    }

    /// Replaces the plain `WebDAV` passwords with their HMAC under the install key, which
    /// is made first when missing. `keep_plain` names the passwords an env variable sets:
    /// those stay as given, because the env is where they live. Returns whether it changed
    /// anything.
    fn hash_webdav_passwords(&mut self, keep_plain: [bool; 2]) -> bool {
        let dav = &mut self.webdav;
        let plain = |secret: &Secret, keep: bool| {
            !keep
                && !secret.0.is_empty()
                && secret.0 != MASK
                && !infinidysk_core::password::is_hashed(&secret.0)
        };
        let todo = [
            plain(&dav.password, keep_plain[0]),
            plain(&dav.read_only_password, keep_plain[1]),
        ];
        if !todo.contains(&true) {
            return false;
        }
        if dav.hash_key.0.is_empty() {
            dav.hash_key.0 = Uuid::new_v4().simple().to_string();
        }
        for (secret, todo) in [&mut dav.password, &mut dav.read_only_password]
            .into_iter()
            .zip(todo)
        {
            if todo {
                secret.0 = infinidysk_core::password::hash_password(&dav.hash_key.0, &secret.0);
            }
        }
        true
    }

    /// Replaces [`MASK`] placeholders with the secrets in `current`.
    fn restore_secrets(&mut self, current: &Self) {
        self.sab.unread_api_key.restore(&current.sab.unread_api_key);
        self.sab.api_key.restore(&current.sab.api_key);
        self.auth.api_key.restore(&current.auth.api_key);
        self.auth.session_key.restore(&current.auth.session_key);
        self.auth
            .oidc
            .client_secret
            .restore(&current.auth.oidc.client_secret);
        self.webdav.password.restore(&current.webdav.password);
        self.webdav
            .read_only_password
            .restore(&current.webdav.read_only_password);
        // The key belongs to the server: another value would invalidate every stored hash.
        if !current.webdav.hash_key.0.is_empty() {
            self.webdav.hash_key.clone_from(&current.webdav.hash_key);
        }
        self.webdav
            .download_key
            .restore(&current.webdav.download_key);
        self.rclone_rc.password.restore(&current.rclone_rc.password);
        self.imports.strm_key.restore(&current.imports.strm_key);
        self.maintenance
            .backup
            .passphrase
            .restore(&current.maintenance.backup.passphrase);
        self.maintenance
            .backup
            .remote
            .s3
            .secret_key
            .restore(&current.maintenance.backup.remote.s3.secret_key);
        self.maintenance
            .backup
            .remote
            .webdav
            .password
            .restore(&current.maintenance.backup.remote.webdav.password);
        self.par2_bucket.restore(&current.par2_bucket);
        self.prowlarr.api_key.restore(&current.prowlarr.api_key);
        self.sab_fallback
            .api_key
            .restore(&current.sab_fallback.api_key);
        for f in &mut self.feeds {
            if let Some(c) = current
                .feeds
                .iter()
                .find(|c| !f.id.is_empty() && c.id == f.id)
            {
                f.url.restore(&c.url);
            }
        }
        self.search
            .tmdb_api_key
            .restore(&current.search.tmdb_api_key);
        self.addon
            .trakt_client_secret
            .restore(&current.addon.trakt_client_secret);
        self.search
            .availability_api_key
            .restore(&current.search.availability_api_key);
        for w in &mut self.watchlists {
            if let Some(c) = current
                .watchlists
                .iter()
                .find(|c| !w.id.is_empty() && c.id == w.id)
            {
                w.trakt_client_secret.restore(&c.trakt_client_secret);
                w.mdblist_api_key.restore(&c.mdblist_api_key);
                w.seerr_api_key.restore(&c.seerr_api_key);
                w.hook_token.restore(&c.hook_token);
            }
        }
        // Only for the same login at the same address, so it cannot be sent elsewhere.
        for x in &mut self.indexers.indexers {
            if x.api_key == MASK
                && let Some(c) =
                    current.indexers.indexers.iter().find(|c| {
                        c.account().is_some() && c.url == x.url && c.account() == x.account()
                    })
            {
                x.api_key.clone_from(&c.api_key);
            }
        }
        for p in &mut self.providers {
            if let Some(c) = current.providers.iter().find(|c| c.id == p.id) {
                p.password.restore(&c.password);
            }
        }
        for a in &mut self.arr_instances {
            if let Some(c) = current.arr_instances.iter().find(|c| c.id == a.id) {
                a.api_key.restore(&c.api_key);
            }
        }
        for w in &mut self.notifications.webhooks {
            if let Some(c) = current.notifications.webhooks.iter().find(|c| c.id == w.id)
                && c.format == w.format
                && c.format.url_is_secret()
                && w.url == c.masked_url()
            {
                w.url.clone_from(&c.url);
            }
            if let Some(c) = current.notifications.webhooks.iter().find(|c| c.id == w.id)
                && c.format == w.format
                && c.format.recipient_is_secret()
                && w.recipient == c.masked_recipient()
            {
                w.recipient.clone_from(&c.recipient);
            }
            if let (Some(secret), Some(c)) = (
                &mut w.secret,
                current.notifications.webhooks.iter().find(|c| c.id == w.id),
            ) && c.format == w.format
                && let Some(current) = &c.secret
            {
                secret.restore(current);
            }
        }
        for m in &mut self.notifications.media_servers {
            if let Some(c) = current
                .notifications
                .media_servers
                .iter()
                .find(|c| c.id == m.id)
            {
                m.token.restore(&c.token);
            }
        }
    }

    /// On load: resets out-of-range numbers and a blank manual category to their defaults,
    /// so a value an older build or a hand edit stored does not stop startup.
    fn reset_invalid(&mut self) {
        let d = Self::default();
        reset(
            "health.check_percent",
            &mut self.health.check_percent,
            &CHECK_PERCENT,
            d.health.check_percent,
        );
        reset(
            "health.import_check_percent",
            &mut self.health.import_check_percent,
            &CHECK_PERCENT,
            d.health.import_check_percent,
        );
        reset(
            "queue.concurrency",
            &mut self.queue.concurrency,
            &QUEUE_CONCURRENCY,
            d.queue.concurrency,
        );
        reset(
            "queue.nzb_retention_days",
            &mut self.queue.nzb_retention_days,
            &NZB_RETENTION_DAYS,
            d.queue.nzb_retention_days,
        );
        // `None` (keep forever) has no range; only a bounded value can be out of it.
        if let Some(days) = self.queue.history_retention_days
            && !HISTORY_RETENTION_DAYS.contains(&days)
        {
            let default = format!("{:?}", d.queue.history_retention_days);
            reset_warning("queue.history_retention_days", &days, &default);
            self.queue.history_retention_days = d.queue.history_retention_days;
        }
        reset(
            "repair.readahead_window_seconds",
            &mut self.repair.readahead_window_seconds,
            &infinidysk_stream::readahead::WINDOW_SECONDS_RANGE,
            d.repair.readahead_window_seconds,
        );
        if self.sab.manual_category.trim().is_empty() {
            reset_warning(
                "sab.manual_category",
                &format!("{:?}", self.sab.manual_category),
                &d.sab.manual_category,
            );
            self.sab.manual_category = d.sab.manual_category;
        }
        if self.maintenance.window.minutes().is_none() {
            let w = &self.maintenance.window;
            reset_warning(
                "maintenance.window",
                &format!("{}-{}", w.start, w.end),
                &format!(
                    "{}-{}",
                    d.maintenance.window.start, d.maintenance.window.end
                ),
            );
            self.maintenance.window = d.maintenance.window;
        }
        if self.maintenance.insufficient_budget() {
            reset_warning(
                "maintenance.recovery_download_mb",
                &self.maintenance.recovery_download_mb,
                &0,
            );
            self.maintenance.recovery_download_mb = 0;
        }
        reset(
            "maintenance.backup.keep",
            &mut self.maintenance.backup.keep,
            &BACKUP_KEEP,
            d.maintenance.backup.keep,
        );
        reset(
            "maintenance.unread_days",
            &mut self.maintenance.unread_days,
            &UNREAD_DAYS,
            d.maintenance.unread_days,
        );
        self.performance.reset_invalid();
        if let Some(limit) = self.network.download_limit_mb_per_s
            && !DOWNLOAD_LIMIT_MB_PER_S.contains(&limit)
        {
            reset_warning("network.download_limit_mb_per_s", &limit, &"no limit");
            self.network.download_limit_mb_per_s = None;
        }
        if let Some(cap) = self.network.max_connections
            && !MAX_CONNECTIONS.contains(&cap)
        {
            reset_warning("network.max_connections", &cap, &"no cap");
            self.network.max_connections = None;
        }
        let pd = Provider::default();
        for p in &mut self.providers {
            let f = format!("providers[{}].", p.label());
            reset(
                &format!("{f}max_connections"),
                &mut p.max_connections,
                &MAX_CONNECTIONS,
                pd.max_connections,
            );
            reset(
                &format!("{f}pipeline_depth"),
                &mut p.pipeline_depth,
                &PIPELINE_DEPTH,
                pd.pipeline_depth,
            );
            reset(&format!("{f}port"), &mut p.port, &PORT, pd.port);
            if let Some(q) = p.quota
                && !QUOTA_GB.contains(&q.gb)
            {
                reset_warning(&format!("{f}quota.gb"), &q.gb, &"no quota");
                p.quota = None;
            }
            if let Some(q) = &mut p.quota {
                reset(
                    &format!("{f}quota.reset_day"),
                    &mut q.reset_day,
                    &RESET_DAY,
                    first_day(),
                );
            }
        }
    }

    /// Checks every field and fills the provider fields that come from the catalog.
    pub fn validate(&mut self) -> Result<(), Error> {
        self.validate_in(DEFAULT_CACHE_DIR)
    }

    /// [`Self::validate`], with the disk cache in `default_cache_dir` when none is saved.
    pub fn validate_in(&mut self, default_cache_dir: &str) -> Result<(), Error> {
        for holy in self
            .arr_instances
            .iter()
            .filter(|a| a.enabled && a.profile == ArrProfile::HolyArrs)
        {
            if self.imports.strategy.library_form() != ImportStrategy::Symlinks
                || self.imports.library_dirs.is_empty()
            {
                return Err(invalid(
                    "arr_instances",
                    "HolyArrs requires symlink imports and a mapped library folder".into(),
                ));
            }
            if self
                .arr_instances
                .iter()
                .any(|a| a.enabled && a.id != holy.id && a.same_endpoint(holy))
            {
                return Err(invalid(
                    "arr_instances",
                    "Only one enabled entry can use each HolyArrs endpoint".into(),
                ));
            }
        }
        if !self.mount.dir.starts_with('/') {
            return Err(invalid(
                "mount.dir",
                format!("Mount dir {:?} must be an absolute path", self.mount.dir),
            ));
        }
        // A mount over the config folder would hide its files once it mounts.
        if let Some(config_dir) = std::path::Path::new(default_cache_dir).parent()
            && config_dir.starts_with(&self.mount.dir)
        {
            return Err(invalid(
                "mount.dir",
                format!(
                    "Mount dir {:?} must not contain the config folder {}",
                    self.mount.dir,
                    config_dir.display()
                ),
            ));
        }
        if self.search.availability_read || self.search.availability_report {
            let url = reqwest::Url::parse(self.search.availability_url.trim()).ok();
            if !url.is_some_and(|u| matches!(u.scheme(), "http" | "https") && u.has_host()) {
                return Err(invalid(
                    "search.availability_url",
                    "Enter the service's http(s) address".to_owned(),
                ));
            }
        }
        if (self.search.availability_read || self.search.availability_report)
            && self.search.availability_api_key.0.trim().is_empty()
        {
            return Err(invalid(
                "search.availability_api_key",
                "The service needs your key".to_owned(),
            ));
        }
        if self.webdav.user.trim().is_empty() {
            return Err(invalid(
                "webdav.user",
                "WebDAV user must not be empty".to_owned(),
            ));
        }
        if !self.webdav.read_only_user.trim().is_empty() {
            if self.webdav.read_only_password.0.is_empty() {
                return Err(invalid(
                    "webdav.read_only_password",
                    "The read-only WebDAV user needs a password".to_owned(),
                ));
            }
            if self.webdav.read_only_user.trim() == self.webdav.user.trim() {
                return Err(invalid(
                    "webdav.read_only_user",
                    "The read-only WebDAV user must differ from the admin WebDAV user".to_owned(),
                ));
            }
        }
        check(
            "webdav.idle_timeout_seconds",
            "Idle timeout seconds",
            self.webdav.idle_timeout_seconds,
            &WEBDAV_IDLE_TIMEOUT_SECONDS,
        )?;
        self.rclone_rc.validate()?;
        if self
            .indexers
            .indexers
            .iter()
            .any(|x| x.account().is_some() && x.api_key == MASK)
        {
            return Err(invalid(
                "indexers.indexers",
                "Enter the Easynews password again for a new address or login".to_owned(),
            ));
        }
        if self.sab.manual_category.trim().is_empty() {
            return Err(invalid(
                "sab.manual_category",
                "Default category must not be empty".to_owned(),
            ));
        }
        // The SAB API would treat the shared key as the regular one and record no consent.
        if !self.sab.unread_api_key.0.is_empty() && self.sab.unread_api_key == self.sab.api_key {
            return Err(invalid(
                "sab.unread_api_key",
                "Unread cleanup key must differ from the API key".to_owned(),
            ));
        }
        self.sab_fallback.validate(&self.sab)?;
        validate_feeds(&mut self.feeds, &self.sab)?;
        validate_watchlists(&mut self.watchlists, &self.sab, &self.profiles)?;
        for profile in &self.profiles.profiles {
            use infinidysk_search::labels;
            labels::check(&profile.stream_name_template, labels::MAX_NAME_TEMPLATE)
                .and_then(|()| {
                    labels::check(
                        &profile.stream_description_template,
                        labels::MAX_DESCRIPTION_TEMPLATE,
                    )
                })
                .and_then(|()| profile.rules.check())
                .map_err(|why| {
                    invalid(
                        "profiles.profiles",
                        format!("Search profile {:?}: {why}", profile.name),
                    )
                })?;
        }
        check(
            "health.check_percent",
            "Check percent",
            self.health.check_percent,
            &CHECK_PERCENT,
        )?;
        check(
            "health.import_check_percent",
            "Import check percent",
            self.health.import_check_percent,
            &CHECK_PERCENT,
        )?;
        check(
            "queue.concurrency",
            "Concurrency",
            self.queue.concurrency,
            &QUEUE_CONCURRENCY,
        )?;
        check(
            "queue.nzb_retention_days",
            "NZB retention days",
            self.queue.nzb_retention_days,
            &NZB_RETENTION_DAYS,
        )?;
        if let Some(days) = self.queue.history_retention_days {
            check(
                "queue.history_retention_days",
                "History retention days",
                days,
                &HISTORY_RETENTION_DAYS,
            )?;
        }
        self.queue.extra_blocklist = self
            .queue
            .extra_blocklist
            .iter()
            .map(|g| g.trim().to_owned())
            .filter(|g| !g.is_empty())
            .collect();
        self.performance
            .validate(&self.mount.dir, default_cache_dir)?;
        if self.maintenance.window.minutes().is_none() {
            return Err(invalid(
                "maintenance.window",
                "The window needs a start and a different end, each HH:MM".to_owned(),
            ));
        }
        self.maintenance.scheduled.sort_unstable();
        self.maintenance.scheduled.dedup();
        if self.maintenance.insufficient_budget() {
            return Err(invalid(
                "maintenance.recovery_download_mb",
                format!(
                    "Set a budget of at least {MIN_RECOVERY_MB} MB or use 0 to turn off downloads."
                ),
            ));
        }
        check(
            "maintenance.backup.keep",
            "Copies to keep",
            self.maintenance.backup.keep,
            &BACKUP_KEEP,
        )?;
        let backup_dir = self.maintenance.backup.dir.trim();
        if !backup_dir.is_empty() {
            if !backup_dir.starts_with('/') {
                return Err(invalid(
                    "maintenance.backup.dir",
                    format!("Backup folder {backup_dir:?} must be an absolute path"),
                ));
            }
            if std::path::Path::new(backup_dir).starts_with(&self.mount.dir) {
                return Err(invalid(
                    "maintenance.backup.dir",
                    format!("Backup folder {backup_dir:?} must be outside the mount"),
                ));
            }
        }
        self.maintenance.backup.dir = backup_dir.to_owned();
        self.maintenance.backup.validate()?;
        self.par2_bucket.check_values()?;
        self.par2_bucket.validate()?;
        check(
            "maintenance.unread_days",
            "Unread for (days)",
            self.maintenance.unread_days,
            &UNREAD_DAYS,
        )?;
        // Each entry is one literal folder name: checked before duplicates go, never split.
        for (index, name) in self.maintenance.unread_categories.iter_mut().enumerate() {
            let trimmed = name.trim();
            if trimmed.is_empty() {
                return Err(invalid(
                    "maintenance.unread_categories",
                    format!("Category {} must not be empty", index + 1),
                ));
            }
            *name = trimmed.to_owned();
        }
        let mut seen = std::collections::HashSet::new();
        self.maintenance
            .unread_categories
            .retain(|name| seen.insert(name.to_lowercase()));
        let strm_dir = self.imports.strm_dir.trim();
        if !strm_dir.starts_with('/') {
            return Err(invalid(
                "imports.strm_dir",
                format!("STRM directory {strm_dir:?} must be an absolute path"),
            ));
        }
        self.imports.strm_dir = strm_dir.to_owned();
        self.imports.check_modes()?;
        self.imports
            .library_dirs
            .retain(|d| !d.path.trim().is_empty());
        for dir in &mut self.imports.library_dirs {
            for path in [&mut dir.path, &mut dir.arr_path] {
                let trimmed = path.trim();
                if !trimmed.is_empty() && !trimmed.starts_with('/') {
                    return Err(invalid(
                        "imports.library_dirs",
                        format!("Library folder {trimmed:?} must be an absolute path"),
                    ));
                }
                *path = if trimmed == "/" {
                    trimmed.to_owned()
                } else {
                    trimmed.trim_end_matches('/').to_owned()
                };
            }
        }
        let inside = |a: &str, b: &str| std::path::Path::new(a).starts_with(b);
        // The mount and the STRM directory may sit inside a library folder (one `/data`
        // for everything); library walks skip them.
        for (i, dir) in self.imports.library_dirs.iter().enumerate() {
            let path = dir.path.as_str();
            let clash = [
                (self.mount.dir.as_str(), "is inside the mount"),
                (
                    self.imports.strm_dir.as_str(),
                    "is inside the completed STRM directory",
                ),
            ]
            .into_iter()
            .find(|(other, _)| inside(path, other))
            .map(|(_, what)| what)
            .or_else(|| {
                self.imports
                    .library_dirs
                    .iter()
                    .enumerate()
                    .any(|(j, o)| i != j && (inside(path, &o.path) || inside(&o.path, path)))
                    .then_some("overlaps another library folder")
            });
            if let Some(what) = clash {
                return Err(invalid(
                    "imports.library_dirs",
                    format!("Library folder {path:?} {what}"),
                ));
            }
        }
        self.network
            .trusted_proxies
            .retain(|p| !p.trim().is_empty());
        for proxy in &mut self.network.trusted_proxies {
            if infinidysk_core::proxy::parse_proxy(proxy).is_none() {
                return Err(invalid(
                    "network.trusted_proxies",
                    format!("Trusted proxy {proxy:?} is not an IP address or CIDR range"),
                ));
            }
            *proxy = proxy.trim().to_owned();
        }
        for (path, value, max) in [
            (
                "auth.ip_block.threshold",
                self.auth.ip_block.threshold,
                10_000,
            ),
            (
                "auth.ip_block.window_minutes",
                self.auth.ip_block.window_minutes,
                10_080,
            ),
        ] {
            if !(1..=max).contains(&value) {
                return Err(invalid(path, format!("Must be between 1 and {max}")));
            }
        }
        if self.auth.ip_block.duration_minutes > 5_256_000 {
            return Err(invalid(
                "auth.ip_block.duration_minutes",
                "Must be at most 5256000 (ten years); 0 blocks until an admin lifts it".to_owned(),
            ));
        }
        if self.auth.login_alert.min_interval_seconds > 86_400 {
            return Err(invalid(
                "auth.login_alert.min_interval_seconds",
                "Must be at most 86400 (one day); 0 sends every alert".to_owned(),
            ));
        }
        self.auth.local_networks.retain(|n| !n.trim().is_empty());
        for net in &mut self.auth.local_networks {
            if infinidysk_core::proxy::parse_proxy(net).is_none() {
                return Err(invalid(
                    "auth.local_networks",
                    format!("Local network {net:?} is not an IP address or CIDR range"),
                ));
            }
            *net = net.trim().to_owned();
        }
        self.network
            .fetch_allow_hosts
            .retain(|h| !h.trim().is_empty());
        for host in &mut self.network.fetch_allow_hosts {
            let typed = host.trim();
            *host = bare_host(typed).ok_or_else(|| {
                invalid(
                    "network.fetch_allow_hosts",
                    format!("Fetch allowlist entry {typed:?} is not a host name"),
                )
            })?;
        }
        let url = self.network.public_url.trim().trim_end_matches('/');
        let host = url
            .strip_prefix("https://")
            .or_else(|| url.strip_prefix("http://"));
        if !url.is_empty()
            && host.is_none_or(|h| {
                h.is_empty()
                    || h.starts_with('/')
                    || h.contains(|c: char| c.is_whitespace() || c == '?' || c == '#')
            })
        {
            return Err(invalid(
                "network.public_url",
                format!(
                    "Public URL {url:?} must be an http:// or https:// address without a query"
                ),
            ));
        }
        self.network.public_url = url.to_owned();
        self.network.url_base = self.network.url_base.trim().to_owned();
        if self.network.url_base.is_empty() {
            "/".clone_into(&mut self.network.url_base);
        }
        infinidysk_core::url::check_base(&self.network.url_base)
            .map_err(|rule| invalid("network.url_base", rule.to_owned()))?;
        self.tls.cert_file = self.tls.cert_file.trim().to_owned();
        self.tls.key_file = self.tls.key_file.trim().to_owned();
        if self.tls.cert_file.is_empty() != self.tls.key_file.is_empty() {
            return Err(invalid(
                "tls.cert_file",
                "Set both the certificate file and the key file, or neither to use the generated \
                 certificate"
                    .to_owned(),
            ));
        }
        if self.tls.https_port == 0 {
            return Err(invalid(
                "tls.https_port",
                "The HTTPS port must be between 1 and 65535".to_owned(),
            ));
        }
        self.tls.names.retain(|n| !n.trim().is_empty());
        for name in &mut self.tls.names {
            let typed = name.trim();
            *name = bare_host(typed).ok_or_else(|| {
                invalid(
                    "tls.names",
                    format!("Certificate name {typed:?} is not a host name or address"),
                )
            })?;
        }
        self.tls.names.sort();
        self.tls.names.dedup();
        let nntp = &self.nntp_listener;
        if nntp.port == 0 {
            return Err(invalid(
                "nntp_listener.port",
                "The NNTP listener port must be between 1 and 65535".to_owned(),
            ));
        }
        if nntp.tls_port != 0 && nntp.tls_port == nntp.port {
            return Err(invalid(
                "nntp_listener.tls_port",
                "The encrypted port must differ from the NNTP listener port".to_owned(),
            ));
        }
        if !(1..=1000).contains(&nntp.max_connections) {
            return Err(invalid(
                "nntp_listener.max_connections",
                "The listener takes between 1 and 1000 connections".to_owned(),
            ));
        }
        if !(5..=3600).contains(&nntp.idle_timeout_seconds) {
            return Err(invalid(
                "nntp_listener.idle_timeout_seconds",
                "The idle timeout must be between 5 and 3600 seconds".to_owned(),
            ));
        }
        let socks5 = self.proxy.socks5.trim();
        if !socks5.is_empty() && infinidysk_proxy::Socks5Url::parse(Some(socks5)).is_none() {
            return Err(invalid(
                "proxy.socks5",
                "Config value for 'proxy.socks5' must be a socks5://host:port URL (socks5h:// \
                 is accepted) without credentials, query, or fragment"
                    .to_owned(),
            ));
        }
        for entry in infinidysk_proxy::BypassMatcher::split_entries(Some(&self.proxy.socks5_bypass))
        {
            if !infinidysk_proxy::BypassMatcher::is_valid_entry(entry) {
                return Err(invalid(
                    "proxy.socks5_bypass",
                    format!(
                        "Config value for 'proxy.socks5_bypass' contains an invalid proxy \
                         exception '{entry}': expected a host name, a domain suffix \
                         (.example.com or *.example.com), an IP address, a CIDR range, or '*'"
                    ),
                ));
            }
        }
        check(
            "repair.readahead_window_seconds",
            "Read-ahead window seconds",
            self.repair.readahead_window_seconds,
            &infinidysk_stream::readahead::WINDOW_SECONDS_RANGE,
        )?;
        self.auth.oidc.validate()?;
        if let Some(limit) = self.network.download_limit_mb_per_s {
            check(
                "network.download_limit_mb_per_s",
                "Download limit MB/s",
                limit,
                &DOWNLOAD_LIMIT_MB_PER_S,
            )?;
        }
        if let Some(cap) = self.network.max_connections {
            check(
                "network.max_connections",
                "Connection cap",
                cap,
                &MAX_CONNECTIONS,
            )?;
        }
        if self.imports.strategy.writes_strm() && self.network.public_url.is_empty() {
            return Err(invalid(
                "imports.strategy",
                "STRM files need a public URL, the address media servers play them from".to_owned(),
            ));
        }
        let mut ids = HashSet::new();
        for p in &mut self.providers {
            if !ids.insert(p.id) {
                return Err(invalid(
                    "providers",
                    format!("Duplicate provider id {}", p.id),
                ));
            }
            p.resolve()?;
        }
        ids.clear();
        for a in &self.arr_instances {
            if !ids.insert(a.id) {
                return Err(invalid(
                    "arr_instances",
                    format!("Duplicate Arr instance id {}", a.id),
                ));
            }
            a.validate()?;
        }
        for w in &self.notifications.webhooks {
            w.validate()?;
        }
        Ok(())
    }
}

impl Provider {
    fn label(&self) -> &str {
        [&self.name, &self.hostname]
            .into_iter()
            .find(|s| !s.is_empty())
            .or(self.profile.as_ref())
            .map_or("", String::as_str)
    }

    pub fn resolve(&mut self) -> Result<(), Error> {
        const P: &str = "providers";
        let label = self.label().to_owned();
        check(
            P,
            &format!("Provider {label}: max connections"),
            self.max_connections,
            &MAX_CONNECTIONS,
        )?;
        check(
            P,
            &format!("Provider {label}: pipeline depth"),
            self.pipeline_depth,
            &PIPELINE_DEPTH,
        )?;
        if let Some(quota) = &self.quota {
            check(
                P,
                &format!("Provider {label}: quota GB"),
                quota.gb,
                &QUOTA_GB,
            )?;
            check(
                P,
                &format!("Provider {label}: quota reset day"),
                quota.reset_day,
                &RESET_DAY,
            )?;
        }
        if let Some(id) = &self.profile {
            let profile = catalog::profile(id).ok_or_else(|| {
                invalid(
                    P,
                    format!("Provider {label}: unknown catalog profile {id:?}"),
                )
            })?;
            let server = if self.hostname.is_empty() {
                profile.servers.first()
            } else {
                profile.server(&self.hostname)
            }
            .ok_or_else(|| {
                invalid(
                    P,
                    format!(
                        "Provider {label}: {} is not a {} server",
                        self.hostname, profile.name
                    ),
                )
            })?;
            server.hostname.clone_into(&mut self.hostname);
            self.port = server.port;
            self.backbone = Some(server.backbone.to_owned());
            if self.name.is_empty() {
                profile.name.clone_into(&mut self.name);
            }
        } else {
            if self.hostname.is_empty()
                || self
                    .hostname
                    .contains(|c: char| c.is_whitespace() || c == '/')
            {
                return Err(invalid(
                    P,
                    format!("Provider {label}: invalid hostname {:?}", self.hostname),
                ));
            }
            check(P, &format!("Provider {label}: port"), self.port, &PORT)?;
            if let Some(b) = &self.backbone
                && catalog::backbone(b).is_none()
            {
                return Err(invalid(
                    P,
                    format!(
                        "Provider {label}: unknown backbone {b:?}; pick one from the catalog or none"
                    ),
                ));
            }
            if self.name.is_empty() {
                self.name.clone_from(&self.hostname);
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod provider_catalog_tests {
    use super::*;

    fn supernews(hostname: &str) -> Provider {
        Provider {
            profile: Some("supernews".to_owned()),
            hostname: hostname.to_owned(),
            ..Provider::default()
        }
    }

    #[test]
    fn saved_supernews_hosts_resolve_to_the_certificate_name() {
        for hostname in [
            "",
            "news.supernews.com",
            "news.us.supernews.com",
            "NEWS.EU.SUPERNEWS.COM",
        ] {
            let mut provider = supernews(hostname);
            provider.resolve().unwrap();
            assert_eq!(provider.hostname, "news.supernews.com");
            assert_eq!(provider.port, 563);
            assert_eq!(provider.backbone.as_deref(), Some("giganews"));
            assert_eq!(provider.name, "Supernews");
        }
    }

    #[test]
    fn other_profile_and_custom_providers_keep_their_existing_resolution() {
        let mut profile_provider = Provider {
            profile: Some("giganews".to_owned()),
            hostname: "news-europe.giganews.com".to_owned(),
            ..Provider::default()
        };
        profile_provider.resolve().unwrap();
        assert_eq!(profile_provider.hostname, "news-europe.giganews.com");
        assert_eq!(profile_provider.backbone.as_deref(), Some("giganews"));

        let mut custom = Provider {
            hostname: "news.example.com".to_owned(),
            port: 1563,
            backbone: Some("giganews".to_owned()),
            ..Provider::default()
        };
        custom.resolve().unwrap();
        assert_eq!(custom.hostname, "news.example.com");
        assert_eq!(custom.port, 1563);
        assert_eq!(custom.backbone.as_deref(), Some("giganews"));

        let mut unknown = supernews("news.example.com");
        assert!(unknown.resolve().is_err());
        assert_eq!(unknown.hostname, "news.example.com");
    }
}

impl ArrInstance {
    pub fn validate(&self) -> Result<(), Error> {
        const A: &str = "arr_instances";
        let label = &self.name;
        if label.trim().is_empty() {
            return Err(invalid(A, "Arr instance name must not be empty".to_owned()));
        }
        let rest = self
            .url
            .strip_prefix("https://")
            .or_else(|| self.url.strip_prefix("http://"));
        if rest.is_none_or(str::is_empty) {
            return Err(invalid(
                A,
                format!("Arr instance {label}: URL must start with http:// or https://"),
            ));
        }
        if self.profile == ArrProfile::HolyArrs && infinidysk_arr::holy_side(&self.url).is_err() {
            return Err(invalid(
                A,
                format!("Arr instance {label}: use a HolyArrs URL ending in /sonarr or /radarr"),
            ));
        }
        if self.api_key.0.is_empty() {
            return Err(invalid(
                A,
                format!("Arr instance {label}: API key is required"),
            ));
        }
        Ok(())
    }

    /// Whether both entries call the same URL.
    #[must_use]
    pub fn same_endpoint(&self, other: &Self) -> bool {
        let url = |a: &Self| reqwest::Url::parse(a.url.trim_end_matches('/')).ok();
        self.url == other.url || url(self).is_some_and(|u| Some(u) == url(other))
    }

    /// Refuses an edit of the saved entry `old` that would keep state or a key that no
    /// longer fits.
    pub fn check_edit(&self, old: &Self) -> Result<(), Error> {
        let switched_side = old.profile == ArrProfile::HolyArrs
            && matches!(
                (
                    infinidysk_arr::holy_side(&self.url),
                    infinidysk_arr::holy_side(&old.url),
                ),
                (Ok(next), Ok(prev)) if next != prev
            );
        if (self.profile == ArrProfile::HolyArrs) != (old.profile == ArrProfile::HolyArrs)
            || switched_side
        {
            return Err(invalid(
                "arr_instances",
                "Add a new entry to switch to or from HolyArrs, or to change its library".into(),
            ));
        }
        if self.api_key.0 == MASK && (!self.same_endpoint(old) || self.profile != old.profile) {
            return Err(invalid(
                "arr_instances",
                "Enter an API key for the new endpoint or profile".into(),
            ));
        }
        Ok(())
    }
}

pub struct Override {
    path: Vec<String>,
    value: Value,
}

/// Whether any parsed environment override sets `target` or a parent object containing it.
pub fn overrides_path(overrides: &[Override], target: &[&str]) -> bool {
    overrides
        .iter()
        .any(|o| o.path.len() <= target.len() && o.path.iter().zip(target).all(|(a, b)| a == b))
}

/// Parses `INFINIDYSK__*` variables into settings paths on top of the defaults.
pub fn parse_overrides(
    vars: impl IntoIterator<Item = (String, String)>,
) -> Result<Vec<Override>, Error> {
    let defaults = serde_json::to_value(Settings::default())?;
    Ok(vars
        .into_iter()
        .filter_map(|(key, raw)| {
            let raw_path: Vec<String> = key
                .strip_prefix(ENV_PREFIX)?
                .split("__")
                .map(str::to_ascii_lowercase)
                .collect();
            // Sections serialized camelCase (play.*, preflight.*, …) are addressed by
            // snake_case env segments: retry with each segment in camelCase.
            let path = if lookup(&defaults, &raw_path).is_some() {
                raw_path
            } else {
                let camel: Vec<String> = raw_path.iter().map(|s| snake_to_camel(s)).collect();
                if lookup(&defaults, &camel).is_some() {
                    camel
                } else {
                    raw_path
                }
            };
            let Some(default) = lookup(&defaults, &path) else {
                tracing::warn!(key, "ignoring unknown config environment variable");
                return None;
            };
            // Strings stay verbatim so a numeric password is not parsed as a number.
            let value = if default.is_string() {
                Value::String(raw)
            } else {
                serde_json::from_str(&raw).unwrap_or(Value::String(raw))
            };
            Some(Override { path, value })
        })
        .collect())
}

/// The settings the variables alone produce on top of the defaults, merged but not
/// validated: an import reads single values from them and validates the settings it will
/// save together with the variables.
pub fn supplied(env: &[Override]) -> Result<Settings, Error> {
    merged_layers(&Map::new(), env)
}

/// The settings startup would use once `settings` is saved and `env` applies on top,
/// checked as startup checks them. A one-time import runs it before it saves, so a
/// variable that clashes with an imported setting fails before the import is done.
pub fn check_saved_with(
    settings: &Settings,
    env: &[Override],
    default_cache_dir: &str,
) -> Result<Settings, Error> {
    let stored = match serde_json::to_value(settings)? {
        Value::Object(map) => map,
        _ => Map::new(),
    };
    effective(&stored, env, default_cache_dir)
}

/// Effective settings plus the layers they came from.
pub struct ConfigStore {
    db: Db,
    stored: Map<String, Value>,
    env: Vec<Override>,
    settings: Settings,
    /// The disk cache folder when none is saved; validation checks it against the mount.
    default_cache_dir: String,
    /// Wakes subscribers (e.g. the Prowlarr sync loop) after a successful save.
    changed: Arc<tokio::sync::Notify>,
    /// Changes on every load and save, so a conditional write sees any write between.
    revision: Uuid,
}

impl ConfigStore {
    /// Loads stored settings and overlays `vars` (normally `std::env::vars()`).
    pub async fn load(
        db: Db,
        vars: impl IntoIterator<Item = (String, String)>,
    ) -> Result<Self, Error> {
        Self::load_in(db, vars, DEFAULT_CACHE_DIR.to_owned()).await
    }

    /// [`Self::load`], checking the disk cache in `default_cache_dir` when none is saved.
    pub async fn load_in(
        db: Db,
        vars: impl IntoIterator<Item = (String, String)>,
        default_cache_dir: String,
    ) -> Result<Self, Error> {
        let vars: Vec<(String, String)> = vars.into_iter().collect();
        let legacy_par2 = experiment_variable(&vars, PAR2_REPAIR);
        let legacy_delete =
            experiment_variable(&vars, infinidysk_settings::CLIENT_DELETE_EXPERIMENT);
        let mut env = parse_overrides(vars)?;
        if let Some(variable) = legacy_par2 {
            tracing::warn!(
                "{variable} names the former par2-repair experiment; PAR2 repair stays on \
                 while it does. Set INFINIDYSK__HEALTH__PAR2_REPAIR=true instead"
            );
            keep_on(&mut env, PAR2_REPAIR_PATH);
        }
        if let Some(variable) = legacy_delete {
            tracing::warn!(
                "{variable} names the former client-delete experiment; deletes stay allowed \
                 while it does. Set INFINIDYSK__WEBDAV__CLIENT_DELETE=true instead"
            );
            // Deletes are permanent, so an explicit answer for the setting wins.
            if !overrides_key(&env, CLIENT_DELETE_PATH) {
                keep_on(&mut env, CLIENT_DELETE_PATH);
            }
        }

        let mut stored = Self::stored_sections(&db).await?;
        Self::migrate_experiment(&db, &mut stored, PAR2_REPAIR, PAR2_REPAIR_PATH).await?;
        // A list a variable replaces is not in effect, so it must not start allowing deletes.
        if !env.iter().any(|o| o.path == ["experiments"]) {
            Self::migrate_experiment(
                &db,
                &mut stored,
                infinidysk_settings::CLIENT_DELETE_EXPERIMENT,
                CLIENT_DELETE_PATH,
            )
            .await?;
        }
        let settings = effective(&stored, &env, &default_cache_dir)?;
        if let Some(old) = stored.get(DECYPHARR_MIXED_MOUNT) {
            check_mixed_mount(old.as_str().unwrap_or_default(), &settings.mount.dir).await?;
        }
        publish_proxy(&settings);
        // Freeze generated ids and catalog fields so env-defined lists round-trip through saves.
        let resolved = serde_json::to_value(&settings)?;
        for o in &mut env {
            if let Some(v) = lookup(&resolved, &o.path) {
                o.value = v.clone();
            }
        }
        Ok(Self {
            db,
            stored,
            env,
            settings,
            default_cache_dir,
            changed: Arc::new(tokio::sync::Notify::new()),
            revision: Uuid::new_v4(),
        })
    }

    /// Moves an earlier version's experiment to the setting it became, once. A saved
    /// value of that setting stays.
    async fn migrate_experiment(
        db: &Db,
        stored: &mut Map<String, Value>,
        experiment: &str,
        [section, key]: [&str; 2],
    ) -> Result<(), Error> {
        let Some(Value::Array(names)) = stored.get_mut("experiments") else {
            return Ok(());
        };
        let before = names.len();
        names.retain(|name| name.as_str() != Some(experiment));
        if names.len() == before {
            return Ok(());
        }
        let experiments = Value::Array(names.clone()).to_string();
        let target = stored
            .entry(section)
            .or_insert_with(|| Value::Object(Map::new()));
        if let Value::Object(target) = target {
            target.entry(key).or_insert_with(|| Value::Bool(true));
        }
        let target = target.to_string();
        db.write_config(
            &[
                ("experiments", experiments.as_str()),
                (section, target.as_str()),
            ],
            &[],
        )
        .await?;
        Ok(())
    }

    async fn stored_sections(db: &Db) -> Result<Map<String, Value>, Error> {
        let mut stored = Map::new();
        for (key, value) in db.config().await? {
            stored.insert(key, serde_json::from_str(&value)?);
        }
        Ok(stored)
    }

    /// Saves settings carried over by an import, validated directly without any runtime
    /// overrides: a fresh destination's default mount may cover its config directory.
    pub async fn save_import(
        db: Db,
        settings: Settings,
        default_cache_dir: &str,
    ) -> Result<(), Error> {
        let mut store = Self {
            stored: Self::stored_sections(&db).await?,
            db,
            env: Vec::new(),
            settings: settings.clone(),
            default_cache_dir: default_cache_dir.to_owned(),
            changed: Arc::new(tokio::sync::Notify::new()),
            revision: Uuid::new_v4(),
        };
        store.save(settings).await?;
        store.generate_missing_secrets().await
    }

    pub const fn settings(&self) -> &Settings {
        &self.settings
    }
    /// The token of the settings as they are now; a successful save replaces it.
    pub const fn revision(&self) -> Uuid {
        self.revision
    }

    /// Fills every empty server secret (API keys, session key, `WebDAV` password and
    /// download key, STRM key) with a random one and stores it.
    pub async fn generate_missing_secrets(&mut self) -> Result<(), Error> {
        let mut next = self.settings.clone();
        let mut changed = false;
        for secret in [
            &mut next.sab.api_key,
            &mut next.auth.api_key,
            &mut next.auth.session_key,
            &mut next.webdav.password,
            &mut next.webdav.hash_key,
            &mut next.webdav.download_key,
            &mut next.imports.strm_key,
        ] {
            if secret.0.is_empty() {
                secret.0 = Uuid::new_v4().simple().to_string();
                changed = true;
            }
        }
        // Passwords stored plain by an older version are hashed now.
        changed |= next.hash_webdav_passwords(self.webdav_env());
        self.hash_stored_env_passwords(&next.webdav.hash_key.0)
            .await?;
        if changed {
            // An unchanged RC password is not entered, so it binds no env URL.
            if !next.rclone_rc.password.0.is_empty() {
                next.rclone_rc.password = Secret(MASK.to_owned());
            }
            next.par2_bucket.mask();
            self.save(next).await?;
        }
        Ok(())
    }

    /// Dotted paths fixed by environment variables.
    pub fn locked(&self) -> impl Iterator<Item = String> + '_ {
        self.env.iter().map(|o| o.path.join("."))
    }

    /// Whether the environment sets `search.availability_api_key`, so no save can.
    #[must_use]
    pub fn availability_key_is_locked(&self) -> bool {
        self.env_sets(["search", "availability_api_key"])
    }

    fn env_sets(&self, path: [&str; 2]) -> bool {
        env_sets(&self.env, path)
    }

    /// Hashes a plain password that an older version saved for a path an env variable now
    /// overrides: it is unused while the variable is set, but it would sit in the database
    /// and come back into use when the variable goes. Returns whether it wrote anything.
    async fn hash_stored_env_passwords(&mut self, key: &str) -> Result<bool, Error> {
        let Some(Value::Object(section)) = self.stored.get("webdav") else {
            return Ok(false);
        };
        let mut section = section.clone();
        let mut changed = false;
        for (field, env) in ["password", "read_only_password"]
            .into_iter()
            .zip(self.webdav_env())
        {
            let plain = section.get(field).and_then(Value::as_str).filter(|v| {
                env && !v.is_empty() && *v != MASK && !infinidysk_core::password::is_hashed(v)
            });
            if let Some(plain) = plain {
                let hashed = infinidysk_core::password::hash_password(key, plain);
                section.insert(field.to_owned(), Value::String(hashed));
                changed = true;
            }
        }
        // Without an own stored key the hashes could not be checked again after a restart.
        if !changed || key.is_empty() || self.env_sets(["webdav", "hash_key"]) {
            return Ok(false);
        }
        section.insert("hash_key".to_owned(), Value::String(key.to_owned()));
        let value = Value::Object(section);
        self.db
            .write_config(&[("webdav", value.to_string().as_str())], &[])
            .await?;
        self.stored.insert("webdav".to_owned(), value);
        Ok(true)
    }

    /// Whether env variables set the `WebDAV` password and the read-only one.
    fn webdav_env(&self) -> [bool; 2] {
        [
            self.env_sets(["webdav", "password"]),
            self.env_sets(["webdav", "read_only_password"]),
        ]
    }

    /// Whether an `INFINIDYSK__` variable pins this settings path (v1 `IsEnvironmentManaged`).
    pub fn env_managed(&self, path: [&str; 2]) -> bool {
        self.env_sets(path)
    }

    /// Wakes on the next successful [`Self::save`] (v1 `ConfigManager.OnConfigChanged`).
    pub fn changed(&self) -> Arc<tokio::sync::Notify> {
        Arc::clone(&self.changed)
    }

    /// Whether a variable sets `path` or an object above it.
    fn env_owns<const N: usize>(&self, path: [&str; N]) -> bool {
        overrides_path(&self.env, &path)
    }

    /// A bucket key entered while variables set part of its destination is stored with
    /// the destination it was entered for, so a later startup sends it only there.
    fn bind_entered_bucket_keys(&self, tree: &mut Value, new: &Par2Bucket, entered: [bool; 2]) {
        let key_id = entered[0] && !self.env_owns(par2_bucket::KEY_ID);
        let secret = entered[1] && !self.env_owns(par2_bucket::SECRET);
        if !(key_id || secret) {
            return;
        }
        let effective = serde_json::to_value(new).unwrap_or(Value::Null);
        for path in par2_bucket::DESTINATION {
            if self.env_owns(path)
                && let Some(value) = effective.get(path[1])
            {
                set(tree, &path.map(str::to_owned), value.clone());
            }
        }
    }

    /// The bucket keys about to be stored stay with the destination they were stored
    /// for, also when environment variables hide part of either.
    fn check_stored_bucket(&self, tree: &Value, entered: [bool; 2]) -> Result<(), Error> {
        let stored = Par2Bucket::from_tree(&Value::Object(self.stored.clone()));
        let next = Par2Bucket::from_tree(tree);
        let key_id_kept = !entered[0] || self.env_owns(par2_bucket::KEY_ID);
        // A secret cannot outlive the key ID it was entered for. Never copy a
        // variable's credential into the database to make that pairing persist.
        if entered[1]
            && !self.env_owns(par2_bucket::SECRET)
            && self.env_owns(par2_bucket::KEY_ID)
            && next.access_key_id != self.settings.par2_bucket.access_key_id
        {
            return Err(invalid(
                "par2_bucket.secret_access_key",
                "Set the secret access key in the environment alongside the access key ID, \
                 or enter both keys here"
                    .to_owned(),
            ));
        }
        if key_id_kept
            && !next.access_key_id.0.is_empty()
            && next.access_key_id == stored.access_key_id
            && next.destination() != stored.destination()
        {
            return Err(bucket_binding_error(
                par2_bucket::KEY_ID,
                "par2_bucket.access_key_id",
            ));
        }
        let secret_kept = !entered[1] || self.env_owns(par2_bucket::SECRET);
        if secret_kept
            && !next.secret_access_key.0.is_empty()
            && next.secret_access_key == stored.secret_access_key
            && (next.destination() != stored.destination()
                || next.access_key_id != stored.access_key_id)
        {
            return Err(bucket_binding_error(
                par2_bucket::SECRET,
                "par2_bucket.secret_access_key",
            ));
        }
        Ok(())
    }

    /// The RC password about to be stored stays with the server it was stored for, also
    /// when environment variables hide either of them.
    fn check_stored_rc(&self, tree: &Value, password_entered: bool) -> Result<(), Error> {
        let stored = Value::Object(self.stored.clone());
        let text = |tree: &Value, path: [&str; 2]| {
            let path = path.map(str::to_owned);
            lookup(tree, &path)
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_owned()
        };
        let password = text(tree, RC_PASSWORD);
        let replaced = password_entered && !self.env_sets(RC_PASSWORD);
        if password.is_empty()
            || replaced
            || password != text(&stored, RC_PASSWORD)
            || RcloneRc::origin(&text(tree, RC_URL)) == RcloneRc::origin(&text(&stored, RC_URL))
        {
            return Ok(());
        }
        Err(if self.env_sets(RC_PASSWORD) {
            invalid(
                "rclone_rc.url",
                "INFINIDYSK__RCLONE_RC__PASSWORD hides a saved RC password that belongs to \
                 the saved RC URL. Keep that URL, or remove the variable and clear the \
                 saved password first"
                    .to_owned(),
            )
        } else {
            invalid(
                "rclone_rc.password",
                "The RC URL points somewhere new: enter its password, or clear it".to_owned(),
            )
        })
    }

    /// The current settings with `changes` merged on top, key by key; a change that does
    /// not fit the settings document is refused.
    pub fn merged(&self, changes: &Map<String, Value>) -> Result<Settings, Error> {
        let mut tree = serde_json::to_value(&self.settings)?;
        merge(&mut tree, Value::Object(changes.clone()));
        serde_json::from_value(tree)
            .map_err(|error| invalid("changes", format!("not a settings change: {error}")))
    }

    /// Validates and persists `new`. [`MASK`] secrets keep their current value.
    pub async fn save(&mut self, mut new: Settings) -> Result<(), Error> {
        let (rc, current_rc) = (&new.rclone_rc, &self.settings.rclone_rc);
        let rc_password_entered = rc.password.0 != MASK && !rc.password.0.is_empty();
        // An env password goes wherever the URL points, however the request sends it.
        if (rc.password.0 == MASK || self.env_sets(RC_PASSWORD))
            && !current_rc.password.0.is_empty()
            && !rc.url.trim().is_empty()
            && RcloneRc::origin(&rc.url) != RcloneRc::origin(&current_rc.url)
        {
            return Err(if self.env_sets(RC_PASSWORD) {
                invalid(
                    "rclone_rc.url",
                    "The RC password comes from INFINIDYSK__RCLONE_RC__PASSWORD, so it \
                     only goes to the current RC server. Set INFINIDYSK__RCLONE_RC__URL \
                     to point it somewhere new"
                        .to_owned(),
                )
            } else {
                invalid(
                    "rclone_rc.password",
                    "The RC URL points somewhere new: enter its password, or clear it".to_owned(),
                )
            });
        }
        let bucket = &new.par2_bucket;
        bucket.check_kept_keys(
            &self.settings.par2_bucket,
            self.env_owns(par2_bucket::KEY_ID),
            self.env_owns(par2_bucket::SECRET),
        )?;
        let bucket_entered = [&bucket.access_key_id, &bucket.secret_access_key]
            .map(|key| key.0 != MASK && !key.0.is_empty());
        for a in &new.arr_instances {
            if let Some(c) = self.settings.arr_instances.iter().find(|c| c.id == a.id) {
                a.check_edit(c)?;
            }
        }
        new.restore_secrets(&self.settings);
        new.hash_webdav_passwords(self.webdav_env());
        new.validate_in(&self.default_cache_dir)?;
        if new.mount.dir != self.settings.mount.dir
            && let Some(old) = self.stored.get(DECYPHARR_MIXED_MOUNT)
        {
            check_mixed_mount(old.as_str().unwrap_or_default(), &new.mount.dir).await?;
        }
        let mut tree = serde_json::to_value(&new)?;
        let current = serde_json::to_value(&self.settings)?;
        let stored = Value::Object(self.stored.clone());
        for o in &self.env {
            if lookup(&tree, &o.path) != lookup(&current, &o.path) {
                return Err(Error::Locked(o.path.join(".")));
            }
            match lookup(&stored, &o.path) {
                Some(v) => set(&mut tree, &o.path, v.clone()),
                None => remove(&mut tree, &o.path),
            }
        }
        // A password entered for an env-set URL is stored with that URL, so a later
        // startup sends it only there.
        if rc_password_entered && self.env_sets(RC_URL) && !self.env_sets(RC_PASSWORD) {
            let path = RC_URL.map(str::to_owned);
            set(&mut tree, &path, Value::String(new.rclone_rc.url.clone()));
        }
        self.check_stored_rc(&tree, rc_password_entered)?;
        self.bind_entered_bucket_keys(&mut tree, &new.par2_bucket, bucket_entered);
        self.check_stored_bucket(&tree, bucket_entered)?;

        let defaults = serde_json::to_value(Settings::default())?;
        let mut next = Map::new();
        if let Value::Object(sections) = tree {
            for (key, value) in sections {
                if let Some(v) = diff(value, defaults.get(&key)) {
                    next.insert(key, v);
                }
            }
        }
        let set: Vec<(&str, String)> = next
            .iter()
            .filter(|(k, v)| self.stored.get(*k) != Some(v))
            .map(|(k, v)| (k.as_str(), v.to_string()))
            .collect();
        let set: Vec<(&str, &str)> = set.iter().map(|(k, v)| (*k, v.as_str())).collect();
        // Keys the current build does not know stay, so a downgrade does not lose them.
        let remove: Vec<&str> = self
            .stored
            .keys()
            .filter(|k| defaults.get(k).is_some() && !next.contains_key(*k))
            .map(String::as_str)
            .collect();
        self.db.write_config(&set, &remove).await?;

        for (k, v) in &self.stored {
            if defaults.get(k).is_none() {
                next.insert(k.clone(), v.clone());
            }
        }
        self.settings = effective(&next, &self.env, &self.default_cache_dir)?;
        publish_proxy(&self.settings);
        self.stored = next;
        self.revision = Uuid::new_v4();
        self.changed.notify_waiters();
        Ok(())
    }
}

/// Publishes the outbound proxy settings to the process-wide state that connections read
/// per connect, so a save applies to new connections.
pub fn publish_proxy(settings: &Settings) {
    infinidysk_http::set_accounts(
        settings
            .indexers
            .indexers
            .iter()
            .filter(|x| x.enabled)
            .filter_map(|x| {
                Some(infinidysk_http::Account {
                    url: x.url.clone(),
                    user: x.account()?.to_owned(),
                    password: x.api_key.clone(),
                })
            })
            .collect(),
    );
    infinidysk_proxy::set_global(infinidysk_proxy::OutboundProxy::new(
        Some(settings.proxy.socks5.as_str()),
        Some(settings.proxy.socks5_bypass.as_str()),
    ));
}

/// The stored settings with `env` applied on top, merged and cleaned up but not validated.
fn merged_layers(stored: &Map<String, Value>, env: &[Override]) -> Result<Settings, Error> {
    let mut tree = serde_json::to_value(Settings::default())?;
    merge(&mut tree, Value::Object(stored.clone()));
    for o in env {
        set(&mut tree, &o.path, o.value.clone());
    }
    reject_readarr(&tree)?;
    let mut settings: Settings = serde_json::from_value(tree)?;
    settings.reset_invalid();
    Ok(settings)
}

/// Config key: a mixed install keeps the source mount for debrid even after symlink
/// retirement, so the saved mount must stay clear of it.
pub const DECYPHARR_MIXED_MOUNT: &str = "upgrade.decypharr_mixed_mount";

/// A mount directory may be created at startup. Resolve its longest existing prefix,
/// failing closed on dangling symlinks and inaccessible directories. Blocking.
pub fn resolve_mount_blocking(path: &Path) -> std::io::Result<PathBuf> {
    for ancestor in path.ancestors() {
        match std::fs::symlink_metadata(ancestor) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
            Err(e) => return Err(e),
            Ok(_) => {
                let base = std::fs::canonicalize(ancestor)?;
                let suffix = path.strip_prefix(ancestor).map_err(std::io::Error::other)?;
                return Ok(base.join(suffix));
            }
        }
    }
    Err(std::io::ErrorKind::NotFound.into())
}

/// Whether one path contains the other by spelling.
pub fn paths_overlap(a: &Path, b: &Path) -> bool {
    a.starts_with(b) || b.starts_with(a)
}

/// A mount directory may be created at startup. Resolve its longest existing prefix,
/// failing closed on dangling symlinks and inaccessible directories.
pub async fn resolved_mount(path: &Path) -> Result<PathBuf, Error> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || resolve_mount_blocking(&path))
        .await
        .map_err(std::io::Error::other)
        .flatten()
        .map_err(|_| {
            invalid(
                "mount.dir",
                "Could not resolve the mixed library mount paths".to_owned(),
            )
        })
}

/// Whether two mount paths contain one another, by spelling or after resolving aliases.
pub async fn mounts_overlap(source: &Path, dest: &Path) -> Result<bool, Error> {
    let overlap = |a: &Path, b: &Path| a.starts_with(b) || b.starts_with(a);
    Ok(overlap(source, dest)
        || overlap(&resolved_mount(source).await?, &resolved_mount(dest).await?))
}

/// Refuses a mount that overlaps the old Decypharr mount of a mixed library.
pub async fn check_mixed_mount(old: &str, destination: &str) -> Result<(), Error> {
    let source = Path::new(old);
    let dest = Path::new(destination);
    if old.is_empty()
        || dest
            .components()
            .any(|c| c == std::path::Component::ParentDir)
        || mounts_overlap(source, dest).await?
    {
        return Err(invalid(
            "mount.dir",
            "Mixed Decypharr libraries require separate mount paths. Check mount_path and INFINIDYSK__MOUNT__DIR".to_owned(),
        ));
    }
    Ok(())
}

fn effective(
    stored: &Map<String, Value>,
    env: &[Override],
    default_cache_dir: &str,
) -> Result<Settings, Error> {
    let mut settings = merged_layers(stored, env)?;
    settings.validate_in(default_cache_dir)?;
    check_rc_url_override(stored, env, &settings.rclone_rc)?;
    check_bucket_override(stored, env, &settings.par2_bucket)?;
    Ok(settings)
}

const PAR2_REPAIR_PATH: [&str; 2] = ["health", "par2_repair"];

const CLIENT_DELETE_PATH: [&str; 2] = ["webdav", "client_delete"];

/// The variable that still switches a former experiment on, if one does.
fn experiment_variable(vars: &[(String, String)], experiment: &str) -> Option<&'static str> {
    let names = |value: &str| {
        value
            .split([',', '[', ']', '"'])
            .any(|name| name.trim() == experiment)
    };
    ["INFINIDYSK_EXPERIMENTS", "INFINIDYSK__EXPERIMENTS"]
        .into_iter()
        .find(|variable| vars.iter().any(|(k, v)| k == variable && names(v)))
}

/// Whether a variable answers for `path`, on its own or inside its section's.
fn overrides_key(env: &[Override], [section, key]: [&str; 2]) -> bool {
    env.iter()
        .any(|o| o.path == [section, key] || (o.path == [section] && o.value.get(key).is_some()))
}

/// Locks the switch at `path` on. A variable for the whole section takes the key itself,
/// since a save cannot tell two overrides of one section apart.
fn keep_on(env: &mut Vec<Override>, path: [&str; 2]) {
    let [section, key] = path;
    env.retain(|o| o.path != path);
    if let Some(Value::Object(object)) = env
        .iter_mut()
        .find(|o| o.path == [section])
        .map(|o| &mut o.value)
    {
        object.insert(key.to_owned(), Value::Bool(true));
        return;
    }
    env.push(Override {
        path: path.map(str::to_owned).to_vec(),
        value: Value::Bool(true),
    });
}

const RC_URL: [&str; 2] = ["rclone_rc", "url"];
const RC_PASSWORD: [&str; 2] = ["rclone_rc", "password"];

fn env_sets(env: &[Override], path: [&str; 2]) -> bool {
    env.iter().any(|o| o.path == path)
}

/// A saved bucket key whose saved destination differs from the one in effect.
fn bucket_binding_error(key: [&str; 2], path: &'static str) -> Error {
    let variable = format!("INFINIDYSK__{}", key.join("__").to_ascii_uppercase());
    invalid(
        path,
        format!(
            "Variables point the bucket somewhere other than where its saved key was \
             entered for, so the saved key is not sent there. Set {variable} too, or remove \
             the variables and enter the key again"
        ),
    )
}

/// The saved bucket keys belong to the saved destination; variables that point the
/// bucket elsewhere stop startup instead of sending a saved key there.
fn check_bucket_override(
    stored: &Map<String, Value>,
    env: &[Override],
    bucket: &Par2Bucket,
) -> Result<(), Error> {
    let owns = |path: [&str; 2]| overrides_path(env, &path);
    if !par2_bucket::DESTINATION.into_iter().any(owns) && !owns(par2_bucket::KEY_ID) {
        return Ok(());
    }
    let saved = Par2Bucket::from_tree(&Value::Object(stored.clone()));
    if !owns(par2_bucket::KEY_ID)
        && !bucket.access_key_id.0.is_empty()
        && saved.destination() != bucket.destination()
    {
        return Err(bucket_binding_error(
            par2_bucket::KEY_ID,
            "par2_bucket.endpoint",
        ));
    }
    if !owns(par2_bucket::SECRET)
        && !bucket.secret_access_key.0.is_empty()
        && (saved.destination() != bucket.destination()
            || saved.access_key_id != bucket.access_key_id)
    {
        return Err(bucket_binding_error(
            par2_bucket::SECRET,
            "par2_bucket.endpoint",
        ));
    }
    Ok(())
}

/// The saved RC password belongs to the saved RC URL; an env URL for another server
/// stops startup instead of sending it there.
fn check_rc_url_override(
    stored: &Map<String, Value>,
    env: &[Override],
    rc: &RcloneRc,
) -> Result<(), Error> {
    if !env_sets(env, RC_URL) || env_sets(env, RC_PASSWORD) || rc.password.0.is_empty() {
        return Ok(());
    }
    let saved = stored
        .get("rclone_rc")
        .and_then(|section| section.get("url"))
        .and_then(Value::as_str)
        .unwrap_or_default();
    if RcloneRc::origin(saved) == RcloneRc::origin(&rc.url) {
        return Ok(());
    }
    Err(invalid(
        "rclone_rc.url",
        "INFINIDYSK__RCLONE_RC__URL points to another server than the saved RC URL, so \
         the saved RC password is not sent there. Set INFINIDYSK__RCLONE_RC__PASSWORD \
         too, or remove INFINIDYSK__RCLONE_RC__URL and clear the saved password"
            .to_owned(),
    ))
}

/// Readarr support was dropped; an instance left from before stops startup with what
/// to do, not a parse error.
fn reject_readarr(tree: &Value) -> Result<(), Error> {
    let Some(arr) = tree["arr_instances"]
        .as_array()
        .and_then(|arrs| arrs.iter().find(|a| a["profile"] == "readarr"))
    else {
        return Ok(());
    };
    Err(invalid(
        "arr_instances",
        format!(
            "Arr instance \"{}\" is a Readarr, which infinidysk no longer supports. Remove \
             it first: in the previous version under Settings > Automation > Arr \
             instances, or from INFINIDYSK__ARR_INSTANCES. Then upgrade and add Chaptarr.",
            arr["name"].as_str().unwrap_or_default()
        ),
    ))
}

/// `watchdog_enabled` → `watchdogEnabled`, for env overrides of camelCase sections.
fn snake_to_camel(s: &str) -> String {
    let mut out = String::with_capacity(s.len());
    let mut upper = false;
    for c in s.chars() {
        if c == '_' {
            upper = true;
        } else if upper {
            out.extend(c.to_uppercase());
            upper = false;
        } else {
            out.push(c);
        }
    }
    out
}

fn lookup<'a>(tree: &'a Value, path: &[String]) -> Option<&'a Value> {
    path.iter().try_fold(tree, |node, key| node.get(key))
}

fn set(tree: &mut Value, path: &[String], value: Value) {
    let mut node = tree;
    for key in path {
        if !node.is_object() {
            *node = Value::Object(Map::new());
        }
        let Value::Object(map) = node else { return };
        node = map.entry(key.clone()).or_insert(Value::Null);
    }
    *node = value;
}

fn remove(tree: &mut Value, path: &[String]) {
    if let Some((last, parents)) = path.split_last()
        && let Some(Value::Object(map)) =
            parents.iter().try_fold(tree, |node, key| node.get_mut(key))
    {
        map.remove(last);
    }
}

/// Objects merge key by key; anything else replaces.
fn merge(base: &mut Value, over: Value) {
    match (base, over) {
        (Value::Object(base), Value::Object(over)) => {
            for (key, value) in over {
                match base.get_mut(&key) {
                    Some(slot) => merge(slot, value),
                    None => {
                        base.insert(key, value);
                    }
                }
            }
        }
        (slot, value) => *slot = value,
    }
}

/// The parts of `value` that differ from `default`; lists compare whole.
fn diff(value: Value, default: Option<&Value>) -> Option<Value> {
    match (value, default) {
        (Value::Object(map), Some(Value::Object(defaults))) => {
            let out: Map<String, Value> = map
                .into_iter()
                .filter_map(|(k, v)| {
                    let d = defaults.get(&k);
                    diff(v, d).map(|v| (k, v))
                })
                .collect();
            (!out.is_empty()).then_some(Value::Object(out))
        }
        (value, Some(default)) if &value == default => None,
        (value, _) => Some(value),
    }
}

#[cfg(test)]
mod import_strategy_tests {
    use super::*;

    #[test]
    fn the_strategy_reads_and_writes_all_three_values_and_old_configs_load_unchanged() {
        for (text, strategy) in [
            ("symlinks", ImportStrategy::Symlinks),
            ("strm", ImportStrategy::Strm),
            ("both", ImportStrategy::Both),
        ] {
            let json = format!("\"{text}\"");
            assert_eq!(
                serde_json::from_str::<ImportStrategy>(&json).unwrap(),
                strategy
            );
            assert_eq!(serde_json::to_string(&strategy).unwrap(), json);
            let imports: Imports =
                serde_json::from_str(&format!("{{\"strategy\":{json}}}")).unwrap();
            assert_eq!(imports.strategy, strategy);
        }
        // A config saved before `both` existed has no new field to read.
        let old: Imports = serde_json::from_str("{}").unwrap();
        assert_eq!(old.strategy, ImportStrategy::Symlinks);
        assert!(serde_json::from_str::<ImportStrategy>("\"neither\"").is_err());
    }

    #[test]
    fn both_writes_strm_files_but_keeps_a_symlink_library() {
        assert!(!ImportStrategy::Symlinks.writes_strm());
        assert!(ImportStrategy::Strm.writes_strm());
        assert!(ImportStrategy::Both.writes_strm());
        assert_eq!(
            ImportStrategy::Both.library_form(),
            ImportStrategy::Symlinks
        );
        assert_eq!(ImportStrategy::Strm.library_form(), ImportStrategy::Strm);
    }

    #[test]
    fn both_needs_a_public_url_like_strm_does() {
        for strategy in [ImportStrategy::Strm, ImportStrategy::Both] {
            let mut settings = Settings::default();
            settings.imports.strategy = strategy;
            settings.network.public_url.clear();
            let error = settings.validate().unwrap_err().to_string();
            assert!(error.contains("public URL"), "{strategy:?}: {error}");
        }
        let mut settings = Settings::default();
        settings.imports.strategy = ImportStrategy::Symlinks;
        assert!(settings.validate().is_ok());
    }

    #[test]
    fn the_url_base_defaults_to_the_root_and_only_valid_ones_are_kept() {
        let mut settings = Settings::default();
        assert_eq!(settings.network.url_base, "/");
        assert_eq!(settings.network.base_path(), "");
        let old: Network = serde_json::from_str("{}").unwrap();
        assert_eq!(old.url_base, "/");
        for (typed, kept) in [("", "/"), ("  /neodysk/ ", "/neodysk/"), ("/a/b/", "/a/b/")] {
            typed.clone_into(&mut settings.network.url_base);
            settings.validate().unwrap();
            assert_eq!(settings.network.url_base, kept);
        }
        assert_eq!(settings.network.base_path(), "/a/b");
        for bad in ["neodysk", "/neodysk", "/a//b/", "/../", "/a b/"] {
            bad.clone_into(&mut settings.network.url_base);
            let error = settings.validate().unwrap_err().to_string();
            assert!(error.contains("slash"), "{bad}: {error}");
        }
    }

    #[test]
    fn the_public_address_adds_the_base_below_the_public_url() {
        let mut network = Network::default();
        assert_eq!(network.public_address(), "");
        network.public_url = "https://h.example".to_owned();
        assert_eq!(network.public_address(), "https://h.example");
        network.url_base = "/neodysk/".to_owned();
        assert_eq!(network.public_address(), "https://h.example/neodysk");
    }
}

#[cfg(test)]
mod backup_settings_tests {
    use super::*;

    #[test]
    fn recovery_downloads_require_opt_in_and_room_for_one_provider_transfer() {
        let mut settings = Settings::default();
        assert!(
            !settings
                .maintenance
                .scheduled
                .contains(&MaintenanceJob::FetchRecoveryData)
        );
        assert_eq!(settings.maintenance.recovery_download_mb, 0);
        settings.validate().unwrap();
        settings.maintenance.recovery_download_mb = 35;
        assert!(matches!(
            settings.validate(),
            Err(Error::Invalid {
                path: "maintenance.recovery_download_mb",
                ..
            })
        ));
        settings.maintenance.recovery_download_mb = 36;
        settings.validate().unwrap();
    }

    fn with_passphrase(pass: &str) -> Settings {
        let mut s = Settings::default();
        s.maintenance.backup.passphrase = Secret(pass.to_owned());
        s
    }

    #[test]
    fn the_remote_kinds_are_spelled_off_s3_and_webdav() {
        for (kind, text) in [
            (RemoteKind::Off, "off"),
            (RemoteKind::S3, "s3"),
            (RemoteKind::WebDav, "webdav"),
        ] {
            assert_eq!(serde_json::to_value(kind).unwrap(), text);
            assert_eq!(
                serde_json::from_value::<RemoteKind>(text.into()).unwrap(),
                kind
            );
        }
    }

    #[tokio::test]
    async fn mixed_mount_rejects_aliases_even_before_the_destination_exists() {
        let root = std::env::temp_dir().join(Uuid::new_v4().to_string());
        let old = root.join("debrid");
        std::fs::create_dir_all(&old).unwrap();
        let alias = root.join("alias");
        std::os::unix::fs::symlink(&old, &alias).unwrap();
        let old = old.to_str().unwrap();
        for dest in [alias.clone(), alias.join("missing/new")] {
            assert!(matches!(
                check_mixed_mount(old, dest.to_str().unwrap()).await,
                Err(Error::Invalid {
                    path: "mount.dir",
                    ..
                })
            ));
        }
        check_mixed_mount(old, root.join("separate/new").to_str().unwrap())
            .await
            .unwrap();
        std::fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn a_short_passphrase_is_refused_naming_the_field() {
        let error = with_passphrase("short")
            .maintenance
            .backup
            .validate()
            .unwrap_err();
        assert_eq!(
            error.path(),
            Some("maintenance.backup.passphrase"),
            "{error}"
        );
        with_passphrase("12345678")
            .maintenance
            .backup
            .validate()
            .expect("eight characters are enough");
    }

    #[test]
    fn a_remote_target_needs_its_own_fields_but_not_a_passphrase() {
        let mut s = Settings::default();
        s.maintenance.backup.remote.kind = RemoteKind::S3;
        let error = s.maintenance.backup.validate().unwrap_err();
        assert_eq!(
            error.path(),
            Some("maintenance.backup.remote.s3.endpoint"),
            "{error}"
        );

        let s3 = &mut s.maintenance.backup.remote.s3;
        s3.endpoint = "https://s3.example.com/".to_owned();
        s3.bucket = " backups ".to_owned();
        s3.access_key = "AKIA".to_owned();
        s3.secret_key = Secret("secret".to_owned());
        s.maintenance
            .backup
            .validate()
            .expect("a remote target without a passphrase saves; recommendations warn instead");
        assert_eq!(
            s.maintenance.backup.remote.s3.endpoint,
            "https://s3.example.com"
        );
        assert_eq!(s.maintenance.backup.remote.s3.bucket, "backups");
        assert_eq!(s.maintenance.backup.remote.s3.region, "us-east-1");

        let mut s = Settings::default();
        s.maintenance.backup.remote.kind = RemoteKind::WebDav;
        s.maintenance.backup.remote.webdav.username = "me".to_owned();
        let error = s.maintenance.backup.validate().unwrap_err();
        assert_eq!(
            error.path(),
            Some("maintenance.backup.remote.webdav.url"),
            "{error}"
        );
        s.maintenance.backup.remote.webdav.url = "https://nas.example/backups/".to_owned();
        let error = s.maintenance.backup.validate().unwrap_err();
        assert_eq!(
            error.path(),
            Some("maintenance.backup.remote.webdav.password"),
            "{error}"
        );
    }

    #[test]
    fn the_passphrase_and_the_remote_keys_are_masked_and_come_back_on_save() {
        let mut s = with_passphrase("correct horse");
        s.maintenance.backup.remote.kind = RemoteKind::S3;
        s.maintenance.backup.remote.s3.secret_key = Secret("s3-secret".to_owned());

        let masked = s.masked();
        assert_eq!(masked.maintenance.backup.passphrase.0, MASK);
        assert_eq!(masked.maintenance.backup.remote.s3.secret_key.0, MASK);

        let leaked = s.secrets();
        for secret in ["correct horse", "s3-secret"] {
            assert!(
                leaked.iter().any(|s| s == secret),
                "the support pack redacts {secret}"
            );
        }

        let mut saved = masked;
        saved.restore_secrets(&s);
        assert_eq!(saved.maintenance.backup.passphrase.0, "correct horse");
        assert_eq!(saved.maintenance.backup.remote.s3.secret_key.0, "s3-secret");
    }
}

#[cfg(test)]
mod easynews_secret_tests {
    use super::*;

    #[test]
    fn an_account_password_is_masked_and_comes_back_only_for_the_same_account() {
        let mut s = Settings::default();
        let account = infinidysk_indexer::models::ConnectionDetails {
            name: "e".to_owned(),
            url: "https://news.example".to_owned(),
            username: Some("someone".to_owned()),
            api_key: "account-pass".to_owned(),
            ..infinidysk_indexer::models::ConnectionDetails::default()
        };
        s.indexers.indexers.push(account);

        let masked = s.masked();
        assert_eq!(masked.indexers.indexers[0].api_key, MASK);
        assert!(s.secrets().iter().any(|x| x == "account-pass"));

        let mut saved = masked.clone();
        saved.indexers.indexers[0].name = "renamed".to_owned();
        saved.restore_secrets(&s);
        assert_eq!(saved.indexers.indexers[0].api_key, "account-pass");

        // Another address does not get the password.
        let mut moved = masked;
        moved.indexers.indexers[0].url = "https://other.example".to_owned();
        moved.restore_secrets(&s);
        assert_eq!(moved.indexers.indexers[0].api_key, MASK);
    }
}

#[cfg(test)]
mod webhook_validation_tests {
    use super::*;

    fn hook(format: WebhookFormat, recipient: &str, secret: Option<&str>) -> Webhook {
        Webhook {
            name: "phone".to_owned(),
            format,
            recipient: recipient.to_owned(),
            secret: secret.map(|s| Secret(s.to_owned())),
            ..Webhook::default()
        }
    }

    #[test]
    fn an_incomplete_telegram_or_pushover_webhook_is_rejected_naming_the_field() {
        let e = hook(WebhookFormat::Telegram, " ", None)
            .validate()
            .unwrap_err();
        assert!(e.to_string().contains("chat id"), "{e}");
        let e = hook(WebhookFormat::Pushover, "", Some("tok"))
            .validate()
            .unwrap_err();
        assert!(e.to_string().contains("user key"), "{e}");
        let e = hook(WebhookFormat::Pushover, "user", None)
            .validate()
            .unwrap_err();
        assert!(e.to_string().contains("application token"), "{e}");
        let e = hook(WebhookFormat::Pushover, "user", Some(MASK))
            .validate()
            .unwrap_err();
        assert!(e.to_string().contains("application token"), "{e}");
    }

    #[test]
    fn a_complete_or_disabled_webhook_passes() {
        hook(WebhookFormat::Telegram, "42", None)
            .validate()
            .unwrap();
        hook(WebhookFormat::Pushover, "user", Some("tok"))
            .validate()
            .unwrap();
        hook(WebhookFormat::Generic, "", None).validate().unwrap();
        let mut draft = hook(WebhookFormat::Telegram, "", None);
        draft.enabled = false;
        draft.validate().unwrap();
    }
}

#[cfg(test)]
mod seerr_watchlist_tests {
    use super::*;

    fn seerr() -> WatchlistSource {
        WatchlistSource {
            kind: WatchlistKind::Seerr,
            name: "requests".to_owned(),
            profile_token: "p".to_owned(),
            seerr_url: " http://seerr:5055/ ".to_owned(),
            seerr_api_key: Secret("key".to_owned()),
            ..WatchlistSource::default()
        }
    }

    #[test]
    fn a_seerr_source_needs_an_address_and_a_key_and_gets_a_hook_token() {
        let sab = Sab::default();
        let mut source = seerr();
        source.validate(&sab).unwrap();
        assert_eq!(source.seerr_url, "http://seerr:5055");
        assert_eq!(source.hook_token.0.len(), 32);
        let token = source.hook_token.clone();
        source.validate(&sab).unwrap();
        assert_eq!(source.hook_token, token, "a set token is kept");

        for bad in ["", "seerr:5055", "ftp://seerr", "http://"] {
            let mut source = seerr();
            bad.clone_into(&mut source.seerr_url);
            let error = source.validate(&sab).unwrap_err().to_string();
            assert!(error.contains("address"), "{bad}: {error}");
        }
        let mut source = seerr();
        source.seerr_api_key = Secret(" ".to_owned());
        let error = source.validate(&sab).unwrap_err().to_string();
        assert!(error.contains("API key"), "{error}");
    }

    #[test]
    fn the_seerr_key_and_hook_token_are_masked_and_restored() {
        let mut settings = Settings::default();
        let mut source = seerr();
        source.id = "s1".to_owned();
        source.hook_token = Secret("tok".to_owned());
        settings.watchlists.push(source);
        let masked = settings.masked();
        assert_eq!(masked.watchlists[0].seerr_api_key.0, MASK);
        assert_eq!(masked.watchlists[0].hook_token.0, MASK);
        let secrets = settings.secrets();
        assert!(secrets.contains(&"key".to_owned()));
        assert!(secrets.contains(&"tok".to_owned()));

        let mut sent = masked;
        sent.restore_secrets(&settings);
        assert_eq!(sent.watchlists[0].seerr_api_key.0, "key");
        assert_eq!(sent.watchlists[0].hook_token.0, "tok");
    }

    #[test]
    fn a_4k_profile_belongs_to_a_seerr_source_and_must_exist() {
        let sab = Sab::default();
        let profiles = |tokens: &[&str]| ProfileConfig {
            profiles: tokens
                .iter()
                .map(|token| infinidysk_search::profile::Profile {
                    token: (*token).to_owned(),
                    ..Default::default()
                })
                .collect(),
        };
        let mut source = seerr();
        source.profile_token_4k = " p4k ".to_owned();
        source.validate(&sab).unwrap();
        assert_eq!(source.profile_token_4k, "p4k", "trimmed");

        let mut sources = [source.clone()];
        validate_watchlists(&mut sources, &sab, &profiles(&["p", "p4k"])).unwrap();
        let error =
            validate_watchlists(&mut [source.clone()], &sab, &profiles(&["p"])).unwrap_err();
        assert_eq!(error.path(), Some("watchlists.profile_token_4k"));
        // Empty is today's behaviour: 4K requests stay skipped, no profile needed.
        let mut plain = seerr();
        validate_watchlists(std::slice::from_mut(&mut plain), &sab, &profiles(&[])).unwrap();

        let mut other = source;
        other.kind = WatchlistKind::Plex;
        let error = other.validate(&sab).unwrap_err();
        assert_eq!(error.path(), Some("watchlists.profile_token_4k"));
    }

    #[test]
    fn users_are_mapped_to_existing_profiles_once_and_for_seerr_only() {
        let sab = Sab::default();
        let profiles = ProfileConfig {
            profiles: ["p", "kids"]
                .iter()
                .map(|token| infinidysk_search::profile::Profile {
                    token: (*token).to_owned(),
                    ..Default::default()
                })
                .collect(),
        };
        let mapping = |user_id: u64, token: &str| SeerrUserProfile {
            user_id,
            profile_token: token.to_owned(),
        };
        let mut source = seerr();
        source.seerr_user_profiles = vec![mapping(3, " kids "), mapping(5, "p")];
        let mut sources = [source.clone()];
        validate_watchlists(&mut sources, &sab, &profiles).unwrap();
        assert_eq!(sources[0].seerr_user_profiles[0].profile_token, "kids");

        let path = |source: &WatchlistSource, profiles: &ProfileConfig| {
            validate_watchlists(&mut [source.clone()], &sab, profiles)
                .unwrap_err()
                .path()
                .map(str::to_owned)
        };
        let want = Some("watchlists.seerr_user_profiles".to_owned());
        let mut bad = source.clone();
        bad.seerr_user_profiles = vec![mapping(3, "nope")];
        assert_eq!(path(&bad, &profiles), want, "the profile must exist");
        bad.seerr_user_profiles = vec![mapping(3, "p"), mapping(3, "kids")];
        assert_eq!(path(&bad, &profiles), want, "one profile per user");
        bad.seerr_user_profiles = vec![mapping(0, "p")];
        assert_eq!(path(&bad, &profiles), want, "no user 0");
        bad.seerr_user_profiles = vec![mapping(3, " ")];
        assert_eq!(path(&bad, &profiles), want, "no empty profile");
        bad.seerr_user_profiles = (1..=101).map(|id| mapping(id, "p")).collect();
        assert_eq!(path(&bad, &profiles), want, "at most 100");
        let mut other = source;
        other.kind = WatchlistKind::Plex;
        assert_eq!(path(&other, &profiles), want, "Seerr only");
    }

    #[test]
    fn declining_given_up_requests_is_off_by_default_and_for_seerr_only() {
        let sab = Sab::default();
        assert!(!seerr().decline_given_up);
        let mut source = seerr();
        source.decline_given_up = true;
        source.validate(&sab).unwrap();
        source.kind = WatchlistKind::Plex;
        let error = source.validate(&sab).unwrap_err();
        assert_eq!(error.path(), Some("watchlists.decline_given_up"));
    }

    #[test]
    fn the_seerr_kind_reads_and_writes_as_seerr() {
        assert_eq!(
            serde_json::to_string(&WatchlistKind::Seerr).unwrap(),
            "\"seerr\""
        );
        let old: WatchlistSource = serde_json::from_str(r#"{"kind":"mdblist"}"#).unwrap();
        assert!(old.seerr_url.is_empty() && old.hook_token.0.is_empty());
    }
}
