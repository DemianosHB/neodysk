//! v1-fork play routes, ported from `backend/Api/Controllers/Profiles/ProfileReadController.cs`
//! and `ProfilePlayController.cs`:
//! - `GET|OPTIONS /adapters/addon/{token}/stream/{type}/{id}.json` — Stremio stream listing.
//! - `GET /adapters/addon/{token}/play/{nzbToken}.mkv` and `GET /api/search/{token}/play/{nzbToken}.mkv`
//!   — resolve the clicked candidate group: reuse an existing/in-flight download, else run the
//!   hedged pre-verify + commit loop, enqueue the winning NZB to the queue, and redirect to
//!   `/view/.ids/…?downloadKey=…&extension=…`. Every attempt is recorded as a watchdog entry;
//!   stall-aborted candidates can be negative-marked (`play.stall-negative-marking-*`).
//!
//! Deviations from v1 (documented in `PORTING.md`): the `VariantResolver` group logic is not
//! ported (the content-group key is still computed and recorded, but there is no group-member
//! reuse/cap enforcement); the play coalescer is a simpler leader/follower map; the play
//! verifier shares the preflight verifier (no separate High-priority gate); the request is not
//! tied to client disconnect via `RequestAborted` but to the total budget token.
//!
//! Fork addition `play.emit-nzb-url` (default off, #315): the stream listing adds a second
//! entry per candidate that carries Stremio's `nzbUrl` (plus `fileIdx` and
//! `fileMustInclude`) instead of a play URL, so a client with a native NNTP engine streams
//! the release from the providers itself and this app stays out of the media path. The NZB
//! URL points at this app's `/api/search/{token}/nzb/{playToken}.nzb` route, so the indexer
//! API key stays in the settings; `play.nzb-url-source = indexer` passes the candidate's
//! indexer URL through instead. `servers` is not emitted: a real connection string would
//! expose the provider credentials in the adapter response, and a scoped token can only be
//! resolved by an NNTP relay this app does not run (see `docs/Stremio-Addons.md`).
//!
//! A click resolves a completed or running job by its play content group (`{type}:{id}`) as
//! well as by file name, so a release re-imported under another name still redirects (#388),
//! and every click leaves a watchdog row — the coalesced follower and the in-flight wait
//! included.
//!
//! Fork addition `play.stream-mode` (default `direct`, #123): instead of enqueue-and-wait,
//! the play URL itself serves the winning candidate's video as an on-demand Usenet stream
//! (`stream_direct` + `Vfs::open_adhoc`), so playback starts after the first segments.
//! Archive-packed releases get their RAR/7z/ZIP headers inspected on the fly and a stored or
//! deflate-compressed video member streams without queueing; packed RAR, encrypted and other
//! compressed archives fall back to the queue
//! path, which `queue` mode always uses. Fallback reasons are logged at `debug` level
//! under the `infinidysk::play` target, except an archive inspection that times out or
//! fails, which logs at `info` with the cap, the remaining play budget and the declared
//! NZB size. The candidate URL in those lines carries its credential query values
//! redacted (`apikey` included), so a Sonarr download URL stays readable without leaking
//! the key (#515). The inspection cap is `play.archive-inspect-timeout-seconds` plus
//! `play.archive-inspect-timeout-seconds-per-gb` per declared GB, and never outlives the
//! play request's total budget. Direct streams keep the queue path's failure
//! handling: a 503 head marks the candidate failed and the batch tries the next one, a
//! stalled read triggers `grab.stall-failover-*` via the session watch, and release failure
//! at all providers swaps the open stream mid-stream (#61) through the in-memory `DirectLink`.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::hash::{DefaultHasher, Hash as _, Hasher as _};
use std::io::SeekFrom;
use std::net::{IpAddr, SocketAddr};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use axum::body::Bytes;
use axum::extract::{ConnectInfo, Path, State};
use axum::http::{Extensions, HeaderMap, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use axum::routing::get;
use axum::{Json, Router};
use futures_util::StreamExt as _;
use jiff::Timestamp;
use serde::Serialize;
use tokio::io::{AsyncReadExt as _, AsyncSeekExt as _};
use tokio_util::sync::CancellationToken;
use tracing::{debug, info, warn};

use crate::analyzed::Analyzed;
use crate::availability::{self, Availability};
use infinidysk_core::link;
use infinidysk_core::{FileMeta, JobId, NzbFile, Segment, Segments, redact};
use infinidysk_db::watchdog::{NewWatchdogEntry, WatchdogOutcome};
use infinidysk_db::{Db, HealthState, Item, JobStatus};
use infinidysk_nntp::Workload;
use infinidysk_profiles::cache::{Candidate, Entry};
use infinidysk_profiles::filename::Wanted;
use infinidysk_profiles::hits::HitType;
use infinidysk_profiles::preferred::{self, PreferredOrderStore};
use infinidysk_queue::import as qimport;
use infinidysk_queue::nzb;
use infinidysk_queue::{Queue, Submission};
use infinidysk_search::profile::Profile;
use infinidysk_search::rules::{self, Attributes, Kind, Rule, Rules};
use infinidysk_search::sorter::QualitySortMode;
use infinidysk_search::{audio, labels, language, quality};
use infinidysk_settings::Play as PlaySettings;
use infinidysk_stream::Report;
use infinidysk_vfs::{Delivery, Origin, Session, Vfs};

use infinidysk_db::play_cache::Kind as KeptKind;

use crate::failover::DirectLink;
pub use crate::play_cache::ColdStart;
use crate::play_cache::{
    Coalescer, ColdStarts, Flights, Found, Inspections, Join, Member, Members, NzbStore, Pins,
    StoredNzb, await_found, decode_geometry, decode_members, disproved, encode_geometry,
    encode_members,
};
use crate::search::{self, Search};
use crate::timeline;
use crate::watchtower::Watchtower;
use crate::{
    ForkContext, NzbFetchError, NzbFetchRequest, NzbMiss, PlayView, VerdictDto as Verdict,
};

/// Time of the play's total budget kept back for verify and opening the stream.
const NZB_FETCH_RESERVE_SECS: u64 = 5;

/// The NZB fetch budget (#687): `play.nzb_fetch_timeout_seconds`, but never so long that it
/// eats the whole `play.total_budget_seconds`, so a slow fetch still leaves time to verify
/// and open the stream. At least 1 s. The play's budget token ends the fetch at the real
/// deadline either way.
fn nzb_fetch_budget(play: &PlaySettings) -> Duration {
    let total = u64::from(play.total_budget_seconds());
    let secs = u64::from(play.nzb_fetch_timeout_seconds())
        .min(total.saturating_sub(NZB_FETCH_RESERVE_SECS))
        .max(1);
    Duration::from_secs(secs)
}

/// The setting that lifts [`nzb_fetch_budget`]: `play.total_budget_seconds` while the fetch
/// setting reaches the cap (the default: 30 s capped to 25 s), because raising the fetch
/// setting alone then changes nothing; else `play.nzb_fetch_timeout_seconds`. Named in the
/// fetch failure warning.
fn nzb_fetch_budget_setting(play: &PlaySettings) -> &'static str {
    let cap = u64::from(play.total_budget_seconds()).saturating_sub(NZB_FETCH_RESERVE_SECS);
    if u64::from(play.nzb_fetch_timeout_seconds()) >= cap {
        "play.total_budget_seconds"
    } else {
        "play.nzb_fetch_timeout_seconds"
    }
}

/// v1 `DefaultSegmentTimeout` for play pre-verify probes.
const SEGMENT_TIMEOUT: Duration = Duration::from_secs(15);
/// v1 `PollInterval` while waiting for a queue item.
const POLL_INTERVAL: Duration = Duration::from_millis(250);
/// The longest a direct play waits for the posted-geometry measurement of a release
/// before it streams anyway; the measurement keeps running and still lands in the cache
/// for later readers (#634).
const PLAY_GEOMETRY_WAIT: Duration = Duration::from_secs(4);
/// The least the head read of a direct stream is given, even when resolution used up
/// the click's budget: a late candidate still gets a real chance to produce its first
/// byte before it fails into the retryable 503 (#726).
const HEAD_READ_MIN: Duration = Duration::from_secs(5);
/// A release whose measurement ended without a geometry (its copies fit the NZB's
/// layout, or no provider quorum formed) is not measured again for this long.
const GEOMETRY_REMEASURE: Duration = Duration::from_secs(600);

/// A token that cancels when `budget` elapses: the same budget-sleeper wiring on the
/// leader, follower and failover paths, so no watch or wait task spawned for a play
/// request outlives its budget (#294, #305, #383).
pub(crate) fn budget_token(budget: Duration) -> CancellationToken {
    let ct = CancellationToken::new();
    let watcher = ct.clone();
    // The sleeper ends with the token too, so a request that finishes early (a follower,
    // a seek) leaves no task sleeping out the whole budget (#664).
    tokio::spawn(async move {
        tokio::select! {
            () = tokio::time::sleep(budget) => watcher.cancel(),
            () = watcher.cancelled() => {}
        }
    });
    ct
}

/// How long a play token stays pinned to the release it streams after its last request. A
/// playback pauses for hours at most; a token unused for this long resolves afresh (#656).
const PIN_IDLE_TTL: Duration = Duration::from_hours(4);
/// How long a verdict of the NZB store is trusted. The bytes of an NZB outlive it, so a
/// later request skips the indexer but still verifies (#657).
const VERDICT_REUSE: Duration = Duration::from_mins(10);

/// v1 `OrphanIdleThreshold` for play-driven queue items (seconds).
const ORPHAN_IDLE_SECS: u64 = 5 * 60;
/// How often newly measured geometry is written to the database.
const GEOMETRY_SAVE_EVERY: Duration = Duration::from_secs(30);
/// How long a direct stream runs before the release it would fail over to is prepared:
/// past the probes a player opens and drops.
const PREPARE_AFTER: Duration = Duration::from_secs(30);
/// A release smaller than this is over before a backup pays off.
const PREPARE_MIN_BYTES: u64 = 256 * 1024 * 1024;
/// How many clicks are remembered as prepared.
const PREPARED_CLICKS: usize = 1024;
/// SAB priority `Force` (v1 `QueueItem.PriorityOption.Force`).
const PRIORITY_FORCE: i16 = 2;
/// SAB post-processing `None` (v1 `QueueItem.PostProcessingOption.None`).
const POST_PROCESSING_NONE: i16 = 0;

/// How one direct-play request ended, for `infinidysk_play_direct_total`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PlayOutcome {
    /// The body was served, `200` or `206`.
    Streamed,
    /// A `HEAD` request answered with the headers only.
    Head,
    /// Nothing could be read from the release, so the client got a retryable `503`.
    Unservable,
    /// The requested range starts past the end, so the client got a `416`.
    RangeUnsatisfiable,
}

impl PlayOutcome {
    pub const ALL: [Self; 4] = [
        Self::Streamed,
        Self::Head,
        Self::Unservable,
        Self::RangeUnsatisfiable,
    ];

    #[must_use]
    pub const fn label(self) -> &'static str {
        match self {
            Self::Streamed => "streamed",
            Self::Head => "head",
            Self::Unservable => "unservable",
            Self::RangeUnsatisfiable => "range_unsatisfiable",
        }
    }
}

/// Direct-play requests by outcome, read by the metrics sampler.
#[derive(Debug, Default)]
pub struct PlayCounters {
    counts: [AtomicU64; PlayOutcome::ALL.len()],
}

impl PlayCounters {
    fn record(&self, outcome: PlayOutcome) {
        self.counts[outcome as usize].fetch_add(1, Ordering::Relaxed);
    }

    /// `(outcome label, count)` per outcome since process start.
    #[must_use]
    pub fn counts(&self) -> [(&'static str, u64); PlayOutcome::ALL.len()] {
        PlayOutcome::ALL.map(|outcome| {
            (
                outcome.label(),
                self.counts[outcome as usize].load(Ordering::Relaxed),
            )
        })
    }
}

/// Shared state for the play routes.
pub struct Play {
    pub ctx: Arc<dyn ForkContext>,
    pub search: Arc<Search>,
    pub queue: Arc<Queue>,
    pub db: Db,
    /// Serves on-demand streams for `play.stream-mode = direct`.
    pub vfs: Arc<Vfs>,
    /// Watchtower service for `TryWarmCacheAsync`; `None` in tests without one.
    pub watchtower: Option<Arc<Watchtower>>,
    /// How many direct-play requests ended, by outcome; also read by the metrics sampler.
    pub counters: Arc<PlayCounters>,
    /// What the shared availability service knows (#1258).
    availability: Arc<Availability>,
    /// Play-owned queue items and when a click last touched them (orphan cleanup).
    last_seen: Mutex<HashMap<JobId, Timestamp>>,
    /// Seconds a queued job no player asks for is kept ([`ORPHAN_IDLE_SECS`]).
    idle_cleanup_secs: AtomicU64,
    /// How long a direct stream runs before its backup is prepared, in milliseconds
    /// ([`PREPARE_AFTER`]), and the size below which it gets none
    /// ([`PREPARE_MIN_BYTES`]).
    prepare_after_ms: AtomicU64,
    /// How often a running episode is asked how far it has played (#1259).
    next_episode_poll_ms: AtomicU64,
    /// The episodes whose successor was already prepared, newest last.
    next_prepared: Mutex<VecDeque<String>>,
    /// One episode is prepared at a time.
    next_slot: tokio::sync::Semaphore,
    prepare_min_bytes: AtomicU64,
    /// The clicks that had a backup prepared, oldest first: one per playback.
    prepared: Mutex<VecDeque<String>>,
    /// Releases whose derived volumes proved wrong, by [`kept_inspection_key`]: they are
    /// inspected whole (#1217).
    read_whole: Mutex<HashSet<String>>,
    /// In-flight leader leases per content group (v1 `PlayResolutionCoalescer`, simplified).
    coalescer: Arc<Coalescer<Publication>>,
    /// The NZBs clicks fetched and verified, kept for the followers, the sidecar
    /// subtitles and the seeks of the same playback (#657).
    nzbs: NzbStore,
    /// The articles of NZBs no provider could serve, so another indexer's copy of the same
    /// post is not checked again (#1375).
    dead_posts: Mutex<VecDeque<(u64, Instant)>>,
    inspections: Inspections,
    /// The cold starts running now, for the admin API (#915).
    cold_starts: Arc<ColdStarts>,
    /// The archive inspections running now, so a retried click joins one instead of
    /// starting it over and an aborted click does not lose it (#911).
    flights: Arc<Flights>,
    /// How many archive inspections read at once; the others wait for a place, so retries
    /// of many cold releases cannot take every provider connection from playback.
    inspection_slots: Arc<tokio::sync::Semaphore>,
    /// What each play token streams, so a seek or reconnect serves the same release
    /// without resolving the click again (#656).
    pins: Pins<Resolved>,
    /// Mid-stream failover driver, wired after construction (it holds an `Arc<Play>`).
    failover: OnceLock<Arc<crate::failover::Failover>>,
    /// Posted-geometry measurements started before direct play, by file content hash:
    /// when one started, and a flag that turns `true` when it ended. A release is
    /// measured once per [`GEOMETRY_REMEASURE`], however many requests open it.
    measuring: Mutex<HashMap<String, (Instant, tokio::sync::watch::Receiver<bool>)>>,
    /// The least the head read of a direct stream is given, in milliseconds; see
    /// [`HEAD_READ_MIN`] and [`Play::set_head_read_min`].
    head_read_min_ms: AtomicU64,
    /// How long a request waits for the posted-geometry measurement, in milliseconds; see
    /// [`PLAY_GEOMETRY_WAIT`] and [`Play::set_geometry_wait`].
    geometry_wait_ms: AtomicU64,
    /// Who each recent click was for (#794): the label of its access token, by click id, so a
    /// watchdog row can name the person without every recording call carrying the request.
    click_labels: Mutex<HashMap<String, String>>,
}

/// The most archive inspections that read at once.
const INSPECTIONS_AT_ONCE: usize = 3;

/// The most click labels kept; the oldest are not tracked, so a full map starts over.
const CLICK_LABELS_MAX: usize = 4096;

/// Builds the play state around the shared search state.
#[must_use]
pub fn build(
    ctx: Arc<dyn ForkContext>,
    search: Arc<Search>,
    queue: Arc<Queue>,
    db: Db,
    vfs: Arc<Vfs>,
    watchtower: Option<Arc<Watchtower>>,
    counters: Arc<PlayCounters>,
) -> Arc<Play> {
    Arc::new(Play {
        ctx,
        search,
        queue,
        db,
        vfs,
        watchtower,
        counters,
        availability: Arc::default(),
        last_seen: Mutex::new(HashMap::new()),
        idle_cleanup_secs: AtomicU64::new(ORPHAN_IDLE_SECS),
        prepare_after_ms: AtomicU64::new(PREPARE_AFTER.as_secs() * 1000),
        next_episode_poll_ms: AtomicU64::new(10_000),
        next_prepared: Mutex::default(),
        next_slot: tokio::sync::Semaphore::new(1),
        prepare_min_bytes: AtomicU64::new(PREPARE_MIN_BYTES),
        prepared: Mutex::default(),
        read_whole: Mutex::default(),
        coalescer: Arc::default(),
        nzbs: NzbStore::default(),
        dead_posts: Mutex::default(),
        inspections: Inspections::default(),
        cold_starts: Arc::new(ColdStarts::default()),
        flights: Arc::default(),
        inspection_slots: Arc::new(tokio::sync::Semaphore::new(INSPECTIONS_AT_ONCE)),
        pins: Pins::new(PIN_IDLE_TTL),
        failover: OnceLock::new(),
        measuring: Mutex::new(HashMap::new()),
        head_read_min_ms: AtomicU64::new(
            u64::try_from(HEAD_READ_MIN.as_millis()).unwrap_or(u64::MAX),
        ),
        geometry_wait_ms: AtomicU64::new(
            u64::try_from(PLAY_GEOMETRY_WAIT.as_millis()).unwrap_or(u64::MAX),
        ),
        click_labels: Mutex::new(HashMap::new()),
    })
}

pub fn router(state: Arc<Play>) -> Router {
    Router::new()
        // axum allows no static suffix on a parameter segment, so the `.json` suffix is
        // matched via a wildcard and checked in the handler (v1 route: `{id}.json`).
        .route(
            "/adapters/addon/{token}/stream/{type}/{*file}",
            get(stream).options(stream_options),
        )
        // axum allows no static suffix on a parameter segment, so the `.mkv` suffix is
        // matched via a wildcard and checked in the handler (v1 route: `{nzbToken}.mkv`).
        .route("/adapters/addon/{token}/play/{*file}", get(play))
        .route("/api/search/{token}/play/{*file}", get(play))
        // Stremio `subtitles` resource (#317): `{id}.json` lists the languages a resolved
        // release serves, each with a play-scoped URL.
        .route(
            "/adapters/addon/{token}/subtitles/{type}/{*file}",
            get(subtitles).options(subtitles_options),
        )
        .with_state(state)
}

// --- GET|OPTIONS /adapters/addon/{token}/stream/{type}/{id}.json (v1 ProfileReadController) ---

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamResponse {
    streams: Vec<StreamItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamItem {
    name: String,
    description: String,
    title: String,
    /// This app's own on-demand play URL. Absent on the `nzbUrl` variant (#315), which
    /// hands the NZB to a client that streams from the providers itself.
    #[serde(skip_serializing_if = "Option::is_none")]
    url: Option<String>,
    /// Stremio `nzbUrl` (#315): the NZB of this candidate, so a client with a native
    /// NNTP engine can stream it without this app in the media path.
    #[serde(skip_serializing_if = "Option::is_none")]
    nzb_url: Option<String>,
    /// Index of the streamed video file inside the NZB (#314); absent when the NZB is
    /// not cached, e.g. when the candidate was not preflight-verified.
    #[serde(skip_serializing_if = "Option::is_none")]
    file_idx: Option<u32>,
    /// Stremio `fileMustInclude` (#315): a regex matching the streamed video file, so the
    /// client picks the file this app would have streamed. Absent with `file_idx`.
    #[serde(skip_serializing_if = "Option::is_none")]
    file_must_include: Option<String>,
    behavior_hints: StreamBehaviorHints,
    meta: StreamMeta,
    failover_id: String,
    extra: StreamExtra,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamBehaviorHints {
    filename: String,
    video_size: i64,
    /// The `OpenSubtitles` hash of the streamed file, only when it was computed for the
    /// measured size sent as `videoSize` (#942).
    #[serde(skip_serializing_if = "Option::is_none")]
    video_hash: Option<String>,
    binge_group: String,
    not_web_ready: bool,
    /// The indexer that listed the release; `AIOStreams` reads it before falling back to the
    /// 🌐 line of the description.
    indexer: String,
    /// When the release was posted (RFC 3339), for the age filters and sorting of `AIOStreams`.
    #[serde(skip_serializing_if = "Option::is_none")]
    publish_date: Option<String>,
    /// The `AIOStreams` service id for the play-URL entry: `nzbdav`, the NzbDAV-compatible
    /// streamer this app is. Without it `AIOStreams` guesses the service from `name` and takes
    /// `[NZB]` for its own engine with nothing cached. Absent on the native `nzbUrl` entry,
    /// which the player's own Usenet engine plays.
    #[serde(skip_serializing_if = "Option::is_none")]
    service: Option<&'static str>,
    /// With `service`: the release is in the library or preflight-verified, so a click
    /// streams it at once.
    #[serde(skip_serializing_if = "Option::is_none")]
    cached: Option<bool>,
    /// Length in seconds of an analyzed library file; `AIOStreams` derives the bitrate
    /// from it.
    #[serde(skip_serializing_if = "Option::is_none")]
    duration: Option<u64>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamMeta {
    indexer: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    in_library: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    availability: Option<String>,
    /// Whether the NZB carries PAR2 recovery blocks (#314); absent when not cached.
    #[serde(skip_serializing_if = "Option::is_none")]
    par2: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    languages: Option<Vec<String>>,
    #[serde(skip_serializing_if = "Option::is_none")]
    subtitle_languages: Option<Vec<String>>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct StreamExtra {
    failover_id: String,
}

async fn stream_options() -> Response {
    search::cors_headers(StatusCode::NO_CONTENT.into_response())
}

async fn stream(
    State(state): State<Arc<Play>>,
    Path((url_token, r#type, file)): Path<(String, String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let arrived = Instant::now();
    let Some(id) = file.strip_suffix(".json") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = id.to_owned();
    let Some(resolved) = search::resolve_url_token(&state.search, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // A native entry is fetched past neodysk, so a link with a bandwidth or data limit
    // gets none: neither could be enforced there (#1383).
    let metered = resolved.access_id.is_some_and(|id| {
        state
            .search
            .service
            .access()
            .meter()
            .limits(id)
            .is_some_and(|l| l.max_bytes_per_sec > 0 || l.monthly_bytes > 0)
    });
    let token = resolved.profile_token;
    let Some(profile) = state.search.service.get_profile(&token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !state
        .search
        .service
        .is_adapter_enabled(&token, "addon")
        .await
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let ct = CancellationToken::new();
    let Some(result) = state.stream_list(&token, &r#type, &id, arrived, &ct).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let settings = state.view().await;
    let broken = state.ctx.preflight_broken_history(negative_ttl(&settings));
    let names: Vec<String> = result
        .candidates
        .iter()
        .map(|c| search::to_nzb_file_name(&c.title))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let ready: HashSet<String> = state
        .db
        .ready_nzb_file_names(&names, &broken, is_video_file)
        .await
        .unwrap_or_default()
        .into_iter()
        .map(|n| n.to_lowercase())
        .collect();
    let base_url = search::public_base_url(&headers, &uri, configured_base_url(&settings));
    let episode = requested_episode(&state.search.service, &result.r#type, &id, &ct).await;
    let in_library: Vec<(&str, String)> = result
        .candidates
        .iter()
        .map(|c| (c.title.as_str(), search::to_nzb_file_name(&c.title)))
        .filter(|(_, name)| ready.contains(&name.to_lowercase()))
        .collect();
    let analyzed = analyzed_files(&state.db, &in_library, &broken, episode).await;
    let streams: Vec<StreamItem> = result
        .candidates
        .iter()
        .zip(result.play_tokens.iter())
        // Another indexer's copy of a release is not listed, only tried (#1375).
        .filter(|(c, _)| c.copy_of.is_none())
        .flat_map(|(c, play_token)| {
            create_streams(
                c,
                listed_on(&result.candidates, c),
                &result.r#type,
                &url_token,
                play_token,
                &base_url,
                &ready,
                &analyzed,
                &settings.play,
                &state,
                episode,
                &profile,
            )
        })
        .filter(|s| !metered || s.nzb_url.is_none())
        .collect();
    search::cors_headers(Json(StreamResponse { streams }).into_response())
}

impl Play {
    /// The releases the addon lists for `id` with `profile_token`, in its order: the search,
    /// a short wait for its preflight and without those known to be dead. The title search
    /// (#1140) asks here too, so both list the same. `None` for an unknown profile or type.
    pub async fn stream_list(
        &self,
        profile_token: &str,
        r#type: &str,
        id: &str,
        arrived: Instant,
        ct: &CancellationToken,
    ) -> Option<infinidysk_profiles::SearchOutcome> {
        self.search.sync_settings().await;
        // Asked alongside the search and never waited for (#1258).
        let early = self.view().await.availability;
        let imdb = availability::imdb_id(id).filter(|_| early.read);
        if let Some(imdb) = imdb {
            self.availability.refresh(&early, imdb);
        }
        let mut result = stream_outcome(self, profile_token, r#type, id, ct).await?;
        let settings = self.view().await;
        wait_for_preflight(self, &result, &settings, arrived).await;
        if let Some(imdb) = imdb {
            let providers = self.ctx.provider_hosts().await;
            self.availability.order(imdb, &providers, &mut result);
        }
        let hidden = hide_known_dead(&mut result, |c| is_known_dead(self, &settings, c));
        if hidden > 0 {
            debug!(
                hidden,
                shown = result.candidates.len(),
                r#type = %result.r#type,
                id = %result.id,
                "stream list: left out releases known to be dead"
            );
        }
        Some(result)
    }
}

/// How long a stream list may still wait for the preflight its search started: at most
/// `wait`, and never past `deadline` counted from the request's arrival (`elapsed` ago).
/// `None` when nothing is left to wait.
fn stream_wait_budget(wait: Duration, deadline: Duration, elapsed: Duration) -> Option<Duration> {
    let budget = wait.min(deadline.saturating_sub(elapsed));
    (!budget.is_zero()).then_some(budget)
}

/// Gives the preflight of this search a short, bounded time to finish before the stream
/// list answers, so the releases it finds dead are left out of the first answer already.
/// The preflight keeps running after the wait; a later request sees its result.
async fn wait_for_preflight(
    state: &Play,
    result: &infinidysk_profiles::SearchOutcome,
    settings: &PlayView,
    arrived: Instant,
) {
    if result.candidates.is_empty() {
        return;
    }
    let Some(budget) = stream_wait_budget(
        settings.preflight_stream_wait,
        settings.preflight_stream_deadline,
        arrived.elapsed(),
    ) else {
        return;
    };
    let started = Instant::now();
    let finished = state
        .ctx
        .preflight_wait_session(&result.profile_token, &result.r#type, &result.id, budget)
        .await;
    debug!(
        finished,
        waited_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
        budget_ms = u64::try_from(budget.as_millis()).unwrap_or(u64::MAX),
        "stream list: waited for preflight"
    );
}

/// Whether a candidate is known to be dead right now: preflight or a click found its
/// articles missing, a click found its file broken, or Warden lists its fingerprint
/// (when `warden.hide_dead` is on). Only in-memory lookups; no provider or indexer traffic.
fn is_known_dead(state: &Play, settings: &PlayView, c: &Candidate) -> bool {
    let ttl = negative_ttl(settings);
    if state.ctx.preflight_is_failed(&c.nzb_url, ttl)
        || state
            .ctx
            .preflight_is_file_name_broken(&search::to_nzb_file_name(&c.title), ttl)
    {
        return true;
    }
    settings.warden_hide_dead && warden_lists_dead(state, c)
}

/// Whether Warden lists the candidate's fingerprint as dead.
fn warden_lists_dead(state: &Play, c: &Candidate) -> bool {
    state.ctx.warden().is_some_and(|w| {
        let fp = preferred::warden_fingerprint(c.size, c.poster.as_deref(), c.usenet_date);
        w.is_dead_cached(fp.as_deref())
    })
}

/// Leaves the candidates `is_dead` names out of a stream list, with their play tokens.
/// When every candidate is dead the list stays as it is, like the search-time Warden
/// filter, so a player never gets an empty answer for content that exists. Returns how
/// many were left out.
fn hide_known_dead(
    result: &mut infinidysk_profiles::SearchOutcome,
    is_dead: impl Fn(&Candidate) -> bool,
) -> usize {
    let dead: Vec<bool> = result.candidates.iter().map(&is_dead).collect();
    let hidden = dead.iter().filter(|d| **d).count();
    if hidden == 0 || hidden == dead.len() {
        return 0;
    }
    let mut keep = dead.iter().map(|d| !*d);
    result.candidates.retain(|_| keep.next().unwrap_or(true));
    let mut keep = dead.iter().map(|d| !*d);
    result.play_tokens.retain(|_| keep.next().unwrap_or(true));
    hidden
}

/// The search outcome behind an addon content id: a catalog tile's `search:` id (#318) is
/// the free-text query it was built from, every other id an external one (v1
/// `SearchByImdbAsync`).
async fn stream_outcome(
    state: &Play,
    token: &str,
    r#type: &str,
    id: &str,
    ct: &CancellationToken,
) -> Option<infinidysk_profiles::SearchOutcome> {
    if let Some(hit) = search::parse_catalog_id(id) {
        // The `|{tile}` discriminator is cosmetic. The query's own id is the content
        // group, so the catalog listing and every stream request for it share one group
        // (play-job reuse, failover order).
        let group_id = search::catalog_meta_id(&hit.query, 0);
        return state
            .search
            .service
            .search_text(token, r#type, &group_id, &hit.query, hit.episode, ct, true)
            .await;
    }
    state
        .search
        .service
        .search_by_imdb(token, r#type, id, ct, None, false, true)
        .await
}

// --- GET|OPTIONS /adapters/addon/{token}/subtitles/{type}/{id}.json (Stremio subtitles resource, #317) ---

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SubtitlesResponse {
    subtitles: Vec<SubtitleItem>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SubtitleItem {
    id: String,
    lang: String,
    url: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    label: Option<String>,
}

async fn subtitles_options() -> Response {
    search::cors_headers(StatusCode::NO_CONTENT.into_response())
}

/// Lists the subtitle languages of every library release the content id resolves to:
/// embedded tracks of its videos plus sidecar sub files, each with a `/view` URL that
/// streams the subtitle (original format) without downloading the video (#192, #317).
async fn subtitles(
    State(state): State<Arc<Play>>,
    Path((url_token, r#type, file)): Path<(String, String, String)>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(id) = file.strip_suffix(".json") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let id = id.to_owned();
    let Some(resolved) = search::resolve_url_token(&state.search, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let access_id = resolved.access_id;
    let token = resolved.profile_token;
    if state.search.service.get_profile(&token).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !state
        .search
        .service
        .is_adapter_enabled(&token, "addon")
        .await
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let ct = CancellationToken::new();
    let Some(result) = state
        .search
        .service
        .search_by_imdb(&token, &r#type, &id, &ct, None, false, true)
        .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let settings = state.view().await;
    let broken = state.ctx.preflight_broken_history(negative_ttl(&settings));
    let names: Vec<String> = result
        .candidates
        .iter()
        .map(|c| search::to_nzb_file_name(&c.title))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    let history = state
        .db
        .completed_history_by_file_names(&names, None, &broken)
        .await
        .unwrap_or_default();
    let base = search::public_base_url(&headers, &uri, configured_base_url(&settings));
    let base = base.trim_end_matches('/');
    let mut subs = Vec::new();
    for entry in &history {
        let items = state
            .db
            .history_file_items(entry.id)
            .await
            .unwrap_or_default();
        let probes = state
            .db
            .media_probes(&items.iter().map(|i| i.id).collect::<Vec<_>>())
            .await
            .unwrap_or_default();
        for item in &items {
            if item.health_state == HealthState::Hidden {
                continue;
            }
            if infinidysk_core::media::is_video(&item.name) {
                let Some(info) = probes.get(&item.id).and_then(|p| p.info.as_deref()) else {
                    continue;
                };
                for stream in infinidysk_db::subs::subtitle_streams(info) {
                    let Some(ext) = infinidysk_core::subs::codec_ext(&stream.codec) else {
                        continue;
                    };
                    let name = infinidysk_core::subs::virtual_name(
                        infinidysk_core::subs::stem(&item.name),
                        &stream,
                        ext,
                    );
                    let lang =
                        infinidysk_core::subs::lang2(stream.language.as_deref().unwrap_or("und"));
                    let dir = item.path.rsplit_once('/').map_or("", |(d, _)| d);
                    subs.push(SubtitleItem {
                        id: format!("{}:{}", item.id, stream.ordinal),
                        label: stream.title.clone().or_else(|| Some(lang.clone())),
                        lang,
                        url: view_url(base, &format!("{dir}/{name}"), &settings, access_id),
                    });
                }
            } else if infinidysk_core::subs::is_subtitle(&item.name)
                && let Some((lang, _)) = infinidysk_core::subs::parse_sidecar(&item.name)
            {
                subs.push(SubtitleItem {
                    id: item.id.to_string(),
                    label: Some(lang.clone()),
                    lang,
                    url: view_url(base, &item.path, &settings, access_id),
                });
            }
        }
    }
    // A release that is only streamed never reaches the history above, so its sidecar
    // subtitles were invisible to a player (#526).
    subs.extend(cached_sidecar_subtitles(
        &state,
        &result.candidates,
        &result.play_tokens,
        &url_token,
        base,
    ));
    search::cors_headers(Json(SubtitlesResponse { subtitles: subs }).into_response())
}

/// The sidecar subtitles of the candidates whose NZB the click already verified: listed from
/// the cached NZB bytes, so a subtitle resource never spends indexer traffic of its own.
fn cached_sidecar_subtitles(
    state: &Play,
    candidates: &[Candidate],
    play_tokens: &[String],
    profile: &str,
    base: &str,
) -> Vec<SubtitleItem> {
    let mut subs = Vec::new();
    for (i, candidate) in candidates.iter().enumerate() {
        let Some(play_token) = play_tokens.get(i) else {
            continue;
        };
        let Some(bytes) = cached_nzb_bytes(state, &candidate.nzb_url) else {
            continue;
        };
        let Some(doc) = parse_nzb(&bytes) else {
            continue;
        };
        for file in &doc.files {
            let name = file.name();
            let multiplexed = name.contains('/') || file.bytes() > SIDECAR_LIMIT;
            if multiplexed || !infinidysk_core::subs::is_subtitle(name) {
                continue;
            }
            let Some((lang, _)) = infinidysk_core::subs::parse_sidecar(name) else {
                continue;
            };
            subs.push(SubtitleItem {
                id: format!("play:{play_token}:{name}"),
                label: Some(lang.clone()),
                lang,
                url: play_sidecar_url(base, profile, play_token, name),
            });
        }
    }
    subs
}

/// A `/view` URL that serves `path` (a `/content/…` path, real or virtual) to a player.
/// An access link gets a key of its own for that one file, never the shared one (#1383).
fn view_url(base: &str, path: &str, settings: &PlayView, link: Option<uuid::Uuid>) -> String {
    let encoded = encode_path(path);
    match link {
        Some(link) => format!(
            "{base}/view{encoded}?{}",
            link_query(settings, path, link, link::UNCOUNTED)
        ),
        None => format!("{base}/view{encoded}?downloadKey={}", settings.download_key),
    }
}

/// The query of a `/view` URL that only works for `link`, counting as `stream`.
fn link_query(settings: &PlayView, path: &str, link: uuid::Uuid, stream: &str) -> String {
    let secret = if settings.strm_key.is_empty() {
        &settings.download_key
    } else {
        &settings.strm_key
    };
    let key = infinidysk_webdav::link_view_key(secret, path, link, stream);
    format!("downloadKey={key}&link={link}&stream={stream}")
}

/// What a play of an access link answers: its bytes counted against the link, and a
/// redirect to the library turned into a URL that still knows the link (#1383).
fn under_link(
    mut response: Response,
    slot: Option<link::Slot>,
    link: uuid::Uuid,
    stream: &str,
    prefix: &str,
    settings: &PlayView,
) -> Response {
    if response.status() == StatusCode::FOUND {
        let view = format!("{prefix}/view/");
        let url = response
            .headers()
            .get(header::LOCATION)
            .and_then(|v| v.to_str().ok())
            .and_then(|url| url.strip_prefix(&view))
            .and_then(|url| url.split_once('?'))
            .and_then(|(path, query)| {
                let extension = query.split('&').find(|p| p.starts_with("extension="))?;
                let query = link_query(settings, path, link, stream);
                HeaderValue::from_str(&format!("{view}{path}?{query}&{extension}")).ok()
            });
        if let Some(url) = url {
            response.headers_mut().insert(header::LOCATION, url);
        }
        // The `/view` request takes its own place under the same stream.
        return response;
    }
    match slot {
        Some(slot) if response.status().is_success() => {
            response.map(|body| infinidysk_webdav::metered_body(body, slot))
        }
        Some(slot) => {
            slot.discard();
            response
        }
        None => response,
    }
}

/// A player-facing URL for one sidecar subtitle of a streamed release: the play route of the
/// token that release was published under, plus the file inside its NZB (#526).
fn play_sidecar_url(base: &str, profile: &str, play_token: &str, name: &str) -> String {
    format!(
        "{base}/adapters/addon/{profile}/play/{play_token}/{}",
        encode_path(name)
    )
}

/// Percent-encodes everything a URL path must not carry, keeping the separators.
fn encode_path(path: &str) -> String {
    use std::fmt::Write as _;
    let mut encoded = String::with_capacity(path.len());
    for &b in path.as_bytes() {
        if b.is_ascii_alphanumeric() || matches!(b, b'-' | b'.' | b'_' | b'~' | b'/') {
            encoded.push(char::from(b));
        } else {
            let _ = write!(encoded, "%{b:02X}");
        }
    }
    encoded
}

/// How many indexers list the release `leader`, itself included.
fn listed_on(candidates: &[Candidate], leader: &Candidate) -> usize {
    let source = |c: &'_ Candidate| {
        c.source_indexer_name
            .clone()
            .unwrap_or_else(|| c.indexer_name.clone())
    };
    candidates
        .iter()
        .filter(|c| c.copy_of.as_ref() == Some(&leader.nzb_url))
        .map(source)
        .chain([source(leader)])
        .collect::<HashSet<_>>()
        .len()
}

/// The media analysis of the file each library release streams for this request, keyed by
/// its lowercased NZB file name. Releases never analyzed are absent.
async fn analyzed_files(
    db: &Db,
    releases: &[(&str, String)],
    broken: &[String],
    episode: Option<Episode>,
) -> HashMap<String, Analyzed> {
    let names: Vec<String> = releases
        .iter()
        .map(|(_, name)| name.clone())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if names.is_empty() {
        return HashMap::new();
    }
    // The analysis only adds detail: a list without it is still right to answer.
    let unreadable = |reason: &dyn std::fmt::Display| {
        warn!(reason = %reason, "could not read the media analysis for the stream list");
    };
    let history = db
        .completed_history_by_file_names(&names, None, broken)
        .await
        .inspect_err(|e| unreadable(e))
        .unwrap_or_default();
    let mut files: Vec<(String, Item, Vec<String>)> = Vec::new();
    for entry in history {
        let name = entry.file_name.to_lowercase();
        // The newest import of a release comes first, and is the one a click plays.
        if files.iter().any(|(n, ..)| *n == name) {
            continue;
        }
        let items = db
            .history_file_items(entry.id)
            .await
            .inspect_err(|e| unreadable(e))
            .unwrap_or_default();
        let videos: Vec<&Item> = items
            .iter()
            .filter(|i| i.health_state != HealthState::Hidden && is_video_file(&i.name))
            .collect();
        let title = releases
            .iter()
            .find(|(_, n)| n.to_lowercase() == name)
            .map(|(title, _)| *title);
        let Some(video) = select_best_video(&videos, episode, title) else {
            continue;
        };
        // Beside a single video every subtitle file is its own, also one in a subfolder; in
        // a pack only those named after the episode's file.
        let only_video = videos
            .iter()
            .filter(|v| !is_sample_candidate(v, &videos))
            .count()
            <= 1;
        let sidecars = items
            .iter()
            .filter(|i| {
                i.health_state != HealthState::Hidden
                    && infinidysk_core::subs::is_subtitle(&i.name)
                    && (only_video || is_sidecar_of(&i.name, &video.name))
            })
            .filter_map(|i| infinidysk_core::subs::parse_sidecar(&i.name).map(|(lang, _)| lang))
            .collect::<Vec<_>>();
        files.push((name, video.clone(), sidecars));
    }
    let ids: Vec<_> = files.iter().map(|(_, video, _)| video.id).collect();
    let probes = db
        .media_probes(&ids)
        .await
        .inspect_err(|e| unreadable(e))
        .unwrap_or_default();
    files
        .into_iter()
        .filter_map(|(name, video, sidecars)| {
            let info = probes.get(&video.id)?.info.as_deref()?;
            let found = Analyzed::parse(info, &sidecars)
                .inspect_err(|e| unreadable(e))
                .ok()?;
            Some((name, found))
        })
        .collect()
}

/// Whether the subtitle file `sidecar` is named after `video`.
fn is_sidecar_of(sidecar: &str, video: &str) -> bool {
    sidecar
        .strip_prefix(infinidysk_core::subs::stem(video))
        .is_some_and(|rest| rest.starts_with('.'))
}

/// v1 `ProfileAddonFactory.CreateStream`, plus the fork's `nzbUrl` variant (#315).
///
/// Returns the play-URL stream this app serves, and — with `play.emit-nzb-url` — a second
/// stream per candidate that carries `nzbUrl` instead of a play URL, so a client with a
/// native NNTP engine can read the release from the providers itself. Two separate entries,
/// not one entry with both sources: the Stremio stream format defines exactly one source per
/// stream, and a client that cannot stream Usenet keeps picking the play URL entry.
#[expect(
    clippy::too_many_arguments,
    reason = "v1 `CreateStream` arguments plus the play settings the fork variant needs"
)]
fn create_streams(
    c: &Candidate,
    listed_on: usize,
    r#type: &str,
    token: &str,
    play_token: &str,
    base_url: &str,
    ready: &HashSet<String>,
    analyzed: &HashMap<String, Analyzed>,
    play: &PlaySettings,
    state: &Play,
    episode: Option<Episode>,
    profile: &Profile,
) -> Vec<StreamItem> {
    let ty = r#type;
    let indexer = listed_indexer(c).to_owned();
    let binge = binge_group(c, ty, play.binge_group());
    let sorted = |value: Option<&str>| {
        let mut v: Vec<String> = language::parse_languages(value).into_iter().collect();
        v.sort();
        v
    };
    let library_name = search::to_nzb_file_name(&c.title).to_lowercase();
    let in_library = ready.contains(&library_name);
    // What the analysis of the library file found replaces what the indexer claims.
    let found = analyzed.get(&library_name);
    let audio_languages = found
        .and_then(|a| a.audio.clone())
        .unwrap_or_else(|| sorted(c.language.as_deref()));
    let subtitle_languages = found
        .and_then(|a| a.subtitles.clone())
        .unwrap_or_else(|| sorted(c.subs.as_deref()));
    let hit = state.ctx.preflight_cache_get(&c.nzb_url);
    let verified_available = c.verified_available
        || hit
            .as_ref()
            .is_some_and(|h| h.verdict == Verdict::Available);
    // #314: from the preflight-cached NZB (no provider traffic), the streamed file's
    // index and whether the release carries PAR2 recovery blocks.
    let nzb_details = hit
        .as_ref()
        .and_then(|h| h.nzb_bytes.as_deref())
        .and_then(|bytes| nzb_stream_details(bytes, episode));
    let file_idx = nzb_details.as_ref().map(|d| d.file_index);
    let par2 = nzb_details.as_ref().map(|d| d.par2);
    let base = base_url.trim_end_matches('/');
    let publish_date = release_date(c).map(|t| t.to_string());
    let (video_size, video_hash) =
        stream_video_size(state, nzb_details.as_ref(), &c.nzb_url, c.size, episode);
    let hints = |binge_group: String, service: Option<&'static str>| StreamBehaviorHints {
        filename: search::sanitize_file_name(&c.title),
        video_size,
        video_hash: video_hash.clone(),
        binge_group,
        not_web_ready: true,
        indexer: indexer.clone(),
        publish_date: publish_date.clone(),
        service,
        cached: service.map(|_| in_library || verified_available),
        duration: found.and_then(|a| a.duration_secs),
    };
    let meta = || StreamMeta {
        indexer: indexer.clone(),
        in_library: in_library.then_some(true),
        availability: verified_available.then_some("available".to_owned()),
        par2,
        languages: (!audio_languages.is_empty()).then_some(audio_languages.clone()),
        subtitle_languages: (!subtitle_languages.is_empty()).then_some(subtitle_languages.clone()),
    };
    let mut description = build_description(
        c,
        &indexer,
        listed_on,
        in_library,
        verified_available,
        &audio_languages,
        &subtitle_languages,
    );
    if let Some(summary) = found.and_then(|a| a.summary.as_deref()) {
        description.push_str("\n🎞️ ");
        description.push_str(summary);
    }
    // The profile's own templates replace the built-in texts (#1382).
    let label = |name: &str| {
        label_value(
            name,
            c,
            &indexer,
            profile,
            &Markers {
                in_library,
                verified_available,
                audio_languages: &audio_languages,
            },
        )
    };
    if !profile.stream_description_template.is_empty() {
        let own = labels::render(
            &profile.stream_description_template,
            labels::MAX_DESCRIPTION_TEMPLATE,
            label,
        );
        if !own.trim().is_empty() {
            description = own;
        }
    }
    let native_label = play.emit_nzb_url.then(|| native_description(&description));
    let container = nzb_details
        .as_ref()
        .map_or("mkv", |d| container_extension(&d.file_name));
    // The resolution tier goes into `name`: clients derive their quality badges, sorting and
    // filters from it, like they do for debrid addons (`[RD] 1080p`) (#762).
    let mut name = stream_name(&indexer, &c.title);
    if !profile.stream_name_template.is_empty() {
        let own = labels::render(
            &profile.stream_name_template,
            labels::MAX_NAME_TEMPLATE,
            label,
        );
        if !own.trim().is_empty() {
            name = own;
        }
    }
    let mut items = vec![StreamItem {
        name: name.clone(),
        title: description.clone(),
        description,
        url: Some(format!(
            "{base}/adapters/addon/{token}/play/{play_token}.{container}"
        )),
        nzb_url: None,
        file_idx,
        file_must_include: None,
        behavior_hints: hints(binge.clone(), Some("nzbdav")),
        meta: meta(),
        failover_id: play_token.to_owned(),
        extra: StreamExtra {
            failover_id: play_token.to_owned(),
        },
    }];
    if let Some(native) = native_label {
        let nzb_url = if play.nzb_url_source() == "indexer" {
            c.nzb_url.trim().to_owned()
        } else {
            format!("{base}/api/search/{token}/nzb/{play_token}.nzb")
        };
        if !nzb_url.is_empty() {
            let file_must_include = nzb_details.as_ref().map(|d| file_must_include(d, &c.title));
            items.push(StreamItem {
                name: format!("{name} · native"),
                title: native.clone(),
                description: native,
                url: None,
                nzb_url: Some(nzb_url),
                file_idx,
                file_must_include,
                behavior_hints: hints(format!("{binge}|native"), None),
                meta: meta(),
                failover_id: format!("{play_token}-native"),
                extra: StreamExtra {
                    failover_id: format!("{play_token}-native"),
                },
            });
        }
    }
    items
}

/// The `nzbUrl` variant's label: the same release description plus a marker, so the two
/// entries for one release stay distinguishable in the client's stream list (#315).
fn native_description(description: &str) -> String {
    format!("{description}\n📡 Native NNTP")
}

/// Stremio `fileMustInclude` (#315): the streamed video file's name and the release name as
/// one case-insensitive regex, in the `/…/i` form of the SDK's examples.
fn file_must_include(details: &NzbStreamDetails, release: &str) -> String {
    let name = details
        .file_name
        .rsplit('/')
        .next()
        .unwrap_or(&details.file_name);
    let release = release.trim();
    if release.is_empty() || name.eq_ignore_ascii_case(release) {
        format!("/{}/i", regex_escape(name))
    } else {
        format!("/{}|{}/i", regex_escape(name), regex_escape(release))
    }
}

/// Escapes the regex metacharacters of a literal file or release name, so a name with dots or
/// brackets matches itself instead of acting as a pattern.
fn regex_escape(value: &str) -> String {
    let mut out = String::with_capacity(value.len());
    for ch in value.chars() {
        if "\\^$.|?*+()[]{}/".contains(ch) {
            out.push('\\');
        }
        out.push(ch);
    }
    out
}

/// When the release was posted: the indexer's date, else the Usenet date. A Watchtower
/// shortlist pointer keeps only the Usenet date, so its candidates have no indexer date.
pub(crate) fn release_date(c: &Candidate) -> Option<Timestamp> {
    c.posted.or(c.usenet_date)
}

/// v1 `ProfileAddonFactory.BuildDescription`.
fn build_description(
    c: &Candidate,
    indexer: &str,
    listed_on: usize,
    in_library: bool,
    verified_available: bool,
    audio_languages: &[String],
    subtitle_languages: &[String],
) -> String {
    let mut details = vec![format!("💾 {}", format_bytes(c.size))];
    if let Some(q) = quality_label(&c.title) {
        details.push(q);
    }
    if let Some(posted) = release_date(c) {
        details.push(format!("📅 {}", format_age(Timestamp::now() - posted)));
    }
    let mut lines = vec![
        c.title.clone(),
        details.join(" | "),
        if listed_on > 1 {
            format!("🌐 {indexer} · {listed_on} indexers")
        } else {
            format!("🌐 {indexer}")
        },
    ];
    let mut markers = state_markers(in_library, verified_available);
    markers.extend(audio_flag_markers(audio_languages));
    if !markers.is_empty() {
        lines.push(markers.join(" "));
    }
    if !subtitle_languages.is_empty() {
        lines.push(format!("💬 Subs: {}", subtitle_languages.join(", ")));
    }
    lines.join("\n")
}

/// What the analysis and the preflight know about a release, as the stream labels say it.
fn state_markers(in_library: bool, verified_available: bool) -> Vec<String> {
    let mut markers = Vec::new();
    if in_library {
        markers.push("⚡ Ready".to_owned());
    }
    if verified_available {
        markers.push("✅ Verified".to_owned());
    }
    markers
}

/// What the stream list knows about a candidate beyond the candidate itself.
struct Markers<'a> {
    in_library: bool,
    verified_available: bool,
    audio_languages: &'a [String],
}

/// The value of one template placeholder; empty when the release states nothing.
fn label_value(
    placeholder: &str,
    c: &Candidate,
    indexer: &str,
    profile: &Profile,
    known: &Markers<'_>,
) -> String {
    let attributes = || Attributes::parse(&c.title);
    let names = |values: Vec<&str>| values.join(" ");
    match placeholder {
        "indexer" => indexer.to_owned(),
        "resolution" => resolution_tier(&c.title).unwrap_or_default().to_owned(),
        "quality" => quality_label(&c.title).unwrap_or_default(),
        "size" if c.size > 0 => format_bytes(c.size),
        "age" => {
            release_date(c).map_or_else(String::new, |posted| format_age(Timestamp::now() - posted))
        }
        "group" => rules::group_as_written(&c.title)
            .unwrap_or_default()
            .to_owned(),
        "hdr" => names(attributes().hdr.iter().filter_map(|h| h.label()).collect()),
        "codec" => names(attributes().codec.iter().map(|c| c.label()).collect()),
        "audio" => names(attributes().audio.iter().map(|a| a.label()).collect()),
        "languages" => known.audio_languages.join(", "),
        "state" => state_markers(known.in_library, known.verified_available).join(" "),
        "score" if !profile.rules.patterns.is_empty() => {
            profile.rules.score(&c.title).0.to_string()
        }
        "release" => c.title.clone(),
        _ => String::new(),
    }
}

/// v1 `ProfileAddonFactory.FormatBytes`.
pub(crate) fn format_bytes(bytes: i64) -> String {
    if bytes <= 0 {
        return "?".to_owned();
    }
    let suffixes = ["B", "KB", "MB", "GB", "TB"];
    let mut index = 0;
    #[allow(clippy::cast_precision_loss)]
    let mut value = bytes as f64;
    while value >= 1024.0 && index < suffixes.len() - 1 {
        value /= 1024.0;
        index += 1;
    }
    let mut s = format!("{value:.2}");
    if s.contains('.') {
        while s.ends_with('0') {
            s.pop();
        }
        if s.ends_with('.') {
            s.pop();
        }
    }
    format!("{} {}", s, suffixes[index])
}

/// v1 `ProfileAddonFactory.FormatAge` (coarse units).
pub(crate) fn format_age(age: jiff::SignedDuration) -> String {
    let secs = age.as_secs();
    let days = secs / 86_400;
    if days >= 365 {
        return format!("{}y", days / 365);
    }
    if days >= 1 {
        return format!("{days}d");
    }
    let hours = secs / 3_600;
    if hours >= 1 {
        return format!("{hours}h");
    }
    format!("{}m", (secs / 60).max(1))
}

/// v1 `ProfileLanguageMetadata.AudioFlags` (flag emoji per language code).
fn audio_flag_markers(codes: &[String]) -> Vec<String> {
    const FLAGS: &[(&str, &str)] = &[
        ("en", "🇬🇧"),
        ("es", "🇪🇸"),
        ("fr", "🇫🇷"),
        ("de", "🇩🇪"),
        ("it", "🇮🇹"),
        ("pt", "🇵🇹"),
        ("nl", "🇳🇱"),
        ("ru", "🇷🇺"),
        ("ja", "🇯🇵"),
        ("ko", "🇰🇷"),
        ("zh", "🇨🇳"),
        ("ar", "🇸🇦"),
        ("hi", "🇮🇳"),
        ("swe", "🇸🇪"),
        ("nor", "🇳🇴"),
        ("dan", "🇩🇰"),
        ("fin", "🇫🇮"),
        ("pol", "🇵🇱"),
        ("tur", "🇹🇷"),
    ];
    let mut out: Vec<String> = codes
        .iter()
        .filter_map(|code| {
            FLAGS
                .iter()
                .find(|(k, _)| *k == code)
                .map(|(_, f)| (*f).to_owned())
        })
        .collect();
    out.dedup();
    out
}

// --- GET /adapters/addon/{token}/play/{nzbToken}.mkv, /api/search/{token}/play/{nzbToken}.mkv ---

async fn play(
    State(state): State<Arc<Play>>,
    Path((token, file)): Path<(String, String)>,
    headers: HeaderMap,
    extensions: Extensions,
    uri: Uri,
    method: Method,
) -> Response {
    let Some((nzb_token, sidecar)) = play_file_parts(&file) else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // An access token resolves to its profile and a label; a revoked one is a 404, so a play
    // URL issued under it stops working with the token (#794).
    let Some(resolved) = search::resolve_url_token(&state.search, &token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    // One read of the settings for the whole request, passed down (#664).
    let settings = state.view().await;
    let prefix = public_path_prefix(&headers, configured_base_url(&settings), &uri);
    // An access link counts one stream per piece of content, and its place is taken before
    // any NZB is fetched, so a refusal costs no indexer hit (#1383). A subtitle and a
    // probe serve no video: only the end date applies, which the token check covered.
    let link = resolved.access_id.map(|id| {
        let entry = state.search.service.cache().get(nzb_token);
        let content = entry
            .as_ref()
            .and_then(|e| content_group_key(&e.r#type, &e.id))
            .unwrap_or_else(|| nzb_token.to_owned());
        (id, content, entry)
    });
    let mut slot = None;
    if let Some((id, content, entry)) = &link
        && sidecar.is_none()
        && method != Method::HEAD
    {
        match state.search.service.access().acquire(*id, content) {
            Ok(taken) => slot = Some(taken),
            Err(refused) => {
                match entry {
                    Some(entry) => {
                        record_refusal(&state, entry, resolved.label.as_deref(), refused);
                    }
                    // Not cached any more: the refusal is still logged, by its content key.
                    None => state.search.service.access().meter().report_refused(
                        *id,
                        refused,
                        content.clone(),
                    ),
                }
                return infinidysk_webdav::link_refused(refused);
            }
        }
    }
    let req = DirectReq {
        headers: &headers,
        head: method == Method::HEAD,
        label: resolved.label.as_deref(),
        access_id: resolved.access_id,
        client: play_client(
            &headers,
            extensions
                .get::<ConnectInfo<SocketAddr>>()
                .map(|info| info.0.ip()),
            &settings.trusted_proxies,
        ),
    };
    let nzb_token = nzb_token.to_owned();
    let mut response = match sidecar {
        Some(name) => play_sidecar(&state, &token, &nzb_token, name, &req).await,
        None => handle(&state, &token, &nzb_token, &prefix, &settings, &req).await,
    };
    if let Some((id, content, _)) = &link {
        let stream = link::stream_id(content);
        response = under_link(response, slot, *id, &stream, &prefix, &settings);
    }
    response.headers_mut().insert(
        header::CACHE_CONTROL,
        HeaderValue::from_static("no-store, no-cache, must-revalidate"),
    );
    response
}

/// What a play URL names: the release's video (`{token}.{container}`) or one of its sidecar
/// subtitle files (`{token}/{name}`), so a streamed release's subtitles need no route of
/// their own (#526).
pub fn play_file_parts(file: &str) -> Option<(&str, Option<&str>)> {
    if !file.contains('/') && infinidysk_core::media::is_video(file) {
        return file.rsplit_once('.').map(|(token, _)| (token, None));
    }
    let (token, name) = file.split_once('/')?;
    let serve =
        !token.is_empty() && !name.contains('/') && infinidysk_core::subs::is_subtitle(name);
    serve.then_some((token, Some(name)))
}

/// The container the play URL ends in when the NZB names its own video file, `.mkv`
/// otherwise: a client that sniffs by extension then picks the demuxer it needs (#526).
fn container_extension(file_name: &str) -> &str {
    match file_name.rsplit_once('.') {
        Some((_, ext)) if infinidysk_core::media::is_video(file_name) => ext,
        _ => "mkv",
    }
}

/// The largest sidecar subtitle served whole; a bigger "subtitle" is not one.
const SIDECAR_LIMIT: u64 = 16_000_000;

/// Serves one sidecar subtitle file of the release a play token points at, read through the
/// same adhoc open the stream uses: a release that is only streamed never reaches the
/// library, so its `.srt` had no URL to list (#526).
async fn play_sidecar(
    state: &Arc<Play>,
    token: &str,
    nzb_token: &str,
    name: &str,
    req: &DirectReq<'_>,
) -> Response {
    // `play()` already synced the settings for this request (#729).
    if state.search.service.get_profile(token).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(entry) = state.search.service.cache().get(nzb_token) else {
        return (
            StatusCode::NOT_FOUND,
            "Link expired. Re-search in your client.",
        )
            .into_response();
    };
    if entry.profile_token != token {
        return StatusCode::NOT_FOUND.into_response();
    }
    // The click that published this play token left its NZB in the play store (or in the
    // preflight cache), so the sidecar is listed and served without any indexer traffic.
    // The release the token streams comes first: it is the one whose subtitles play.
    let streamed = state
        .pins
        .get(token, nzb_token)
        .and_then(|pinned| cached_nzb_bytes(state, &pinned.nzb_url));
    let Some(bytes) = streamed.or_else(|| {
        entry
            .candidates
            .iter()
            .find_map(|c| cached_nzb_bytes(state, &c.nzb_url))
    }) else {
        debug!(
            url = %redact::credentials(&entry.primary().nzb_url),
            name = %name,
            "play sidecar: the release's NZB is not cached; nothing to serve"
        );
        return StatusCode::NOT_FOUND.into_response();
    };
    let Some(file) =
        parse_nzb(&bytes).and_then(|doc| doc.files.into_iter().find(|f| f.name() == name))
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if file.bytes() > SIDECAR_LIMIT {
        return StatusCode::PAYLOAD_TOO_LARGE.into_response();
    }
    let origin = Origin {
        delivery: Delivery::Play,
        client: req.client.clone(),
        // Who the play URL's access token is for, so Sessions show who plays (#794).
        player: req.label.map(str::to_owned),
    };
    // No geometry key and no fill observer: a zero-filled subtitle fails the NUL check below.
    let Ok(mut handle) =
        state
            .vfs
            .open_adhoc(&Arc::new(nzb_file_meta(&file)), name, origin, None, None)
    else {
        return unservable();
    };
    let session = handle.session().cloned();
    let mut body = Vec::new();
    let read = (&mut handle)
        .take(SIDECAR_LIMIT)
        .read_to_end(&mut body)
        .await;
    if let Some(session) = &session {
        state.vfs.sessions().close(session);
    }
    // A subtitle is text: filler from unanswered articles shows up as a NUL byte, and that
    // is not a subtitle the player can use.
    if read.is_err() || body.is_empty() || body.contains(&0) {
        return unservable();
    }
    let mut out = HeaderMap::new();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(infinidysk_webdav::content_type(name)),
    );
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(body.len()));
    if req.head {
        return (StatusCode::OK, out).into_response();
    }
    (StatusCode::OK, out, body).into_response()
}

/// A retryable `503`, the shape both the head gate and an unreadable sidecar answer with.
fn unservable() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, HeaderValue::from_static("5"))],
    )
        .into_response()
}

/// What the on-demand stream path needs from the request: the Range header and HEAD flag.
struct DirectReq<'a> {
    headers: &'a HeaderMap,
    head: bool,
    /// Who the play URL's access token is for (#794); `None` on a bare profile token.
    label: Option<&'a str>,
    /// The id of that token; only such a link's playback is ever reported (#1381).
    access_id: Option<uuid::Uuid>,
    /// User agent and peer address, so separate players do not share read-ahead progress.
    client: String,
}

/// Names a direct-play client for read history and per-client read-ahead state. Forwarded
/// addresses count only when the peer is a configured proxy, as for `WebDAV` reads.
fn play_client(
    headers: &HeaderMap,
    peer: Option<IpAddr>,
    trusted: &[infinidysk_core::proxy::IpNet],
) -> String {
    let fallback = headers
        .get(header::USER_AGENT)
        .and_then(|value| value.to_str().ok())
        .unwrap_or("play");
    let identified = infinidysk_webdav::client(headers, peer, trusted);
    if identified.is_empty() {
        fallback.to_owned()
    } else {
        identified
    }
}

/// v1 `ProfilePlayController.HandleAsync`.
async fn handle(
    state: &Arc<Play>,
    token: &str,
    nzb_token: &str,
    prefix: &str,
    settings: &PlayView,
    req: &DirectReq<'_>,
) -> Response {
    if state.search.service.get_profile(token).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    // A token that streams a release already serves it again as it is: a seek must not
    // pick another release because a mark landed between two requests (#656).
    if let Some(response) = serve_pinned(state, token, nzb_token, settings, req).await {
        return response;
    }
    let Some(entry) = state.search.service.cache().get(nzb_token) else {
        return (
            StatusCode::NOT_FOUND,
            "Link expired. Re-search in your client.",
        )
            .into_response();
    };
    if entry.profile_token != token {
        return StatusCode::NOT_FOUND.into_response();
    }
    // v1 `WatchtowerStore.TryWarmCacheAsync`: seed the preflight cache from a ready
    // watchtower item so the play does not re-verify the winner NZB.
    if let Some(wt) = &state.watchtower {
        wt.try_warm_cache(&entry.r#type, &entry.id).await;
    }
    state
        .ctx
        .preflight_cancel_session(&entry.profile_token, &entry.r#type, &entry.id);

    if let Some(redirect) = try_resolve_existing(state, &entry, settings, prefix).await {
        return redirect;
    }
    if let Some(response) = wait_for_queued_job(state, &entry, settings, prefix).await {
        return response;
    }
    resolve_and_commit(state, nzb_token, entry, settings, prefix, req).await
}

/// The play content group of the clicked content, when it has one (v1 `ContentGroupKey`).
fn entry_content_groups(entry: &Entry) -> Vec<String> {
    content_group_key(&entry.r#type, &entry.id)
        .into_iter()
        .collect()
}

fn entry_file_names(entry: &Entry) -> Vec<String> {
    entry
        .candidates
        .iter()
        .map(|c| search::to_nzb_file_name(&c.title))
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect()
}

fn negative_ttl(s: &PlayView) -> Duration {
    Duration::from_secs(u64::from(s.play.candidate_negative_cache_ttl_minutes()) * 60)
}

fn stall_ttl(s: &PlayView) -> Duration {
    Duration::from_secs(u64::from(s.play.stall_negative_marking_ttl_minutes()) * 60)
}

/// The configured base URL for addon stream/play URLs: `network.public_url` wins, the
/// fork's `play.base_url` (#193) is the fallback while it is empty.
fn configured_base_url(settings: &PlayView) -> &str {
    if settings.public_url.trim().is_empty() {
        settings.play.base_url.trim()
    } else {
        settings.public_url.trim()
    }
}

/// v1 `VariantResolver.BuildContentGroupKey`.
fn content_group_key(r#type: &str, id: &str) -> Option<String> {
    if r#type.trim().is_empty() || id.trim().is_empty() {
        return None;
    }
    let ty = r#type;
    Some(format!("{ty}:{id}"))
}

/// v1 `TryResolveExistingAsync`: match the click against completed history — first by
/// content group, so a release re-imported under another name still counts as the same
/// content (#388), then by the candidates' file names.
async fn try_resolve_existing(
    state: &Arc<Play>,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
) -> Option<Response> {
    let broken = state.ctx.preflight_broken_history(negative_ttl(settings));
    let mut rows = match content_group_key(&entry.r#type, &entry.id) {
        Some(key) => state
            .db
            .completed_history_by_content_group(&[key], None, &broken)
            .await
            .ok()?,
        None => Vec::new(),
    };
    let seen: BTreeSet<JobId> = rows.iter().map(|row| row.id).collect();
    rows.extend(
        state
            .db
            .completed_history_by_file_names(&entry_file_names(entry), None, &broken)
            .await
            .ok()?
            .into_iter()
            .filter(|row| !seen.contains(&row.id)),
    );
    for row in rows {
        if let Some(redirect) =
            build_redirect_for_history(state, row.id, Some(entry), settings, prefix).await
        {
            return Some(redirect);
        }
    }
    None
}

/// How long a click waits for the queue job of another release of the same content before
/// it resolves its own release (#965). The job is not that release, so the player is not
/// kept waiting on an import of unknown length (a PAR2 repair, say).
const OTHER_RELEASE_WAIT: Duration = Duration::from_secs(10);

/// The whole play budget: the longest any click waits.
fn play_budget(settings: &PlayView) -> Duration {
    Duration::from_secs(u64::from(settings.play.total_budget_seconds()))
}

/// How long a click waits for a queued job: the whole budget for its own release, a short
/// grace (never beyond the budget) for another release of the same content.
fn queued_job_wait(same_release: bool, budget: Duration) -> Duration {
    if same_release {
        budget
    } else {
        OTHER_RELEASE_WAIT.min(budget)
    }
}

/// Waits for a queue job that already imports what the click asks for, and answers with its
/// result. The release of the click gets the whole play budget; a job of another release of
/// the same content only [`OTHER_RELEASE_WAIT`]. `None` when there is no such job, it did not
/// finish in time or it failed: the click then resolves its own release. Says in the log
/// what it waits for, so a play that waits is not silent (#965).
async fn wait_for_queued_job(
    state: &Arc<Play>,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
) -> Option<Response> {
    let job = state
        .db
        .in_flight_queue(&entry_file_names(entry), &entry_content_groups(entry))
        .await
        .ok()??;
    let limit = queued_job_wait(job.same_release, play_budget(settings));
    info!(
        job = %job.id.0,
        same_release = job.same_release,
        wait_s = limit.as_secs(),
        "play: waiting for the import of this item that is already queued"
    );
    let waited = wait_for_in_flight(state, job.id, entry, settings, prefix, limit).await;
    let Some(waited) = waited else {
        info!(
            job = %job.id.0,
            "play: the queued import did not finish in time; resolving the clicked release"
        );
        return None;
    };
    record_wait(state, entry, job.id, &waited.file_name);
    Some(waited.response)
}

/// What the in-flight wait found: the redirect to the job that reached history, and the
/// history file name the click is recorded under.
struct Waited {
    response: Response,
    file_name: String,
}

/// v1 `WaitForInFlightAsync`: waits for the job to reach history. The queue bumps a watch
/// when a job finishes, so the wait sleeps instead of reading the database every 250 ms
/// (#388); a receiver sees a bump it missed, so no row slips between the read and the
/// wait. `limit` bounds the wait, and never exceeds the play budget.
async fn wait_for_in_flight(
    state: &Arc<Play>,
    nzo_id: JobId,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
    limit: Duration,
) -> Option<Waited> {
    state.touch(nzo_id);
    let deadline = Instant::now() + limit.min(play_budget(settings));
    let mut history = state.queue.history_watch();
    while Instant::now() < deadline {
        if let Ok(Some(h)) = state.db.history_entry(nzo_id).await {
            state.untouch(&nzo_id);
            if h.status != JobStatus::Completed {
                return None;
            }
            let response =
                build_redirect_for_history(state, nzo_id, Some(entry), settings, prefix).await?;
            return Some(Waited {
                response,
                file_name: h.file_name,
            });
        }
        state.touch(nzo_id);
        let left = deadline.saturating_duration_since(Instant::now());
        tokio::select! {
            () = tokio::time::sleep(left) => return None,
            // The queue is gone, so no history row can appear any more.
            changed = history.changed() => changed.ok()?,
        }
    }
    None
}

// --- Coalescer (v1 PlayResolutionCoalescer, simplified leader/follower) ---

/// What a leader published for its content group: a queue job to wait on, or the winner
/// NZB URL of a direct stream a follower can serve from the preflight cache without
/// re-running the pre-verify batch, with the subtitle-sidecar verdict the leader measured
/// so a follower's result describes the same release (#388).
#[derive(Clone, Debug)]
enum Published {
    Queue(JobId),
    Stream { url: String, has_sidecar_subs: bool },
}

/// What a leader publishes: its outcome and the release the click that led was for. A
/// follower takes the outcome only for the same release (#945).
#[derive(Clone, Debug)]
struct Publication {
    /// The canonical NZB URL of the clicked candidate ([`Entry::primary`]).
    release: String,
    published: Published,
}

/// The coalescer key of a click: the profile, the play content group and the release that
/// was clicked. Two clicks on the same release share one resolution; two releases of one
/// content group, or one content id of two profiles, each resolve their own, so a click
/// starts the release it was on and not the one a concurrent click happened to start
/// (#945).
fn coalescer_key(entry: &Entry) -> Option<String> {
    let group = content_group_key(&entry.r#type, &entry.id)?;
    Some(format!(
        "{}\n{group}\n{}",
        entry.profile_token,
        entry.primary().nzb_url
    ))
}

/// The publication for a direct-stream winner: its NZB URL plus the sidecar verdict the
/// pre-verify measured.
fn published_stream(pv: &PreVerifyResult) -> Published {
    Published::Stream {
        url: pv.candidate.nzb_url.clone(),
        has_sidecar_subs: pv.has_sidecar_subs,
    }
}

impl Play {
    /// Remembers who a click is for, so its watchdog rows carry the label (#794).
    fn note_click(&self, click_id: &str, label: Option<&str>) {
        let Some(label) = label else { return };
        let mut labels = self
            .click_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner);
        if labels.len() >= CLICK_LABELS_MAX {
            labels.clear();
        }
        labels.insert(click_id.to_owned(), label.to_owned());
    }

    fn click_label(&self, click_id: &str) -> Option<String> {
        self.click_labels
            .lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
            .get(click_id)
            .cloned()
    }

    /// The cold starts running now, longest first: releases whose archive set is being
    /// inspected before their first byte (#915).
    #[must_use]
    pub fn cold_starts(&self) -> Vec<ColdStart> {
        self.cold_starts.snapshot()
    }

    /// Whether the play link of `nzb_token` under `profile_token` still streams a pinned
    /// release (#656). Tests read it to tell a kept pin from a click resolved again (#940).
    #[must_use]
    pub fn is_pinned(&self, profile_token: &str, nzb_token: &str) -> bool {
        self.pins.get(profile_token, nzb_token).is_some()
    }

    /// Sets the least the head read of a direct stream is given when the click's budget is
    /// already spent (default [`HEAD_READ_MIN`]). Tests lower it to end a stalled head read
    /// before the provider layer's own watchdog does (#726).
    pub fn set_head_read_min(&self, least: Duration) {
        self.head_read_min_ms.store(
            u64::try_from(least.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// Takes back the geometry an earlier run measured, so the first play after a restart
    /// starts healed.
    pub async fn restore_geometry(&self) {
        let now = Timestamp::now().as_millisecond();
        let rows = match self.db.play_cache_all(KeptKind::Geometry, now).await {
            Ok(rows) => rows,
            Err(error) => {
                warn!(reason = %error, "could not read the saved geometry");
                return;
            }
        };
        for row in rows {
            let Some(geometry) = decode_geometry(&row.value) else {
                continue;
            };
            let left = Duration::from_millis(u64::try_from(row.expires_at - now).unwrap_or(0));
            self.vfs.geometry().restore(&row.key, geometry, left);
        }
    }

    /// Writes the geometry measured since the last call to the database.
    pub async fn save_geometry(&self) {
        for (key, geometry, left) in self.vfs.geometry().take_unsaved() {
            let Some(value) = encode_geometry(geometry) else {
                continue;
            };
            self.keep(KeptKind::Geometry, &key, &value, left).await;
        }
    }

    /// The inspection saved under `key` by this or an earlier run, while it is young.
    async fn kept_inspection(&self, key: &str) -> Option<Members> {
        let now = Timestamp::now().as_millisecond();
        let value = self
            .db
            .play_cache_get(KeptKind::Inspection, key, now)
            .await
            .ok()??;
        decode_members(&value)
    }

    /// Restores the saved geometry, then saves new measurements every
    /// [`GEOMETRY_SAVE_EVERY`] until `cancel`.
    pub async fn keep_geometry(self: Arc<Self>, cancel: CancellationToken) {
        self.restore_geometry().await;
        loop {
            let stopping = tokio::select! {
                () = cancel.cancelled() => true,
                () = tokio::time::sleep(GEOMETRY_SAVE_EVERY) => false,
            };
            self.save_geometry().await;
            if stopping {
                return;
            }
        }
    }

    async fn keep(&self, kind: KeptKind, key: &str, value: &[u8], ttl: Duration) {
        let ttl = i64::try_from(ttl.as_millis()).unwrap_or(i64::MAX);
        let expires_at = Timestamp::now().as_millisecond().saturating_add(ttl);
        if let Err(error) = self.db.play_cache_put(kind, key, value, expires_at).await {
            debug!(reason = %error, "could not save a play cache entry");
        }
    }

    /// Sets how long a direct stream runs before its backup is prepared, and the size
    /// below which a release gets none.
    pub fn set_fallback_preparation(&self, after: Duration, min_bytes: u64) {
        let after = u64::try_from(after.as_millis()).unwrap_or(u64::MAX);
        self.prepare_after_ms.store(after, Ordering::Relaxed);
        self.prepare_min_bytes.store(min_bytes, Ordering::Relaxed);
    }

    /// Sets how long a queued job no player asks for is kept (default 5 minutes). Tests
    /// shorten it.
    pub fn set_next_episode_poll(&self, every: Duration) {
        self.next_episode_poll_ms.store(
            u64::try_from(every.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    pub fn set_idle_cleanup(&self, idle: Duration) {
        self.idle_cleanup_secs
            .store(idle.as_secs(), Ordering::Relaxed);
    }

    /// Sets how long a request waits for the posted-geometry measurement before it builds
    /// its headers (default [`PLAY_GEOMETRY_WAIT`]). Tests shorten it to answer before a
    /// slow measurement ends (#916).
    pub fn set_geometry_wait(&self, wait: Duration) {
        self.geometry_wait_ms.store(
            u64::try_from(wait.as_millis()).unwrap_or(u64::MAX),
            Ordering::Relaxed,
        );
    }

    /// Makes sure the posted geometry of a freshly released file is measured before its
    /// first segment is read (#634). An untrusted layout makes every prefetched segment
    /// walk all providers before a quorum adopts the posted layout; one BODY of the first
    /// segment measures the whole run, so the stream opens healed. Waits at most
    /// [`PLAY_GEOMETRY_WAIT`] and never past `deadline`; the measurement itself is not
    /// cancelled by that, and requests for the same file share one.
    async fn measure_geometry_before_open(
        &self,
        nzb_bytes: &[u8],
        key: String,
        deadline: Instant,
        ct: &CancellationToken,
    ) {
        let cache = Arc::clone(self.vfs.geometry());
        if cache.get(&key).is_some() {
            return;
        }
        let mut done = {
            let mut measuring = self
                .measuring
                .lock()
                .unwrap_or_else(std::sync::PoisonError::into_inner);
            let now = Instant::now();
            measuring.retain(|_, (at, _)| now.duration_since(*at) < GEOMETRY_REMEASURE);
            let running = measuring.get(&key).map(|(_, done)| done.clone());
            if let Some(done) = running {
                done
            } else {
                let (finished, done) = tokio::sync::watch::channel(false);
                measuring.insert(key.clone(), (now, done.clone()));
                drop(measuring);
                let ctx = Arc::clone(&self.ctx);
                let bytes = nzb_bytes.to_vec();
                let file_key = key.clone();
                // The wait below must not cancel the measurement, so it gets its own
                // token; only a shutdown-sized timeout bounds it.
                let own = CancellationToken::new();
                tokio::spawn(async move {
                    // Ends the verifier's token watcher once the measurement is over.
                    let _stop = own.clone().drop_guard();
                    if let Some((measured, healed)) = ctx
                        .preflight_measure_geometry(&bytes, Some(&file_key), SEGMENT_TIMEOUT, &own)
                        .await
                    {
                        debug!(
                            key = measured,
                            part_len = healed.part_len,
                            file_size = healed.file_size,
                            segments = healed.segments,
                            "play: measured posted geometry before the first read"
                        );
                        cache.store(&measured, healed);
                    }
                    let _ = finished.send(true);
                });
                done
            }
        };
        let wait = Duration::from_millis(self.geometry_wait_ms.load(Ordering::Relaxed))
            .min(deadline.saturating_duration_since(Instant::now()));
        tokio::select! {
            () = ct.cancelled() => {}
            _ = tokio::time::timeout(wait, done.wait_for(|finished| *finished)) => {}
        }
    }

    /// Current settings slice for the play routes.
    pub async fn view(&self) -> PlayView {
        self.ctx.play_view().await
    }

    /// Wires the mid-stream failover driver into play so direct streams can be swapped (#61).
    pub fn set_failover(&self, failover: Arc<crate::failover::Failover>) {
        let _ = self.failover.set(failover);
    }

    fn touch(&self, id: JobId) {
        self.last_seen
            .lock()
            .expect("lock")
            .insert(id, Timestamp::now());
    }

    fn untouch(&self, id: &JobId) {
        self.last_seen.lock().expect("lock").remove(id);
    }
}

/// Serves a direct stream for the leader's published winner `nzb_url` from the preflight
/// cache: no new NZB fetch, no hedged pre-verify batch. `None` when the cache has no
/// verified bytes for it, so the caller falls back to the full body.
#[expect(
    clippy::too_many_arguments,
    reason = "the play route's context: state, winner, token, request, entry, settings, click"
)]
async fn follower_stream(
    state: &Arc<Play>,
    nzb_url: &str,
    has_sidecar_subs: bool,
    nzb_token: &str,
    entry: &Entry,
    settings: &PlayView,
    req: &DirectReq<'_>,
    click_id: &str,
) -> Option<Response> {
    if settings.play.stream_mode() != "direct" {
        return None;
    }
    let (verdict, nzb_bytes, responder_host) = verified_nzb(state, nzb_url)?;
    if verdict != Verdict::Available {
        return None;
    }
    let candidate = entry
        .candidates
        .iter()
        .find(|c| c.nzb_url == nzb_url)?
        .clone();
    let pv = PreVerifyResult {
        candidate,
        nzb_bytes: Some(nzb_bytes),
        verdict,
        responder_host,
        has_sidecar_subs,
        doc: None,
    };
    let total_budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
    let deadline = Instant::now() + total_budget;
    // The same budget-sleeper wiring as the leader: the follower's stall watch must end
    // with the play budget, not run until the session closes (#383).
    let ct = budget_token(total_budget);
    stream_direct(
        state, &pv, nzb_token, req, entry, settings, deadline, &ct, click_id,
    )
    .await
}

/// v1 `ResolveAndCommitAsync`.
async fn resolve_and_commit(
    state: &Arc<Play>,
    nzb_token: &str,
    entry: Entry,
    settings: &PlayView,
    prefix: &str,
    req: &DirectReq<'_>,
) -> Response {
    let Some(key) = coalescer_key(&entry) else {
        return leader_body(state, nzb_token, &entry, settings, prefix, None, req).await;
    };
    let release = entry.primary().nzb_url.clone();
    let budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
    let lease = state.coalescer.acquire(&key);
    if !lease.is_leader {
        let wait_ct = CancellationToken::new();
        let watcher = wait_ct.clone();
        let sleeper = tokio::spawn(async move {
            tokio::time::sleep(budget).await;
            watcher.cancel();
        });
        let published = lease.wait(&wait_ct).await;
        // The wait ended (the leader published, or the budget elapsed): the sleeper must
        // not run to completion when the leader published early (#383).
        sleeper.abort();
        // A coalesced click is a click too: it gets its own watchdog row, so the playback
        // stats count it instead of losing it behind the leader (#388).
        let click_id = uuid::Uuid::new_v4().as_simple().to_string();
        state.note_click(&click_id, req.label);
        // The key already names the release; the leader's publication names it again, and
        // a follower takes nothing that is for another one.
        if let Some(published) = published
            .filter(|p| p.release == release)
            .map(|p| p.published)
        {
            match published {
                Published::Queue(id) => {
                    let budget = play_budget(settings);
                    if let Some(waited) =
                        wait_for_in_flight(state, id, &entry, settings, prefix, budget).await
                    {
                        record_wait(state, &entry, id, &waited.file_name);
                        return waited.response;
                    }
                }
                // The leader streamed this candidate directly; serve it from the preflight
                // cache instead of re-running the whole pre-verify batch.
                Published::Stream {
                    url,
                    has_sidecar_subs,
                } => {
                    if let Some(response) = follower_stream(
                        state,
                        &url,
                        has_sidecar_subs,
                        nzb_token,
                        &entry,
                        settings,
                        req,
                        &click_id,
                    )
                    .await
                    {
                        record_follower_stream(state, &entry, &url, &click_id);
                        return response;
                    }
                }
            }
        }
        if let Some(redirect) = try_resolve_existing(state, &entry, settings, prefix).await {
            return redirect;
        }
        if let Some(response) = wait_for_queued_job(state, &entry, settings, prefix).await {
            return response;
        }
        // The leader published nothing useful; run the body ourselves (v1: coalesceLease = null).
        // Another follower may have claimed the key meanwhile: then this body runs without
        // the lease and publishes nothing.
        let lease = state.coalescer.acquire(&key);
        let mut resolved = None;
        let response = leader_body(
            state,
            nzb_token,
            &entry,
            settings,
            prefix,
            Some(&mut resolved),
            req,
        )
        .await;
        if lease.is_leader {
            lease.publish(publication(&release, resolved));
        }
        return response;
    }
    let mut resolved = None;
    let response = leader_body(
        state,
        nzb_token,
        &entry,
        settings,
        prefix,
        Some(&mut resolved),
        req,
    )
    .await;
    lease.publish(publication(&release, resolved));
    response
}

fn publication(release: &str, published: Option<Published>) -> Option<Publication> {
    published.map(|published| Publication {
        release: release.to_owned(),
        published,
    })
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum CommitReason {
    Completed,
    QueueFailed,
    /// A direct stream's first read failed once. It may be a provider's hiccup, so the
    /// candidate is skipped for this click only and carries no mark (#658).
    HeadUnreadable,
    /// A short read in the middle of the file failed on a click's first request (a player's
    /// side request): the request answers its own `503`, no other release is tried for it
    /// and nothing is marked (#940).
    SideRequestFailed,
    EnqueueFailed,
    BudgetTimeout,
    Cancelled,
    Aborted,
}

#[derive(Debug)]
enum BatchOutcome {
    Winner(Response, Option<Published>),
    Cancelled(Option<Published>),
    BudgetTimeout,
    AllFailed,
}

struct PreVerifyResult {
    candidate: Candidate,
    nzb_bytes: Option<Arc<Vec<u8>>>,
    verdict: Verdict,
    responder_host: Option<String>,
    has_sidecar_subs: bool,
    /// The NZB parsed once for the sidecar check, when that ran, so resolving the stream
    /// does not parse the same bytes again (#664).
    doc: Option<Arc<nzb::Nzb>>,
}

/// v1 `ResolveLeaderBodyAsync`.
async fn leader_body(
    state: &Arc<Play>,
    nzb_token: &str,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
    resolved: Option<&mut Option<Published>>,
    req: &DirectReq<'_>,
) -> Response {
    let play = &settings.play;
    let total_budget = Duration::from_secs(u64::from(play.total_budget_seconds()));
    let deadline = Instant::now() + total_budget;
    let total_ct = budget_token(total_budget);
    let click_id = uuid::Uuid::new_v4().as_simple().to_string();
    state.note_click(&click_id, req.label);
    let requested_title = entry.primary().title.clone();
    let content_type = entry.r#type.clone();
    let cgk = content_group_key(&entry.r#type, &entry.id);
    let mut starts_at: HashMap<String, Timestamp> = HashMap::new();
    let neg_ttl = negative_ttl(settings);
    let stall_ttl = stall_ttl(settings);
    let providers = all_providers_display(&state.ctx.provider_hosts().await);

    // Watchdog OFF → simple single-candidate flow (no fallback, no pre-verify, no negative cache).
    if !play.watchdog_enabled {
        let primary = entry.primary().clone();
        starts_at.insert(primary.nzb_url.clone(), Timestamp::now());
        let Ok(nzb_bytes) = fetch_nzb_bytes(state, &primary, settings, &total_ct).await else {
            record_attempt(
                state,
                &click_id,
                &primary,
                &content_type,
                &requested_title,
                0,
                WatchdogOutcome::EnqueueFailed,
                Some("Indexer NZB fetch failed".to_owned()),
                &starts_at,
                false,
                cgk.as_deref(),
                None,
                None,
            );
            return resolve_existing_or_error(
                state,
                entry,
                settings,
                prefix,
                StatusCode::BAD_GATEWAY,
                "Failed to fetch NZB from indexer.",
                10,
            )
            .await;
        };
        remember_nzb(
            state,
            settings,
            &primary.nzb_url,
            &nzb_bytes,
            Verdict::Available,
            None,
        );
        let single = PreVerifyResult {
            candidate: primary.clone(),
            nzb_bytes: Some(nzb_bytes),
            verdict: Verdict::Available,
            responder_host: None,
            has_sidecar_subs: false,
            doc: None,
        };
        // Fork `play.stream-mode = direct`: stream on demand instead of queueing.
        if play.stream_mode() == "direct"
            && let Some(response) = stream_direct(
                state, &single, nzb_token, req, entry, settings, deadline, &total_ct, &click_id,
            )
            .await
        {
            if response.status() != StatusCode::SERVICE_UNAVAILABLE {
                record_attempt(
                    state,
                    &click_id,
                    &primary,
                    &content_type,
                    &requested_title,
                    0,
                    WatchdogOutcome::Streamed,
                    None,
                    &starts_at,
                    true,
                    cgk.as_deref(),
                    None,
                    None,
                );
                if let Some(r) = resolved {
                    *r = Some(published_stream(&single));
                }
                return response;
            }
            if failed_side_request(&response) {
                info!(
                    url = %redact::credentials(&primary.nzb_url),
                    "play direct stream: a short mid-file read failed; answering this request only"
                );
                return response;
            }
            // An unservable head is not a stream: fall through to the queue commit, as the
            // batch path does, instead of handing a hard 503 to the player.
            debug!(
                url = %redact::credentials(&primary.nzb_url),
                "play direct stream: head read failed (503); falling back to the queue path"
            );
        }
        let (result, reason, new_nzo) = commit(
            state, &single, entry, settings, prefix, deadline, &total_ct, false,
        )
        .await;
        record_attempt(
            state,
            &click_id,
            &primary,
            &content_type,
            &requested_title,
            0,
            map_commit_reason(reason),
            commit_reason_message(reason).map(str::to_owned),
            &starts_at,
            reason == CommitReason::Completed,
            cgk.as_deref(),
            None,
            new_nzo,
        );
        if reason == CommitReason::Completed
            && let Some(r) = resolved
        {
            *r = new_nzo.map(Published::Queue);
        }
        if let Some(response) = result {
            return response;
        }
        return resolve_existing_or_error(
            state,
            entry,
            settings,
            prefix,
            StatusCode::SERVICE_UNAVAILABLE,
            "Still processing. Retry the link in a few seconds.",
            5,
        )
        .await;
    }

    let preferred_order =
        state
            .search
            .preferred_order
            .get_order(&entry.profile_token, &entry.r#type, &entry.id);
    let profile = state.search.service.get_profile(&entry.profile_token).await;
    let preferred_audio = audio::normalize_preferred(
        profile
            .as_ref()
            .and_then(|p| p.preferred_audio_languages.as_deref()),
    );
    let (quality_sort, rules) = profile.map_or_default(|p| (p.quality_sort, p.rules));
    let mut fallback_queue = build_fallback_queue(
        entry,
        preferred_order.as_deref(),
        play.prefer_subtitles,
        &preferred_audio,
        quality_sort,
        &rules,
    );
    let mark_stalled = play.stall_negative_marking_enabled;
    let is_dead = |c: &Candidate| warden_lists_dead(state, c);
    // Fork (stall negative marking): advisory marks; ignored for this click when every
    // non-permanently-excluded candidate already carries a warm stall mark (fail-open).
    let mark_abandoned = play.abandon_marking_enabled;
    let is_marked = |c: &Candidate| {
        (mark_stalled && state.ctx.preflight_is_stalled(&c.nzb_url, stall_ttl))
            || (mark_abandoned && state.ctx.preflight_is_abandoned(&c.nzb_url, stall_ttl))
    };
    // The same exclusions the pool applies, so a candidate that can never play does not
    // keep the marks of the others in force.
    let mut ignore_stall_marks = (mark_stalled || mark_abandoned)
        && fallback_queue
            .iter()
            .filter(|c| {
                !state.ctx.preflight_is_failed(&c.nzb_url, neg_ttl)
                    && !is_dead(c)
                    && !state
                        .ctx
                        .preflight_is_file_name_broken(&search::to_nzb_file_name(&c.title), neg_ttl)
            })
            .all(&is_marked);
    // Candidates skipped for an advisory mark: tried after all, once nothing else is left.
    let mut deferred: Vec<Candidate> = Vec::new();

    let mut rank_index: HashMap<String, i32> = HashMap::new();
    let mut display_rank: i32 = 0;
    let mut queue_index = 0usize;
    let mut attempts_used = 0usize;
    let mut saw_any_batch = false;
    let max_candidates = play.max_candidates() as usize;
    let max_attempts = play.max_attempts() as usize;

    loop {
        if queue_index >= fallback_queue.len() && !ignore_stall_marks && !deferred.is_empty() {
            // Every unmarked alternative is used up: fail open instead of ending the
            // click with the marked candidates untried.
            ignore_stall_marks = true;
            fallback_queue.append(&mut deferred);
        }
        if attempts_used >= max_attempts || queue_index >= fallback_queue.len() {
            break;
        }
        if total_ct.is_cancelled() || Instant::now() >= deadline {
            break;
        }
        let batch_budget = max_candidates.min(max_attempts - attempts_used);
        let mut pool: Vec<Candidate> = Vec::new();
        while queue_index < fallback_queue.len() && pool.len() < batch_budget {
            let c = fallback_queue[queue_index].clone();
            queue_index += 1;
            let skipped_rank = display_rank;
            if state.ctx.preflight_is_failed(&c.nzb_url, neg_ttl) || is_dead(&c) {
                display_rank += 1;
                rank_index.insert(c.nzb_url.clone(), skipped_rank);
                starts_at.insert(c.nzb_url.clone(), Timestamp::now());
                record_attempt(
                    state,
                    &click_id,
                    &c,
                    &content_type,
                    &requested_title,
                    skipped_rank,
                    WatchdogOutcome::PreVerifyDead,
                    Some(
                        "Previously marked dead by preflight or earlier verify — skipped"
                            .to_owned(),
                    ),
                    &starts_at,
                    false,
                    cgk.as_deref(),
                    Some(providers.clone()),
                    None,
                );
                continue;
            }
            if !ignore_stall_marks && is_marked(&c) {
                deferred.push(c.clone());
                display_rank += 1;
                rank_index.insert(c.nzb_url.clone(), skipped_rank);
                starts_at.insert(c.nzb_url.clone(), Timestamp::now());
                record_attempt(
                    state, &click_id, &c, &content_type, &requested_title, skipped_rank,
                    WatchdogOutcome::PreVerifyDead,
                    Some(
                        if state.ctx.preflight_is_abandoned(&c.nzb_url, stall_ttl) {
                            "Recently abandoned by the player after its head — skipped while its mark is warm"
                        } else {
                            "Recently aborted for a serving stall — skipped while its stall mark is warm"
                        }
                        .to_owned(),
                    ),
                    &starts_at, false, cgk.as_deref(), Some(providers.clone()), None,
                );
                continue;
            }
            let candidate_file_name = search::to_nzb_file_name(&c.title);
            if state
                .ctx
                .preflight_is_file_name_broken(&candidate_file_name, neg_ttl)
            {
                display_rank += 1;
                rank_index.insert(c.nzb_url.clone(), skipped_rank);
                starts_at.insert(c.nzb_url.clone(), Timestamp::now());
                record_attempt(
                    state,
                    &click_id,
                    &c,
                    &content_type,
                    &requested_title,
                    skipped_rank,
                    WatchdogOutcome::PreVerifyDead,
                    Some(
                        "Candidate proven broken by a prior mid-read failure — skipped".to_owned(),
                    ),
                    &starts_at,
                    false,
                    cgk.as_deref(),
                    Some(providers.clone()),
                    None,
                );
                continue;
            }
            rank_index.insert(c.nzb_url.clone(), display_rank);
            display_rank += 1;
            pool.push(c);
        }
        if pool.is_empty() {
            if !ignore_stall_marks && !deferred.is_empty() {
                continue;
            }
            break;
        }
        saw_any_batch = true;
        attempts_used += pool.len();
        let more_releases = attempts_used < max_attempts
            && (queue_index < fallback_queue.len() || !deferred.is_empty());

        let outcome = run_batch(
            state,
            &pool,
            &rank_index,
            nzb_token,
            &content_type,
            &requested_title,
            &click_id,
            &mut starts_at,
            play.verify_mode(),
            play.verify_sample_count(),
            Duration::from_secs(u64::from(play.hedge_delay_seconds())),
            deadline,
            &total_ct,
            cgk.as_deref(),
            play.prefer_subtitles,
            mark_stalled,
            entry,
            settings,
            prefix,
            &providers,
            req,
            more_releases,
        )
        .await;
        match outcome {
            BatchOutcome::Winner(response, published) => {
                if let Some(r) = resolved {
                    *r = published;
                }
                return response;
            }
            BatchOutcome::Cancelled(published) => {
                if let Some(r) = resolved {
                    *r = published;
                }
                return StatusCode::OK.into_response();
            }
            BatchOutcome::BudgetTimeout => {
                return resolve_existing_or_error(
                    state,
                    entry,
                    settings,
                    prefix,
                    StatusCode::SERVICE_UNAVAILABLE,
                    "Still processing. Retry the link in a few seconds.",
                    5,
                )
                .await;
            }
            BatchOutcome::AllFailed => {}
        }
    }

    if !saw_any_batch {
        return resolve_existing_or_error(
            state,
            entry,
            settings,
            prefix,
            StatusCode::SERVICE_UNAVAILABLE,
            "All ranked candidates recently failed; try again shortly.",
            5,
        )
        .await;
    }
    resolve_existing_or_error(
        state,
        entry,
        settings,
        prefix,
        StatusCode::SERVICE_UNAVAILABLE,
        "All tried candidates failed. Retry in a few seconds.",
        5,
    )
    .await
}

/// v1 `BuildFallbackQueue`.
pub(crate) fn build_fallback_queue(
    entry: &Entry,
    preferred_order: Option<&[String]>,
    prefer_subtitles: bool,
    preferred_audio: &[String],
    quality_sort: QualitySortMode,
    rules: &Rules,
) -> Vec<Candidate> {
    let primary = entry.primary().clone();
    // The other indexers' copies of the clicked release come right after it (#1375).
    // Every other release is ordered by its listed entry and brings its copies along.
    let release_of = |c: &Candidate| c.copy_of.clone().unwrap_or_else(|| c.nzb_url.clone());
    let clicked = release_of(&primary);
    let mut queue = vec![primary.clone()];
    let mut others: Vec<Candidate> = Vec::new();
    let mut copies: HashMap<String, Vec<Candidate>> = HashMap::new();
    for (i, c) in entry.candidates.iter().enumerate() {
        if i == entry.start_index {
            continue;
        }
        if release_of(c) == clicked {
            queue.push(c.clone());
        } else if let Some(leader) = &c.copy_of {
            copies.entry(leader.clone()).or_default().push(c.clone());
        } else {
            others.push(c.clone());
        }
    }

    // Base order: client-reported order, else size proximity to the clicked release.
    let mut ordered = if let Some(order) = preferred_order.filter(|o| !o.is_empty()) {
        PreferredOrderStore::apply_order(
            &others,
            |c| {
                preferred::release_identity_key(
                    c.size,
                    c.poster.as_deref(),
                    c.usenet_date,
                    Some(&c.nzb_url),
                )
            },
            Some(order),
        )
    } else if primary.size <= 0 {
        let mut v = others;
        v.sort_by_key(|c| std::cmp::Reverse(c.size));
        v
    } else {
        let mut smaller: Vec<Candidate> = others
            .iter()
            .filter(|c| c.size <= primary.size)
            .cloned()
            .collect();
        smaller.sort_by_key(|c| std::cmp::Reverse(c.size));
        let mut larger: Vec<Candidate> = others
            .iter()
            .filter(|c| c.size > primary.size)
            .cloned()
            .collect();
        larger.sort_by_key(|c| c.size);
        smaller.extend(larger);
        smaller
    };

    // Subtitle bias (stable, never discards).
    if prefer_subtitles {
        let primary_languages = language::parse_languages(primary.subs.as_deref());
        let primary_has_subs = !primary_languages.is_empty();
        ordered.sort_by_key(|c| {
            std::cmp::Reverse(language::subtitle_rank(
                c.subs.as_deref(),
                &primary_languages,
                primary_has_subs,
            ))
        });
    }

    // Fork (preferred audio languages): language tier first, then quality (v1 applies
    // resolution then source whenever qualitySort != Off), both stable over the base order.
    if !preferred_audio.is_empty() || quality_sort != QualitySortMode::Off {
        ordered.sort_by_cached_key(|c| {
            let rank = if preferred_audio.is_empty() {
                0
            } else {
                audio::rank(preferred_audio, c.language.as_deref(), Some(&c.title))
            };
            if quality_sort == QualitySortMode::Off {
                return (rank, std::cmp::Reverse(None));
            }
            let q = quality::parse(Some(&c.title));
            (rank, std::cmp::Reverse(Some((q.resolution, q.source))))
        });
    }

    // The profile's own preferences and sort order rank above the base order. The list was
    // filtered and capped by the search, so only the order is taken here.
    if rules.orders() {
        let order = Rules {
            sort_order: rules.sort_order.clone(),
            resolution: prefer_only(&rules.resolution),
            source: prefer_only(&rules.source),
            hdr: prefer_only(&rules.hdr),
            video_codec: prefer_only(&rules.video_codec),
            audio: prefer_only(&rules.audio),
            group: prefer_only(&rules.group),
            patterns: rules.patterns.clone(),
            ..Rules::default()
        };
        ordered = order
            .apply(
                ordered,
                |c| c.title.as_str(),
                |c| c.size,
                |c| c.posted,
                |c| {
                    if preferred_audio.is_empty() {
                        0
                    } else {
                        audio::rank(preferred_audio, c.language.as_deref(), Some(&c.title))
                    }
                },
                |c| c.grabs.unwrap_or(0),
                |c| Kind::of_name(&c.title),
            )
            .kept;
    }

    queue.extend(infinidysk_profiles::merge::with_copies(ordered, copies));
    queue
}

fn prefer_only<T: Clone>(rule: &Rule<T>) -> Rule<T> {
    Rule {
        prefer: rule.prefer.clone(),
        ..Rule::default()
    }
}

#[expect(clippy::too_many_arguments, reason = "v1 RunBatchAsync shape")]
fn spawn_preverify(
    state: &Arc<Play>,
    handles: &mut Vec<(usize, tokio::task::JoinHandle<()>)>,
    i: usize,
    c: Candidate,
    tx: &tokio::sync::mpsc::Sender<(usize, PreVerifyResult)>,
    ct: &CancellationToken,
    verify_mode: &str,
    sample_count: u32,
    prefer_subtitles: bool,
    settings: &PlayView,
) {
    let state = Arc::clone(state);
    let tx = tx.clone();
    let ct = ct.clone();
    let vm = verify_mode.to_owned();
    let settings = settings.clone();
    handles.push((
        i,
        tokio::spawn(async move {
            let r = pre_verify(
                &state,
                &c,
                &vm,
                sample_count,
                prefer_subtitles,
                &settings,
                &ct,
            )
            .await;
            let _ = tx.send((i, r)).await;
        }),
    ));
}

/// Fires every pending candidate the hedge has not started yet.
///
/// A batch only starts `pool[0]` and holds the backups back for `hedge_delay`. Whenever the
/// batch has no winner to commit and would wait for a result, the backups it still holds
/// back are the only way left to play the click, so they start now (#526, #943). Spawning
/// goes through here so `starts_at`, `spawned` and the join handles stay in step: a
/// candidate counted as attempted has always been spawned.
#[expect(clippy::too_many_arguments, reason = "v1 RunBatchAsync shape")]
fn spawn_waiting(
    state: &Arc<Play>,
    pool: &[Candidate],
    pending: &HashSet<usize>,
    spawned: &mut HashSet<usize>,
    starts_at: &mut HashMap<String, Timestamp>,
    handles: &mut Vec<(usize, tokio::task::JoinHandle<()>)>,
    tx: &tokio::sync::mpsc::Sender<(usize, PreVerifyResult)>,
    ct: &CancellationToken,
    verify_mode: &str,
    sample_count: u32,
    prefer_subtitles: bool,
    settings: &PlayView,
) {
    let mut waiting: Vec<usize> = pending
        .iter()
        .copied()
        .filter(|i| !spawned.contains(i))
        .collect();
    waiting.sort_unstable();
    for i in waiting {
        spawned.insert(i);
        starts_at.insert(pool[i].nzb_url.clone(), Timestamp::now());
        spawn_preverify(
            state,
            handles,
            i,
            pool[i].clone(),
            tx,
            ct,
            verify_mode,
            sample_count,
            prefer_subtitles,
            settings,
        );
    }
}

/// What a backup that is ready keeps of the budget to open its stream.
const HEDGE_OPEN_RESERVE: Duration = Duration::from_secs(5);

/// When a batch stops waiting for a better ranked release and plays the backup that became
/// ready at `ready_at`: after twice the hedge delay, and early enough to open the stream
/// before the budget ends.
fn hedge_settle_by(ready_at: Instant, hedge_delay: Duration, deadline: Instant) -> Instant {
    let latest = deadline.checked_sub(HEDGE_OPEN_RESERVE).unwrap_or(deadline);
    (ready_at + hedge_delay.saturating_mul(2)).min(latest)
}

/// v1 `RunBatchAsync`: hedged pre-verify, then commit the best-ranked verified candidate.
#[expect(clippy::too_many_arguments, reason = "v1 RunBatchAsync shape")]
#[allow(
    clippy::too_many_lines,
    reason = "v1 RunBatchAsync is one long state machine"
)]
async fn run_batch(
    state: &Arc<Play>,
    pool: &[Candidate],
    rank_index: &HashMap<String, i32>,
    nzb_token: &str,
    content_type: &str,
    requested_title: &str,
    click_id: &str,
    starts_at: &mut HashMap<String, Timestamp>,
    verify_mode: &str,
    verify_sample_count: u32,
    hedge_delay: Duration,
    deadline: Instant,
    total_ct: &CancellationToken,
    cgk: Option<&str>,
    prefer_subtitles: bool,
    mark_stalled: bool,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
    providers: &str,
    req: &DirectReq<'_>,
    more_releases: bool,
) -> BatchOutcome {
    for c in pool {
        starts_at.insert(c.nzb_url.clone(), Timestamp::now());
    }
    let batch_ct = total_ct.child_token();
    let (tx, mut rx) = tokio::sync::mpsc::channel::<(usize, PreVerifyResult)>(pool.len() + 1);
    let mut handles: Vec<(usize, tokio::task::JoinHandle<()>)> = Vec::new();
    let mut pending: HashSet<usize> = (0..pool.len()).collect();
    let handled: Arc<Mutex<HashSet<usize>>> = Arc::new(Mutex::new(HashSet::new()));

    spawn_preverify(
        state,
        &mut handles,
        0,
        pool[0].clone(),
        &tx,
        &batch_ct,
        verify_mode,
        verify_sample_count,
        prefer_subtitles,
        settings,
    );

    let mut ready: BTreeMap<i32, PreVerifyResult> = BTreeMap::new();
    let mut spawned: HashSet<usize> = HashSet::from([0]);
    // Set once a release verified available is ready: from then on a better ranked one has
    // only until this moment.
    let mut settle_by: Option<Instant> = None;

    // Hedge: if the primary has not passed by `hedge_delay`, fire the backups.
    if pool.len() > 1 {
        tokio::select! {
            r = rx.recv() => {
                if let Some((i, res)) = r {
                    pending.remove(&i);
                    absorb(state, i, res, pool, rank_index, &mut ready, click_id, content_type,
                        requested_title, starts_at, cgk, &handled, providers);
                }
            }
            () = tokio::time::sleep(hedge_delay) => {
                spawn_waiting(state, pool, &pending, &mut spawned, starts_at, &mut handles,
                    &tx, &batch_ct, verify_mode, verify_sample_count, prefer_subtitles,
                    settings);
            }
        }
    }

    while !pending.is_empty() || !ready.is_empty() {
        while let Ok((i, res)) = rx.try_recv() {
            pending.remove(&i);
            absorb(
                state,
                i,
                res,
                pool,
                rank_index,
                &mut ready,
                click_id,
                content_type,
                requested_title,
                starts_at,
                cgk,
                &handled,
                providers,
            );
        }
        // A last resort (a verify that timed out) starts no grace period.
        if settle_by.is_none() && ready.keys().next().is_some_and(|k| *k < FALLBACK_RANK_BASE) {
            settle_by = Some(hedge_settle_by(Instant::now(), hedge_delay, deadline));
        }
        if !ready.is_empty()
            && !better_ranked_in_flight(
                &pending,
                pool,
                rank_index,
                &ready,
                settle_by.unwrap_or(deadline),
            )
        {
            // Among the head verdict tier, prefer a candidate that carries subtitles.
            let head_verdict = ready.values().next().map(|r| r.verdict);
            let pick = if prefer_subtitles {
                ready
                    .iter()
                    .take_while(|(_, r)| Some(r.verdict) == head_verdict)
                    .find(|(_, r)| has_subtitles(r))
                    .map_or_else(|| *ready.keys().next().expect("non-empty"), |(k, _)| *k)
            } else {
                *ready.keys().next().expect("non-empty")
            };
            let best = ready.remove(&pick).expect("present");
            // Fork `play.stream-mode = direct`: stream the winner on demand; an NZB
            // without a streamable video file falls back to the queue commit.
            let mut streamed = false;
            let (action, reason, nzo) = if settings.play.stream_mode() == "direct" {
                match stream_direct(
                    state, &best, nzb_token, req, entry, settings, deadline, total_ct, click_id,
                )
                .await
                {
                    Some(response) if response.status() != StatusCode::SERVICE_UNAVAILABLE => {
                        streamed = true;
                        (Some(response), CommitReason::Completed, None)
                    }
                    Some(unservable) if failed_side_request(&unservable) => {
                        info!(
                            url = %redact::credentials(&best.candidate.nzb_url),
                            "play direct stream: a short mid-file read failed; answering this request only"
                        );
                        (Some(unservable), CommitReason::SideRequestFailed, None)
                    }
                    Some(unservable) => {
                        // Filler at every provider marks the candidate for the failed TTL;
                        // a read that failed once marks nothing (#658).
                        let reason = commit_reason_of_unservable(&unservable);
                        let zero_filled = reason == CommitReason::QueueFailed;
                        if zero_filled && let Some(bytes) = &best.nzb_bytes {
                            state.remember_dead_post(bytes);
                        }
                        info!(
                            url = %redact::credentials(&best.candidate.nzb_url),
                            reason = if zero_filled {
                                "the first segment was zero-filled"
                            } else {
                                "the head read failed"
                            },
                            "play direct stream: candidate unservable; trying the next one"
                        );
                        // The winner's head read failed, so the candidates the hedge never
                        // fired are the batch's only remaining way to play this click: fire
                        // them now instead of ending with nothing (#526).
                        spawn_waiting(
                            state,
                            pool,
                            &pending,
                            &mut spawned,
                            starts_at,
                            &mut handles,
                            &tx,
                            &batch_ct,
                            verify_mode,
                            verify_sample_count,
                            prefer_subtitles,
                            settings,
                        );
                        (None, reason, None)
                    }
                    None => {
                        let another = more_releases || !pending.is_empty() || !ready.is_empty();
                        commit(
                            state, &best, entry, settings, prefix, deadline, total_ct, another,
                        )
                        .await
                    }
                }
            } else {
                let another = more_releases || !pending.is_empty() || !ready.is_empty();
                commit(
                    state, &best, entry, settings, prefix, deadline, total_ct, another,
                )
                .await
            };
            let outcome = if streamed {
                WatchdogOutcome::Streamed
            } else {
                map_commit_reason(reason)
            };
            record_attempt(
                state,
                click_id,
                &best.candidate,
                content_type,
                requested_title,
                rank_index
                    .get(&best.candidate.nzb_url)
                    .copied()
                    .unwrap_or(0),
                outcome,
                commit_reason_message(reason).map(str::to_owned),
                starts_at,
                reason == CommitReason::Completed,
                cgk,
                best.responder_host.clone(),
                nzo,
            );
            let published = if streamed {
                Some(published_stream(&best))
            } else {
                nzo.map(Published::Queue)
            };
            match reason {
                CommitReason::Completed | CommitReason::SideRequestFailed => {
                    cancel_remaining_and_record(
                        state,
                        pool,
                        &pending,
                        &ready,
                        rank_index,
                        click_id,
                        content_type,
                        requested_title,
                        starts_at,
                        &handled,
                        handles,
                        &batch_ct,
                        "Winner found; loser cancelled to free provider connections",
                        cgk,
                    );
                    return BatchOutcome::Winner(action.expect("winner has a response"), published);
                }
                CommitReason::Aborted => {
                    if mark_stalled {
                        state.ctx.preflight_mark_stalled(&best.candidate.nzb_url);
                    }
                    if let Some(id) = nzo {
                        remove_aborted_queue_item(state, id).await;
                    }
                }
                CommitReason::QueueFailed | CommitReason::EnqueueFailed => {
                    state.ctx.preflight_mark_failed(&best.candidate.nzb_url);
                }
                CommitReason::HeadUnreadable => {}
                CommitReason::Cancelled => {
                    cancel_remaining_and_record(
                        state,
                        pool,
                        &pending,
                        &ready,
                        rank_index,
                        click_id,
                        content_type,
                        requested_title,
                        starts_at,
                        &handled,
                        handles,
                        &batch_ct,
                        "Client disconnected; loser cancelled",
                        cgk,
                    );
                    return BatchOutcome::Cancelled(published);
                }
                CommitReason::BudgetTimeout => {
                    cancel_remaining_and_record(
                        state,
                        pool,
                        &pending,
                        &ready,
                        rank_index,
                        click_id,
                        content_type,
                        requested_title,
                        starts_at,
                        &handled,
                        handles,
                        &batch_ct,
                        "Budget exhausted; loser cancelled",
                        cgk,
                    );
                    return BatchOutcome::BudgetTimeout;
                }
            }
            continue;
        }
        if pending.is_empty() {
            break;
        }
        if Instant::now() >= deadline {
            break;
        }
        // About to wait with no winner to commit: a primary that ended early without a
        // usable release, or a commit that failed, must not leave the backups unstarted
        // behind a hedge timer that is already used up (#943).
        spawn_waiting(
            state,
            pool,
            &pending,
            &mut spawned,
            starts_at,
            &mut handles,
            &tx,
            &batch_ct,
            verify_mode,
            verify_sample_count,
            prefer_subtitles,
            settings,
        );
        let settle_in = settle_by
            .filter(|_| !ready.is_empty())
            .map(|at| at.saturating_duration_since(Instant::now()));
        tokio::select! {
            () = batch_ct.cancelled() => break,
            () = tokio::time::sleep(settle_in.unwrap_or_default()), if settle_in.is_some() => {}
            r = rx.recv() => match r {
                Some((i, res)) => {
                    pending.remove(&i);
                    absorb(state, i, res, pool, rank_index, &mut ready, click_id, content_type,
                        requested_title, starts_at, cgk, &handled, providers);
                }
                None => break,
            },
        }
    }

    cancel_remaining_and_record(
        state,
        pool,
        &pending,
        &ready,
        rank_index,
        click_id,
        content_type,
        requested_title,
        starts_at,
        &handled,
        handles,
        &batch_ct,
        "Batch exited without a winner; remaining verifies cancelled",
        cgk,
    );
    BatchOutcome::AllFailed
}

/// Where the last-resort candidates (a verify that timed out but fetched its NZB) start in
/// the `ready` order: the upper half of the `i32` range, which no real rank reaches, so a
/// fallback never outranks an available candidate however large the pool grows (#729).
const FALLBACK_RANK_BASE: i32 = i32::MAX / 2;

/// The `ready` key of a fallback candidate: after every real rank, in rank order among
/// fallbacks.
fn fallback_rank(rank: i32) -> i32 {
    FALLBACK_RANK_BASE.saturating_add(rank.max(0))
}

/// Folds one settled pre-verify into `ready` or records a Dead outcome (v1 `RunBatchAsync`).
#[expect(clippy::too_many_arguments, reason = "v1 RunBatchAsync bookkeeping")]
fn absorb(
    state: &Arc<Play>,
    i: usize,
    res: PreVerifyResult,
    pool: &[Candidate],
    rank_index: &HashMap<String, i32>,
    ready: &mut BTreeMap<i32, PreVerifyResult>,
    click_id: &str,
    content_type: &str,
    requested_title: &str,
    starts_at: &mut HashMap<String, Timestamp>,
    cgk: Option<&str>,
    handled: &Arc<Mutex<HashSet<usize>>>,
    providers: &str,
) {
    let rank = rank_index
        .get(&pool[i].nzb_url)
        .copied()
        .unwrap_or_default();
    handled.lock().expect("lock").insert(i);
    match res.verdict {
        Verdict::Available => {
            ready.insert(rank, res);
        }
        Verdict::Dead => {
            state.ctx.preflight_mark_failed(&res.candidate.nzb_url);
            if let Some(content) = cgk {
                report_availability(
                    state,
                    res.candidate.clone(),
                    content.to_owned(),
                    None,
                    false,
                );
            }
            let fp = preferred::warden_fingerprint(
                res.candidate.size,
                res.candidate.poster.as_deref(),
                res.candidate.usenet_date,
            );
            let warden = state.ctx.warden();
            if let Some(warden) = warden {
                tokio::spawn(async move {
                    warden.mark_dead(fp.as_deref()).await;
                });
            }
            record_attempt(
                state,
                click_id,
                &res.candidate,
                content_type,
                requested_title,
                rank,
                WatchdogOutcome::PreVerifyDead,
                Some("STAT/HEAD reported article missing on every provider".to_owned()),
                starts_at,
                false,
                cgk,
                Some(providers.to_owned()),
                None,
            );
        }
        Verdict::Timeout => {
            // Don't poison on timeout; try it as a last resort only when the NZB was fetched.
            if res.nzb_bytes.is_some() {
                ready.insert(fallback_rank(rank), res);
            } else {
                // The indexer did not deliver the NZB, or the batch was cancelled: the
                // candidate stays unmarked, in the failed cache and in Warden (#658).
                record_attempt(
                    state,
                    click_id,
                    &res.candidate,
                    content_type,
                    requested_title,
                    rank,
                    WatchdogOutcome::PreVerifyTimeout,
                    Some(
                        "No verdict: the NZB was not fetched or the check was cancelled — not marked"
                            .to_owned(),
                    ),
                    starts_at,
                    false,
                    cgk,
                    Some(providers.to_owned()),
                    None,
                );
            }
        }
    }
}

/// v1 `BetterRankedVerifyInFlight`.
fn better_ranked_in_flight(
    pending: &HashSet<usize>,
    pool: &[Candidate],
    rank_index: &HashMap<String, i32>,
    ready: &BTreeMap<i32, PreVerifyResult>,
    deadline: Instant,
) -> bool {
    if pending.is_empty() || ready.is_empty() || Instant::now() >= deadline {
        return false;
    }
    let best_ready = *ready.keys().next().expect("non-empty");
    pending.iter().any(|i| {
        rank_index
            .get(&pool[*i].nzb_url)
            .is_some_and(|r| *r < best_ready)
    })
}

fn has_subtitles(r: &PreVerifyResult) -> bool {
    !r.candidate
        .subs
        .as_deref()
        .is_none_or(|s| s.trim().is_empty())
        || r.has_sidecar_subs
}

/// v1 `CancelRemainingAndRecord`: abort in-flight verifies and record everything as Cancelled.
#[expect(
    clippy::too_many_arguments,
    reason = "v1 CancelRemainingAndRecord shape"
)]
fn cancel_remaining_and_record(
    state: &Arc<Play>,
    pool: &[Candidate],
    pending: &HashSet<usize>,
    ready: &BTreeMap<i32, PreVerifyResult>,
    rank_index: &HashMap<String, i32>,
    click_id: &str,
    content_type: &str,
    requested_title: &str,
    starts_at: &HashMap<String, Timestamp>,
    handled: &Arc<Mutex<HashSet<usize>>>,
    handles: Vec<(usize, tokio::task::JoinHandle<()>)>,
    batch_ct: &CancellationToken,
    reason: &str,
    cgk: Option<&str>,
) {
    if !pending.is_empty() && !batch_ct.is_cancelled() {
        batch_ct.cancel();
    }
    for r in ready.values() {
        let rank = rank_index.get(&r.candidate.nzb_url).copied().unwrap_or(0);
        record_attempt(
            state,
            click_id,
            &r.candidate,
            content_type,
            requested_title,
            rank,
            WatchdogOutcome::Cancelled,
            Some(reason.to_owned()),
            starts_at,
            false,
            cgk,
            None,
            None,
        );
    }
    if pending.is_empty() {
        return;
    }
    let state = Arc::clone(state);
    let pool: Vec<Candidate> = pool.to_vec();
    let pending: Vec<usize> = pending.iter().copied().collect();
    let handled = Arc::clone(handled);
    let handles: Vec<(usize, tokio::task::JoinHandle<()>)> = handles
        .into_iter()
        .filter(|(i, _)| pending.contains(i))
        .collect();
    let click_id = click_id.to_owned();
    let content_type = content_type.to_owned();
    let requested_title = requested_title.to_owned();
    let starts_at = starts_at.clone();
    let rank_index = rank_index.clone();
    let reason = reason.to_owned();
    let cgk = cgk.map(str::to_owned);
    tokio::spawn(async move {
        for (i, handle) in handles {
            let _ = handle.await;
            if handled.lock().expect("lock").contains(&i) {
                continue;
            }
            let c = &pool[i];
            let rank = rank_index.get(&c.nzb_url).copied().unwrap_or(0);
            record_attempt(
                &state,
                &click_id,
                c,
                &content_type,
                &requested_title,
                rank,
                WatchdogOutcome::Cancelled,
                Some(reason.clone()),
                &starts_at,
                false,
                cgk.as_deref(),
                None,
                None,
            );
        }
    });
}

/// v1 `PreVerifyAsync`.
async fn pre_verify(
    state: &Arc<Play>,
    c: &Candidate,
    verify_mode: &str,
    sample_count: u32,
    prefer_subtitles: bool,
    settings: &PlayView,
    ct: &CancellationToken,
) -> PreVerifyResult {
    let detect_sidecar = prefer_subtitles && c.subs.as_deref().is_none_or(|s| s.trim().is_empty());
    let fail = |verdict, bytes: Option<Arc<Vec<u8>>>| PreVerifyResult {
        candidate: c.clone(),
        nzb_bytes: bytes,
        verdict,
        responder_host: None,
        has_sidecar_subs: false,
        doc: None,
    };
    // A verdict reached moments ago stands, whatever the mode: the followers of a click,
    // a seek of the same playback and a retry see the release as it was verified, and the
    // samples are not read again for each of them (#657). An older verdict keeps its
    // bytes (see `fetch_nzb_bytes`) but is checked again.
    if let Some(stored) = state.nzbs.get(&c.nzb_url)
        && stored.verdict == Verdict::Available
        && stored.verified_at.elapsed() < VERDICT_REUSE
    {
        let (sidecar, doc) = sidecar_check(detect_sidecar, &stored.bytes);
        return PreVerifyResult {
            candidate: c.clone(),
            nzb_bytes: Some(stored.bytes),
            verdict: Verdict::Available,
            responder_host: stored.responder_host,
            has_sidecar_subs: sidecar,
            doc,
        };
    }
    if verify_mode != "body"
        && let Some(hit) = state.ctx.preflight_cache_get(&c.nzb_url)
        && hit.verdict == Verdict::Available
        && let Some(bytes) = hit.nzb_bytes.clone()
    {
        let (sidecar, doc) = sidecar_check(detect_sidecar, &bytes);
        return PreVerifyResult {
            candidate: c.clone(),
            nzb_bytes: Some(bytes),
            verdict: Verdict::Available,
            responder_host: hit.responder_host,
            has_sidecar_subs: sidecar,
            doc,
        };
    }
    if ct.is_cancelled() {
        return fail(Verdict::Timeout, None);
    }
    // An indexer that could not deliver the NZB says nothing about the release: only an
    // NNTP answer may call it dead, so a failed fetch is a `Timeout`, never `Dead` (#658).
    let Ok(bytes) = fetch_nzb_bytes(state, c, settings, ct).await else {
        return fail(Verdict::Timeout, None);
    };
    // The batch may have been cancelled during the download.
    if ct.is_cancelled() {
        return fail(Verdict::Timeout, None);
    }
    // Another indexer's NZB of articles that were just found missing.
    if state.is_dead_post(&bytes, negative_ttl(settings)) {
        return fail(Verdict::Dead, Some(bytes));
    }
    let outcome = state
        .ctx
        .preflight_verify(&bytes, verify_mode, sample_count, SEGMENT_TIMEOUT, ct)
        .await;
    if ct.is_cancelled() {
        // A cancellation has no bytes to commit and must not be enqueued (v1 PreVerifyAsync).
        return fail(Verdict::Timeout, None);
    }
    if outcome.verdict == Verdict::Dead {
        state.remember_dead_post(&bytes);
    } else {
        remember_nzb(
            state,
            settings,
            &c.nzb_url,
            &bytes,
            outcome.verdict,
            outcome.responder_host.clone(),
        );
    }
    let (sidecar, doc) = sidecar_check(detect_sidecar, &bytes);
    PreVerifyResult {
        candidate: c.clone(),
        nzb_bytes: Some(bytes),
        verdict: outcome.verdict,
        responder_host: outcome.responder_host,
        has_sidecar_subs: sidecar,
        doc,
    }
}

/// Keeps a fetched NZB for the rest of its playback: the leader's followers, the sidecar
/// subtitles and a seek long after the fetch coalescer's cache expired read it from here
/// and never ask the indexer again (#657). It lives as long as the play token does.
fn remember_nzb(
    state: &Play,
    settings: &PlayView,
    nzb_url: &str,
    bytes: &Arc<Vec<u8>>,
    verdict: Verdict,
    responder_host: Option<String>,
) {
    let ttl = Duration::from_secs(u64::from(settings.play.resolution_cache_ttl_hours()) * 3600);
    state
        .nzbs
        .put(nzb_url, Arc::clone(bytes), verdict, responder_host, ttl);
}

/// The NZB bytes of `nzb_url` that a click already fetched: the play store first, the
/// preflight cache (search-time preflight and Watchtower fill it) second.
fn cached_nzb_bytes(state: &Play, nzb_url: &str) -> Option<Arc<Vec<u8>>> {
    state
        .nzbs
        .get(nzb_url)
        .map(|stored| stored.bytes)
        .or_else(|| {
            state
                .ctx
                .preflight_cache_get(nzb_url)
                .and_then(|hit| hit.nzb_bytes)
        })
}

/// The verified NZB of `nzb_url`: verdict, bytes and the provider that answered.
fn verified_nzb(state: &Play, nzb_url: &str) -> Option<(Verdict, Arc<Vec<u8>>, Option<String>)> {
    if let Some(StoredNzb {
        bytes,
        verdict,
        responder_host,
        ..
    }) = state.nzbs.get(nzb_url)
    {
        return Some((verdict, bytes, responder_host));
    }
    let hit = state.ctx.preflight_cache_get(nzb_url)?;
    Some((hit.verdict, hit.nzb_bytes?, hit.responder_host))
}

/// v1 `HasSidecarSubtitlesAsync`: any subtitle sidecar file inside the NZB.
fn has_sidecar_subtitles(doc: &nzb::Nzb) -> bool {
    doc.files
        .iter()
        .any(|f| language::is_subtitle_file(Some(f.name())))
}

/// Parses `nzb_bytes` once for a candidate's pre-verification: whether a subtitle sidecar
/// is inside (only asked for when `detect` is set) and the parsed NZB, kept for the stream
/// that may follow (#664).
fn sidecar_check(detect: bool, nzb_bytes: &[u8]) -> (bool, Option<Arc<nzb::Nzb>>) {
    if !detect {
        return (false, None);
    }
    let doc = parse_nzb(nzb_bytes).map(Arc::new);
    let sidecar = doc.as_deref().is_some_and(has_sidecar_subtitles);
    (sidecar, doc)
}

/// Why the indexer could not deliver a candidate's NZB. None of them says anything about
/// the release itself (#658).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum NzbFetchFailure {
    /// The indexer's download limit is used up.
    HitLimit,
    /// The request was cancelled while it waited or downloaded.
    Cancelled,
    /// The indexer answered without an NZB, or the transfer failed or timed out. Carries how
    /// long the transfer ran and its budget, so a too-short budget shows in the log (#687).
    Unavailable {
        elapsed_ms: u64,
        budget_seconds: u64,
        miss: NzbMiss,
    },
}

impl NzbFetchFailure {
    const fn reason(self) -> &'static str {
        match self {
            Self::HitLimit => "indexer_download_limit_reached",
            Self::Cancelled => "cancelled",
            Self::Unavailable { miss, .. } => miss.reason(),
        }
    }
}

/// v1 `FetchNzbBytesAsync`: preflight cache and play store, then a coalesced, rate-limited
/// fetch bounded by [`nzb_fetch_budget`]. A failure is logged once, with its `reason`; the
/// candidate is not marked, so the next click tries it again.
async fn fetch_nzb_bytes(
    state: &Arc<Play>,
    c: &Candidate,
    settings: &PlayView,
    ct: &CancellationToken,
) -> Result<Arc<Vec<u8>>, NzbFetchFailure> {
    if let Some(bytes) = cached_nzb_bytes(state, &c.nzb_url) {
        return Ok(bytes);
    }
    let result = download_nzb(state, c, settings, ct).await;
    if let Err(failure) = result {
        if failure == NzbFetchFailure::Cancelled {
            debug!(
                indexer = %c.indexer_name,
                url = %redact::credentials(&c.nzb_url),
                "play: the NZB download was cancelled"
            );
        } else if let NzbFetchFailure::Unavailable {
            elapsed_ms,
            budget_seconds,
            miss,
        } = failure
        {
            let raise_setting = nzb_fetch_budget_setting(&settings.play);
            warn!(
                indexer = %c.indexer_name,
                url = %redact::credentials(&c.nzb_url),
                reason = failure.reason(),
                elapsed_ms,
                budget_seconds,
                raise_setting,
                cause = miss.hint(),
                "play: the NZB could not be fetched from the indexer; skipping this candidate \
                 for now, it is not marked (if elapsed_ms is near budget_seconds, raise \
                 {raise_setting})"
            );
        } else {
            warn!(
                indexer = %c.indexer_name,
                url = %redact::credentials(&c.nzb_url),
                reason = failure.reason(),
                "play: the NZB could not be fetched from the indexer; skipping this candidate \
                 for now, it is not marked"
            );
        }
    }
    result
}

async fn download_nzb(
    state: &Arc<Play>,
    c: &Candidate,
    settings: &PlayView,
    ct: &CancellationToken,
) -> Result<Arc<Vec<u8>>, NzbFetchFailure> {
    if let Some(indexer) = settings
        .indexers
        .indexers
        .iter()
        .find(|x| x.name == c.indexer_name)
    {
        let now = Timestamp::now();
        let check = state
            .search
            .service
            .hit_tracker()
            .check(
                &c.indexer_name,
                HitType::Download,
                indexer.download_limit.map(i64::from),
                indexer
                    .hit_limit_reset_time
                    .and_then(|h| i32::try_from(h).ok()),
                now,
            )
            .await;
        if let Some(check) = &check
            && !check.allowed
        {
            return Err(NzbFetchFailure::HitLimit);
        }
        if state
            .search
            .service
            .rate_limiter()
            .wait(&c.indexer_name, indexer.max_requests_per_minute, ct)
            .await
            .is_err()
        {
            return Err(NzbFetchFailure::Cancelled);
        }
    }
    let skip_tls = settings
        .indexers
        .should_skip_tls_verification(&c.indexer_name);
    let req = NzbFetchRequest {
        url: c.nzb_url.clone(),
        indexer_name: c.indexer_name.clone(),
        proxy_url: c.proxy_url.clone().unwrap_or_default(),
        user_agent: c.indexer_user_agent.clone(),
        skip_tls_verification: skip_tls,
    };
    let budget = nzb_fetch_budget(&settings.play);
    let started = Instant::now();
    let fetched = state.ctx.nzb_fetch(req, budget, false, ct.clone()).await;
    // A download that ended because the batch was cancelled is not an indexer failure.
    if ct.is_cancelled() {
        return Err(NzbFetchFailure::Cancelled);
    }
    match fetched {
        Ok(Some(bytes)) => Ok(Arc::new(bytes)),
        // Only the transfer is timed: the rate-limiter wait above is not part of the budget.
        other => Err(NzbFetchFailure::Unavailable {
            elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
            budget_seconds: budget.as_secs(),
            miss: match other {
                Err(NzbFetchError::Failed(miss)) => miss,
                _ => NzbMiss::NoNzb,
            },
        }),
    }
}

/// Whether the play queue fallback drops the job it queued, to try another release: the
/// job runs and has made no progress for the stall window, or runs longer than the ceiling.
/// `running` is how long it has run and how long its progress has not moved; a job waiting
/// behind others is not running. With no other release left, the job stays.
fn give_up_on_job(
    another_release: bool,
    running: Option<(Duration, Duration)>,
    stall_window: Duration,
    ceiling: Duration,
) -> bool {
    another_release
        && running.is_some_and(|(total, still)| still >= stall_window || total >= ceiling)
}

/// A job this click queued must not stay for nobody. Unless the job reached its end, or
/// the click removes it, dropping this (the budget ran out, or the player hung up and took
/// the request with it) removes the job once no player has asked for it for a while.
struct Unattended<'a> {
    state: &'a Arc<Play>,
    job: Option<JobId>,
}

impl Drop for Unattended<'_> {
    fn drop(&mut self) {
        if let Some(job) = self.job
            && tokio::runtime::Handle::try_current().is_ok()
        {
            schedule_orphan_cleanup(self.state, job);
        }
    }
}

/// v1 `CommitAsync`: reuse an existing queue/history item, else enqueue, then poll to completion.
#[expect(
    clippy::too_many_arguments,
    reason = "the play route's context: state, candidate, entry, settings, budget, token, others left"
)]
async fn commit(
    state: &Arc<Play>,
    pv: &PreVerifyResult,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
    deadline: Instant,
    ct: &CancellationToken,
    another_release: bool,
) -> (Option<Response>, CommitReason, Option<JobId>) {
    let c = &pv.candidate;
    let Some(nzb_bytes) = pv.nzb_bytes.clone() else {
        return (None, CommitReason::EnqueueFailed, None);
    };
    let file_name = search::to_nzb_file_name(&c.title);
    let category = if entry.r#type.trim().is_empty() {
        settings.manual_category.clone()
    } else {
        entry.r#type.clone()
    };
    let neg_ttl = negative_ttl(settings);

    let nzo: JobId;
    let mut newly: Option<JobId> = None;
    match state
        .db
        .queue_item_by_file_name(&file_name, &category)
        .await
    {
        Ok(Some(id)) => nzo = id,
        Ok(None) => {
            let broken = state.ctx.preflight_broken_history(neg_ttl);
            let completed = state
                .db
                .completed_history_by_file_names(
                    std::slice::from_ref(&file_name),
                    Some(&category),
                    &broken,
                )
                .await;
            if let Ok(rows) = completed
                && let Some(row) = rows.into_iter().next()
            {
                nzo = row.id;
            } else {
                let job = Submission {
                    file_name: &file_name,
                    category: &category,
                    priority: PRIORITY_FORCE,
                    post_processing: POST_PROCESSING_NONE,
                    // v1 `ProfilePlayController` records the candidate's indexer on the history item.
                    indexer_name: Some(c.indexer_name.as_str()),
                };
                // Links the job to its play content group, so a running stream can fail
                // over to another candidate mid-stream (#61).
                let cgk = content_group_key(&entry.r#type, &entry.id);
                let _permit = state.queue.db().write_permit().await;
                match state
                    .queue
                    .enqueue_for_play(&job, nzb_bytes.as_ref().clone(), cgk.as_deref())
                    .await
                {
                    Ok(id) => {
                        nzo = id;
                        newly = Some(id);
                        state.touch(id);
                    }
                    Err(e) => {
                        debug!(url = %redact::credentials(&c.nzb_url), error = %e, "play enqueue failed");
                        return (None, CommitReason::EnqueueFailed, None);
                    }
                }
            }
        }
        Err(_) => return (None, CommitReason::EnqueueFailed, None),
    }
    if newly.is_none() {
        state.touch(nzo);
    }
    let mut unattended = Unattended { state, job: newly };

    let stall_failover =
        settings.stall_failover_enabled && settings.play.watchdog_enabled && newly.is_some();
    let stall_window = Duration::from_secs(u64::from(settings.stall_failover_window_seconds));
    let ceiling = Duration::from_secs(u64::from(settings.stall_failover_ceiling_seconds));
    let mut running_since: Option<Instant> = None;
    let mut last_progress: Option<u8> = None;
    let mut last_progress_at = Instant::now();

    // The budget's own token is cancelled at the deadline: that is a timeout, not a client
    // that hung up.
    let stopped = || {
        if Instant::now() >= deadline {
            CommitReason::BudgetTimeout
        } else {
            CommitReason::Cancelled
        }
    };
    while Instant::now() < deadline {
        if ct.is_cancelled() {
            return (None, stopped(), newly);
        }
        if let Ok(Some(h)) = state.db.history_entry(nzo).await {
            unattended.job = None;
            state.untouch(&nzo);
            if h.status != JobStatus::Completed {
                debug!(url = %redact::credentials(&c.nzb_url), fail = ?h.fail_message, "play candidate failed in queue");
                return (None, CommitReason::QueueFailed, newly);
            }
            return match build_redirect_for_history(state, nzo, Some(entry), settings, prefix).await
            {
                Some(r) => (Some(r), CommitReason::Completed, newly),
                None => (None, CommitReason::QueueFailed, newly),
            };
        }
        if stall_failover {
            let progress = state
                .queue
                .progress()
                .into_iter()
                .find(|(id, _)| *id == nzo)
                .map(|(_, s)| s.percent);
            let now = Instant::now();
            if progress.is_some() {
                running_since.get_or_insert(now);
            }
            if progress.is_none() || last_progress != progress {
                last_progress = progress;
                last_progress_at = now;
            }
            let running = running_since
                .filter(|_| progress.is_some())
                .map(|since| (now - since, now - last_progress_at));
            if give_up_on_job(another_release, running, stall_window, ceiling) {
                unattended.job = None;
                return (None, CommitReason::Aborted, newly);
            }
        }
        state.touch(nzo);
        tokio::select! {
            () = ct.cancelled() => return (None, stopped(), newly),
            () = tokio::time::sleep(POLL_INTERVAL) => {}
        }
    }
    (None, CommitReason::BudgetTimeout, newly)
}

/// First body chunk read before the status line, so an unservable head yields a
/// retryable 503 instead of a cut-short body (same as the `WebDAV` GET path).
const FIRST_CHUNK: u64 = 64 * 1024;
/// Frame size of a play body after the head: the `WebDAV` GET path's 256 KiB, not the
/// 4 KiB default of `ReaderStream`, so a seek-heavy read is not a syscall per 4 KiB (#661).
const BODY_CHUNK: usize = 256 * 1024;
/// Decimal GB in bytes; sizes are decimal per project rules.
const GB: u64 = 1_000_000_000;

/// A direct-play release resolved down to what serving it needs: the file meta, the
/// validators and the failover link. A play token keeps it pinned for the playback, so a
/// seek or reconnect on the token skips candidate resolution, the marks, the batch and the
/// NZB parse (#656).
#[derive(Clone)]
pub(crate) struct Resolved {
    nzb_url: String,
    meta: Arc<FileMeta>,
    name: String,
    geometry_key: Option<String>,
    size: u64,
    etag: Option<HeaderValue>,
    modified: Option<HeaderValue>,
    disposition: Option<HeaderValue>,
    /// The failover link of the stream; `None` for content without a play content group.
    link: Option<DirectLink>,
    /// The content hash of a plain video file: the key of the posted-geometry measurement
    /// that runs before the first read. Archive members have none.
    measure_key: Option<String>,
    /// The release's title, for the play history of the session that streams it (#633).
    title: String,
    /// How to continue a player of the release this one replaced mid-stream (#742).
    resume: Option<Arc<Resume>>,
    /// What to report once a player has taken enough of this release (#1258).
    played: Option<Arc<Played>>,
}

/// One release for the availability service: the candidate, its title id and the provider
/// that answered for it.
struct Played {
    candidate: Candidate,
    content_id: String,
    provider: String,
}

/// How long after a swap a reconnect without validator may still be taken for the
/// continuation of the response the swap ended (#742).
const RESUME_WINDOW: Duration = Duration::from_secs(120);
/// How far behind the reader's position a player may resume: what it buffered and had
/// not played when the response ended.
const RESUME_BEHIND: u64 = 256_000_000;
/// How long building the two seek indexes of a swap may take before the swap goes without
/// a mapping.
const RESUME_BUDGET: Duration = Duration::from_secs(10);

/// What a failover swap knows about the releases a token streamed before the current one,
/// so a player that reconnects with their offsets continues at the same time (#742).
pub(crate) struct Resume {
    /// The seek index of the release the token serves now.
    to: Arc<timeline::SeekIndex>,
    from: Vec<Arc<Predecessor>>,
}

/// A release the token streamed before.
struct Predecessor {
    etag: Option<HeaderValue>,
    index: Arc<timeline::SeekIndex>,
    /// Where the reader stood when the swap ended its response; only the last swap has one.
    anchor: Option<u64>,
    until: Instant,
    /// A reconnect without validator is taken for the continuation once.
    taken: AtomicBool,
}

impl Resume {
    /// The start offset in the current release for a request that continues a predecessor:
    /// one whose `If-Range` names its `ETag`, or, once, a reconnect without validator at
    /// the byte its response ended at.
    fn start_for(&self, headers: &HeaderMap) -> Option<u64> {
        let validator = headers
            .get(header::IF_RANGE)
            .and_then(|v| v.to_str().ok())
            .map(str::trim);
        for predecessor in self.from.iter().rev() {
            let start = |from: &timeline::SeekIndex| {
                // Only an open-ended `bytes=N-` is a resume; the end of a bounded or suffix
                // range belongs to the old entity.
                let open_ended = headers
                    .get(header::RANGE)
                    .and_then(|v| v.to_str().ok())
                    .is_some_and(|v| v.trim_end().ends_with('-') && !v.contains(','));
                let (start, _) = infinidysk_webdav::range(headers, from.size())
                    .ok()
                    .flatten()
                    .filter(|_| open_ended)?;
                Some(start)
            };
            let named = validator.is_some_and(|v| {
                predecessor.etag.as_ref().is_some_and(|etag| {
                    etag.as_bytes() == v.as_bytes()
                        || etag
                            .to_str()
                            .ok()
                            .and_then(|e| e.strip_prefix('"')?.strip_suffix('"'))
                            .is_some_and(|e| e == v)
                })
            });
            let offset = if named {
                start(&predecessor.index)
            } else if validator.is_none()
                && let Some(anchor) = predecessor.anchor
                && Instant::now() < predecessor.until
                && !predecessor.taken.load(Ordering::Relaxed)
            {
                start(&predecessor.index).filter(|&start| {
                    start <= anchor
                        && anchor - start <= RESUME_BEHIND
                        && !predecessor.taken.swap(true, Ordering::Relaxed)
                })
            } else {
                None
            };
            if let Some(offset) = offset
                && let Some(mapped) = self.to.map_from(&predecessor.index, offset)
            {
                return Some(mapped);
            }
        }
        None
    }
}

/// The seek indexes a swap onto another encode needs to map a position (#742).
pub(crate) struct ResumePlan {
    old: Arc<timeline::SeekIndex>,
    new: Arc<timeline::SeekIndex>,
    old_etag: Option<HeaderValue>,
    carried: Vec<Arc<Predecessor>>,
}

impl Resolved {
    pub(crate) const fn meta(&self) -> &Arc<FileMeta> {
        &self.meta
    }

    pub(crate) fn name(&self) -> &str {
        &self.name
    }

    pub(crate) fn geometry_key(&self) -> Option<&str> {
        self.geometry_key.as_deref()
    }

    /// The failover link of the release.
    pub(crate) const fn link(&self) -> Option<&DirectLink> {
        self.link.as_ref()
    }
}

/// Why a direct stream answered `503` before its first byte. The batch marks a candidate
/// for the long failed-candidate TTL only when its first segment is filler at every
/// provider; a read that failed once may be a provider's hiccup and marks nothing (#658).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum HeadFailure {
    /// The first read errored or ended before any byte.
    Unreadable,
    /// The first segment was zero-filled at every provider.
    ZeroFilled,
}

/// The longest range a failed read may ask for and still count as a side request of a
/// player (a subtitle hash reads the last 64 KB, a probe a few segments) rather than the
/// playback itself (#940). A bigger or open-ended range is the stream.
const SIDE_REQUEST_MAX_BYTES: u64 = 8 * 1024 * 1024;

/// The range a `503` was answered for, in the response's extensions: a pinned link keeps
/// its pin when a short read in the middle of the file fails (#940).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct ServedRange {
    start: u64,
    remaining: u64,
}

impl ServedRange {
    /// A bounded read that does not start the file: what fails alone, without saying
    /// anything about the release.
    fn is_side_request(self) -> bool {
        self.start > 0 && self.remaining <= SIDE_REQUEST_MAX_BYTES
    }
}

/// Whether a `503` is a failed short read in the middle of the file: no verdict on the
/// release (#940).
fn failed_side_request(response: &Response) -> bool {
    response.extensions().get::<HeadFailure>() == Some(&HeadFailure::Unreadable)
        && response
            .extensions()
            .get::<ServedRange>()
            .is_some_and(|range| range.is_side_request())
}

fn head_failed(kind: HeadFailure) -> Response {
    let mut response = unservable();
    response.extensions_mut().insert(kind);
    response
}

/// What a direct stream's `503` means for its candidate: filler at every provider is a
/// failure the candidate keeps for the failed TTL; anything else is skipped for this click
/// only (#658).
fn commit_reason_of_unservable(response: &Response) -> CommitReason {
    if response.extensions().get::<HeadFailure>() == Some(&HeadFailure::ZeroFilled) {
        CommitReason::QueueFailed
    } else {
        CommitReason::HeadUnreadable
    }
}

/// [`resolve_fallback`] for a library file (#1257): only a release whose file has exactly
/// `size` bytes and the same extension can take over under the open reader.
#[expect(
    clippy::too_many_arguments,
    reason = "the group, the file to match and the click's budget"
)]
pub(crate) async fn resolve_same_size(
    state: &Arc<Play>,
    entry: &Entry,
    name: &str,
    size: u64,
    head: &[u8],
    settings: &PlayView,
    deadline: Instant,
    ct: &CancellationToken,
) -> Option<(Resolved, Candidate)> {
    let extension = |name: &str| {
        name.rsplit_once('.')
            .map(|(_, extension)| extension.to_ascii_lowercase())
    };
    let link = DirectLink {
        content_group_key: format!("{}:{}", entry.r#type, entry.id),
        file_name: String::new(),
        nzb_url: String::new(),
        click_id: String::new(),
        content_type: entry.r#type.clone(),
        requested_title: String::new(),
        profile_token: entry.profile_token.clone(),
        nzb_token: entry.token.clone(),
        direct: true,
    };
    let mut tried = HashSet::new();
    for _ in 0..settings.play.max_candidates() {
        let (resolved, candidate) =
            resolve_fallback(state, entry, &link, &tried, settings, deadline, ct).await?;
        // The NZB only estimates the size; the posted yEnc header states it.
        if let (Some(key), Some(bytes)) = (
            resolved.measure_key.clone(),
            cached_nzb_bytes(state, &candidate.nzb_url),
        ) {
            state
                .measure_geometry_before_open(&bytes, key, deadline, ct)
                .await;
        }
        // A plain video is as long as its posted yEnc header says (the NZB only estimates,
        // and the measurement above keeps nothing when the claims fit). An archive
        // member's length is stated by the archive's own headers.
        let (measured, start) = match (&resolved.measure_key, &**resolved.meta()) {
            (Some(_), FileMeta::Nzb(file)) => {
                match first_article(state, file, deadline, ct).await {
                    Some(body) => (Some(body.file_size), Some(body.data)),
                    None => (None, None),
                }
            }
            (_, meta) if meta.size() == size => {
                (Some(size), file_start(state, meta, deadline, ct).await)
            }
            (_, meta) => (Some(meta.size()), None),
        };
        // The size alone does not make it the same file: another encode differs in its
        // first bytes (a Matroska header carries a random segment id).
        if measured == Some(size)
            && extension(resolved.name()) == extension(name)
            && start.is_some_and(|start| same_start(head, &start))
        {
            return Some((resolved, candidate));
        }
        debug!(
            url = %redact::credentials(&candidate.nzb_url),
            size = ?measured,
            wanted = size,
            "library failover: not the same file"
        );
        tried.insert(candidate.nzb_url);
    }
    None
}

/// How many leading bytes of two files have to agree before a reader moves over.
const SAME_START_BYTES: usize = 64 << 10;

/// Whether the two starts agree on every byte both have.
fn same_start(a: &[u8], b: &[u8]) -> bool {
    let n = a.len().min(b.len()).min(SAME_START_BYTES);
    n > 0 && a[..n] == b[..n]
}

/// The first article of a plain file, which states the file's size and holds its start.
async fn first_article(
    state: &Play,
    file: &NzbFile,
    deadline: Instant,
    ct: &CancellationToken,
) -> Option<infinidysk_nntp::Body> {
    let first = file.segments.items.first()?;
    let fetch = state.vfs.client().body(&first.id, Workload::Stream, None);
    tokio::select! {
        () = ct.cancelled() => None,
        body = tokio::time::timeout_at(deadline.into(), fetch) => body.ok()?.ok(),
    }
}

/// The first bytes of a file: of a plain file its first article, of an archive member
/// what the reader delivers. `None` when they cannot be read.
pub(crate) async fn file_start(
    state: &Play,
    meta: &FileMeta,
    deadline: Instant,
    ct: &CancellationToken,
) -> Option<Bytes> {
    if let FileMeta::Nzb(file) = meta {
        return first_article(state, file, deadline, ct)
            .await
            .map(|body| body.data);
    }
    let wanted =
        usize::try_from(meta.size()).map_or(SAME_START_BYTES, |size| size.min(SAME_START_BYTES));
    let mut reader = state.vfs.open_meta(meta).ok()?;
    let mut start = vec![0; wanted];
    let read = reader.read_exact(&mut start);
    tokio::select! {
        () = ct.cancelled() => return None,
        read = tokio::time::timeout_at(deadline.into(), read) => read.ok()?.ok()?,
    };
    Some(start.into())
}

/// The posted-geometry measurement a first request runs before it opens the file (#634).
struct Measure<'a> {
    bytes: &'a [u8],
    key: String,
    deadline: Instant,
    ct: &'a CancellationToken,
}

/// Fork `play.stream-mode = direct`: serve the winning candidate's video straight from
/// Usenet over the play URL, without queueing a download first. Returns `None` when
/// nothing in the NZB is streamable (a compressed archive, or an encrypted one whose
/// password neither the NZB name nor its metadata carries), so the caller falls back to
/// the queue path. `click_id` is the click this stream belongs to, so a mid-stream
/// failover swap is recorded against it (#388). A served stream is pinned to its play
/// token (`nzb_token`).
#[expect(
    clippy::too_many_arguments,
    reason = "the play route's context: state, candidate, token, request, entry, settings, budget, token, click"
)]
async fn stream_direct(
    state: &Arc<Play>,
    pv: &PreVerifyResult,
    nzb_token: &str,
    req: &DirectReq<'_>,
    entry: &Entry,
    settings: &PlayView,
    deadline: Instant,
    total_ct: &CancellationToken,
    click_id: &str,
) -> Option<Response> {
    let mut resolved = resolve_stream(
        state,
        pv,
        nzb_token,
        entry,
        settings,
        deadline,
        total_ct,
        click_id,
        Workload::Stream,
    )
    .await?;
    let measure = match (&resolved.measure_key, pv.nzb_bytes.as_deref()) {
        (Some(key), Some(bytes)) => Some(Measure {
            bytes,
            key: key.clone(),
            deadline,
            ct: total_ct,
        }),
        _ => None,
    };
    if settings.availability.report {
        resolved.played = played_release(state, pv, &entry.id);
    }
    let response = serve_resolved(state, &resolved, req, settings, measure, deadline).await?;
    if response.status() != StatusCode::SERVICE_UNAVAILABLE {
        state.pins.put(&entry.profile_token, nzb_token, resolved);
    }
    Some(response)
}

/// Parses the candidate's NZB and picks what direct play streams: its file meta, the
/// validators a player keeps across seeks and the failover link. `None` when nothing in
/// the NZB is streamable.
#[expect(
    clippy::too_many_arguments,
    reason = "the play route's context: state, candidate, token, entry, settings, budget, token, click"
)]
async fn resolve_stream(
    state: &Arc<Play>,
    pv: &PreVerifyResult,
    nzb_token: &str,
    entry: &Entry,
    settings: &PlayView,
    deadline: Instant,
    total_ct: &CancellationToken,
    click_id: &str,
    workload: Workload,
) -> Option<Resolved> {
    let Some(bytes) = pv.nzb_bytes.as_deref() else {
        debug!(
            url = %redact::credentials(&pv.candidate.nzb_url),
            "play direct stream: no NZB bytes; falling back to queue path"
        );
        return None;
    };
    let doc = if let Some(doc) = &pv.doc {
        Arc::clone(doc)
    } else {
        let xml = match nzb::decompress(bytes) {
            Ok(xml) => xml,
            Err(e) => {
                debug!(
                    url = %redact::credentials(&pv.candidate.nzb_url),
                    error = %e,
                    "play direct stream: NZB decompress failed; falling back to queue path"
                );
                return None;
            }
        };
        match nzb::parse(&xml) {
            Ok(doc) => Arc::new(doc),
            Err(e) => {
                debug!(
                    url = %redact::credentials(&pv.candidate.nzb_url),
                    error = %e,
                    "play direct stream: NZB parse failed; falling back to queue path"
                );
                return None;
            }
        }
    };
    let (meta, name) = pick_stream_meta(
        state, pv, &doc, entry, settings, deadline, total_ct, workload,
    )
    .await?;
    // The file direct play streams is keyed by the content hash of the segments it
    // reads: a plain video file by its own segment ids, a stored archive member by the
    // ids covering its volumes, whose posted placement determines the member's. A
    // geometry a provider quorum measured for those segments before heals this
    // ephemeral adhoc item at once, and the member's own measurement reaches every
    // later stream of the same volumes (#358, #360, #384).
    // The plain file `meta` reads, if it reads one. A stored archive member must not be keyed
    // by the hash of a sample or of another episode posted beside it.
    let plain = match &*meta {
        FileMeta::Nzb(nzb_file) => nzb_file.segments.items.first().and_then(|first| {
            plain_videos(&doc).find(|f| f.segments.first().is_some_and(|s| s.id == first.id))
        }),
        _ => None,
    };
    let measure_key = plain.map(nzb::File::content_hash);
    let geometry_key = measure_key
        .clone()
        .or_else(|| Some(archive_geometry_key(&meta)));
    let size = meta.size();
    if size == 0 {
        debug!(
            url = %redact::credentials(&pv.candidate.nzb_url),
            name = %name,
            "play direct stream: streamable file has size 0; falling back to queue path"
        );
        return None;
    }
    // A player that reconnects or resumes validates the entity it saw before. The
    // validator is the content hash of the segments the stream reads, the same key the
    // geometry cache uses, so a player may keep it across seeks and reconnects while a
    // failover swap onto another release changes it with the bytes (#387).
    let etag = geometry_key
        .as_deref()
        .and_then(|key| HeaderValue::try_from(format!("\"{key}\"")).ok());
    // The release's own date is the closest thing to a representation date it has; a
    // release without one gets no `Last-Modified` rather than an invented one.
    let modified = pv
        .candidate
        .usenet_date
        .or(pv.candidate.posted)
        .and_then(|at| HeaderValue::try_from(search::rfc1123(at)).ok());
    let disposition = HeaderValue::try_from(content_disposition(&pv.candidate.title, &name)).ok();
    let link = content_group_key(&entry.r#type, &entry.id).map(|content_group_key| DirectLink {
        content_group_key,
        file_name: search::to_nzb_file_name(&pv.candidate.title),
        nzb_url: pv.candidate.nzb_url.clone(),
        click_id: click_id.to_owned(),
        content_type: entry.r#type.clone(),
        requested_title: entry.primary().title.clone(),
        profile_token: entry.profile_token.clone(),
        nzb_token: nzb_token.to_owned(),
        direct: true,
    });
    Some(Resolved {
        nzb_url: pv.candidate.nzb_url.clone(),
        meta,
        name,
        geometry_key,
        size,
        etag,
        modified,
        disposition,
        link,
        measure_key,
        title: pv.candidate.title.clone(),
        resume: None,
        played: None,
    })
}

/// The length of a plain video file once a provider quorum measured its posted geometry
/// (#916). An NZB's segment `bytes` count the posted articles with their encoding, so
/// their sum is a few percent above the decoded file. A reader opened with the measured
/// geometry ends at the measured length, so `Content-Length`, `Content-Range` and range
/// checks must use it too: with the NZB's length, a player's probe near the claimed end
/// starts past the real end and reads nothing, and a full read ends early. `None` when
/// nothing was measured for the file, or the measurement is for another run of segments.
fn measured_size(state: &Play, resolved: &Resolved) -> Option<u64> {
    let key = resolved.measure_key.as_deref()?;
    let FileMeta::Nzb(file) = &*resolved.meta else {
        return None;
    };
    let healed = state.vfs.geometry().get(key)?;
    (healed.segments == file.segments.items.len() && healed.file_size > 0)
        .then_some(healed.file_size)
}

impl Resolved {
    /// The length of the file this release streams: the measured one once a provider
    /// quorum measured it, else the NZB's claim. The one size the response, the failover
    /// resume decision and the reader's swap decision share (#946).
    pub(crate) fn effective_size(&self, state: &Play) -> u64 {
        measured_size(state, self).unwrap_or(self.size)
    }
}

/// How a failed head read is named in the log (#916): no byte before the window ended, a read
/// error, or a read that ended with no byte at the start of the file.
const fn head_failure_kind(timed_out: bool, errored: bool) -> &'static str {
    if timed_out {
        "deadline"
    } else if errored {
        "read_error"
    } else {
        "empty_read"
    }
}

/// Answers a request for the release `resolved` names: the headers of the entity, then the
/// requested range of its bytes. `None` when the file cannot be opened, so the caller
/// falls back to the queue path.
async fn serve_resolved(
    state: &Arc<Play>,
    resolved: &Resolved,
    req: &DirectReq<'_>,
    settings: &PlayView,
    measure: Option<Measure<'_>>,
    deadline: Instant,
) -> Option<Response> {
    let Resolved {
        nzb_url,
        meta,
        name,
        geometry_key,
        etag,
        modified,
        disposition,
        link,
        played,
        ..
    } = resolved;
    // The measurement runs before any header is built: it can show that the file is
    // shorter than the NZB claims, and every header and range below must use the
    // length the reader will serve (#916).
    //
    // A `HEAD` is the exception: it never costs provider traffic (#526). It answers with
    // the length a measurement already left in the cache, or else the NZB's claim, and a
    // later `GET` that measures a shorter file answers a probe past the real end with
    // `416` and the real size (#936), so a client that ranges by the claim recovers.
    if let Some(measure) = measure
        && !req.head
    {
        state
            .measure_geometry_before_open(measure.bytes, measure.key, measure.deadline, measure.ct)
            .await;
    }
    let size = resolved.effective_size(state);
    let mut out = HeaderMap::new();
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(infinidysk_webdav::content_type(name)),
    );
    out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    if let Some(etag) = etag {
        out.insert(header::ETAG, etag.clone());
    }
    if let Some(modified) = modified {
        out.insert(header::LAST_MODIFIED, modified.clone());
    }
    if let Some(disposition) = disposition {
        out.insert(header::CONTENT_DISPOSITION, disposition.clone());
    }
    // A validator that no longer matches means the client asked for a resume of bytes
    // this response does not continue: the Range is ignored and the whole file served
    // (RFC 9110 §13.1.5) instead of handing it a slice of another entity.
    //
    // A player of the release a failover swap replaced continues at the same time here
    // instead (#742).
    let resumed = resolved
        .resume
        .as_ref()
        .and_then(|resume| resume.start_for(req.headers));
    let requested = if let Some(start) = resumed {
        debug!(
            url = %redact::credentials(nzb_url),
            start,
            "play direct stream: a reconnect of the release a failover replaced continues at the same time"
        );
        Ok(Some((start, size)))
    } else if if_range_holds(req.headers, etag.as_ref(), modified.as_ref()) {
        infinidysk_webdav::range(req.headers, size)
    } else {
        Ok(None)
    };
    let (status, start, end) = match requested {
        Ok(None) => (StatusCode::OK, 0, size),
        Ok(Some((start, end))) => {
            if let Ok(value) = HeaderValue::try_from(format!("bytes {start}-{}/{size}", end - 1)) {
                out.insert(header::CONTENT_RANGE, value);
            }
            (StatusCode::PARTIAL_CONTENT, start, end)
        }
        Err(()) => {
            if let Ok(value) = HeaderValue::try_from(format!("bytes */{size}")) {
                out.insert(header::CONTENT_RANGE, value);
            }
            state.counters.record(PlayOutcome::RangeUnsatisfiable);
            return Some((StatusCode::RANGE_NOT_SATISFIABLE, out).into_response());
        }
    };
    let remaining = end - start;
    out.insert(header::CONTENT_LENGTH, HeaderValue::from(remaining));
    // A probe asks for the entity's metadata, not its bytes: answering here leaves no
    // session row and no stall watch behind, and needs neither the open nor a body (#526).
    if req.head {
        state.counters.record(PlayOutcome::Head);
        return Some((status, out).into_response());
    }
    let origin = Origin {
        delivery: Delivery::Play,
        client: req.client.clone(),
        // Who the play URL's access token is for, so Sessions show who plays (#794).
        player: req.label.map(str::to_owned),
    };
    // A direct stream must not open on filler: the container header sits in the first
    // segment, and a player that decodes zeros starts with a broken file. The observer
    // records the lowest zero-filled segment of this read, so the gate before the body
    // refuses a head that is not the release's own (#526).
    let lowest_filled = Arc::new(AtomicU64::new(u64::MAX));
    let observer: Report = {
        let lowest_filled = Arc::clone(&lowest_filled);
        Arc::new(move |index, _| {
            lowest_filled.fetch_min(
                u64::try_from(index).unwrap_or(u64::MAX - 1),
                Ordering::Relaxed,
            );
        })
    };
    let mut handle =
        match state
            .vfs
            .open_adhoc(meta, name, origin, geometry_key.as_deref(), Some(observer))
        {
            Ok(handle) => handle,
            Err(e) => {
                debug!(
                    url = %redact::credentials(nzb_url),
                    name = %name,
                    error = %e,
                    "play direct stream: open_adhoc failed; falling back to queue path"
                );
                return None;
            }
        };
    let session = handle.session().cloned();
    if let Some(session) = &session {
        session.set_label(&resolved.title);
        if let Some(played) = played
            && settings.availability.report
        {
            report_once_played(state, session, Arc::clone(played));
        }
    }
    // The person behind the link and the title it plays, for what is reported about it.
    if let (Some(session), Some(access_id), Some(link)) = (&session, req.access_id, link)
        && let Some((content_type, content_id)) = link.content_group_key.split_once(':')
    {
        state.ctx.playback_opened(crate::Playback {
            access_id,
            content_type: content_type.to_owned(),
            content_id: content_id.to_owned(),
            session: Arc::clone(session),
            meta: Arc::clone(meta),
            name: name.clone(),
            geometry_key: geometry_key.clone(),
        });
    }
    if let Some(failover) = state.failover.get()
        && let (Some(session), Some(link)) = (&session, link)
    {
        let item = session.item;
        failover.track(item, link.clone());
        let watched = settings.play.watchdog_enabled;
        let abandon = (watched && settings.play.abandon_marking_enabled)
            .then(|| (nzb_url.clone(), remaining));
        // Armed per session (not per item id) and ended by the session, not by the play
        // budget: a mid-stream swap re-arms the watch on the release the session serves
        // now (#382), and the watch lives on when the idle reaper is off and the session
        // stays open (#305, #383).
        let stall = (watched && settings.stall_failover_enabled)
            .then(|| Duration::from_secs(u64::from(settings.stall_failover_window_seconds)));
        if abandon.is_some() || stall.is_some() {
            failover.watch(Arc::clone(session), item, stall, abandon);
        }
    }
    // Early returns below serve no body, so no idle guard wraps the session: close it
    // explicitly instead of leaving the adhoc read open until the idle reaper — with
    // reaping disabled it would never end (#383).
    let close_session = |session: &Option<Arc<infinidysk_vfs::Session>>| {
        if let Some(session) = session {
            state.vfs.sessions().close(session);
        }
    };

    handle.set_end(end);
    if start > 0 && handle.seek(SeekFrom::Start(start)).await.is_err() {
        close_session(&session);
        return Some(StatusCode::INTERNAL_SERVER_ERROR.into_response());
    }
    let mut body = handle.take(remaining);
    let mut first = vec![0u8; usize::try_from(remaining.min(FIRST_CHUNK)).unwrap_or(usize::MAX)];
    // The streamable file has size > 0, so an immediate EOF means nothing could be served:
    // the same retryable 503 as a failed read, never the zero-filled buffer.
    // Every provider stalling on the first segments must not hang the response: the head
    // read ends at the click's deadline, but never sooner than `HEAD_READ_MIN` (#726).
    let least = Duration::from_millis(state.head_read_min_ms.load(Ordering::Relaxed));
    let head_by = Instant::now()
        .checked_add(least)
        .map_or(deadline, |floor| deadline.max(floor));
    let head_started = Instant::now();
    let read = tokio::time::timeout_at(head_by.into(), body.read(&mut first)).await;
    let head_timed_out = read.is_err();
    let head = read.unwrap_or_else(|_| {
        Err(std::io::Error::new(
            std::io::ErrorKind::TimedOut,
            "the first read produced no byte before the head deadline",
        ))
    });
    // An empty read of a range that starts at or past the measured end is no fault of the
    // release: the headers were built with the NZB's longer claim because the measurement
    // ended late, and the reader then learned the real length. A 416 that names it lets the
    // player ask again inside the file; a 503 would send the click to another release (#916).
    if matches!(head, Ok(0))
        && let Some(measured) = measured_size(state, resolved)
        && start >= measured
    {
        debug!(
            url = %redact::credentials(nzb_url),
            name = %name,
            start,
            size,
            measured,
            "play direct stream: the range starts past the measured end; answering 416"
        );
        close_session(&session);
        let mut out = HeaderMap::new();
        if let Ok(value) = HeaderValue::try_from(format!("bytes */{measured}")) {
            out.insert(header::CONTENT_RANGE, value);
        }
        state.counters.record(PlayOutcome::RangeUnsatisfiable);
        return Some((StatusCode::RANGE_NOT_SATISFIABLE, out).into_response());
    }
    let reason = match &head {
        Ok(0) => Some("the first read ended before any byte".to_owned()),
        Err(error) => Some(error.to_string()),
        Ok(_) => None,
    };
    if let Some(reason) = reason {
        // Which of the three ways a head read fails, and how long it ran, tell a slow or
        // refusing provider (timed out, error) from a read that found no data at the
        // start of the file (empty read) (#916).
        let kind = head_failure_kind(head_timed_out, head.is_err());
        let first_filled = lowest_filled.load(Ordering::Relaxed);
        warn!(
            url = %redact::credentials(nzb_url),
            name = %name,
            reason = %reason,
            kind,
            elapsed_ms = u64::try_from(head_started.elapsed().as_millis()).unwrap_or(u64::MAX),
            head_window_ms = u64::try_from(head_by.saturating_duration_since(head_started).as_millis())
                .unwrap_or(u64::MAX),
            size,
            start,
            first_zero_filled_segment = (first_filled != u64::MAX).then_some(first_filled),
            "play direct stream: the head could not be read; answering a retryable 503"
        );
        state.counters.record(PlayOutcome::Unservable);
        close_session(&session);
        let mut response = head_failed(HeadFailure::Unreadable);
        response
            .extensions_mut()
            .insert(ServedRange { start, remaining });
        return Some(response);
    }
    first.truncate(head.unwrap_or(0));
    // The release's first segment was zero-filled at every provider, so the head of this
    // response is not the release's own. A retryable 503 lets the caller try another
    // candidate instead of handing the player a header of filler (#526).
    if lowest_filled.load(Ordering::Relaxed) == 0 {
        warn!(
            url = %redact::credentials(nzb_url),
            name = %name,
            "play direct stream: the first segment was zero-filled; answering a retryable 503"
        );
        state.counters.record(PlayOutcome::Unservable);
        close_session(&session);
        return Some(head_failed(HeadFailure::ZeroFilled));
    }
    let stream =
        futures_util::stream::once(async move { Ok::<_, std::io::Error>(Bytes::from(first)) })
            .chain(tokio_util::io::ReaderStream::with_capacity(
                body, BODY_CHUNK,
            ));
    // The same idle reaping as the `WebDAV` GET path: a player that stops consuming the
    // play stream must not keep the read in the active reads while it holds the connection.
    let idle_secs = u64::from(settings.webdav_idle_timeout_seconds);
    let idle_timeout = (idle_secs > 0).then(|| Duration::from_secs(idle_secs));
    if settings.play.watchdog_enabled
        && size >= state.prepare_min_bytes.load(Ordering::Relaxed)
        && !(ServedRange { start, remaining }).is_side_request()
        && state.failover.get().is_some()
        && let (Some(session), Some(link)) = (&session, link)
    {
        prepare_fallback(state, session, link.clone(), settings.clone());
    }
    if settings.play.prepare_next_episode
        && !(ServedRange { start, remaining }).is_side_request()
        && let (Some(session), Some(link)) = (&session, link)
        && link.content_type == "series"
    {
        prepare_next_episode(state, session, link.clone(), settings.clone());
    }
    let body =
        infinidysk_webdav::idle_guarded_body(stream, session, state.vfs.sessions(), idle_timeout);
    state.counters.record(PlayOutcome::Streamed);
    Some((status, out, body).into_response())
}

/// Serves a request on a play token that already streams a release: a seek, a reconnect or
/// a probe goes straight to range parsing and the open, with the release the token
/// resolved to. It resolves no candidate, reads no mark, parses no NZB and leaves no
/// watchdog row, so the playback stays one click (#656). `None` hands the request to the
/// full resolution: there is no pin, or the pinned release proved unservable.
async fn serve_pinned(
    state: &Arc<Play>,
    token: &str,
    nzb_token: &str,
    settings: &PlayView,
    req: &DirectReq<'_>,
) -> Option<Response> {
    let pinned = state.pins.get(token, nzb_token)?;
    // A derived volume that did not hold sends the click back to a full inspection.
    if disproved(&pinned.meta) {
        state.pins.remove(token, nzb_token);
        return None;
    }
    // Switching `play.stream-mode` away from `direct` takes effect on a pinned token too.
    if settings.play.stream_mode() != "direct" {
        state.pins.remove(token, nzb_token);
        return None;
    }
    let budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
    let deadline = Instant::now() + budget;
    // A `HEAD` pinned the release without measuring it (#948). The first request that
    // reads it measures, so the stream opens healed and its length is the measured one.
    // The measurement is a no-op when the geometry is cached already.
    let nzb_bytes = (!req.head && pinned.measure_key.is_some())
        .then(|| cached_nzb_bytes(state, &pinned.nzb_url))
        .flatten();
    let measure_ct = nzb_bytes.is_some().then(|| budget_token(budget));
    let measure = match (&pinned.measure_key, &nzb_bytes, &measure_ct) {
        (Some(key), Some(bytes), Some(ct)) => Some(Measure {
            bytes,
            key: key.clone(),
            deadline,
            ct,
        }),
        _ => None,
    };
    let response = serve_resolved(state, &pinned, req, settings, measure, deadline).await;
    if let Some(ct) = &measure_ct {
        ct.cancel();
    }
    match response {
        Some(response) if response.status() != StatusCode::SERVICE_UNAVAILABLE => Some(response),
        // A short read in the middle of the file that failed says nothing about the
        // release: the player's side request (a subtitle hash reads the file's tail) gets
        // its own 503 and the stream keeps its pin (#940). A failed file start, filler or
        // a failed open drops it as before.
        Some(response) if failed_side_request(&response) => {
            debug!(
                url = %redact::credentials(&pinned.nzb_url),
                "play direct stream: a short read of the pinned release failed; keeping the pin"
            );
            Some(response)
        }
        _ => {
            state.pins.remove(token, nzb_token);
            debug!(
                url = %redact::credentials(&pinned.nzb_url),
                "play direct stream: the pinned release could not be served; resolving the click again"
            );
            None
        }
    }
}

/// Builds what mapping a player's position onto `next` needs, before the swap runs: the
/// seek index of `next` and of the release the token streams now. `None` when the swap
/// keeps the stream byte-continuous (same length), when `next` cannot be resumed
/// mid-file, when either file has no index or when it takes longer than the budget. The
/// swap itself never waits on more than the budget and never fails on this (#742).
pub(crate) async fn plan_resume(
    state: &Play,
    old: &DirectLink,
    next: &Resolved,
) -> Option<ResumePlan> {
    let pinned = state.pins.get(&old.profile_token, &old.nzb_token)?;
    // Both lengths are the effective ones, the same the response and the reader's swap
    // use: two releases of one claimed size can differ in their real length, and two of
    // different claims can be the same file (#946).
    let (old_size, next_size) = (pinned.effective_size(state), next.effective_size(state));
    if old_size == next_size {
        return None;
    }
    let build = async {
        let new = index_of(&state.vfs, next, next_size).await?;
        let (old_index, carried) = match &pinned.resume {
            Some(resume) => (Arc::clone(&resume.to), resume.from.clone()),
            None => (index_of(&state.vfs, &pinned, old_size).await?, Vec::new()),
        };
        Some(ResumePlan {
            old: old_index,
            new,
            old_etag: pinned.etag.clone(),
            carried,
        })
    };
    let plan = tokio::time::timeout(RESUME_BUDGET, build)
        .await
        .ok()
        .flatten();
    if plan.is_none() {
        debug!(
            url = %redact::credentials(&next.nzb_url),
            "failover swap: no seek index to map the position onto the new release"
        );
    }
    plan
}

/// The seek index of a release whose file is `size` bytes long (its effective size).
///
/// The file is read through [`Vfs::open_unstored`]: the posted-geometry cache, the key and the
/// gap handling of the playback, so an offset of the index is an offset of the bytes the
/// player is served, whatever the NZB claims (#947). `None` when the read had to fill a
/// missing segment with zeros: an index is never built on filler. The read starts no
/// playback session and no watch, and touches no pin.
async fn index_of(vfs: &Vfs, release: &Resolved, size: u64) -> Option<Arc<timeline::SeekIndex>> {
    let filled = Arc::new(AtomicBool::new(false));
    let observer: Report = {
        let filled = Arc::clone(&filled);
        Arc::new(move |_, _| filled.store(true, Ordering::Relaxed))
    };
    let mut reader = vfs
        .open_unstored(
            &release.meta,
            &release.name,
            release.geometry_key.as_deref(),
            Some(observer),
        )
        .ok()?;
    let index = timeline::build(&mut reader, size).await.ok()??;
    (!filled.load(Ordering::Relaxed)).then(|| Arc::new(index))
}

/// The runtime the container of a streamed file states, read as the file's playback reads
/// it; `None` when it states none or a segment of it is missing.
pub async fn container_duration(
    vfs: &Vfs,
    meta: &Arc<FileMeta>,
    name: &str,
    geometry_key: Option<&str>,
    size: u64,
) -> Option<u64> {
    let filled = Arc::new(AtomicBool::new(false));
    let observer: Report = {
        let filled = Arc::clone(&filled);
        Arc::new(move |_, _| filled.store(true, Ordering::Relaxed))
    };
    let mut reader = vfs
        .open_unstored(meta, name, geometry_key, Some(observer))
        .ok()?;
    let duration = timeline::duration_ms(&mut reader, size).await.ok()??;
    (!filled.load(Ordering::Relaxed)).then_some(duration)
}

/// Moves the pin of a play token onto the release a mid-stream failover swapped its stream
/// to, so the next seek serves what the player is reading now (#656, #660). A token that is
/// not pinned stays unpinned. With a `plan`, a player that reconnects with an offset of the
/// release it read before continues at the same time in this one (#742); `position` is the
/// byte its reader stood at.
pub(crate) fn follow_swap(
    state: &Play,
    link: &DirectLink,
    mut resolved: Resolved,
    plan: Option<ResumePlan>,
    position: Option<u64>,
) {
    resolved.resume = plan.map(|plan| {
        let mut from = plan.carried;
        // Only the newest predecessor knows where the reader stood.
        from.push(Arc::new(Predecessor {
            etag: plan.old_etag,
            index: plan.old,
            anchor: position,
            until: Instant::now() + RESUME_WINDOW,
            taken: AtomicBool::new(false),
        }));
        Arc::new(Resume { to: plan.new, from })
    });
    state
        .pins
        .replace(&link.profile_token, &link.nzb_token, resolved);
}

/// Whether the request's `If-Range` validator matches the entity this response would
/// serve. Without the header a client may always range; a mismatching one makes the
/// server ignore the Range and send the whole file (RFC 9110 §13.1.5).
fn if_range_holds(
    headers: &HeaderMap,
    etag: Option<&HeaderValue>,
    modified: Option<&HeaderValue>,
) -> bool {
    let Some(validator) = headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok()) else {
        return true;
    };
    let validator = validator.trim();
    if validator.starts_with('"') || validator.starts_with("W/") {
        return etag.is_some_and(|etag| etag.as_bytes() == validator.as_bytes());
    }
    // A client that sends the entity tag without its quotes asked for the same entity: RFC
    // 9110 makes the quoting mandatory, so this only widens what resumes (§526).
    if let Some(etag) = etag.and_then(|etag| etag.to_str().ok()) {
        let unquoted = etag.strip_prefix('"').and_then(|e| e.strip_suffix('"'));
        if unquoted.is_some_and(|etag| etag == validator) {
            return true;
        }
    }
    modified.is_some_and(|modified| modified.as_bytes() == validator.as_bytes())
}

/// RFC 5987 `attr-char`: what an `ext-value` may carry unescaped.
const ATTR_CHAR: &percent_encoding::AsciiSet = &percent_encoding::NON_ALPHANUMERIC
    .remove(b'!')
    .remove(b'#')
    .remove(b'$')
    .remove(b'&')
    .remove(b'+')
    .remove(b'-')
    .remove(b'.')
    .remove(b'^')
    .remove(b'_')
    .remove(b'`')
    .remove(b'|')
    .remove(b'~');

/// `Content-Disposition: inline` for the streamed release: its readable title with the
/// streamed member's extension, an ASCII name for clients without RFC 6266 support and
/// the UTF-8 name for the rest.
fn content_disposition(title: &str, member: &str) -> String {
    let mut name = search::sanitize_file_name(title);
    if let Some((_, extension)) = member.rsplit_once('.')
        && !extension.is_empty()
        && !name
            .to_lowercase()
            .ends_with(&format!(".{}", extension.to_lowercase()))
    {
        name.push('.');
        name.push_str(extension);
    }
    let ascii: String = name
        .chars()
        .map(|c| {
            if c.is_ascii_graphic() || c == ' ' {
                c
            } else {
                '_'
            }
        })
        .collect();
    let encoded = percent_encoding::utf8_percent_encode(&name, ATTR_CHAR);
    format!("inline; filename=\"{ascii}\"; filename*=UTF-8''{encoded}")
}

/// Total size the NZB declares for its segments (sum of per-segment `bytes`).
fn nzb_declared_bytes(doc: &nzb::Nzb) -> u64 {
    doc.files
        .iter()
        .flat_map(|f| &f.segments)
        .fold(0u64, |acc, s| acc.saturating_add(u64::from(s.bytes)))
}

/// The archive inspect cap for an NZB of `declared_bytes`: the configured base plus the
/// configured seconds per declared GB. The caller additionally bounds it by the remaining
/// play budget, so inspection never exceeds `min(cap, remaining budget)`.
fn archive_inspect_cap(settings: &PlayView, declared_bytes: u64) -> Duration {
    let base = u64::from(settings.play.archive_inspect_timeout_seconds());
    let per_gb = u64::from(settings.play.archive_inspect_timeout_seconds_per_gb());
    Duration::from_secs(base.saturating_add(per_gb.saturating_mul(declared_bytes / GB)))
}

fn lock_set(set: &Mutex<HashSet<String>>) -> std::sync::MutexGuard<'_, HashSet<String>> {
    set.lock().unwrap_or_else(PoisonError::into_inner)
}

/// The key an inspection is saved under: the NZB's articles and the password that opens
/// them, so a copy without the password stays locked. Never the URL, which can hold the
/// indexer's API key.
fn kept_inspection_key(doc: &nzb::Nzb, title: &str, stream_compressed: bool) -> String {
    let file_name = search::to_nzb_file_name(title);
    let password = archive_password(&file_name, doc);
    let segments = doc.files.iter().flat_map(|file| &file.segments);
    let ids = segments.map(|s| s.id.as_str()).chain(password);
    format!("{}|{stream_compressed}", nzb::content_hash_of(ids))
}

/// The archive password direct play opens encrypted headers and members with: the
/// `{{password}}` convention in the candidate's NZB file name wins, else the NZB's own
/// `<head><meta type="password">`. The same precedence the queue's import and inspection
/// paths use, so direct play opens what the queue path would import (#517).
fn archive_password<'a>(nzb_file_name: &'a str, doc: &'a nzb::Nzb) -> Option<&'a str> {
    infinidysk_queue::names::password(nzb_file_name).or_else(|| doc.meta("password").next())
}

/// What to stream for a candidate: a plain video file from the NZB, else the largest
/// video member of an archive set whose headers are inspected on the fly. Only stored
/// (uncompressed) archive members are streamable; compressed or encrypted ones make this
/// return `None`, so the caller queues the release instead.
#[expect(
    clippy::too_many_arguments,
    reason = "the play route's context: state, candidate, NZB, entry, settings, budget, token, workload"
)]
async fn pick_stream_meta(
    state: &Arc<Play>,
    pv: &PreVerifyResult,
    doc: &Arc<nzb::Nzb>,
    entry: &Entry,
    settings: &PlayView,
    deadline: Instant,
    total_ct: &CancellationToken,
    workload: Workload,
) -> Option<(Arc<FileMeta>, String)> {
    let episode =
        requested_episode(&state.search.service, &entry.r#type, &entry.id, total_ct).await;
    // A disc folder is played through its playlists, which only an inspection reads.
    let plain = pick_stream_file_for(doc, episode).filter(|_| !disc_release(doc));
    // A small video next to an archive is the packed release's sample, not the release, and
    // one tagged with another episode leaves the clicked one in the archive: inspect it.
    let in_archive = plain.is_some_and(|file| {
        packed_release(doc)
            && (small_part_of(file.bytes(), nzb_declared_bytes(doc))
                || episode.is_some_and(|e| names_another_episode(file.name(), e)))
    });
    if let Some(file) = plain.filter(|_| !in_archive) {
        let name = file.name().to_owned();
        debug!(
            url = %redact::credentials(&pv.candidate.nzb_url),
            file = %name,
            bytes = file.bytes(),
            "play direct stream: streaming plain video file from NZB"
        );
        return Some((Arc::new(nzb_file_meta(file)), name));
    }
    // An inspection that timed out or failed here before found nothing direct-play
    // can stream, and repeat clicks are common (players probing the URL, followers,
    // retries): a recent verdict skips the re-inspection and falls straight back to
    // the queue path (#385). The mark never reads as a dead candidate — the queue
    // path still plays the release.
    let inspection_key = format!("{}|{}", pv.candidate.nzb_url, settings.stream_compressed);
    // The same release by its articles, for what is remembered beyond its URL.
    let kept_key = kept_inspection_key(doc, &pv.candidate.title, settings.stream_compressed);
    if let Some(known) = state.inspections.get(&inspection_key) {
        if !known.iter().any(|(meta, _)| disproved(meta)) {
            debug!(
                url = %redact::credentials(&pv.candidate.nzb_url),
                videos = known.len(),
                "play direct stream: reusing the archive inspection of this release"
            );
            return choose_member(&known, episode);
        }
        // A reader found that a derived volume does not hold what was derived for it
        // (#1217): this time every volume is read.
        lock_set(&state.read_whole).insert(kept_key.clone());
        state.inspections.remove(&inspection_key);
    }
    // An inspection kept from before a restart.
    let ttl = Duration::from_secs(u64::from(settings.play.geometry_cache_ttl_seconds()));
    if let Some(known) = state.kept_inspection(&kept_key).await {
        state.inspections.put(&inspection_key, &known, ttl);
        return choose_member(&known, episode);
    }
    let neg_ttl = negative_ttl(settings);
    if state
        .ctx
        .preflight_is_uninspectable(&pv.candidate.nzb_url, neg_ttl)
    {
        debug!(
            url = %redact::credentials(&pv.candidate.nzb_url),
            ttl_s = neg_ttl.as_secs(),
            "play direct stream: archive inspection failed recently; skipping re-inspection, falling back to queue path"
        );
        return None;
    }
    let category = if entry.r#type.trim().is_empty() {
        settings.manual_category.clone()
    } else {
        entry.r#type.clone()
    };
    let declared_bytes = nzb_declared_bytes(doc);
    let remaining_budget = || deadline.saturating_duration_since(Instant::now());
    // The inspection reads gigabytes. It runs as a task of its own, so a player that gives
    // up first does not throw the work away: the result still lands in the inspection
    // cache and the click it retries with finds it (#911). A repeat click while it runs
    // joins it instead of starting the reads over.
    let rx = match state.flights.join(&inspection_key) {
        Join::Wait(rx) => {
            debug!(
                url = %redact::credentials(&pv.candidate.nzb_url),
                "play direct stream: joining the archive inspection already running for this release"
            );
            rx
        }
        Join::Run(flight) => {
            let rx = flight.watch();
            let job = Inspection {
                state: Arc::clone(state),
                url: pv.candidate.nzb_url.clone(),
                title: pv.candidate.title.clone(),
                category,
                doc: Arc::clone(doc),
                stream_compressed: settings.stream_compressed,
                key: inspection_key,
                kept_key,
                ttl,
                cap: archive_inspect_cap(settings, declared_bytes),
                declared_bytes,
                workload,
            };
            // A cold start of a packed release reads gigabytes before the first byte. Say so
            // once, so the log shows "cold start" instead of silence, and again when the
            // inspection ends, whatever became of the click that started it (#915).
            let url = redact::credentials(&job.url).to_string();
            info!(
                url = %url,
                declared_bytes,
                cap_s = job.cap.as_secs(),
                "play direct stream: inspecting the archive set of this release (cold start); \
                 it goes on in the background if the player gives up"
            );
            // A backup prepared in the background keeps nobody waiting.
            let cold_start = (workload == Workload::Stream).then(|| {
                state
                    .cold_starts
                    .begin(&job.title, "inspecting-archive", declared_bytes)
            });
            tokio::spawn(async move {
                let _cold_start = cold_start;
                let started = Instant::now();
                let found = run_inspection(job).await;
                info!(
                    url = %url,
                    found = found.is_some(),
                    elapsed_ms = u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                    "play direct stream: archive inspection finished"
                );
                flight.finish(found);
            });
            rx
        }
    };
    // Bounded by the remaining play budget, so the queue fallback still fits after an
    // inspection that is not done in time.
    let waited = tokio::select! {
        () = total_ct.cancelled() => None,
        res = tokio::time::timeout(remaining_budget(), await_found(rx)) => res.ok(),
    };
    let Some(found) = waited else {
        info!(
            url = %redact::credentials(&pv.candidate.nzb_url),
            remaining_budget_s = remaining_budget().as_secs(),
            declared_bytes,
            "play direct stream: archive inspection is still running at the end of the play budget; falling back to queue path, the inspection goes on for the next click"
        );
        return None;
    };
    choose_member(&found?, episode)
}

/// What the inspection task needs, owned: it outlives the request that started it.
struct Inspection {
    state: Arc<Play>,
    url: String,
    title: String,
    category: String,
    doc: Arc<nzb::Nzb>,
    stream_compressed: bool,
    key: String,
    /// The key the result is saved under, to outlive a restart.
    kept_key: String,
    ttl: Duration,
    cap: Duration,
    declared_bytes: u64,
    /// [`Workload::Health`] for a backup nobody waits for yet.
    workload: Workload,
}

/// Inspects the archive set of a release and keeps the stream it found in the inspection
/// cache. Bounded by `cap` only, not by the click that started it. A release with nothing
/// direct play can stream is marked, so the next click goes straight to the queue path.
async fn run_inspection(job: Inspection) -> Found {
    let Inspection {
        state,
        url,
        title,
        category,
        doc,
        stream_compressed,
        key,
        kept_key,
        ttl,
        cap,
        declared_bytes,
        workload,
    } = job;
    // No existence sampling: the stream zero-fills missing articles, as WebDAV does.
    // An inspection a play request waits for runs as stream work, not queue work.
    let rules = qimport::Rules {
        check_percent: 0,
        stream_compressed,
        workload,
        // Read the first volumes of a long set only, unless that already proved wrong.
        derive_volumes: !lock_set(&state.read_whole).contains(&kept_key),
        ..Default::default()
    };
    let nzb_file_name = search::to_nzb_file_name(&title);
    let password = archive_password(&nzb_file_name, &doc);
    // The wait for a place is not part of the cap: the cap bounds the reads.
    let _place = state.inspection_slots.acquire().await.ok();
    let progress = Arc::new(qimport::Progress::default());
    let imported = tokio::time::timeout(
        cap,
        qimport::import(
            state.vfs.client(),
            &doc,
            &title,
            &category,
            &rules,
            password,
            Arc::clone(&progress),
            None,
            None,
            false,
            &[],
            std::collections::HashMap::new(),
        ),
    )
    .await;
    // What the inspection read, whatever became of it: a cold start of a packed release
    // that reads gigabytes shows here which volumes took the whole-volume path and why (#957).
    let reads = progress.reads();
    info!(
        url = %redact::credentials(&url),
        declared_bytes,
        bodies = reads.bodies,
        bytes_read = reads.bytes,
        quick_volumes = reads.quick_volumes,
        measured_repeated_article = reads.measured_repeated,
        measured_last_article_mismatch = reads.measured_tail,
        measured_size_unchecked = reads.measured_geometry,
        "play direct stream: archive inspection read"
    );
    let outputs = match imported {
        Err(_) => {
            info!(
                url = %redact::credentials(&url),
                timeout_s = cap.as_secs(),
                declared_bytes,
                "play direct stream: archive inspection timed out; falling back to queue path"
            );
            // Behind running streams an inspection may time out for want of a
            // connection, which says nothing about the release.
            if workload == Workload::Stream {
                state.ctx.preflight_mark_uninspectable(&url);
            }
            return None;
        }
        Ok(Err(e)) => {
            info!(
                url = %redact::credentials(&url),
                error = %e,
                timeout_s = cap.as_secs(),
                declared_bytes,
                "play direct stream: archive inspection failed; falling back to queue path"
            );
            state.ctx.preflight_mark_uninspectable(&url);
            return None;
        }
        Ok(Ok(qimport::Imported::Files { outputs, .. })) => outputs,
        // The NZB holds another NZB, not a release; the queue path follows it.
        Ok(Ok(qimport::Imported::Nzb(_))) => {
            debug!(
                url = %redact::credentials(&url),
                "play direct stream: NZB holds another NZB; falling back to queue path"
            );
            state.ctx.preflight_mark_uninspectable(&url);
            return None;
        }
    };
    let mut members: Vec<Member> = outputs
        .iter()
        .filter(|o| o.path.last().is_some_and(|n| is_video_file(n)))
        .filter_map(|o| Some((Arc::new(o.meta.clone()), o.path.last()?.clone())))
        .collect();
    if members.is_empty() {
        debug!(
            url = %redact::credentials(&url),
            outputs = %outputs.len(),
            "play direct stream: no video member after archive inspection; falling back to queue path"
        );
        state.ctx.preflight_mark_uninspectable(&url);
        return None;
    }
    // A video posted beside the archive can be the release (the archive held extras) or
    // another episode of it, so it competes with the members.
    // The clips of a disc that was collapsed were already judged by its playlists. A disc
    // left as it was keeps them as candidates.
    let disc = disc_release(&doc)
        && !outputs
            .iter()
            .any(|o| o.path.last().is_some_and(|n| ends_in(n, "mpls")));
    members.extend(
        plain_videos(&doc)
            .filter(|file| !(disc && ends_in(file.name(), "m2ts")))
            .map(|file| (Arc::new(nzb_file_meta(file)), file.name().to_owned())),
    );
    debug!(
        url = %redact::credentials(&url),
        videos = members.len(),
        "play direct stream: streaming from the inspected archive set"
    );
    let members: Members = Arc::new(members);
    state.inspections.put(&key, &members, ttl);
    // Written behind: the clicks waiting for this inspection do not wait for the database.
    if let Some(value) = encode_members(&members) {
        let state = Arc::clone(&state);
        tokio::spawn(async move {
            state
                .keep(KeptKind::Inspection, &kept_key, &value, ttl)
                .await;
        });
    }
    Some(members)
}

/// The content hash of the segments a streamed archive member reads: the ids covering
/// its volumes, whose posted placement determines the member's (#384).
fn archive_geometry_key(meta: &FileMeta) -> String {
    nzb::content_hash_of(
        meta.segment_lists()
            .iter()
            .flat_map(|list| list.items.iter().map(|s| s.id.as_str())),
    )
}

/// A posted file whole; its layout comes from the NZB segment list.
fn nzb_file_meta(file: &nzb::File) -> FileMeta {
    FileMeta::Nzb(NzbFile {
        segments: Segments {
            items: file
                .segments
                .iter()
                .map(|s| Segment {
                    id: s.id.clone(),
                    size: s.bytes,
                    fallbacks: Vec::new(),
                })
                .collect(),
            // NZB `bytes` attributes are approximate; the reader checks yEnc headers.
            sizes_trusted: false,
            missing: Vec::new(),
            corrupt: Vec::new(),
        },
        proof: None,
    })
}

/// The episode a series click asks for.
type Episode = Wanted;

/// The episode of a series content id, if it names one.
async fn requested_episode(
    search: &infinidysk_profiles::SearchService,
    r#type: &str,
    id: &str,
    ct: &CancellationToken,
) -> Option<Episode> {
    if r#type != "series" {
        return None;
    }
    search.wanted(id, ct).await
}

/// Whether the episode tag of a file name covers `episode`.
fn names_episode(name: &str, episode: Episode) -> bool {
    use infinidysk_profiles::filename::{Verdict, judge};
    judge(name, &episode) == Verdict::Match
}

/// Whether a file name is numbered, and with another episode than `episode`.
fn names_another_episode(name: &str, episode: Episode) -> bool {
    use infinidysk_profiles::filename::{Verdict, judge, parse_episode};
    match judge(name, &episode) {
        Verdict::Match => false,
        Verdict::Mismatch => true,
        // A pack's tag without an episode still names no wanted one.
        Verdict::Unknown => parse_episode(Some(name)).is_some(),
    }
}

/// The index of the video direct play streams out of `videos` (name and size): the
/// requested episode when a file names it, else the largest; a sample or decoy only when
/// there is nothing else. `None` when several videos are numbered and none is the episode. The library's [`select_best_video`] chooses the same way.
fn choose_video(videos: &[(&str, u64)], episode: Option<Episode>) -> Option<usize> {
    let largest = videos.iter().map(|(_, size)| *size).max()?;
    let mut pool: Vec<usize> = (0..videos.len())
        .filter(|&i| {
            let (name, size) = videos[i];
            !is_probably_decoy(name) && !is_sample_file(name, size, largest)
        })
        .collect();
    if pool.is_empty() {
        pool = (0..videos.len()).collect();
    }
    let biggest_of = |wanted: &dyn Fn(usize) -> bool| {
        pool.iter()
            .copied()
            .filter(|&i| wanted(i))
            .max_by_key(|&i| videos[i].1)
    };
    if let Some(episode) = episode {
        if let Some(named) = biggest_of(&|i| names_episode(videos[i].0, episode)) {
            return Some(named);
        }
        // Several videos numbered, none of them the one asked for: it is not in here.
        let numbered = |&i: &usize| infinidysk_profiles::filename::carries_number(videos[i].0);
        if videos.len() > 1 && pool.iter().any(numbered) {
            return None;
        }
    }
    biggest_of(&|_| true)
}

/// The video of an inspected release a click for `episode` streams.
fn choose_member(members: &[Member], episode: Option<Episode>) -> Option<Member> {
    let videos: Vec<(&str, u64)> = members
        .iter()
        .map(|(meta, name)| (name.as_str(), meta.size()))
        .collect();
    choose_video(&videos, episode).map(|i| members[i].clone())
}

/// Whether the NZB posts the playlists of a Blu-ray folder as files.
fn disc_release(doc: &nzb::Nzb) -> bool {
    doc.files.iter().any(|f| ends_in(f.name(), "mpls"))
}

fn ends_in(name: &str, extension: &str) -> bool {
    name.rsplit_once('.')
        .is_some_and(|(_, e)| e.eq_ignore_ascii_case(extension))
}

/// The video-named files of an NZB that can stream as they are: PAR2 sets left out.
fn plain_videos(doc: &nzb::Nzb) -> impl Iterator<Item = &nzb::File> {
    doc.files
        .iter()
        .filter(|f| !f.segments.is_empty() && !is_par2_file(f) && is_video_file(f.name()))
}

/// The file to stream from an NZB when no episode is asked for: the largest video-named
/// file, skipping PAR2 sets and a sample of a bigger video in the same NZB. `None` when
/// there is none, so archive-packed releases go to archive inspection. A release that holds
/// nothing but a sample still plays it: the queue path would deliver the same file.
pub fn pick_stream_file(doc: &nzb::Nzb) -> Option<&nzb::File> {
    pick_stream_file_for(doc, None)
}

/// [`pick_stream_file`] for a click on `episode`: a season pack streams that episode.
fn pick_stream_file_for(doc: &nzb::Nzb, episode: Option<Episode>) -> Option<&nzb::File> {
    let files: Vec<&nzb::File> = plain_videos(doc).collect();
    let videos: Vec<(&str, u64)> = files.iter().map(|f| (f.name(), f.bytes())).collect();
    choose_video(&videos, episode).map(|i| files[i])
}

/// Whether an NZB carries an archive set (RAR, 7z, zip or a raw split), so the release's
/// video may be packed rather than posted as a file of its own.
fn packed_release(doc: &nzb::Nzb) -> bool {
    doc.files.iter().any(|f| {
        !matches!(
            infinidysk_queue::names::classify(f.name()),
            infinidysk_queue::names::Kind::Plain | infinidysk_queue::names::Kind::Par2
        )
    })
}

/// An NZB as an indexer delivered it, plain or compressed.
/// How many dead posts are remembered.
const DEAD_POSTS: usize = 256;

/// One value for the set of articles an NZB names, whatever indexer wrote it.
fn post_fingerprint(bytes: &[u8]) -> Option<u64> {
    let doc = parse_nzb(bytes)?;
    let mut ids: Vec<&str> = doc
        .files
        .iter()
        .flat_map(|f| f.segments.iter().map(|s| s.id.as_str()))
        .collect();
    if ids.is_empty() {
        return None;
    }
    ids.sort_unstable();
    ids.dedup();
    let mut hasher = DefaultHasher::new();
    ids.hash(&mut hasher);
    Some(hasher.finish())
}

impl Play {
    /// Records that no provider could serve the articles `bytes` names.
    fn remember_dead_post(&self, bytes: &[u8]) {
        let Some(post) = post_fingerprint(bytes) else {
            return;
        };
        let mut posts = self
            .dead_posts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        posts.retain(|(p, _)| *p != post);
        posts.push_back((post, Instant::now()));
        if posts.len() > DEAD_POSTS {
            posts.pop_front();
        }
    }

    fn is_dead_post(&self, bytes: &[u8], ttl: Duration) -> bool {
        let posts = self
            .dead_posts
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        !posts.is_empty()
            && post_fingerprint(bytes)
                .is_some_and(|post| posts.iter().any(|(p, at)| *p == post && at.elapsed() < ttl))
    }
}

fn parse_nzb(bytes: &[u8]) -> Option<nzb::Nzb> {
    let xml = nzb::decompress(bytes).ok()?;
    nzb::parse(&xml).ok()
}

/// Whether `size` is at most a fifth of `declared`: the ratio the library treats as a
/// sample next to the release (`is_sample_file`), here for a packed release whose only
/// video file is the sample the packer left outside the archive.
fn small_part_of(size: u64, declared: u64) -> bool {
    size > 0 && declared > 0 && size.saturating_mul(5) < declared
}

/// The plain video file a release streams, as the geometry measurement and the
/// `OpenSubtitles` hash see it (#942): `None` for a packed release, whose streamed file is
/// an archive member, and for an NZB without a streamable video.
pub struct PlainStreamFile {
    pub meta: Arc<FileMeta>,
    pub name: String,
    /// The file's content hash, the key of the geometry cache.
    pub key: String,
}

pub fn plain_stream_file(nzb_bytes: &[u8]) -> Option<PlainStreamFile> {
    let doc = parse_nzb(nzb_bytes)?;
    if packed_release(&doc) {
        return None;
    }
    let file = pick_stream_file(&doc)?;
    Some(PlainStreamFile {
        meta: Arc::new(nzb_file_meta(file)),
        name: file.name().to_owned(),
        key: file.content_hash(),
    })
}

/// The streamed video file of a cached NZB: where it sits, what it is called, and whether
/// the release carries PAR2 recovery blocks (#314, #315).
struct NzbStreamDetails {
    file_index: u32,
    file_name: String,
    par2: bool,
    /// The streamed plain video file's size as the NZB lists it (its articles' bytes, with
    /// the encoding overhead), its content hash (the geometry cache's key) and its segment
    /// count. `None` for a packed release: the file the play URL streams is then an
    /// archive's member and not the plain file picked here (#941).
    file: Option<NzbFileSize>,
}

/// The size facts of the picked file, for [`stream_video_size`] (#941).
struct NzbFileSize {
    nzb_bytes: u64,
    content_hash: String,
    segments: usize,
}

/// The `videoSize` of a stream entry: the size of the file the play URL streams, which a
/// client uses as that file's size (the `OpenSubtitles` hash, size filters), not the size of
/// the release. In order: the length a provider quorum measured (when it is for this
/// file's run of segments), else the picked file's NZB bytes (above the real size by the
/// encoding overhead, but far closer than the release with its PAR2 files and samples),
/// else the release size `release_size` itself. With a measured size, the `OpenSubtitles` hash
/// computed for it comes along when the cache has one (#942). No provider is asked: only
/// caches (#941).
fn stream_video_size(
    state: &Play,
    details: Option<&NzbStreamDetails>,
    nzb_url: &str,
    release_size: i64,
    episode: Option<Episode>,
) -> (i64, Option<String>) {
    let Some(file) = details.and_then(|d| d.file.as_ref()) else {
        return (
            inspected_member_size(state, nzb_url, episode).unwrap_or_else(|| release_size.max(0)),
            None,
        );
    };
    let measured = state
        .vfs
        .geometry()
        .get(&file.content_hash)
        .filter(|healed| healed.segments == file.segments && healed.file_size > 0)
        .map(|healed| healed.file_size);
    // A hash goes out only with the measured size it was computed over, never with the
    // NZB's claim: the hash of a size the file does not have matches nothing (#942).
    let hash = measured.and_then(|size| state.vfs.subtitle_hashes().get(&file.content_hash, size));
    let size =
        i64::try_from(measured.unwrap_or(file.nzb_bytes)).unwrap_or_else(|_| release_size.max(0));
    (size, hash)
}

/// The size of the stored archive member a packed release streams, when an earlier click
/// inspected the archive and the inspection is still held: the member's exact length from
/// the archive headers, far closer to the file than the release with its volumes' overhead
/// and PAR2 files (#941). No provider is asked. The inspection is keyed by the
/// `stream_compressed` setting too; either mode's member has the same streamed length.
fn inspected_member_size(state: &Play, nzb_url: &str, episode: Option<Episode>) -> Option<i64> {
    [true, false].into_iter().find_map(|compressed| {
        let known = state.inspections.get(&format!("{nzb_url}|{compressed}"))?;
        let (meta, _) = choose_member(&known, episode)?;
        i64::try_from(meta.size()).ok().filter(|size| *size > 0)
    })
}

/// The details above from a cached NZB; `None` when the NZB does not parse or has no
/// streamable video file.
fn nzb_stream_details(nzb_bytes: &[u8], episode: Option<Episode>) -> Option<NzbStreamDetails> {
    let doc = parse_nzb(nzb_bytes)?;
    let picked = pick_stream_file_for(&doc, episode)?;
    let idx = doc.files.iter().position(|f| std::ptr::eq(f, picked))?;
    Some(NzbStreamDetails {
        file_index: u32::try_from(idx).ok()?,
        file_name: picked.name().to_owned(),
        par2: doc.files.iter().any(is_par2_file),
        file: (!packed_release(&doc)).then(|| NzbFileSize {
            nzb_bytes: picked.bytes(),
            content_hash: picked.content_hash(),
            segments: picked.segments.len(),
        }),
    })
}

/// The resolution tier of a release title as clients' quality heuristics expect it
/// (`2160p`, `1080p`, `720p`, `576p`, `480p`). It comes from the same parse as [`quality_label`], so
/// the stream `name` and its description never disagree.
fn resolution_tier(title: &str) -> Option<&'static str> {
    match quality::parse(Some(title)).resolution {
        quality::RESOLUTION_4320 => Some("4320p"),
        quality::RESOLUTION_2160 => Some("2160p"),
        quality::RESOLUTION_1080 => Some("1080p"),
        quality::RESOLUTION_720 => Some("720p"),
        // The parser's SD bucket holds 576p, 480p and a bare `SD`; name the one the title
        // states and leave a bare `SD` without a tier rather than claim 480p.
        quality::RESOLUTION_SD => {
            let title = title.to_ascii_lowercase();
            if title.contains("576p") {
                Some("576p")
            } else if title.contains("480p") {
                Some("480p")
            } else {
                None
            }
        }
        _ => None,
    }
}

/// `[NZB] <indexer>`, plus ` · <tier>` when the release title names a resolution (#762).
fn stream_name(indexer: &str, title: &str) -> String {
    match resolution_tier(title) {
        Some(tier) => format!("[NZB] {indexer} · {tier}"),
        None => format!("[NZB] {indexer}"),
    }
}

/// Short quality label parsed from the release name (#314), e.g. `1080p WEB-DL`.
pub(crate) fn quality_label(title: &str) -> Option<String> {
    let q = quality::parse(Some(title));
    let resolution = match q.resolution {
        quality::RESOLUTION_4320 => Some("8K"),
        quality::RESOLUTION_2160 => Some("4K"),
        quality::RESOLUTION_1080 => Some("1080p"),
        quality::RESOLUTION_720 => Some("720p"),
        quality::RESOLUTION_SD => Some("SD"),
        _ => None,
    };
    let source = match q.source {
        quality::SOURCE_REMUX => Some("REMUX"),
        quality::SOURCE_BLURAY => Some("Blu-ray"),
        quality::SOURCE_WEB_DL => Some("WEB-DL"),
        quality::SOURCE_WEB_RIP => Some("WEBRip"),
        quality::SOURCE_HDTV => Some("HDTV"),
        quality::SOURCE_DVD => Some("DVD"),
        _ => None,
    };
    match (resolution, source) {
        (Some(r), Some(s)) => Some(format!("{r} {s}")),
        (Some(r), None) => Some(r.to_owned()),
        (None, Some(s)) => Some(s.to_owned()),
        (None, None) => None,
    }
}

/// v1 `PlaybackFastVerifier.IsPar2`.
fn is_par2_file(f: &nzb::File) -> bool {
    f.name().to_ascii_lowercase().ends_with(".par2")
        || f.subject.to_ascii_lowercase().contains(".par2")
}

/// v1 `ResolveExistingOrErrorAsync` (without the variant fallback, which is not ported).
async fn resolve_existing_or_error(
    state: &Arc<Play>,
    entry: &Entry,
    settings: &PlayView,
    prefix: &str,
    status: StatusCode,
    message: &str,
    retry_after: u32,
) -> Response {
    if let Some(redirect) = try_resolve_existing(state, entry, settings, prefix).await {
        return redirect;
    }
    let mut response = (status, message.to_owned()).into_response();
    if let Ok(value) = HeaderValue::from_str(&retry_after.to_string()) {
        response.headers_mut().insert(header::RETRY_AFTER, value);
    }
    response
}

/// v1 `BuildRedirectForHistoryItemAsync`: pick the best video file of a completed download and
/// redirect to its `/view` URL.
async fn build_redirect_for_history(
    state: &Arc<Play>,
    history_id: JobId,
    entry: Option<&Entry>,
    settings: &PlayView,
    prefix: &str,
) -> Option<Response> {
    let best = best_video_of_history(state, history_id, entry).await?;
    let ext = best
        .name
        .rsplit('.')
        .next()
        .map_or_default(str::to_lowercase);
    Some(redirect_response(&best, &ext, prefix, settings))
}

/// The best video file of a completed download, as [`build_redirect_for_history`] picks it.
async fn best_video_of_history(
    state: &Arc<Play>,
    history_id: JobId,
    entry: Option<&Entry>,
) -> Option<Item> {
    let items = state.db.history_file_items(history_id).await.ok()?;
    let videos: Vec<&Item> = items.iter().filter(|i| is_video_file(&i.name)).collect();
    if videos.is_empty() {
        return None;
    }
    let episode = match entry {
        Some(e) => {
            let ct = CancellationToken::new();
            requested_episode(&state.search.service, &e.r#type, &e.id, &ct).await
        }
        None => None,
    };
    let primary_title = entry.map(|e| e.primary().title.as_str());
    select_best_video(&videos, episode, primary_title).cloned()
}

/// The fallback candidates of `entry` a mid-stream swap may still try, best first: not the
/// release the stream reads now, not one this stream tried before and not one a mark
/// excludes.
async fn fallback_candidates(
    state: &Arc<Play>,
    entry: &Entry,
    current_nzb_url: &str,
    tried: &HashSet<String>,
    settings: &PlayView,
) -> Vec<Candidate> {
    let play = &settings.play;
    let preferred_order =
        state
            .search
            .preferred_order
            .get_order(&entry.profile_token, &entry.r#type, &entry.id);
    let profile = state.search.service.get_profile(&entry.profile_token).await;
    let preferred_audio = audio::normalize_preferred(
        profile
            .as_ref()
            .and_then(|p| p.preferred_audio_languages.as_deref()),
    );
    let (quality_sort, rules) = profile.map_or_default(|p| (p.quality_sort, p.rules));
    let fallback_queue = build_fallback_queue(
        entry,
        preferred_order.as_deref(),
        play.prefer_subtitles,
        &preferred_audio,
        quality_sort,
        &rules,
    );
    let neg_ttl = negative_ttl(settings);
    let stall_ttl = stall_ttl(settings);
    let abandoned = |c: &Candidate| {
        play.abandon_marking_enabled && state.ctx.preflight_is_abandoned(&c.nzb_url, stall_ttl)
    };
    let usable = |c: &Candidate| {
        c.nzb_url != current_nzb_url
            && !tried.contains(&c.nzb_url)
            && !state.ctx.preflight_is_failed(&c.nzb_url, neg_ttl)
            && !warden_lists_dead(state, c)
            && !state.ctx.preflight_is_stalled(&c.nzb_url, stall_ttl)
            && !state
                .ctx
                .preflight_is_file_name_broken(&search::to_nzb_file_name(&c.title), neg_ttl)
    };
    // An abandonment mark only excludes a candidate while an unmarked one is left (#646).
    let unmarked_left = fallback_queue.iter().any(|c| usable(c) && !abandoned(c));
    let usable_queue: Vec<Candidate> = fallback_queue
        .into_iter()
        .filter(|c| usable(c) && !(unmarked_left && abandoned(c)))
        .collect();
    let current_size = entry
        .candidates
        .iter()
        .find(|c| c.nzb_url == current_nzb_url)
        .map_or(0, |c| c.size);
    prefer_byte_compatible(usable_queue, current_size)
}

/// A candidate of the same size as the release a stream reads now (within
/// [`SAME_SIZE_PERMILLE`]) can take the open reader over byte for byte: the swap keeps the
/// response and the reader's offset, and the player plays on at the same scene. Any other
/// encode ends the response, and the player returns to a new one. So the compatible
/// candidates go first, each group in its own order; nothing is dropped (#742).
fn prefer_byte_compatible(queue: Vec<Candidate>, current_size: i64) -> Vec<Candidate> {
    if current_size <= 0 {
        return queue;
    }
    let tolerance = current_size / 1000 * SAME_SIZE_PERMILLE;
    let (same, other): (Vec<_>, Vec<_>) = queue
        .into_iter()
        .partition(|c| c.size > 0 && (c.size - current_size).abs() <= tolerance);
    same.into_iter().chain(other).collect()
}

/// How far the size of an indexer's report may differ from the running release's for the
/// two to count as one file, in permille.
const SAME_SIZE_PERMILLE: i64 = 5;

/// The job file names of the releases a stream has read: the current one and those tried.
fn used_release_names(
    entry: &Entry,
    current_nzb_url: &str,
    tried: &HashSet<String>,
) -> HashSet<String> {
    entry
        .candidates
        .iter()
        .filter(|c| c.nzb_url == current_nzb_url || tried.contains(&c.nzb_url))
        .map(|c| search::to_nzb_file_name(&c.title))
        .collect()
}

/// Commits the first not-yet-tried, not negative-marked fallback candidate of `entry`
/// after `current_nzb_url` and returns its job, best video item and the candidate itself
/// (so the failover can chain `tried` to it, #382). Used by the mid-stream release
/// failover (#61) of a library stream; the response redirect is discarded.
pub(crate) async fn commit_fallback(
    state: &Arc<Play>,
    entry: &Entry,
    current_nzb_url: &str,
    tried: &HashSet<String>,
    settings: &PlayView,
    deadline: Instant,
    ct: &CancellationToken,
) -> Option<(JobId, Item, Candidate)> {
    let play = &settings.play;
    // `commit` reuses a job by its file name, so a candidate named like a release this
    // stream already read would swap back to that release.
    let read = used_release_names(entry, current_nzb_url, tried);
    for c in fallback_candidates(state, entry, current_nzb_url, tried, settings).await {
        if read.contains(&search::to_nzb_file_name(&c.title)) {
            continue;
        }
        let pv = pre_verify(
            state,
            &c,
            play.verify_mode(),
            play.verify_sample_count(),
            play.prefer_subtitles,
            settings,
            ct,
        )
        .await;
        if pv.verdict != Verdict::Available || pv.nzb_bytes.is_none() {
            continue;
        }
        // A library swap goes on to the next candidate when this one is too slow.
        let (_response, reason, new_nzo) =
            commit(state, &pv, entry, settings, "", deadline, ct, true).await;
        if reason == CommitReason::Completed
            && let Some(nzo) = new_nzo
            && let Some(item) = best_video_of_history(state, nzo, Some(entry)).await
        {
            return Some((nzo, item, c.clone()));
        }
    }
    None
}

/// The fallback of a stalled direct stream: the first not-yet-tried candidate that verifies
/// and has a streamable file, resolved the way `stream_direct` resolves it. Nothing is
/// queued: the failover hands the open reader this release's file meta, so the swap shows
/// up nowhere in the library and waits for no import (#660). `link` is the stream's own
/// click and play token; the result carries the link of the new release.
pub(crate) async fn resolve_fallback(
    state: &Arc<Play>,
    entry: &Entry,
    link: &DirectLink,
    tried: &HashSet<String>,
    settings: &PlayView,
    deadline: Instant,
    ct: &CancellationToken,
) -> Option<(Resolved, Candidate)> {
    let candidates = fallback_candidates(state, entry, &link.nzb_url, tried, settings).await;
    let click = Fallback {
        state,
        entry,
        link,
        settings,
        deadline,
        ct,
        workload: Workload::Stream,
    };
    // Two at a time, so an unusable release does not delay the one ranked after it.
    for pair in candidates.chunks(2) {
        let [first, rest @ ..] = pair else {
            continue;
        };
        // The second is checked alongside, as a task, so a download it started is
        // finished and counted even when the first passes. A first whose NZB is here
        // already, as a prepared backup's is, needs no company.
        let second = rest
            .first()
            .filter(|_| cached_nzb_bytes(state, &first.nzb_url).is_none())
            .map(|c| tokio::spawn(verify_candidate(state, c, settings, ct)));
        let pv = verify_candidate(state, first, settings, ct).await;
        if let Some(resolved) = click.resolve(&pv).await {
            return Some((resolved, first.clone()));
        }
        if let Some(c) = rest.first() {
            let pv = match second {
                Some(task) => task.await.ok(),
                None => Some(verify_candidate(state, c, settings, ct).await),
            };
            if let Some(pv) = pv
                && let Some(resolved) = click.resolve(&pv).await
            {
                return Some((resolved, c.clone()));
            }
        }
    }
    None
}

/// [`pre_verify`] of a fallback candidate, owned, so it can run as its own task.
fn verify_candidate(
    state: &Arc<Play>,
    c: &Candidate,
    settings: &PlayView,
    ct: &CancellationToken,
) -> impl Future<Output = PreVerifyResult> + Send + use<> {
    let (state, c, settings, ct) = (Arc::clone(state), c.clone(), settings.clone(), ct.clone());
    async move {
        let play = &settings.play;
        pre_verify(
            &state,
            &c,
            play.verify_mode(),
            play.verify_sample_count(),
            play.prefer_subtitles,
            &settings,
            &ct,
        )
        .await
    }
}

/// What resolving a verified fallback candidate needs.
struct Fallback<'a> {
    state: &'a Arc<Play>,
    entry: &'a Entry,
    link: &'a DirectLink,
    settings: &'a PlayView,
    deadline: Instant,
    ct: &'a CancellationToken,
    workload: Workload,
}

impl Fallback<'_> {
    /// The release a swap can take, when `pv` verified and holds a streamable file.
    async fn resolve(&self, pv: &PreVerifyResult) -> Option<Resolved> {
        if pv.verdict != Verdict::Available || pv.nzb_bytes.is_none() {
            return None;
        }
        let resolved = resolve_stream(
            self.state,
            pv,
            &self.link.nzb_token,
            self.entry,
            self.settings,
            self.deadline,
            self.ct,
            &self.link.click_id,
            self.workload,
        )
        .await?;
        // The swap compares the new release's length with the old one's, so the new
        // one is measured first, the way the first response measured the old one:
        // both sides then speak of the same kind of length (#946).
        if let (Some(key), Some(bytes)) = (&resolved.measure_key, pv.nzb_bytes.as_deref()) {
            self.state
                .measure_geometry_before_open(bytes, key.clone(), self.deadline, self.ct)
                .await;
        }
        Some(resolved)
    }
}

/// Resolves the release a stream of `link` would fail over to, some time after it
/// started and while it is still open: its NZB, verdict, archive inspection and geometry
/// land in the caches a swap reads, so a later stall does not wait for them. Nothing is
/// pinned to the play token. Once per click, and only while providers are free.
fn prepare_fallback(
    state: &Arc<Play>,
    session: &Arc<Session>,
    link: DirectLink,
    settings: PlayView,
) {
    let state = Arc::clone(state);
    let session = Arc::downgrade(session);
    let after = Duration::from_millis(state.prepare_after_ms.load(Ordering::Relaxed));
    tokio::spawn(async move {
        tokio::time::sleep(after).await;
        let open = session
            .upgrade()
            .is_some_and(|session| session.closed_at().is_none());
        if !open
            || state.vfs.client().free_permits() == Some(0)
            || state.inspection_slots.available_permits() == 0
        {
            return;
        }
        {
            let mut prepared = state
                .prepared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if prepared.contains(&link.click_id) {
                return;
            }
            prepared.push_back(link.click_id.clone());
            if prepared.len() > PREPARED_CLICKS {
                prepared.pop_front();
            }
        }
        let cache = state.search.service.cache();
        let Some(entry) = cache.get_exact(
            &link.nzb_token,
            &link.profile_token,
            &link.content_group_key,
        ) else {
            return;
        };
        let budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
        let ct = budget_token(budget);
        let tried = HashSet::new();
        let candidates =
            fallback_candidates(&state, &entry, &link.nzb_url, &tried, &settings).await;
        if let Some(c) = candidates.first() {
            let pv = verify_candidate(&state, c, &settings, &ct).await;
            let backup = Fallback {
                state: &state,
                entry: &entry,
                link: &link,
                settings: &settings,
                deadline: Instant::now() + budget,
                ct: &ct,
                // Behind every running stream.
                workload: Workload::Health,
            };
            if backup.resolve(&pv).await.is_some() {
                debug!(
                    url = %redact::credentials(&c.nzb_url),
                    "play direct stream: the backup of this stream is prepared"
                );
            }
        }
        ct.cancel();
    });
}

/// The share of an episode that has to have been read before the next one is prepared.
// ponytail (#353): a fixed share, no setting; a player buffers ahead, so playback is a bit behind.
const NEXT_EPISODE_AT_PERCENT: u64 = 70;
/// How long a prepared stream list stays answerable.
const NEXT_EPISODE_HELD: Duration = Duration::from_mins(45);

/// The content ids the episode after `id` may have: the next number of the season, then
/// the first of the next one. Anime ids number episodes without seasons.
fn next_episode_ids(id: &str) -> Vec<String> {
    let mut parts: Vec<&str> = id.split(':').collect();
    let Some(Ok(episode)) = parts.pop().map(str::parse::<u32>) else {
        return Vec::new();
    };
    let next = episode.saturating_add(1);
    if matches!(parts.as_slice(), [_] | ["kitsu" | "mal" | "anilist", _]) {
        return vec![format!("{}:{next}", parts.join(":"))];
    }
    let Some(Ok(season)) = parts.pop().map(str::parse::<u32>) else {
        return Vec::new();
    };
    let head = parts.join(":");
    vec![
        format!("{head}:{season}:{next}"),
        format!("{head}:{}:1", season.saturating_add(1)),
    ]
}

/// The indexer a stream entry names: the source behind an aggregator, else the indexer.
fn listed_indexer(c: &Candidate) -> &str {
    c.source_indexer_name
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&c.indexer_name)
}

/// A name as one part of a `bingeGroup`, whose parts `|` separates.
fn part(name: &str) -> String {
    name.replace('|', "-")
}

/// The `bingeGroup` of a release's stream entry (`play.binge_group`, #1377). The player
/// starts the next episode with the first stream of the same group.
fn binge_group(c: &Candidate, ty: &str, mode: &str) -> String {
    let resolution = || resolution_tier(&c.title).unwrap_or("unknown");
    match mode {
        "indexer" => format!("nzbdav|{}|{ty}", part(listed_indexer(c))),
        "release_group" => format!(
            "nzbdav|{ty}|{}|{}",
            resolution(),
            part(
                &Attributes::parse(&c.title)
                    .group
                    .unwrap_or_else(|| "unknown".to_owned())
            )
        ),
        _ => format!("nzbdav|{ty}|{}", resolution()),
    }
}

/// How unlike `current` a release is, for the releases outside its `bingeGroup`: resolution
/// first, then the release group, then the indexer.
fn unlike(current: &Candidate, other: &Candidate) -> (bool, bool, bool) {
    let group = |c: &Candidate| Attributes::parse(&c.title).group;
    (
        resolution_tier(&current.title) != resolution_tier(&other.title),
        group(current) != group(other),
        current.indexer_name != other.indexer_name,
    )
}

/// Watches a direct play of an episode and, once it is far enough, searches the next
/// episode and checks its release behind the running streams (#1259).
fn prepare_next_episode(
    state: &Arc<Play>,
    session: &Arc<Session>,
    link: DirectLink,
    settings: PlayView,
) {
    let state = Arc::clone(state);
    let session = Arc::downgrade(session);
    let every = Duration::from_millis(state.next_episode_poll_ms.load(Ordering::Relaxed));
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(every).await;
            let Some(session) = session.upgrade().filter(|s| s.closed_at().is_none()) else {
                return;
            };
            // A read of the file's end alone is a player looking for its index.
            let far = session.pos().saturating_mul(100)
                >= session.size.saturating_mul(NEXT_EPISODE_AT_PERCENT)
                && session.served() >= session.size / 100;
            if far && state.vfs.client().free_permits() != Some(0) {
                break;
            }
        }
        // Claimed before the wait for the slot, so one episode queues one preparation
        // however many connections watch it.
        let key = format!("{}|{}", link.profile_token, link.content_group_key);
        {
            let mut prepared = state
                .next_prepared
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if prepared.contains(&key) {
                return;
            }
            prepared.push_back(key.clone());
            if prepared.len() > PREPARED_CLICKS {
                prepared.pop_front();
            }
        }
        // A later play tries again what this one could not prepare.
        let forget = || {
            state
                .next_prepared
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .retain(|k| *k != key);
        };
        let Ok(_slot) = state.next_slot.acquire().await else {
            return;
        };
        // The play may have ended while another preparation held the slot.
        if session.upgrade().is_none_or(|s| s.closed_at().is_some()) {
            forget();
            return;
        }
        let budget = Duration::from_secs(u64::from(settings.play.total_budget_seconds()));
        let ct = budget_token(budget);
        let done =
            search_and_check_next(&state, &link, &settings, Instant::now() + budget, &ct).await;
        ct.cancel();
        if !done {
            forget();
        }
    });
}

async fn search_and_check_next(
    state: &Arc<Play>,
    link: &DirectLink,
    settings: &PlayView,
    deadline: Instant,
    ct: &CancellationToken,
) -> bool {
    let Some(id) = link.content_group_key.strip_prefix("series:") else {
        return false;
    };
    let cache = state.search.service.cache();
    let current = cache.get(&link.nzb_token).and_then(|e| {
        e.candidates
            .iter()
            .find(|c| c.nzb_url == link.nzb_url)
            .cloned()
    });
    for next in next_episode_ids(id) {
        let Some(outcome) = stream_outcome(state, &link.profile_token, "series", &next, ct).await
        else {
            return false;
        };
        // Not aired, or past the end of the season.
        if outcome.candidates.is_empty() {
            continue;
        }
        state
            .search
            .service
            .hold_result(&outcome, NEXT_EPISODE_HELD);
        let mut order: Vec<(&Candidate, &String)> = outcome
            .candidates
            .iter()
            .zip(&outcome.play_tokens)
            .collect();
        if let Some(current) = &current {
            // What the player starts by itself comes first, in list order.
            let mode = settings.play.binge_group();
            let running = binge_group(current, "series", mode);
            order.sort_by_key(|(c, _)| {
                let other = binge_group(c, "series", mode) != running;
                (
                    other,
                    if other {
                        unlike(current, c)
                    } else {
                        <_>::default()
                    },
                )
            });
        }
        let attempts = usize::try_from(settings.play.max_candidates()).unwrap_or(1);
        for (candidate, token) in order.into_iter().take(attempts) {
            let Some(entry) = cache.get(token) else {
                continue;
            };
            let pv = verify_candidate(state, candidate, settings, ct).await;
            let next_link = DirectLink {
                nzb_token: token.clone(),
                nzb_url: candidate.nzb_url.clone(),
                content_group_key: format!("series:{next}"),
                ..link.clone()
            };
            let ahead = Fallback {
                state,
                entry: &entry,
                link: &next_link,
                settings,
                deadline,
                ct,
                // Behind every running stream.
                workload: Workload::Health,
            };
            if ahead.resolve(&pv).await.is_some() {
                debug!(episode = %next, "play direct stream: the next episode is prepared");
                return true;
            }
        }
        return false;
    }
    false
}

/// v1 `BuildRedirectAsync` → 302 to `/view/.ids/…?downloadKey=…&extension=…`.
fn redirect_response(item: &Item, extension: &str, prefix: &str, settings: &PlayView) -> Response {
    let path = item.id.ids_path();
    let strm_key = &settings.strm_key;
    let download_key = if strm_key.is_empty() {
        settings.download_key.clone()
    } else {
        infinidysk_webdav::strm_key(strm_key, &path)
    };
    let url = format!("{prefix}/view/{path}?downloadKey={download_key}&extension={extension}");
    let mut response = StatusCode::FOUND.into_response();
    if let Ok(value) = HeaderValue::from_str(&url) {
        response.headers_mut().insert(header::LOCATION, value);
    }
    response
}

// --- v1 VideoSelection ---

/// v1 `VideoSelection.IsProbablyDecoy`.
fn is_probably_decoy(name: &str) -> bool {
    let lower = name.to_lowercase();
    lower.contains(".unpack.") || lower.contains("rickroll")
}

/// v1 `FileFilterUtil.LooksLikeSampleName`: whole-word `sample`/`samples` with
/// non-alphanumeric (or boundary) delimiters, case-insensitive, on the file name.
fn looks_like_sample_name(file_name: &str) -> bool {
    let name = file_name.rsplit(['/', '\\']).next().unwrap_or(file_name);
    let lower = name.to_lowercase();
    let bytes = lower.as_bytes();
    let mut i = 0;
    while i + 6 <= bytes.len() {
        if bytes[i..i + 6].eq_ignore_ascii_case(b"sample") {
            let before_ok = i == 0 || !bytes[i - 1].is_ascii_alphanumeric();
            let after = i + 6;
            let next = if bytes.get(after) == Some(&b's') || bytes.get(after) == Some(&b'S') {
                after + 1
            } else {
                after
            };
            let end_ok = next >= bytes.len() || !bytes[next].is_ascii_alphanumeric();
            if before_ok && end_ok {
                return true;
            }
        }
        i += 1;
    }
    false
}

/// v1 `FileFilterUtil.IsSampleFile` (size-ratio half; callers pre-filter to video files).
fn is_sample_file(file_name: &str, file_size: u64, largest_video: u64) -> bool {
    if !looks_like_sample_name(file_name) {
        return false;
    }
    if file_size == 0 || largest_video == 0 {
        return false;
    }
    #[allow(clippy::cast_precision_loss)]
    let ratio = file_size as f64 / largest_video as f64;
    ratio < 0.20
}

fn is_sample_candidate(candidate: &Item, videos: &[&Item]) -> bool {
    let largest = videos
        .iter()
        .map(|v| v.size.unwrap_or(0))
        .max()
        .unwrap_or(0);
    let size = candidate.size.unwrap_or(0);
    if largest > 0 && size > 0 {
        return is_sample_file(&candidate.name, size, largest);
    }
    looks_like_sample_name(&candidate.name)
}

/// v1 `VideoSelection.SelectBest`.
fn select_best_video<'a>(
    videos: &[&'a Item],
    episode: Option<Episode>,
    primary_title: Option<&str>,
) -> Option<&'a Item> {
    if videos.is_empty() {
        return None;
    }
    if let Some(episode) = episode {
        if let Some(file) = select_episode_file(videos, episode) {
            return Some(file);
        }
        let real: Vec<&&Item> = videos
            .iter()
            .filter(|v| !is_sample_candidate(v, videos) && !is_probably_decoy(&v.name))
            .collect();
        if videos.len() > 1
            && real
                .iter()
                .any(|v| infinidysk_profiles::filename::carries_number(&v.name))
        {
            return None;
        }
    }
    let Some(title) = primary_title else {
        return pick_fallback(videos);
    };
    let click_tokens = tokenize_name(title);
    if click_tokens.is_empty() {
        return pick_fallback(videos);
    }
    let mut best: Option<&Item> = None;
    let mut best_score = 0usize;
    let mut best_size = -1i64;
    for v in videos {
        if is_sample_candidate(v, videos) || is_probably_decoy(&v.name) {
            continue;
        }
        let stem = v
            .name
            .rsplit_once('.')
            .map_or(v.name.as_str(), |(stem, _)| stem);
        let file_tokens = tokenize_name(stem);
        if file_tokens.is_empty() {
            continue;
        }
        let score = file_tokens
            .iter()
            .filter(|t| click_tokens.contains(*t))
            .count();
        #[allow(clippy::cast_possible_wrap)]
        let size = v.size.map_or(0, |s| s as i64);
        if score > best_score || (score == best_score && score > 0 && size > best_size) {
            best = Some(v);
            best_score = score;
            best_size = size;
        }
    }
    if best_score > 0 { best } else { None }
}

fn select_episode_file<'a>(videos: &[&'a Item], episode: Episode) -> Option<&'a Item> {
    let mut best: Option<&Item> = None;
    let mut best_size = -1i64;
    for v in videos {
        if is_sample_candidate(v, videos) || is_probably_decoy(&v.name) {
            continue;
        }
        if !names_episode(&v.name, episode) {
            continue;
        }
        #[allow(clippy::cast_possible_wrap)]
        let size = v.size.map_or(0, |s| s as i64);
        if size > best_size {
            best = Some(v);
            best_size = size;
        }
    }
    best
}

fn pick_fallback<'a>(videos: &[&'a Item]) -> Option<&'a Item> {
    let non_decoy: Vec<&Item> = videos
        .iter()
        .copied()
        .filter(|v| !is_probably_decoy(&v.name) && !is_sample_candidate(v, videos))
        .collect();
    let pool: &[&Item] = if non_decoy.is_empty() {
        videos
    } else {
        non_decoy.as_slice()
    };
    if pool.len() == 1 {
        return pool.first().copied();
    }
    pool.iter().max_by_key(|v| v.size.unwrap_or(0)).copied()
}

/// v1 `VideoSelection.TokenizeName`.
fn tokenize_name(s: &str) -> HashSet<String> {
    s.split(['.', '_', '-', ' ', '(', ')', '[', ']', '{', '}', '+'])
        .map(str::trim)
        .filter(|t| t.len() > 1)
        .map(str::to_lowercase)
        .collect()
}

// --- Watchdog + cleanup helpers ---

/// The candidate of a click that matches a job's file name, with its display rank; the
/// primary candidate when none matches.
fn candidate_by_file_name<'a>(entry: &'a Entry, file_name: &str) -> (&'a Candidate, i32) {
    entry
        .candidates
        .iter()
        .enumerate()
        .find(|(_, c)| search::to_nzb_file_name(&c.title) == file_name)
        .map_or_else(
            || (entry.primary(), 0),
            |(at, c)| (c, i32::try_from(at).unwrap_or(0)),
        )
}

/// Records a click that ended as a redirect to a job which was already running or already
/// finished: a coalesced follower and a plain in-flight wait leave no other watchdog trail
/// (#388).
pub(crate) fn record_wait(state: &Arc<Play>, entry: &Entry, job: JobId, file_name: &str) {
    let (candidate, rank) = candidate_by_file_name(entry, file_name);
    record_attempt(
        state,
        &uuid::Uuid::new_v4().as_simple().to_string(),
        candidate,
        &entry.r#type,
        &entry.primary().title,
        rank,
        WatchdogOutcome::QueueCompleted,
        None,
        &HashMap::new(),
        true,
        content_group_key(&entry.r#type, &entry.id).as_deref(),
        None,
        Some(job),
    );
}

/// Records a coalesced follower click that streamed the leader's published winner (#388).
pub(crate) fn record_follower_stream(
    state: &Arc<Play>,
    entry: &Entry,
    nzb_url: &str,
    click_id: &str,
) {
    let Some((rank, candidate)) = entry
        .candidates
        .iter()
        .enumerate()
        .find(|(_, c)| c.nzb_url == nzb_url)
    else {
        return;
    };
    let provider = state
        .ctx
        .preflight_cache_get(nzb_url)
        .and_then(|hit| hit.responder_host);
    record_attempt(
        state,
        click_id,
        candidate,
        &entry.r#type,
        &entry.primary().title,
        i32::try_from(rank).unwrap_or(0),
        WatchdogOutcome::Streamed,
        None,
        &HashMap::new(),
        true,
        content_group_key(&entry.r#type, &entry.id).as_deref(),
        provider,
        None,
    );
}

/// A Watchdog row for a play an access link's limits refused (#1383).
fn record_refusal(state: &Arc<Play>, entry: &Entry, label: Option<&str>, refused: link::Refused) {
    let click_id = uuid::Uuid::new_v4().as_simple().to_string();
    state.note_click(&click_id, label);
    let primary = entry.primary();
    record_attempt(
        state,
        &click_id,
        primary,
        &entry.r#type,
        &primary.title,
        0,
        WatchdogOutcome::LinkRefused,
        Some(refused.message().to_owned()),
        &HashMap::new(),
        false,
        content_group_key(&entry.r#type, &entry.id).as_deref(),
        None,
        None,
    );
}

#[expect(
    clippy::too_many_arguments,
    reason = "v1 watchdog row: click, candidate, request and outcome context"
)]
pub(crate) fn record_attempt(
    state: &Arc<Play>,
    click_id: &str,
    c: &Candidate,
    content_type: &str,
    requested_title: &str,
    rank: i32,
    outcome: WatchdogOutcome,
    fail_reason: Option<String>,
    starts_at: &HashMap<String, Timestamp>,
    is_winner: bool,
    cgk: Option<&str>,
    provider_host: Option<String>,
    nzo: Option<JobId>,
) {
    let attempted_at = starts_at
        .get(&c.nzb_url)
        .copied()
        .unwrap_or_else(Timestamp::now);
    let now = Timestamp::now();
    let entry = NewWatchdogEntry {
        click_id: click_id.to_owned(),
        attempted_at: attempted_at.as_millisecond(),
        content_type: content_type.to_owned(),
        requested_title: requested_title.to_owned(),
        candidate_title: c.title.clone(),
        indexer_name: c.indexer_name.clone(),
        size: c.size,
        rank_index: rank,
        result: outcome,
        fail_reason,
        duration_ms: (now.as_millisecond() - attempted_at.as_millisecond()).max(0),
        is_winner,
        provider_host,
        queue_item_id: nzo.map(|j| j.0.as_simple().to_string()),
        content_group_key: cgk.map(str::to_owned),
        client_label: state.click_label(click_id),
    };
    let db = state.db.clone();
    tokio::spawn(async move {
        if let Err(e) = db.watchdog_record(&entry).await {
            debug!(error = %e, "watchdog record failed");
        }
    });
}

/// Tells the availability service about one release, if reporting is on. `providers`
/// defaults to every configured one, which is what "missing everywhere" means.
fn report_availability(
    state: &Arc<Play>,
    candidate: Candidate,
    content_id: String,
    providers: Option<Vec<String>>,
    complete: bool,
) {
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let view = state.view().await.availability;
        if !view.report {
            return;
        }
        let providers = match providers {
            Some(providers) => providers,
            None => state.ctx.provider_hosts().await,
        };
        state
            .availability
            .report(&view, &candidate, &content_id, providers, complete);
    });
}

/// How much of a release, and for how long, a player has to take before the release is
/// reported as complete: holes past the first seconds would otherwise go out as good.
const PLAYED_BYTES: u64 = 64 << 20;
const PLAYED_FOR: Duration = Duration::from_secs(20);

fn played_enough(served: u64, size: u64, elapsed: Duration) -> bool {
    size > 0 && served >= PLAYED_BYTES.min(size / 2) && elapsed >= PLAYED_FOR
}

fn played_release(state: &Play, pv: &PreVerifyResult, content_id: &str) -> Option<Arc<Played>> {
    let provider = pv.responder_host.clone().or_else(|| {
        state
            .ctx
            .preflight_cache_get(&pv.candidate.nzb_url)
            .and_then(|hit| hit.responder_host)
    })?;
    Some(Arc::new(Played {
        candidate: pv.candidate.clone(),
        content_id: content_id.to_owned(),
        provider,
    }))
}

fn report_once_played(state: &Arc<Play>, session: &Arc<Session>, played: Arc<Played>) {
    let state = Arc::clone(state);
    let session = Arc::downgrade(session);
    let started = Instant::now();
    // ponytail (#353): polled, since a session has one byte-count wakeup and abandonment
    // marking uses it.
    tokio::spawn(async move {
        loop {
            tokio::time::sleep(Duration::from_secs(5)).await;
            let Some(session) = session.upgrade() else {
                return;
            };
            if played_enough(session.served(), session.size, started.elapsed()) {
                // A play that failed over is not proof the first release is complete.
                let ttl = negative_ttl(&state.view().await);
                let candidate = &played.candidate;
                let name = search::to_nzb_file_name(&candidate.title);
                if !state.ctx.preflight_is_failed(&candidate.nzb_url, ttl)
                    && !state.ctx.preflight_is_file_name_broken(&name, ttl)
                {
                    report_availability(
                        &state,
                        candidate.clone(),
                        played.content_id.clone(),
                        Some(vec![played.provider.clone()]),
                        true,
                    );
                }
                return;
            }
            if session.closed_at().is_some() {
                return;
            }
        }
    });
}

/// v1 `MapCommitReason`.
fn map_commit_reason(r: CommitReason) -> WatchdogOutcome {
    match r {
        CommitReason::Completed => WatchdogOutcome::QueueCompleted,
        CommitReason::QueueFailed
        | CommitReason::HeadUnreadable
        | CommitReason::SideRequestFailed => WatchdogOutcome::QueueFailed,
        CommitReason::EnqueueFailed => WatchdogOutcome::EnqueueFailed,
        CommitReason::BudgetTimeout => WatchdogOutcome::BudgetTimeout,
        CommitReason::Cancelled | CommitReason::Aborted => WatchdogOutcome::Cancelled,
    }
}

/// v1 `CommitReasonToMessage`.
fn commit_reason_message(r: CommitReason) -> Option<&'static str> {
    match r {
        CommitReason::Completed => None,
        CommitReason::QueueFailed => Some("Queue processing marked the item as Failed"),
        CommitReason::HeadUnreadable => {
            Some("The first read failed — skipped for this click, not marked")
        }
        CommitReason::SideRequestFailed => Some(
            "A short read in the middle of the file failed — this request only, no other release tried",
        ),
        CommitReason::EnqueueFailed => Some("Could not enqueue the NZB (DB or fetch error)"),
        CommitReason::BudgetTimeout => Some("Queue still processing when total budget elapsed"),
        CommitReason::Cancelled => Some("Client disconnected or request cancelled"),
        CommitReason::Aborted => {
            Some("Aborted: no progress within the stall window — trying the next candidate")
        }
    }
}

/// v1 `AllConfiguredProvidersDisplay`.
fn all_providers_display(hosts: &[String]) -> String {
    let hosts: Vec<&str> = hosts
        .iter()
        .map(|h| h.trim())
        .filter(|h| !h.is_empty())
        .collect::<BTreeSet<_>>()
        .into_iter()
        .collect();
    if hosts.is_empty() {
        "—".to_owned()
    } else {
        hosts.join(", ")
    }
}

/// v1 `ScheduleOrphanCleanup`.
fn schedule_orphan_cleanup(state: &Arc<Play>, nzo: JobId) {
    let state = Arc::clone(state);
    tokio::spawn(async move {
        let idle = state.idle_cleanup_secs.load(Ordering::Relaxed);
        tokio::time::sleep(Duration::from_secs(idle)).await;
        let last = state.last_seen.lock().expect("lock").get(&nzo).copied();
        let Some(last) = last else {
            return;
        };
        let quiet = Timestamp::now().as_second() - last.as_second();
        if u64::try_from(quiet).unwrap_or(0) < idle {
            schedule_orphan_cleanup(&state, nzo);
            return;
        }
        let still_queued = state
            .db
            .queue()
            .await
            .is_ok_and(|q| q.iter().any(|j| j.id == nzo));
        if still_queued {
            debug!(nzo = %nzo.0, "removing orphan play-driven queue item after idle threshold");
            let _ = state.db.remove_job(nzo).await;
        }
        state.untouch(&nzo);
    });
}

/// v1 `RemoveAbortedQueueItemAsync`.
async fn remove_aborted_queue_item(state: &Arc<Play>, nzo: JobId) {
    let _ = state.db.remove_job(nzo).await;
    state.untouch(&nzo);
}

/// v1 `HttpContextExtensions.NormalizePathPrefix`.
fn normalize_path_prefix(raw: Option<&str>) -> Option<String> {
    let raw = raw?.trim().trim_end_matches('/');
    if raw.is_empty() || raw == "/" {
        return None;
    }
    if !raw.starts_with('/')
        || raw.contains("//")
        || raw
            .chars()
            .any(|c| !(c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '~' | '-' | '/')))
    {
        return None;
    }
    Some(raw.to_owned())
}

/// v1 `HttpContextExtensions.GetPublicPathPrefix` (the request's own scheme/host are irrelevant
/// here; only the configured public URL's path and `X-Forwarded-Prefix` matter).
fn public_path_prefix(headers: &HeaderMap, configured: &str, _uri: &Uri) -> String {
    let configured_prefix = reqwest::Url::parse(configured)
        .ok()
        .and_then(|u| normalize_path_prefix(Some(u.path())));
    let forwarded = headers
        .get("x-forwarded-prefix")
        .and_then(|v| v.to_str().ok())
        .and_then(|v| normalize_path_prefix(Some(v)));
    match (configured_prefix, forwarded) {
        (Some(c), Some(f)) if !c.ends_with(f.as_str()) => format!("{c}{f}"),
        (Some(c), _) => c,
        (None, Some(f)) => f,
        (None, None) => String::new(),
    }
}

/// v1 `FilenameUtil.VideoExtensions` restricted to what v1's content-type map reports as
/// `video/*` (`.rmvb`, `.iso`, `.img`, `.bin`… are `application/*` there and stay out).
fn is_video_file(name: &str) -> bool {
    const VIDEO: &[&str] = &[
        ".3gp", ".asf", ".asx", ".avi", ".divx", ".flv", ".m2ts", ".m2v", ".m4v", ".mkv", ".mk3d",
        ".mov", ".mp4", ".mpe", ".mpeg", ".mpg", ".ogm", ".ogv", ".qt", ".ts", ".vob", ".webm",
        ".wmv", ".wtv", ".xvid",
    ];
    let ext = name.rsplit('.').next().map(|e| format!(".{e}"));
    ext.is_some_and(|e| VIDEO.iter().any(|v| v.eq_ignore_ascii_case(&e)))
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_sidecar_of_a_pack_belongs_to_the_whole_file_name() {
        assert!(super::is_sidecar_of("Episode 1.en.srt", "Episode 1.mkv"));
        assert!(super::is_sidecar_of("Episode 1.srt", "Episode 1.mkv"));
        assert!(!super::is_sidecar_of("Episode 10.en.srt", "Episode 1.mkv"));
    }

    fn release(title: &str, indexer: &str) -> super::Candidate {
        super::Candidate {
            title: title.to_owned(),
            indexer_name: indexer.to_owned(),
            ..super::Candidate::default()
        }
    }

    #[test]
    fn the_binge_group_follows_what_the_viewer_notices() {
        use super::binge_group;
        let c = release("Show.S01E01.2160p.WEB-DL.x265-GRP", "idx|one");
        assert_eq!(
            binge_group(&c, "series", "resolution"),
            "nzbdav|series|2160p"
        );
        assert_eq!(
            binge_group(&c, "series", "release_group"),
            "nzbdav|series|2160p|grp"
        );
        assert_eq!(
            binge_group(&c, "series", "indexer"),
            "nzbdav|idx-one|series"
        );
    }

    #[test]
    fn a_missing_tier_or_group_is_unknown_and_a_source_suffix_is_no_group() {
        use super::binge_group;
        for title in ["Show.S01E01", "Show.S01E01.WEB-DL", "Show.S01E01.DTS-HD"] {
            assert_eq!(
                binge_group(&release(title, "a"), "series", "release_group"),
                "nzbdav|series|unknown|unknown",
                "{title}"
            );
        }
        assert_eq!(
            binge_group(&release("[a|b] Show - 01", "a"), "series", "release_group"),
            "nzbdav|series|unknown|a-b"
        );
    }

    #[test]
    fn two_nzbs_of_the_same_articles_are_one_post() {
        use super::post_fingerprint;
        let nzb = |subject: &str, ids: [&str; 2]| {
            format!(
                r#"<?xml version="1.0"?><nzb><file poster="p" date="0" subject="{subject}"><groups><group>a.b</group></groups><segments><segment bytes="100" number="1">{}</segment><segment bytes="100" number="2">{}</segment></segments></file></nzb>"#,
                ids[0], ids[1]
            )
            .into_bytes()
        };
        let post = post_fingerprint(&nzb("a", ["1@x", "2@x"]));
        assert!(post.is_some());
        assert_eq!(post, post_fingerprint(&nzb("b", ["1@x", "2@x"])));
        assert_ne!(post, post_fingerprint(&nzb("a", ["1@x", "3@x"])));
        assert_eq!(post_fingerprint(b"not an NZB"), None);
    }

    #[test]
    fn a_queued_job_of_another_release_is_waited_for_only_briefly() {
        use super::{OTHER_RELEASE_WAIT, queued_job_wait};
        use std::time::Duration;
        let budget = Duration::from_secs(60);
        assert_eq!(queued_job_wait(true, budget), budget, "the clicked release");
        assert_eq!(queued_job_wait(false, budget), OTHER_RELEASE_WAIT);
        let short = Duration::from_secs(3);
        assert_eq!(
            queued_job_wait(false, short),
            short,
            "never beyond the budget"
        );
    }

    #[test]
    fn the_stream_name_carries_the_resolution_tier_only_when_the_title_has_one() {
        use super::stream_name;
        assert_eq!(
            stream_name("a", "Dune.2024.2160p.WEB-DL"),
            "[NZB] a · 2160p"
        );
        assert_eq!(
            stream_name("a", "Dune.1984.1080p.BluRay.x264"),
            "[NZB] a · 1080p"
        );
        assert_eq!(stream_name("a", "Dune.1984.720p.HDTV"), "[NZB] a · 720p");
        assert_eq!(stream_name("a", "Dune.1984.DVDRip.480p"), "[NZB] a · 480p");
        assert_eq!(stream_name("a", "Dune.1984.576p.DVDRip"), "[NZB] a · 576p");
        assert_eq!(stream_name("a", "Dune.1984.SD.DVDRip"), "[NZB] a");
        assert_eq!(stream_name("a", "Dune.1984.German.DL"), "[NZB] a");
    }

    #[test]
    fn fallback_ranks_sort_after_every_real_rank() {
        use super::{FALLBACK_RANK_BASE, fallback_rank};
        // A pool far past the old fixed offset of 10_000 still keeps the order.
        assert!(fallback_rank(0) > 1_000_000);
        assert!(fallback_rank(0) >= FALLBACK_RANK_BASE);
        assert!(
            fallback_rank(3) < fallback_rank(4),
            "rank order among fallbacks"
        );
        assert_eq!(fallback_rank(i32::MAX), i32::MAX, "saturates, never wraps");
    }

    use super::*;
    use infinidysk_core::{ByteRange, FilePart, ItemId, MultipartFile};
    use infinidysk_profiles::cache::Candidate;

    /// An NZB of `(name, bytes)` files, in articles of at most 700 kB.
    fn nzb_of(files: &[(&str, u64)]) -> nzb::Nzb {
        use std::fmt::Write as _;
        const ARTICLE: u64 = 700_000;
        let mut body = String::new();
        for (name, bytes) in files {
            let count = bytes.div_ceil(ARTICLE);
            write!(
                body,
                r#"<file subject="{name} yEnc (1/{count})"><groups><group>alt.binaries.test</group></groups><segments>"#
            )
            .unwrap();
            for number in 1..=count {
                let size = ARTICLE.min(bytes.saturating_sub((number - 1) * ARTICLE));
                write!(
                    body,
                    r#"<segment bytes="{size}" number="{number}">{name}.{number}@test</segment>"#
                )
                .unwrap();
            }
            body.push_str("</segments></file>");
        }
        let xml = format!(
            r#"<?xml version="1.0" encoding="UTF-8"?><nzb xmlns="http://www.newzbin.com/DTD/2003/nzb"><head><meta type="title">release</meta></head>{body}</nzb>"#
        );
        nzb::parse(xml.as_bytes()).expect("the test NZB parses")
    }

    #[test]
    fn a_sample_next_to_the_episode_is_not_streamed() {
        let doc = nzb_of(&[
            ("a.episode.1080p.mkv", 7_000_000),
            ("a.episode.1080p-sample.mkv", 400_000),
            ("a.episode.1080p.nfo", 2_000),
            ("a.episode.1080p.vol00+01.par2", 900_000),
        ]);
        assert_eq!(
            pick_stream_file(&doc).map(nzb::File::name),
            Some("a.episode.1080p.mkv")
        );
    }

    #[test]
    fn a_compressed_nzb_describes_the_same_stream_as_a_plain_one() {
        let xml = br#"<?xml version="1.0"?><nzb><file poster="p" date="0" subject="generic.mkv yEnc"><groups><group>a.b</group></groups><segments><segment bytes="1000" number="1">a@t</segment></segments></file></nzb>"#;
        let mut gzip = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::default());
        std::io::Write::write_all(&mut gzip, xml).unwrap();
        let gzip = gzip.finish().unwrap();
        for bytes in [xml.as_slice(), &gzip] {
            let details = nzb_stream_details(bytes, None).expect("stream details");
            assert_eq!(details.file_name, "generic.mkv");
            assert_eq!(
                plain_stream_file(bytes).expect("plain file").name,
                "generic.mkv"
            );
        }
    }

    #[test]
    fn a_queued_job_is_given_up_only_while_it_runs_and_another_release_is_left() {
        use super::give_up_on_job;
        let window = Duration::from_secs(2);
        let ceiling = Duration::from_secs(5);
        let give_up = |left, running: Option<(u64, u64)>| {
            let running = running.map(|(a, b)| (Duration::from_secs(a), Duration::from_secs(b)));
            give_up_on_job(left, running, window, ceiling)
        };
        assert!(!give_up(true, None), "it waits behind other jobs");
        assert!(!give_up(true, Some((4, 1))), "it makes progress");
        assert!(give_up(true, Some((3, 2))), "it stalls");
        assert!(give_up(true, Some((5, 0))), "it takes too long");
        assert!(
            !give_up(false, Some((60, 60))),
            "nothing else is left to try"
        );
    }

    #[test]
    fn the_clicked_episode_wins_over_a_bigger_one() {
        fn pick<'a>(videos: &[(&'a str, u64)], episode: Option<Episode>) -> Option<&'a str> {
            choose_video(videos, episode).map(|i| videos[i].0)
        }
        let pack = [
            ("x.S01E01.mkv", 5),
            ("x.S01E02.mkv", 9),
            ("x.S01E03-E04.mkv", 7),
            ("x.S01E01-sample.mkv", 1),
        ];
        assert_eq!(pick(&pack, Some(Wanted::new(1, 1))), Some("x.S01E01.mkv"));
        assert_eq!(
            pick(&pack, Some(Wanted::new(1, 4))),
            Some("x.S01E03-E04.mkv")
        );
        // No episode asked for: the largest, as before.
        assert_eq!(pick(&pack, None), Some("x.S01E02.mkv"));
        // A numbered pack without the episode does not play another one.
        assert_eq!(pick(&pack, Some(Wanted::new(2, 1))), None);
        let absolute = [("x - 05.mkv", 5), ("x - 06.mkv", 9)];
        assert_eq!(pick(&absolute, Some(Wanted::new(1, 5))), Some("x - 05.mkv"));
        assert_eq!(pick(&absolute, Some(Wanted::new(1, 7))), None);
        let dated = [("x.2026.01.02.mkv", 5), ("x.2026.01.03.mkv", 9)];
        assert_eq!(pick(&dated, Some(Wanted::new(2026, 1))), None);
        // The wrong episode being left out does not make the rest the wanted one.
        let mixed = [("x.S01E02.mkv", 9), ("plain.mkv", 5)];
        assert_eq!(pick(&mixed, Some(Wanted::new(1, 1))), None);
        // A sample next to the wrong episode does not make it the only video.
        let sampled = [("x.S01E02.mkv", 900), ("x.S01E01-sample.mkv", 5)];
        assert_eq!(pick(&sampled, Some(Wanted::new(1, 1))), None);
        // One video, or files without numbers, are played as before.
        assert_eq!(
            pick(&[("x.S01E02.mkv", 5)], Some(Wanted::new(1, 1))),
            Some("x.S01E02.mkv")
        );
        let plain = [("abc.mkv", 5), ("def.mkv", 9)];
        assert_eq!(pick(&plain, Some(Wanted::new(1, 1))), Some("def.mkv"));
        assert_eq!(
            pick(&[("obfuscated.mkv", 3)], Some(Wanted::new(1, 1))),
            Some("obfuscated.mkv")
        );
        assert_eq!(pick(&[], Some(Wanted::new(1, 1))), None);
        assert!(names_another_episode("x.S01E02.mkv", Wanted::new(1, 1)));
        assert!(!names_another_episode("obfuscated.mkv", Wanted::new(1, 1)));
    }

    #[test]
    fn a_library_swap_skips_releases_named_like_one_it_already_read() {
        let entry = entry(
            vec![
                candidate("Release A", 1, "a"),
                candidate("Release B", 1, "b"),
                candidate("Release A", 1, "a2"),
            ],
            0,
        );
        let read = used_release_names(&entry, "b", &HashSet::from(["a".to_owned()]));
        assert_eq!(
            read,
            HashSet::from([
                search::to_nzb_file_name("Release A"),
                search::to_nzb_file_name("Release B"),
            ])
        );
    }

    #[test]
    fn a_release_that_is_only_a_sample_still_plays() {
        let doc = nzb_of(&[
            ("a.episode-sample.mkv", 400_000),
            ("a.episode-sample.nfo", 2_000),
            ("a.episode-sample.par2", 100_000),
        ]);
        assert_eq!(
            pick_stream_file(&doc).map(nzb::File::name),
            Some("a.episode-sample.mkv")
        );
    }

    #[test]
    fn a_small_video_next_to_an_archive_counts_as_that_release_s_sample() {
        let packed = nzb_of(&[
            ("a.episode-sample.mkv", 400_000),
            ("a.episode.part01.rar", 9_000_000),
        ]);
        assert!(packed_release(&packed));
        assert!(small_part_of(400_000, nzb_declared_bytes(&packed)));

        let plainly = nzb_of(&[
            ("a.episode.mkv", 7_000_000),
            ("a.episode.vol00+01.par2", 900_000),
        ]);
        assert!(!packed_release(&plainly));
        assert!(!small_part_of(7_000_000, nzb_declared_bytes(&plainly)));
    }

    #[test]
    fn direct_play_resolves_the_archive_password_like_the_import_path() {
        let doc = |meta: &[(&str, &str)]| nzb::Nzb {
            meta: meta
                .iter()
                .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
                .collect(),
            files: Vec::new(),
        };
        let with_meta = doc(&[("password", "meta")]);
        assert_eq!(
            archive_password("release.nzb", &with_meta),
            Some("meta"),
            "the NZB's own password metadata opens the archive (#517)"
        );
        assert_eq!(
            archive_password("release{{named}}.nzb", &with_meta),
            Some("named"),
            "the file name convention keeps precedence, as in the import path"
        );
        assert_eq!(
            archive_password("release.nzb", &doc(&[])),
            None,
            "no password anywhere stays no password"
        );
    }

    #[test]
    fn content_disposition_names_the_release_with_the_member_extension() {
        assert_eq!(
            content_disposition("Show.S01E01.1080p", "obfuscated"),
            "inline; filename=\"Show.S01E01.1080p\"; filename*=UTF-8''Show.S01E01.1080p"
        );
        assert_eq!(
            content_disposition("Show.S01E01.1080p", "xyz.mkv"),
            "inline; filename=\"Show.S01E01.1080p.mkv\"; \
             filename*=UTF-8''Show.S01E01.1080p.mkv"
        );
        // An extension the title already carries is not repeated, a title character no
        // header may carry is sanitised away, and the non-ASCII one gets the ASCII
        // fallback plus the UTF-8 name.
        assert_eq!(
            content_disposition("Re\u{00fc}cke \"x\".mp4", "abc.MP4"),
            "inline; filename=\"Re_cke _x_.mp4\"; \
             filename*=UTF-8''Re%C3%BCcke%20_x_.mp4"
        );
    }

    #[test]
    fn play_urls_name_the_release_s_own_container() {
        assert_eq!(container_extension("Release.2026.1080p.mkv"), "mkv");
        assert_eq!(container_extension("Release.2026.1080p.MP4"), "MP4");
        assert_eq!(container_extension("Release.2026.ts"), "ts");
        // No video extension to name: the URL keeps the container it always had.
        assert_eq!(container_extension("release.rar"), "mkv");
        assert_eq!(container_extension("release"), "mkv");
    }

    #[test]
    fn if_range_holds_only_for_the_served_entity() {
        let etag = HeaderValue::from_static("\"abc\"");
        let modified = HeaderValue::from_static("Thu, 01 Jan 2026 00:00:00 GMT");
        let holds = |value: &'static str| {
            let mut headers = HeaderMap::new();
            headers.insert(header::IF_RANGE, HeaderValue::from_static(value));
            if_range_holds(&headers, Some(&etag), Some(&modified))
        };
        assert!(
            if_range_holds(&HeaderMap::new(), Some(&etag), Some(&modified)),
            "a request without If-Range may range"
        );
        assert!(holds("\"abc\""), "the served entity continues the range");
        assert!(!holds("\"other\""), "another entity must not be continued");
        assert!(!holds("W/\"abc\""), "a weak validator never matches");
        assert!(holds("abc"), "an unquoted entity tag means the same entity");
        assert!(
            holds("Thu, 01 Jan 2026 00:00:00 GMT"),
            "a matching date continues the range"
        );
        assert!(
            !holds("Fri, 02 Jan 2026 00:00:00 GMT"),
            "an older date does not"
        );
    }

    #[test]
    fn the_coalescer_key_names_the_profile_the_group_and_the_clicked_release() {
        let list = || {
            vec![
                candidate("A", 1000, "u1"),
                candidate("B", 900, "u2"),
                candidate("C", 1200, "u3"),
            ]
        };
        let a = coalescer_key(&entry(list(), 0)).expect("key");
        // Two tokens of one list clicked on different releases never share a resolution.
        assert_ne!(a, coalescer_key(&entry(list(), 1)).expect("key"));
        assert_ne!(
            coalescer_key(&entry(list(), 1)),
            coalescer_key(&entry(list(), 2))
        );
        // The same release clicked through a repeated search (another token, another
        // list) still coalesces.
        let again = Entry {
            token: "other".into(),
            created_at: Timestamp::now(),
            ..entry(
                vec![candidate("B", 900, "u2"), candidate("A", 1000, "u1")],
                0,
            )
        };
        assert_eq!(coalescer_key(&entry(list(), 1)), coalescer_key(&again));
        // Another profile with the same content id keeps its own.
        let other_profile = Entry {
            profile_token: "tok2".into(),
            ..entry(list(), 0)
        };
        assert_ne!(Some(a), coalescer_key(&other_profile));
        // No content group, no coalescing.
        let no_id = Entry {
            id: String::new(),
            ..entry(list(), 0)
        };
        assert_eq!(coalescer_key(&no_id), None);
    }

    #[test]
    fn a_published_stream_carries_the_leader_sidecar_verdict() {
        let mut pv = PreVerifyResult {
            candidate: candidate("A", 1000, "u1"),
            nzb_bytes: None,
            verdict: Verdict::Available,
            responder_host: None,
            has_sidecar_subs: true,
            doc: None,
        };
        match published_stream(&pv) {
            Published::Stream {
                url,
                has_sidecar_subs,
            } => {
                assert_eq!(url, "u1");
                assert!(has_sidecar_subs, "a follower must see the leader's verdict");
            }
            Published::Queue(_) => panic!("a stream winner publishes a stream"),
        }
        pv.has_sidecar_subs = false;
        assert!(matches!(
            published_stream(&pv),
            Published::Stream {
                has_sidecar_subs: false,
                ..
            }
        ));
    }

    #[test]
    fn only_filler_at_every_provider_marks_the_candidate_failed() {
        let filler = head_failed(HeadFailure::ZeroFilled);
        assert_eq!(filler.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            commit_reason_of_unservable(&filler),
            CommitReason::QueueFailed
        );
        // A read that failed once marks nothing, and so does a 503 of unknown cause.
        let once = head_failed(HeadFailure::Unreadable);
        assert_eq!(once.status(), StatusCode::SERVICE_UNAVAILABLE);
        assert_eq!(
            commit_reason_of_unservable(&once),
            CommitReason::HeadUnreadable
        );
        assert_eq!(
            commit_reason_of_unservable(&unservable()),
            CommitReason::HeadUnreadable
        );
    }

    #[test]
    fn play_outcomes_are_counted_per_label() {
        let counters = PlayCounters::default();
        assert_eq!(
            counters.counts(),
            [
                ("streamed", 0),
                ("head", 0),
                ("unservable", 0),
                ("range_unsatisfiable", 0)
            ]
        );
        counters.record(PlayOutcome::Streamed);
        counters.record(PlayOutcome::RangeUnsatisfiable);
        assert_eq!(
            counters.counts(),
            [
                ("streamed", 1),
                ("head", 0),
                ("unservable", 0),
                ("range_unsatisfiable", 1)
            ]
        );
    }

    #[test]
    fn archive_geometry_key_hashes_the_segments_covering_the_member() {
        let part = |ids: &[&str]| FilePart {
            segments: Segments {
                items: ids
                    .iter()
                    .map(|id| Segment {
                        id: (*id).to_owned(),
                        size: 700,
                        fallbacks: Vec::new(),
                    })
                    .collect(),
                ..Segments::default()
            },
            offset: 0,
            data: ByteRange {
                start: 0,
                end: 700 * u64::try_from(ids.len()).unwrap(),
            },
            split_after: false,
            proof: None,
        };
        let meta = FileMeta::Multipart(MultipartFile {
            unverified: None,
            parts: vec![part(&["a@x", "b@x"]), part(&["c@x"])],
            crypt: None,
        });
        assert_eq!(
            archive_geometry_key(&meta),
            nzb::content_hash_of(["a@x", "b@x", "c@x"].into_iter()),
            "the member is keyed by the ids of every volume its parts cover"
        );
        assert_ne!(
            archive_geometry_key(&meta),
            nzb::content_hash_of(["a@x", "b@x"].into_iter()),
            "a member of only the first volume is keyed by its own ids"
        );
    }

    #[test]
    fn a_failed_head_read_is_named_by_how_it_failed() {
        assert_eq!(head_failure_kind(true, true), "deadline");
        assert_eq!(head_failure_kind(false, true), "read_error");
        assert_eq!(head_failure_kind(false, false), "empty_read");
    }

    #[tokio::test]
    async fn budget_token_cancels_when_the_budget_elapses() {
        // The leader, follower and failover paths all hand this token to their watch
        // tasks; it must cancel when the play budget ends (#294, #305, #383).
        let ct = budget_token(Duration::from_millis(100));
        assert!(!ct.is_cancelled());
        tokio::time::sleep(Duration::from_millis(400)).await;
        assert!(ct.is_cancelled());
    }

    #[test]
    fn nzb_fetch_budget_leaves_room_in_the_total_budget() {
        let mut play = PlaySettings::default();
        // Defaults: 30 s fetch inside a 30 s total budget leaves the 5 s reserve.
        assert_eq!(nzb_fetch_budget(&play), Duration::from_secs(25));
        play.total_budget_seconds = 60;
        assert_eq!(nzb_fetch_budget(&play), Duration::from_secs(30));
        play.nzb_fetch_timeout_seconds = 10;
        assert_eq!(nzb_fetch_budget(&play), Duration::from_secs(10));
        // A tiny total budget still gets a 1 s fetch, never zero.
        play.total_budget_seconds = 3;
        assert_eq!(nzb_fetch_budget(&play), Duration::from_secs(1));
    }

    #[test]
    fn the_fetch_failure_names_the_setting_that_lifts_the_budget() {
        let mut play = PlaySettings::default();
        // Defaults: the total budget caps the 30 s fetch at 25 s, so it is the knob.
        assert_eq!(nzb_fetch_budget_setting(&play), "play.total_budget_seconds");
        play.total_budget_seconds = 60;
        assert_eq!(
            nzb_fetch_budget_setting(&play),
            "play.nzb_fetch_timeout_seconds"
        );
        play.total_budget_seconds = 35;
        assert_eq!(
            nzb_fetch_budget_setting(&play),
            "play.total_budget_seconds",
            "exactly at the cap, a longer fetch needs a longer total budget"
        );
        play.total_budget_seconds = 36;
        assert_eq!(
            nzb_fetch_budget_setting(&play),
            "play.nzb_fetch_timeout_seconds"
        );
        // A total budget below the reserve: only the total budget lifts the 1 s floor.
        play.total_budget_seconds = 3;
        assert_eq!(nzb_fetch_budget_setting(&play), "play.total_budget_seconds");
    }

    #[test]
    fn the_age_falls_back_to_the_usenet_date() {
        let mut c = candidate("t", 1, "u");
        let two_days_ago = Timestamp::now() - jiff::SignedDuration::from_secs(2 * 86_400 + 60);
        assert!(!build_description(&c, "idx", 1, false, false, &[], &[]).contains('📅'));
        c.usenet_date = Some(two_days_ago);
        assert!(build_description(&c, "idx", 1, false, false, &[], &[]).contains("📅 2d"));
        c.posted = Some(Timestamp::now() - jiff::SignedDuration::from_secs(3 * 86_400 + 60));
        assert!(build_description(&c, "idx", 1, false, false, &[], &[]).contains("📅 3d"));
    }

    fn candidate(title: &str, size: i64, nzb_url: &str) -> Candidate {
        Candidate {
            indexer_name: "idx".into(),
            indexer_user_agent: "ua".into(),
            nzb_url: nzb_url.into(),
            title: title.into(),
            size,
            posted: None,
            usenet_date: None,
            poster: None,
            grabs: None,
            password: None,
            proxy_url: None,
            source_indexer_name: None,
            language: None,
            subs: None,
            info_hash: None,
            verified_available: false,
            details_url: None,
            copy_of: None,
        }
    }

    fn outcome(urls: &[&str]) -> infinidysk_profiles::SearchOutcome {
        infinidysk_profiles::SearchOutcome {
            profile_token: "tok".into(),
            r#type: "movie".into(),
            id: "tt1".into(),
            candidates: urls.iter().map(|u| candidate(u, 1, u)).collect(),
            play_tokens: urls.iter().map(|u| format!("pt-{u}")).collect(),
        }
    }

    #[test]
    fn hide_known_dead_drops_dead_candidates_with_their_play_tokens() {
        let mut result = outcome(&["a", "b", "c", "d"]);
        let hidden = hide_known_dead(&mut result, |c| c.nzb_url == "b" || c.nzb_url == "d");
        assert_eq!(hidden, 2);
        let urls: Vec<&str> = result
            .candidates
            .iter()
            .map(|c| c.nzb_url.as_str())
            .collect();
        assert_eq!(urls, ["a", "c"]);
        assert_eq!(result.play_tokens, ["pt-a", "pt-c"]);
    }

    #[test]
    fn hide_known_dead_keeps_the_list_when_every_candidate_is_dead() {
        let mut result = outcome(&["a", "b"]);
        assert_eq!(hide_known_dead(&mut result, |_| true), 0);
        assert_eq!(result.candidates.len(), 2);
        assert_eq!(result.play_tokens, ["pt-a", "pt-b"]);
    }

    #[test]
    fn hide_known_dead_leaves_a_clean_list_alone() {
        let mut result = outcome(&["a", "b"]);
        assert_eq!(hide_known_dead(&mut result, |_| false), 0);
        assert_eq!(result.candidates.len(), 2);
    }

    #[test]
    fn stream_wait_budget_stays_inside_the_deadline() {
        let ms = Duration::from_millis;
        // Search was quick: the full wait fits.
        assert_eq!(
            stream_wait_budget(ms(2000), ms(4000), ms(500)),
            Some(ms(2000))
        );
        // Search was slow: only what is left before the deadline.
        assert_eq!(
            stream_wait_budget(ms(2000), ms(4000), ms(3200)),
            Some(ms(800))
        );
        // Deadline already passed, or waiting is off: no wait.
        assert_eq!(stream_wait_budget(ms(2000), ms(4000), ms(4000)), None);
        assert_eq!(stream_wait_budget(ms(2000), ms(4000), ms(6000)), None);
        assert_eq!(stream_wait_budget(Duration::ZERO, ms(4000), ms(0)), None);
    }

    fn entry(candidates: Vec<Candidate>, start_index: usize) -> Entry {
        Entry {
            token: format!("token{start_index}"),
            candidates: Arc::new(candidates),
            start_index,
            r#type: "movie".into(),
            profile_token: "tok".into(),
            id: "tt1".into(),
            created_at: Timestamp::now(),
        }
    }

    #[test]
    fn fallback_queue_keeps_primary_first_and_orders_by_size_proximity() {
        let e = entry(
            vec![
                candidate("A", 1000, "u1"),
                candidate("B", 900, "u2"),
                candidate("C", 1200, "u3"),
                candidate("D", 800, "u4"),
            ],
            0,
        );
        let q = build_fallback_queue(
            &e,
            None,
            false,
            &[],
            QualitySortMode::Off,
            &Rules::default(),
        );
        let urls: Vec<&str> = q.iter().map(|c| c.nzb_url.as_str()).collect();
        assert_eq!(urls, ["u1", "u2", "u4", "u3"]);
    }

    fn resume(anchor: Option<u64>, until: Instant) -> Resume {
        let old = timeline::SeekIndex::new(
            vec![(0, 1000), (10_000, 500_000_000), (20_000, 1_000_000_000)],
            1_500_000_000,
            false,
        )
        .unwrap();
        let new = timeline::SeekIndex::new(
            vec![(0, 100), (5_000, 2_000), (15_000, 9_000)],
            20_000,
            true,
        )
        .unwrap();
        Resume {
            to: Arc::new(new),
            from: vec![Arc::new(Predecessor {
                etag: Some(HeaderValue::from_static("\"old\"")),
                index: Arc::new(old),
                anchor,
                until,
                taken: AtomicBool::new(false),
            })],
        }
    }

    fn request(range: Option<&str>, if_range: Option<&str>) -> HeaderMap {
        let mut headers = HeaderMap::new();
        if let Some(range) = range {
            headers.insert(header::RANGE, HeaderValue::from_str(range).unwrap());
        }
        if let Some(if_range) = if_range {
            headers.insert(header::IF_RANGE, HeaderValue::from_str(if_range).unwrap());
        }
        headers
    }

    #[test]
    fn a_reconnect_with_the_old_etag_continues_at_the_same_time() {
        let resume = resume(None, Instant::now());
        // 500 MB into the old file is ten seconds: the keyframe at five seconds is the
        // last one before it in the new file.
        let headers = request(Some("bytes=500000000-"), Some("\"old\""));
        assert_eq!(resume.start_for(&headers), Some(2_000));
        // As often as the player asks, and with the tag unquoted: 750 MB is 15 s.
        let headers = request(Some("bytes=750000000-"), Some("old"));
        assert_eq!(resume.start_for(&headers), Some(9_000));
        // A tag the swap does not know, no range and a bounded range map nothing.
        assert_eq!(
            resume.start_for(&request(Some("bytes=5-"), Some("\"x\""))),
            None
        );
        assert_eq!(resume.start_for(&request(None, Some("\"old\""))), None);
        assert_eq!(
            resume.start_for(&request(Some("bytes=0-99"), Some("\"old\""))),
            None
        );
    }

    #[test]
    fn a_reconnect_without_validator_is_taken_for_the_continuation_once() {
        let window = Instant::now() + Duration::from_secs(60);
        let resume = resume(Some(600_000_000), window);
        let headers = request(Some("bytes=500000000-"), None);
        assert_eq!(resume.start_for(&headers), Some(2_000));
        // A second request is a seek into the new file, whatever its offset.
        assert_eq!(resume.start_for(&headers), None);
    }

    #[test]
    fn a_request_far_from_where_the_reader_stood_is_a_seek_into_the_new_file() {
        let window = Instant::now() + Duration::from_secs(60);
        let resume = resume(Some(900_000_000), window);
        // Ahead of the reader, or more than what a player buffers behind it.
        assert_eq!(
            resume.start_for(&request(Some("bytes=950000000-"), None)),
            None
        );
        assert_eq!(resume.start_for(&request(Some("bytes=1000-"), None)), None);
        assert_eq!(resume.start_for(&request(Some("bytes=-5000"), None)), None);
        // Past the window, the same request maps nothing.
        let late = self::resume(Some(900_000_000), Instant::now());
        assert_eq!(
            late.start_for(&request(Some("bytes=800000000-"), None)),
            None
        );
    }

    #[test]
    fn a_swap_prefers_candidates_the_open_reader_can_take_over_byte_for_byte() {
        let queue = vec![
            candidate("small", 800_000_000, "u1"),
            candidate("same", 6_200_000_000, "u2"),
            candidate("big", 9_000_000_000, "u3"),
            candidate("nearly", 6_201_000_000, "u4"),
            candidate("unknown", 0, "u5"),
        ];
        let urls = |q: Vec<Candidate>| q.into_iter().map(|c| c.nzb_url).collect::<Vec<_>>();
        // Compatible ones first; the rest keeps its order and nothing is dropped.
        assert_eq!(
            urls(prefer_byte_compatible(queue.clone(), 6_200_000_000)),
            ["u2", "u4", "u1", "u3", "u5"]
        );
        // Nothing is known about the running release: the order stands.
        assert_eq!(
            urls(prefer_byte_compatible(queue, 0)),
            ["u1", "u2", "u3", "u4", "u5"]
        );
    }

    #[test]
    fn fallback_queue_applies_preferred_order() {
        let e = entry(
            vec![
                candidate("A", 1000, "u1"),
                candidate("B", 900, "u2"),
                candidate("C", 800, "u3"),
            ],
            0,
        );
        // Reported order ranks u3 first among the non-primary candidates.
        let order = vec![
            preferred::release_identity_key(1000, None, None, Some("u1")),
            preferred::release_identity_key(800, None, None, Some("u3")),
            preferred::release_identity_key(900, None, None, Some("u2")),
        ];
        let q = build_fallback_queue(
            &e,
            Some(&order),
            false,
            &[],
            QualitySortMode::Off,
            &Rules::default(),
        );
        let urls: Vec<&str> = q.iter().map(|c| c.nzb_url.as_str()).collect();
        assert_eq!(urls, ["u1", "u3", "u2"]);
    }

    #[test]
    fn fallback_queue_prefers_matching_subtitle_language() {
        let mut primary = candidate("A", 1000, "u1");
        primary.subs = Some("de".into());
        let mut with_de = candidate("B", 900, "u2");
        with_de.subs = Some("de".into());
        let mut with_en = candidate("C", 800, "u3");
        with_en.subs = Some("en".into());
        let plain = candidate("D", 700, "u4");
        let e = entry(vec![primary, with_de, with_en, plain], 0);
        let q = build_fallback_queue(&e, None, true, &[], QualitySortMode::Off, &Rules::default());
        let urls: Vec<&str> = q.iter().map(|c| c.nzb_url.as_str()).collect();
        assert_eq!(urls, ["u1", "u2", "u3", "u4"]);
    }

    /// #1256: what the profile's rules prefer is tried first; the base order breaks ties.
    #[test]
    fn fallback_queue_follows_the_profile_rules() {
        let e = entry(
            vec![
                candidate("Title.720p", 1000, "u1"),
                candidate("Title.1080p.x264", 990, "u2"),
                candidate("Title.1080p.x265", 500, "u3"),
                candidate("Title.2160p", 400, "u4"),
            ],
            0,
        );
        let rules = Rules {
            video_codec: Rule {
                prefer: vec![infinidysk_search::rules::Codec::Hevc],
                ..Rule::default()
            },
            sort_order: vec![infinidysk_search::rules::SortKey::Resolution],
            ..Rules::default()
        };
        let q = build_fallback_queue(&e, None, false, &[], QualitySortMode::Off, &rules);
        let urls: Vec<&str> = q.iter().map(|c| c.nzb_url.as_str()).collect();
        assert_eq!(urls, ["u1", "u3", "u4", "u2"]);
    }

    #[test]
    fn stream_label_values_come_from_the_release_name() {
        let profile = Profile {
            stream_name_template: "{resolution}".to_owned(),
            ..Profile::default()
        };
        let c = candidate("Title.2160p.WEB-DL.DV.HDR10.HEVC.Atmos-GrP", 0, "u");
        let known = Markers {
            in_library: true,
            verified_available: false,
            audio_languages: &["de".to_owned(), "en".to_owned()],
        };
        let value = |name: &str| label_value(name, &c, "one", &profile, &known);
        for (name, wanted) in [
            ("indexer", "one"),
            ("resolution", "2160p"),
            ("group", "GrP"),
            ("hdr", "Dolby Vision HDR10"),
            ("codec", "HEVC"),
            ("audio", "Atmos"),
            ("languages", "de, en"),
            ("state", "⚡ Ready"),
            // No size, and no patterns to score with.
            ("size", ""),
            ("score", ""),
        ] {
            assert_eq!(value(name), wanted, "{name}");
        }
        // Every placeholder the save accepts has a value here or is empty on purpose.
        for name in labels::PLACEHOLDERS {
            let _ = value(name);
        }
    }

    #[test]
    fn fallback_queue_tries_higher_pattern_scores_first() {
        let e = entry(
            vec![
                candidate("A", 1000, "u1"),
                candidate("B", 900, "u2"),
                candidate("C.goodtag", 800, "u3"),
            ],
            0,
        );
        let rules = Rules {
            patterns: vec![infinidysk_search::rules::Pattern {
                name: "good".to_owned(),
                pattern: "goodtag".to_owned(),
                score: 5,
            }],
            ..Rules::default()
        };
        let q = build_fallback_queue(&e, None, false, &[], QualitySortMode::Off, &rules);
        let urls: Vec<&str> = q.iter().map(|c| c.nzb_url.as_str()).collect();
        // The clicked release stays first; the rest follow the score.
        assert_eq!(urls, ["u1", "u3", "u2"]);
    }

    #[test]
    fn fallback_queue_ranks_preferred_audio_language_first() {
        let e = entry(
            vec![
                candidate("A", 1000, "u1"),
                candidate("B.2160p", 900, "u2"),
                candidate("C.German.1080p", 800, "u3"),
            ],
            0,
        );
        let mut c_lang = |c: &Candidate| c.clone();
        let _ = &mut c_lang;
        let mut e = e;
        Arc::get_mut(&mut e.candidates).unwrap()[1].language = Some("en".into());
        Arc::get_mut(&mut e.candidates).unwrap()[2].language = Some("de".into());
        let q = build_fallback_queue(
            &e,
            None,
            false,
            &["de".to_owned()],
            QualitySortMode::Off,
            &Rules::default(),
        );
        let urls: Vec<&str> = q.iter().map(|c| c.nzb_url.as_str()).collect();
        assert_eq!(urls, ["u1", "u3", "u2"]);
    }

    fn item(name: &str, size: u64) -> Item {
        Item {
            id: ItemId::new(),
            parent: None,
            name: name.to_owned(),
            path: format!("/content/movie/x/{name}"),
            kind: infinidysk_core::ItemKind::NzbFile,
            size: Some(size),
            meta_blob: None,
            nzb_blob: None,
            created_at: 0,
            release_date: None,
            health_state: infinidysk_db::HealthState::Healthy,
            encrypted: false,
            pinned: false,
        }
    }

    #[test]
    fn video_selection_prefers_episode_match_then_token_overlap_and_skips_decoys() {
        let ep = item("Show.S01E02.1080p.mkv", 4_000);
        let other = item("Show.S01E01.1080p.mkv", 3_900);
        let decoy = item("Show.S01E02.unpack.mkv", 9_999);
        let sample = item("Show.S01E02.sample.mkv", 10);
        let videos = vec![&ep, &other, &decoy, &sample];
        let best = select_best_video(
            &videos,
            Some(Wanted::new(1, 2)),
            Some("Show.S01E02.1080p.WEB-DL"),
        );
        assert_eq!(best.map(|b| b.name.as_str()), Some("Show.S01E02.1080p.mkv"));
    }

    #[test]
    fn a_numbered_download_without_the_episode_has_no_video_for_it() {
        let first = item("Show.S01E01.mkv", 4_000);
        let second = item("Show.S01E02.mkv", 3_900);
        let videos = vec![&first, &second];
        let best = select_best_video(&videos, Some(Wanted::new(1, 3)), Some("Show.S01.1080p"));
        assert_eq!(best.map(|b| b.name.as_str()), None);
        let sample = item("Show.S01E03-sample.mkv", 40);
        let sampled = vec![&first, &sample];
        let best = select_best_video(&sampled, Some(Wanted::new(1, 3)), Some("Show.S01.1080p"));
        assert_eq!(best.map(|b| b.name.as_str()), None);
    }

    #[test]
    fn video_selection_falls_back_to_largest_non_decoy() {
        let a = item("Release.A.mkv", 100);
        let b = item("Release.B.mkv", 500);
        let decoy = item("Release.unpack.mkv", 9_999);
        let videos = vec![&a, &b, &decoy];
        // v1 returns None when no file token overlaps the clicked title.
        let best = select_best_video(&videos, None, Some("Unrelated Title XYZ"));
        assert_eq!(best.map(|x| x.name.as_str()), None);
        // With overlap, the tie breaks to the larger file; the decoy never wins.
        let best = select_best_video(&videos, None, Some("Release.B.2024.WEB-DL"));
        assert_eq!(best.map(|x| x.name.as_str()), Some("Release.B.mkv"));
    }

    #[test]
    fn sample_and_decoy_detection() {
        assert!(looks_like_sample_name("Show.S01E01.sample.mkv"));
        assert!(looks_like_sample_name("sample-Show.mkv"));
        assert!(!looks_like_sample_name("Resampled.mkv"));
        assert!(is_probably_decoy("x.unpack.mkv"));
        assert!(is_probably_decoy("rickroll.mkv"));
        assert!(!is_probably_decoy("Unpacked.2017.mkv"));
        assert!(is_sample_file("a.sample.mkv", 10, 100));
        assert!(!is_sample_file("a.sample.mkv", 50, 100));
        assert!(!is_sample_file("a.mkv", 10, 100));
    }

    #[test]
    fn path_prefix_combines_configured_and_forwarded() {
        let headers = HeaderMap::new();
        assert_eq!(
            public_path_prefix(&headers, "http://x/", &Uri::from_static("http://x/")),
            ""
        );
        let mut h2 = HeaderMap::new();
        h2.insert("x-forwarded-prefix", HeaderValue::from_static("/dysk"));
        assert_eq!(
            public_path_prefix(
                &h2,
                "https://example.com/app",
                &Uri::from_static("http://x/")
            ),
            "/app/dysk"
        );
        assert_eq!(
            public_path_prefix(
                &h2,
                "https://example.com/app/dysk",
                &Uri::from_static("http://x/")
            ),
            "/app/dysk"
        );
    }

    #[test]
    fn video_extension_filter() {
        assert!(is_video_file("a/b/movie.MKV"));
        assert!(is_video_file("movie.mp4"));
        assert!(!is_video_file("movie.rmvb"));
        assert!(!is_video_file("movie.nzb"));
        assert!(!is_video_file("noext"));
    }

    #[test]
    fn format_bytes_and_age() {
        assert_eq!(format_bytes(0), "?");
        assert_eq!(format_bytes(512), "512 B");
        assert_eq!(format_bytes(5 * 1024 * 1024), "5 MB");
        assert_eq!(format_bytes(3 * 1024 * 1024 * 1024), "3 GB");
        assert_eq!(
            format_age(jiff::SignedDuration::from_secs(400 * 86_400)),
            "1y"
        );
        assert_eq!(
            format_age(jiff::SignedDuration::from_secs(2 * 86_400)),
            "2d"
        );
        assert_eq!(format_age(jiff::SignedDuration::from_secs(3 * 3_600)), "3h");
        assert_eq!(format_age(jiff::SignedDuration::ZERO), "1m");
    }

    #[test]
    fn archive_inspect_cap_scales_with_declared_size() {
        let settings = PlayView::default();
        assert_eq!(
            settings.play.archive_inspect_timeout_seconds(),
            20,
            "default base cap"
        );
        assert_eq!(
            settings.play.archive_inspect_timeout_seconds_per_gb(),
            2,
            "default per-GB knob"
        );
        // Below 1 GB the cap is the flat base.
        assert_eq!(
            archive_inspect_cap(&settings, 999_999_999),
            Duration::from_secs(20)
        );
        // Each declared GB adds the per-GB seconds; GB are decimal (10^9 bytes).
        assert_eq!(
            archive_inspect_cap(&settings, 10 * GB),
            Duration::from_secs(40)
        );
        // The base and per-GB knobs clamp to their ranges.
        let clamped = PlayView {
            play: infinidysk_settings::Play {
                archive_inspect_timeout_seconds: 10_000,
                archive_inspect_timeout_seconds_per_gb: 500,
                ..Default::default()
            },
            ..Default::default()
        };
        assert_eq!(archive_inspect_cap(&clamped, GB).as_secs(), 600 + 60);
        // Saturates instead of overflowing on absurd declared sizes.
        assert_eq!(
            archive_inspect_cap(&settings, u64::MAX),
            Duration::from_secs(20u64.saturating_add(2u64.saturating_mul(u64::MAX / GB)))
        );
    }

    #[test]
    fn declared_bytes_sum_segments_saturating() {
        let doc = nzb::Nzb {
            meta: Vec::new(),
            files: vec![
                nzb::File {
                    subject: "a".into(),
                    date: None,
                    segments: vec![
                        nzb::Segment {
                            id: "x".into(),
                            bytes: 700_000_000,
                            number: 1,
                            disputed: false,
                        },
                        nzb::Segment {
                            id: "y".into(),
                            bytes: 700_000_000,
                            number: 2,
                            disputed: false,
                        },
                    ],
                    gap: false,
                },
                nzb::File {
                    subject: "b".into(),
                    date: None,
                    segments: vec![nzb::Segment {
                        id: "z".into(),
                        bytes: u32::MAX,
                        number: 1,
                        disputed: false,
                    }],
                    gap: false,
                },
            ],
        };
        assert_eq!(
            nzb_declared_bytes(&doc),
            1_400_000_000 + u64::from(u32::MAX)
        );
    }

    /// #1259: the next number of the season, then the next season's first; anime ids
    /// count on without seasons.
    #[test]
    fn next_episode_ids_follow_the_id_scheme() {
        assert_eq!(next_episode_ids("tt1:2:9"), ["tt1:2:10", "tt1:3:1"]);
        assert_eq!(
            next_episode_ids("search:title:1:1"),
            ["search:title:1:2", "search:title:2:1"]
        );
        assert_eq!(next_episode_ids("kitsu:123:5"), ["kitsu:123:6"]);
        assert_eq!(next_episode_ids("tt1"), [] as [String; 0]);
    }

    #[test]
    fn a_release_counts_as_played_only_after_enough_bytes_and_time() {
        let big = 1 << 30;
        assert!(played_enough(PLAYED_BYTES, big, PLAYED_FOR));
        assert!(!played_enough(PLAYED_BYTES - 1, big, PLAYED_FOR));
        assert!(!played_enough(big, big, Duration::from_secs(19)));
        assert!(played_enough(500, 1000, PLAYED_FOR), "half of a small file");
        assert!(!played_enough(0, 0, PLAYED_FOR));
    }

    #[test]
    fn content_group_key_format() {
        assert_eq!(
            content_group_key("movie", "tt1"),
            Some("movie:tt1".to_owned())
        );
        assert_eq!(content_group_key("", "tt1"), None);
        assert_eq!(content_group_key("movie", "  "), None);
    }
}
