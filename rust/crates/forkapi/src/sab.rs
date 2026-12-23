//! The SABnzbd API at `/api?mode=…`, as Sonarr, Radarr and friends call it.
//!
//! Parameters come from the query string, then the form body; empty values count as absent.
//! Every response is JSON, whatever `output` asks for.
//!
//! Split out of the `infinidysk` binary crate (#394). The queue, the provider client and
//! the search service are handles from the lower crates; the settings snapshot, the
//! metrics history, the event ring, the NZB fetcher and the Arr-probe bookkeeping reach
//! this module through the [`ForkContext`] seam, so routes, gates and response shapes
//! stay byte-identical.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::Arc;
use std::sync::atomic::{AtomicI64, Ordering};
use std::time::Duration;

use axum::Router;
use axum::extract::{DefaultBodyLimit, FromRequest, Multipart, Query, Request, State};
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::{Form, Json};
use infinidysk_core::{JobId, name::fold};
use infinidysk_db::{
    Forward, ForwardState, HistoryEntry, HistoryQuery, JobStatus, QueueEntry, now_ms,
};
use infinidysk_nntp::{Client, ProviderStats, WorkloadStats};
use infinidysk_profiles::SearchService;
use infinidysk_profiles::hits::HitType;
use infinidysk_queue::SubmissionName;
use infinidysk_queue::import::Snapshot;
use infinidysk_queue::{Queue, Submission, service};
use jiff::Span;
use jiff::tz::TimeZone;
use serde::Deserialize;
use serde_json::{Map, Value, json};
use uuid::Uuid;

use crate::{ForkContext, ProviderHour, SabView};

/// The SABnzbd version we answer as. `assets/api-docs/sab.json` states it too.
pub const VERSION: &str = "4.5.1";
pub const MAX_NZB: usize = infinidysk_queue::nzb::MAX_UPLOAD;
const MAX_NAME: usize = 255;
const HISTORY_CAP: usize = 10_000;
const AUTH_WARN_EVERY_MS: i64 = 5 * 60 * 1000;
/// Local days of per-provider traffic the `server_stats` answer lists, today included.
const STATS_DAYS: i64 = 30;
/// The modes answered, besides `config`, which is answered only with `name=speedlimit`.
/// `assets/api-docs/sab.json` documents each one.
pub const MODES: [&str; 14] = [
    "version",
    "get_config",
    "get_cats",
    "status",
    "fullstatus",
    "addfile",
    "addurl",
    "queue",
    "history",
    "retry",
    "pause",
    "resume",
    "server_stats",
    "warnings",
];
const FOLDER_GONE: &str = "Download folder no longer exists.";

/// Shared state for the SAB routes: the lower-crate handles plus the [`ForkContext`] seam.
pub struct Sab {
    pub queue: Arc<Queue>,
    /// Provider counters behind `server_stats` and the per-server part of `status`.
    client: Arc<Client>,
    /// Shared with the search routes: records indexer download hits on `addurl` and
    /// attributes the grab to the indexer whose host serves the NZB URL (v1 behavior).
    search: Arc<SearchService>,
    /// Settings, metrics history, the event ring and the NZB fetcher.
    ctx: Arc<dyn ForkContext>,
    last_auth_warning: AtomicI64,
}

/// What the SAB API is built from.
pub struct Parts {
    pub queue: Arc<Queue>,
    pub client: Arc<Client>,
    pub search: Arc<SearchService>,
    pub ctx: Arc<dyn ForkContext>,
}

impl Sab {
    #[must_use]
    pub fn new(parts: Parts) -> Self {
        let Parts {
            queue,
            client,
            search,
            ctx,
        } = parts;
        Self {
            queue,
            client,
            search,
            ctx,
            last_auth_warning: AtomicI64::new(i64::MIN),
        }
    }
}

/// `/sabnzbd/api` is the path under SABnzbd's default URL base, so an Arr set up for
/// SABnzbd works with its URL base left as it is.
pub fn router(state: Arc<Sab>) -> Router {
    Router::new()
        .route("/api", axum::routing::get(api).post(api))
        .route("/sabnzbd/api", axum::routing::get(api).post(api))
        .layer(DefaultBodyLimit::max(MAX_NZB))
        .with_state(state)
}

enum Fail {
    Bad(String),
    Auth(&'static str),
    Internal,
}

impl From<infinidysk_db::Error> for Fail {
    fn from(error: infinidysk_db::Error) -> Self {
        tracing::warn!(reason = %error, "SAB API request failed");
        Self::Internal
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        let (code, error) = match self {
            Self::Bad(msg) => (StatusCode::BAD_REQUEST, msg),
            Self::Auth(msg) => (StatusCode::UNAUTHORIZED, msg.to_owned()),
            Self::Internal => (
                StatusCode::INTERNAL_SERVER_ERROR,
                "An internal server error occurred.".to_owned(),
            ),
        };
        (code, Json(json!({ "status": false, "error": error }))).into_response()
    }
}

fn bad(msg: &str) -> Fail {
    Fail::Bad(msg.to_owned())
}

#[derive(Default)]
struct Params {
    pairs: Vec<(String, String)>,
    nzb: Option<(String, Vec<u8>)>,
    /// `nzo_ids` from a JSON body.
    json_ids: Vec<String>,
}

#[derive(Deserialize)]
struct JsonIds {
    #[serde(default)]
    nzo_ids: Vec<String>,
}

impl Params {
    async fn read(req: Request) -> Result<Self, Fail> {
        let mut params = Self {
            pairs: Query::<Vec<(String, String)>>::try_from_uri(req.uri())
                .map_err(|_| bad("Invalid query string"))?
                .0,
            ..Self::default()
        };
        let kind = req
            .headers()
            .get(header::CONTENT_TYPE)
            .and_then(|v| v.to_str().ok())
            .unwrap_or_default()
            .to_ascii_lowercase();
        if kind.starts_with("multipart/form-data") {
            let mut form = Multipart::from_request(req, &())
                .await
                .map_err(|_| bad("Invalid multipart body"))?;
            while let Some(field) = form
                .next_field()
                .await
                .map_err(|_| bad("Invalid multipart body"))?
            {
                let name = field.name().unwrap_or_default().to_owned();
                let file_name = field.file_name().map(str::to_owned);
                let is_nzb_file = name.eq_ignore_ascii_case("nzbFile");
                match file_name {
                    Some(file_name) if is_nzb_file || name.eq_ignore_ascii_case("name") => {
                        let data = field.bytes().await.map_err(|_| bad("Invalid nzbFile"))?;
                        if is_nzb_file || params.nzb.is_none() {
                            params.nzb = Some((file_name, Vec::from(data)));
                        }
                    }
                    _ => {
                        let value = field.text().await.map_err(|_| bad("Invalid form field"))?;
                        params.pairs.push((name, value));
                    }
                }
            }
        } else if kind.starts_with("application/x-www-form-urlencoded") {
            let Form(pairs) = Form::<Vec<(String, String)>>::from_request(req, &())
                .await
                .map_err(|_| bad("Invalid form body"))?;
            params.pairs.extend(pairs);
        } else if kind.starts_with("application/json") {
            let Json(body) = Json::<JsonIds>::from_request(req, &())
                .await
                .map_err(|_| bad("Invalid JSON body"))?;
            params.json_ids = body.nzo_ids;
        }
        Ok(params)
    }

    /// Keys match case-insensitively, like the original's request collections.
    fn get(&self, key: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(k, v)| k.eq_ignore_ascii_case(key) && !v.is_empty())
            .map(|(_, v)| v.as_str())
    }

    /// Every `value` token plus JSON `nzo_ids`, trimmed.
    fn values(&self) -> impl Iterator<Item = &str> {
        self.pairs
            .iter()
            .filter(|(k, _)| k.eq_ignore_ascii_case("value"))
            .flat_map(|(_, v)| v.split(','))
            .chain(self.json_ids.iter().map(String::as_str))
            .map(str::trim)
            .filter(|v| !v.is_empty())
    }

    fn category(&self, view: &SabView) -> Option<String> {
        let cat = self.get("cat").or_else(|| self.get("category"))?;
        Some(if cat == "*" {
            view.manual_category.clone()
        } else {
            cat.to_owned()
        })
    }

    fn search(&self) -> Option<String> {
        self.get("search")
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(fold)
    }

    fn start(&self) -> Result<usize, Fail> {
        self.get("start").map_or(Ok(0), |s| {
            s.parse::<i64>()
                .map(|n| usize::try_from(n).unwrap_or(0))
                .map_err(|_| bad("Invalid start parameter"))
        })
    }

    /// `None` means unlimited.
    fn limit(&self, key: &str, msg: &str) -> Result<Option<usize>, Fail> {
        self.get(key).map_or(Ok(None), |s| {
            s.parse::<i64>()
                .map(|n| usize::try_from(n).ok().filter(|&n| n > 0))
                .map_err(|_| bad(msg))
        })
    }
}

async fn api(State(state): State<Arc<Sab>>, req: Request) -> Response {
    match handle(&state, req).await {
        Ok(body) => Json(body).into_response(),
        Err(fail) => fail.into_response(),
    }
}

async fn handle(state: &Sab, req: Request) -> Result<Value, Fail> {
    let header_key = req
        .headers()
        .get("x-api-key")
        .and_then(|v| v.to_str().ok())
        .map(str::to_owned);
    // An Arr's probe call carries its nonce; it counts only once the call authorized.
    let probe = state.ctx.sab_probe(req.extensions());
    let p = Params::read(req).await?;
    let view = state.ctx.sab_view().await;
    let mode = p.get("mode").unwrap_or_default();
    let name = p.get("name").unwrap_or_default();
    let known = MODES.contains(&mode) || (mode, name) == ("config", "speedlimit");
    if !known {
        return Err(bad("Invalid mode"));
    }
    let key = header_key.as_deref().or_else(|| p.get("apikey"));
    let unread_client = !view.unread_api_key.is_empty()
        && view.unread_api_key != view.api_key
        && key.is_some_and(|k| same(k.as_bytes(), view.unread_api_key.as_bytes()));
    if mode != "version" {
        if !(unread_client
            && (mode == "addurl" || (matches!(mode, "queue" | "history") && name.is_empty())))
        {
            authorize(state, &view, key, mode)?;
        }
        // Arr discovery only counts a caller with the regular key.
        if !unread_client && let Some(nonce) = probe {
            state.ctx.sab_probe_arrived(&nonce);
        }
    }
    match (mode, name) {
        ("version", _) => Ok(json!({ "status": true, "error": null, "version": VERSION })),
        ("get_config", _) => Ok(get_config(&view)),
        ("get_cats", _) => {
            let cats: Vec<&str> = std::iter::once("*")
                .chain(
                    view.categories
                        .iter()
                        .map(String::as_str)
                        .filter(|c| *c != "*"),
                )
                .collect();
            Ok(json!({ "categories": cats }))
        }
        ("status" | "fullstatus", _) => {
            let servers = servers(state, &view);
            Ok(json!({ "status": {
                "completedir": view.completed_dir,
                "paused": state.queue.is_paused(),
                "speedlimit": "0",
                "speedlimit_abs": "0",
                "servers": servers,
            }}))
        }
        ("server_stats", _) => server_stats(state, &view).await,
        ("warnings", name) => {
            if name == "clear" {
                state.ctx.clear_warnings();
            }
            Ok(warnings(state))
        }
        ("addfile", _) => add_file(state, &view, p).await,
        ("addurl", _) => add_url(state, &view, &p, unread_client).await,
        ("pause" | "resume", _) => {
            state
                .queue
                .set_paused(mode == "pause")
                .await
                .map_err(queue_failed)?;
            Ok(json!({ "status": true, "error": null }))
        }
        // Streaming has no download to throttle; accepted for clients that set it.
        ("config", _) => Ok(json!({ "status": true, "error": null })),
        ("queue", "delete") => delete_queue(state, &p).await,
        ("queue", "pause" | "resume") => {
            let db = state.queue.db();
            let ids = resolve_job_ids(db, p.get("value").unwrap_or_default().split(',')).await?;
            state
                .queue
                .pause_jobs(&ids, name == "pause")
                .await
                .map_err(queue_failed)?;
            let external = db.legacy_external_ids(&ids).await?;
            let ids: Vec<String> = ids
                .iter()
                .map(|id| external.get(id).cloned().unwrap_or_else(|| id.to_string()))
                .collect();
            Ok(json!({ "status": true, "error": null, "nzo_ids": ids }))
        }
        ("queue", _) => list_queue(state, &view, &p).await,
        ("history", "delete") => delete_history(state, &p).await,
        ("retry", _) => retry(state, &p).await,
        _ => list_history(state, &view, &p).await,
    }
}

fn authorize(state: &Sab, view: &SabView, given: Option<&str>, mode: &str) -> Result<(), Fail> {
    let fail = match given {
        None => "API Key Required",
        Some(key) if !view.api_key.is_empty() && same(key.as_bytes(), view.api_key.as_bytes()) => {
            return Ok(());
        }
        Some(_) => "API Key Incorrect",
    };
    let now = now_ms();
    let last = state.last_auth_warning.load(Ordering::Relaxed);
    if now.saturating_sub(last) >= AUTH_WARN_EVERY_MS
        && state
            .last_auth_warning
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::warn!(
            mode,
            reason = fail,
            "SAB API request rejected; update the API key in the download client"
        );
    }
    Err(Fail::Auth(fail))
}

/// Compares two secrets without an early exit, so a timing side channel cannot reveal a
/// shared prefix. Shared with the `auth` and `WebDAV` gates.
pub use infinidysk_core::secret::same;

fn get_config(view: &SabView) -> Value {
    let mut categories = vec![json!({
        "name": "*", "order": 0, "pp": "3", "script": "None", "dir": "", "newzbin": "", "priority": 0,
    })];
    categories.extend(view.categories.iter().map(|c| {
        json!({
            "name": c, "order": 0, "pp": "", "script": "Default", "dir": c, "newzbin": "", "priority": -100,
        })
    }));
    json!({ "config": {
        "misc": {
            "complete_dir": view.completed_dir,
            "pre_check": 0,
            "history_retention": "",
            "history_retention_option": "all",
            "history_retention_number": 1,
            "permissions": view.permissions,
        },
        "categories": categories,
        "servers": [],
    }})
}

const UNITS: [&str; 5] = ["", "K", "M", "G", "T"];

/// Bytes in SABnzbd's `to_units` notation: steps of 1024, no decimal under `M`.
fn sab_units(bytes: u64) -> String {
    if bytes < 1024 {
        return bytes.to_string();
    }
    #[allow(clippy::cast_precision_loss)] // Display only; a rate never needs 53 bits.
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit < UNITS.len() - 1 {
        value /= 1024.0;
        unit += 1;
    }
    let mut decimals = usize::from(unit > 1);
    let mut rounded = round(value, decimals);
    // Rounding can carry into the next unit, which then shows one decimal.
    if rounded >= 1024.0 && unit < UNITS.len() - 1 {
        unit += 1;
        decimals = usize::from(unit > 1);
        rounded = round(rounded / 1024.0, decimals);
    }
    format!("{rounded:.decimals$} {}", UNITS[unit])
}

/// `value` to `decimals` places, so a value rounded up to the next unit is visible.
fn round(value: f64, decimals: usize) -> f64 {
    let scale = 10f64.powi(i32::try_from(decimals).unwrap_or(0));
    (value * scale).round() / scale
}

/// The start of today, of this week (Monday) and of this month in a time zone, and of the
/// first day `daily` lists, as Unix milliseconds. SABnzbd counts its `day`, `week` and
/// `month` the same way, in the server's local time.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Windows {
    day: i64,
    week: i64,
    month: i64,
    first: i64,
}

impl Windows {
    fn of(now_ms: i64, tz: &TimeZone) -> Option<Self> {
        let today = jiff::Timestamp::from_millisecond(now_ms)
            .ok()?
            .to_zoned_datetime(tz.clone())
            .date();
        let start = |date: jiff::civil::Date| {
            let zoned = date.to_zoned_datetime(tz.clone()).ok()?;
            Some(zoned.timestamp().as_millisecond())
        };
        let back = |days: i64| today.checked_sub(Span::new().days(days)).ok();
        Some(Self {
            day: start(today)?,
            week: start(back(i64::from(today.weekday().to_monday_zero_offset()))?)?,
            month: start(today.first_of_month())?,
            first: start(back(STATS_DAYS - 1)?)?,
        })
    }

    /// The oldest hour any window reads.
    fn oldest(&self) -> i64 {
        self.week.min(self.month).min(self.first)
    }
}

/// A local calendar day as `YYYY-MM-DD`, the key of `daily` and the article maps.
fn local_date(at_ms: i64, tz: &TimeZone) -> String {
    jiff::Timestamp::from_millisecond(at_ms)
        .map_or_default(|at| at.to_zoned_datetime(tz.clone()).date().to_string())
}

/// One provider's numbers in the `server_stats` answer.
#[derive(Debug, Default, PartialEq, Eq)]
struct ServerStats {
    day: u64,
    week: u64,
    month: u64,
    /// Since the history began, or since the process started while the history is off.
    total: u64,
    /// Bytes per local day.
    daily: BTreeMap<String, u64>,
    /// Articles asked for per local day.
    articles_tried: BTreeMap<String, u64>,
    /// Of those, the ones the provider did not deliver. A cancelled request is not one:
    /// its reply was drained and never failed.
    articles_failed: BTreeMap<String, u64>,
}

impl ServerStats {
    /// `hours` are one provider's rows of the metrics history, `total` its bytes since the
    /// history began. Rows from the future (a clock that stepped back) are ignored.
    fn of(hours: &[&ProviderHour], total: u64, now_ms: i64, win: &Windows, tz: &TimeZone) -> Self {
        let mut stats = Self {
            total,
            ..Self::default()
        };
        for hour in hours.iter().filter(|h| h.hour_ms <= now_ms) {
            if hour.hour_ms >= win.day {
                stats.day += hour.bytes;
            }
            if hour.hour_ms >= win.week {
                stats.week += hour.bytes;
            }
            if hour.hour_ms >= win.month {
                stats.month += hour.bytes;
            }
            if hour.hour_ms >= win.first {
                let date = local_date(hour.hour_ms, tz);
                *stats.daily.entry(date.clone()).or_default() += hour.bytes;
                *stats.articles_tried.entry(date.clone()).or_default() += hour.tried;
                *stats.articles_failed.entry(date).or_default() += hour.failed;
            }
        }
        stats
    }

    fn json(&self) -> Value {
        // SABnzbd 4 answers `articles_failed` where its own reference lists
        // `articles_success`, so both go out and either client finds its field.
        let success: BTreeMap<&String, u64> = self
            .articles_tried
            .iter()
            .map(|(date, tried)| {
                let failed = self.articles_failed.get(date).copied().unwrap_or(0);
                (date, tried.saturating_sub(failed))
            })
            .collect();
        json!({
            "day": self.day,
            "week": self.week,
            "month": self.month,
            "total": self.total,
            "daily": self.daily,
            "articles_tried": self.articles_tried,
            "articles_success": success,
            "articles_failed": self.articles_failed,
        })
    }
}

/// One entry of `Settings.providers` with whatever the running pools know about it.
struct Configured {
    /// The settings id, as a string; the key the client and the history use.
    key: String,
    /// The display name, or the hostname when none is set.
    name: String,
    enabled: bool,
    priority: u32,
    tls: bool,
    max_connections: usize,
    /// The provider's live counters; none while it is disabled.
    live: Option<ProviderStats>,
    /// The counters it collected while no pool ran for it, so a disabled provider keeps what
    /// it already downloaded instead of falling back to zero.
    stored: Option<Vec<WorkloadStats>>,
}

/// Every configured provider, enabled or not: SABnzbd lists disabled servers too, with
/// `serveractive` false, and the history still knows their past traffic.
fn configured(state: &Sab, view: &SabView) -> Vec<Configured> {
    let mut live: HashMap<String, ProviderStats> = state
        .client
        .stats()
        .into_iter()
        .map(|provider| (provider.key.clone(), provider))
        .collect();
    view.providers
        .iter()
        .map(|provider| {
            let key = provider.key.clone();
            let now = live.remove(&key);
            let stored = if now.is_some() {
                None
            } else {
                state.client.stored_stats(&key)
            };
            Configured {
                name: if provider.name.is_empty() {
                    provider.hostname.clone()
                } else {
                    provider.name.clone()
                },
                enabled: provider.enabled,
                priority: provider.priority,
                tls: provider.tls,
                max_connections: provider.max_connections,
                live: now,
                stored,
                key,
            }
        })
        .collect()
}

/// A key for the `servers` maps. SABnzbd keys a server by its name, but two providers may
/// share one, so a repeated name carries the provider's id to keep both entries.
fn unique_name(taken: &mut HashSet<String>, name: &str, key: &str) -> String {
    if taken.insert(name.to_owned()) {
        return name.to_owned();
    }
    let mut candidate = format!("{name} ({})", key.get(..8).unwrap_or(key));
    let mut count = 2;
    loop {
        if taken.insert(candidate.clone()) {
            return candidate;
        }
        candidate = format!("{name} ({count})");
        count += 1;
    }
}

/// SABnzbd's `server_stats`: per provider the bytes downloaded today, this week and this
/// month in the server's local time, the bytes since the history began, the days behind
/// those windows, and the article counts per day.
async fn server_stats(state: &Sab, view: &SabView) -> Result<Value, Fail> {
    // ponytail: the unflushed minute of traffic is missing (#353). Ceiling: about one
    // minute of traffic, and an hour counts for the local day it starts in, which is off
    // by half an hour of traffic in time zones with a fractional offset. Upgrade path: add
    // the unflushed counters like the live panels do.
    let now = now_ms();
    let tz = TimeZone::system();
    let Some(win) = Windows::of(now, &tz) else {
        return Err(Fail::Internal);
    };
    // The binary's metrics history logs its own reason; without it there is no window
    // traffic to report, never zeroes it made up.
    let Ok(usage) = state.ctx.sab_provider_usage(win.oldest()).await else {
        return Err(Fail::Internal);
    };
    let mut hours: HashMap<&str, Vec<&ProviderHour>> = HashMap::new();
    for hour in &usage.hours {
        hours.entry(hour.provider.as_str()).or_default().push(hour);
    }
    let mut taken = HashSet::new();
    let mut servers = Map::new();
    let (mut day, mut week, mut month, mut total) = (0_u64, 0_u64, 0_u64, 0_u64);
    for provider in configured(state, view) {
        // Without the history the counters since start are all there is.
        let total_bytes = usage
            .lifetime_bytes
            .get(&provider.key)
            .copied()
            .unwrap_or_else(|| {
                provider
                    .live
                    .as_ref()
                    .map(|live| live.workloads.as_slice())
                    .or(provider.stored.as_deref())
                    .map_or(0, |workloads| workloads.iter().map(|w| w.bytes).sum())
            });
        let own = hours
            .get(provider.key.as_str())
            .map_or(&[][..], Vec::as_slice);
        let stats = ServerStats::of(own, total_bytes, now, &win, &tz);
        day += stats.day;
        week += stats.week;
        month += stats.month;
        total += stats.total;
        let name = unique_name(&mut taken, &provider.name, &provider.key);
        servers.insert(name, stats.json());
    }
    Ok(json!({
        "day": day,
        "week": week,
        "month": month,
        "total": total,
        "servers": servers,
    }))
}

/// The connection counts `servers` reports: SABnzbd counts every open connection as active,
/// whether a request is on it or not, and the provider's configured limit as its total.
fn connection_counts(live: Option<&ProviderStats>, max_connections: usize) -> (usize, usize) {
    live.map_or((0, max_connections), |provider| {
        (provider.live, provider.max_connections)
    })
}

/// The `servers` array of SABnzbd's `status`: every configured provider with its
/// connections, its current rate and why it last failed.
fn servers(state: &Sab, view: &SabView) -> Vec<Value> {
    let rates = state.ctx.sab_provider_rates();
    configured(state, view)
        .into_iter()
        .map(|provider| {
            let live = provider.live.as_ref();
            let (active, total) = connection_counts(live, provider.max_connections);
            json!({
                "servername": provider.name,
                "serveractive": provider.enabled,
                "serveractiveconn": active,
                "servertotalconn": total,
                "serverconnections": [],
                "serverssl": provider.tls,
                "serversslinfo": null,
                "serveripaddress": null,
                "servercanonname": null,
                "serverwarning": live.and_then(|provider| provider.paused.as_ref())
                    .map(|paused| paused.reason.to_string()),
                "servererror": live.and_then(|provider| provider.connect_error.as_deref())
                    .unwrap_or_default(),
                "serverpriority": provider.priority,
                "serveroptional": 0,
                "serverbps": sab_units(rates.get(&provider.key).copied().unwrap_or(0)),
            })
        })
        .collect()
}

/// SABnzbd's `warnings`: the newest health, repair, import and provider events, newest
/// first, as `text`, `type` and the Unix second they happened.
fn warnings(state: &Sab) -> Value {
    let warnings: Vec<Value> = state
        .ctx
        .recent_warnings()
        .into_iter()
        .map(|event| {
            json!({
                "text": event.text,
                "type": event.severity,
                "time": event.at_ms / 1000,
            })
        })
        .collect();
    json!({ "warnings": warnings })
}

/// The NZB's own meta `name` entry, when neither the request nor the served file named
/// the job.
fn nzb_meta_name(body: &[u8]) -> Option<String> {
    let xml = infinidysk_queue::nzb::decompress(body).ok()?;
    let nzb = infinidysk_queue::nzb::parse(&xml).ok()?;
    nzb.meta("name")
        .find(|name| !name.trim().is_empty())
        .map(str::to_owned)
}

/// SABnzbd's NZB naming: trimmed, no `.gz` or `.bz2`, ending in `.nzb`, one path segment.
pub fn nzb_file_name(raw: &str) -> Result<String, &'static str> {
    let name = raw.trim();
    let name = [".gz", ".bz2"]
        .into_iter()
        .find_map(|suffix| {
            let cut = name.len().checked_sub(suffix.len())?;
            name.get(cut..)?
                .eq_ignore_ascii_case(suffix)
                .then(|| &name[..cut])
        })
        .unwrap_or(name);
    let has_ext = name
        .len()
        .checked_sub(4)
        .and_then(|cut| name.get(cut..))
        .is_some_and(|e| e.eq_ignore_ascii_case(".nzb"));
    let name = if has_ext {
        name.to_owned()
    } else {
        format!("{name}.nzb")
    };
    if name.contains(['/', '\\', '\0']) || name == "." || name == ".." {
        return Err("NZB filename must be a single path segment.");
    }
    if name.len() > MAX_NAME {
        return Err("NZB filename exceeds the maximum name length.");
    }
    Ok(name)
}

async fn add_file(state: &Sab, view: &SabView, mut p: Params) -> Result<Value, Fail> {
    let Some((form_name, raw)) = p.nzb.take() else {
        return Err(bad("Invalid nzbFile/name param"));
    };
    let name = p
        .get("nzbname")
        .filter(|n| !n.trim().is_empty())
        .unwrap_or(&form_name);
    if name.trim().is_empty() {
        return Err(bad("NZB filename could not be determined."));
    }
    let file_name = nzb_file_name(name).map_err(bad)?;
    let (priority, post_processing, category) = options(view, &p)?;
    let job = Submission {
        file_name: &file_name,
        category: &category,
        priority,
        post_processing,
        indexer_name: None,
    };
    let _writing = state.queue.db().write_permit().await;
    match state.queue.enqueue_all(&job, raw).await {
        Ok(enqueued) => Ok(json!({
            "status": true,
            "error": null,
            "nzo_ids": nzo_ids(&enqueued),
        })),
        // Part of the upload queued before it stopped: its ids go out with the reason.
        Err(stopped) => {
            let ids = nzo_ids(&stopped.queued);
            if ids.is_empty() {
                return Err(queue_failed(*stopped.error));
            }
            Ok(json!({
                "status": false,
                "error": stopped.error.to_string(),
                "nzo_ids": ids,
            }))
        }
    }
}

/// The ids a SABnzbd answer carries: every NZB of the upload that queued, and for an upload
/// that was one NZB also the id of the job health asked an Arr to replace. SABnzbd answers the
/// id of a job it took even when that job lands in the history as failed, and a single NZB did
/// so before archived uploads existed. What an archive's rejected members answer is left open.
fn nzo_ids(enqueued: &service::Enqueued) -> Vec<String> {
    let rejected = if enqueued.single {
        enqueued.rejected.as_slice()
    } else {
        &[]
    };
    enqueued
        .queued
        .iter()
        .chain(rejected)
        .map(ToString::to_string)
        .collect()
}

/// Fetches the NZB at `name` and queues it. Like SABnzbd, it answers with a job id even
/// when the fetch or the NZB fails; that job is in history as failed with the reason.
/// `unread_client` marks a submission with the unread cleanup key, which records
/// consent for unread cleanup.
async fn add_url(
    state: &Sab,
    view: &SabView,
    p: &Params,
    unread_client: bool,
) -> Result<Value, Fail> {
    let Some(url) = p.get("name").map(str::trim) else {
        return Err(bad("Invalid URL"));
    };
    let (priority, post_processing, category) = options(view, p)?;
    let given = p.get("nzbname").filter(|n| !n.trim().is_empty());
    let given = given.map(nzb_file_name).transpose().map_err(bad)?;
    // The fetcher, its policy and the indexer attribution live in the binary and come from
    // one settings read; its reason is fit for history and never carries the URL.
    let fetched = state.ctx.sab_fetch_nzb(url).await;
    // An explicit `nzbname` wins; then the first name the response suggests that is
    // valid. An invalid suggestion is skipped, never an error. Otherwise the job is
    // named by time.
    let suggested = given
        .map(|name| (name, SubmissionName::Original))
        .or_else(|| {
            let fetched = fetched.nzb.as_ref().ok()?;
            fetched
                .names
                .iter()
                .find_map(|name| nzb_file_name(name).ok())
                .map(|name| (name, fetched.name_source))
        });
    // No name anywhere: the NZB's own meta name names the job.
    let (file_name, source) = if let Some(found) = suggested {
        found
    } else {
        let meta = match &fetched.nzb {
            Ok(f) => {
                let body = f.body.clone();
                let source = f.name_source;
                tokio::task::spawn_blocking(move || nzb_meta_name(&body))
                    .await
                    .ok()
                    .flatten()
                    .map(|name| (name, source))
            }
            Err(_) => None,
        };
        meta.unwrap_or_else(|| {
            (
                format!("Unnamed NZB {}.nzb", now_ms()),
                SubmissionName::Unverified,
            )
        })
    };
    let file_name = nzb_file_name(&file_name).map_err(bad)?;
    // v1 `AddUrlRequest`: an NZB URL served by a configured indexer attributes the grab
    // to it (and counts a download hit), like the search-page "queue" action. Recorded
    // only once the request survived the name check, so a refused submission is not a hit.
    if let Some(name) = &fetched.indexer {
        state
            .search
            .hit_tracker()
            .record(name, HitType::Download, jiff::Timestamp::now())
            .await;
    }
    let job = Submission {
        file_name: &file_name,
        category: &category,
        priority,
        post_processing,
        indexer_name: fetched.indexer.as_deref(),
    };
    let writing = state.queue.db().write_permit().await;
    let queued = match fetched.nzb {
        Ok(nzb) => {
            state
                .queue
                .enqueue_with_unread_consent(&job, nzb.body, unread_client, source)
                .await
        }
        Err(reason) => state.queue.refuse(&job, 0, reason).await,
    };
    drop(writing);
    let id = match queued {
        Ok(id) | Err(service::Error::Invalid { job: id, .. }) => id,
        Err(error) => return Err(queue_failed(error)),
    };
    Ok(json!({ "status": true, "error": null, "nzo_ids": [id.to_string()] }))
}

/// `priority`, `pp` and `cat` of an add request.
fn options(view: &SabView, p: &Params) -> Result<(i16, i16, String), Fail> {
    // -2 adds the job paused.
    let priority = match p.get("priority") {
        None | Some("-100" | "0") => 0,
        Some(s @ ("-3" | "-2" | "-1" | "1" | "2")) => s.parse().unwrap_or_default(),
        Some(_) => return Err(bad("Invalid priority")),
    };
    let post_processing = match p.get("pp") {
        None | Some("-1" | "0") => 0,
        Some(s @ ("1" | "2" | "3")) => s.parse().unwrap_or_default(),
        Some(_) => return Err(bad("Invalid pp param")),
    };
    let category = p
        .category(view)
        .unwrap_or_else(|| view.manual_category.clone());
    Ok((priority, post_processing, category))
}

fn queue_failed(error: service::Error) -> Fail {
    match error {
        service::Error::Nzb(_)
        | service::Error::Invalid { .. }
        | service::Error::NotInHistory
        | service::Error::NotFailed
        | service::Error::NoNzb => Fail::Bad(error.to_string()),
        error => {
            tracing::warn!(reason = %error, "SAB API queue request failed");
            Fail::Internal
        }
    }
}

fn priority_name(priority: i16) -> &'static str {
    match priority {
        -3 => "Duplicate",
        -2 => "Paused",
        -1 => "Low",
        1 => "High",
        2 => "Force",
        _ => "Normal",
    }
}

fn mib(bytes: u128) -> String {
    #[allow(clippy::cast_precision_loss)] // Display only; two decimals of MiB.
    let mib = bytes as f64 / (1024.0 * 1024.0);
    format!("{mib:.2}")
}

/// SAB's display units use powers of 1024 and one decimal from MB up.
fn sab_size(bytes: u128) -> String {
    #[allow(clippy::cast_precision_loss)] // Display only, rounded to at most one decimal.
    let mut value = bytes as f64;
    for unit in ["B", "KB", "MB", "GB", "TB"] {
        if value <= 1023.0 {
            return if matches!(unit, "B" | "KB") {
                format!("{value:.0} {unit}")
            } else {
                format!("{value:.1} {unit}")
            };
        }
        value /= 1024.0;
    }
    format!("{value:.1} PB")
}

/// What is left of `bytes` with `done` thousandths of them downloaded.
fn remaining_bytes(bytes: u64, done: u16) -> u128 {
    u128::from(bytes) * u128::from(1000 - done.min(1000)) / 1000
}

fn matches_search(search: Option<&str>, job_name: &str, file_name: &str) -> bool {
    search.is_none_or(|s| fold(job_name).contains(s) || fold(file_name).contains(s))
}

fn page<T>(items: Vec<T>, start: usize, limit: Option<usize>) -> impl Iterator<Item = T> {
    items
        .into_iter()
        .skip(start)
        .take(limit.unwrap_or(usize::MAX))
}

// The queue honors `sort`/`dir` (name, size, age); history stays newest-first. (#95)
async fn list_queue(state: &Sab, view: &SabView, p: &Params) -> Result<Value, Fail> {
    let start = p.start()?;
    let limit = p.limit("limit", "Invalid limit parameter")?;
    let category = p.category(view);
    let search = p.search();
    let wanted = p.get("status").map(str::to_ascii_lowercase);
    // Progress is in start order. Use the same snapshot for status, order and sizes.
    let progress: HashMap<JobId, (usize, Snapshot)> = state
        .queue
        .progress()
        .into_iter()
        .enumerate()
        .map(|(index, (id, snapshot))| (id, (index, snapshot)))
        .collect();
    // A job the external SABnzbd downloads is an active download to the Arr, never a failed
    // one: it reports "Queued" until its NZB is there, "Downloading" from then on.
    let forwards: HashMap<JobId, Forward> = state
        .queue
        .db()
        .forwards()
        .await?
        .into_iter()
        .map(|f| (f.job, f))
        .collect();
    let status = |job: &QueueEntry| match forwards.get(&job.id) {
        Some(f) if f.state == ForwardState::Sending => "Queued",
        Some(_) => "Downloading",
        None if progress.contains_key(&job.id) => "Downloading",
        None if job.paused => "Paused",
        None => "Queued",
    };

    // Thousandths of a job's bytes that are downloaded, here or at the external SABnzbd.
    let done = |job: &QueueEntry| match forwards.get(&job.id) {
        Some(f) => u16::try_from(f.progress_permille.unwrap_or(0).clamp(0, 1000)).unwrap_or(0),
        None => progress
            .get(&job.id)
            .map_or(0, |(_, p)| u16::from(p.percent) * 10),
    };
    let mut jobs = state.queue.db().queue().await?;

    // SAB totals span all pages and categories. A hold does not stop a running import.
    let mut count = 0_usize;
    let mut bytes = 0_u128;
    let mut left = 0_u128;
    for job in &jobs {
        if status(job) == "Paused" {
            continue;
        }
        count += 1;
        bytes += u128::from(job.total_bytes);
        left += remaining_bytes(job.total_bytes, done(job));
    }
    let importing = jobs.iter().any(|job| status(job) == "Downloading");
    let longest = jobs
        .iter()
        .filter_map(|job| progress.get(&job.id)?.1.eta)
        .max();
    jobs.retain(|j| {
        category.as_ref().is_none_or(|c| &j.category == c)
            && matches_search(search.as_deref(), &j.job_name, &j.file_name)
            && wanted
                .as_deref()
                .is_none_or(|w| status(j).eq_ignore_ascii_case(w))
    });
    // Importing jobs first, in start order; the sort is stable.
    jobs.sort_by_key(|j| progress.get(&j.id).map_or(usize::MAX, |&(index, _)| index));
    sort_jobs(
        &mut jobs,
        p.get("sort"),
        matches!(p.get("dir"), Some(d) if d.eq_ignore_ascii_case("desc")),
    );
    let total = jobs.len();
    let page_jobs: Vec<_> = page(jobs, start, limit).collect();
    let page_ids: Vec<JobId> = page_jobs.iter().map(|j| j.id).collect();
    let external = state.queue.db().legacy_external_ids(&page_ids).await?;
    let slots: Vec<Value> = page_jobs
        .into_iter()
        .enumerate()
        .map(|(i, j)| {
            let done = done(&j);
            let percent = (done / 10).to_string();
            let left = remaining_bytes(j.total_bytes, done);
            let nzo_id = external
                .get(&j.id)
                .cloned()
                .unwrap_or_else(|| j.id.to_string());
            json!({
                "index": start + i,
                "nzo_id": nzo_id,
                "priority": priority_name(j.priority),
                "filename": j.job_name,
                "cat": j.category,
                "percentage": percent,
                "true_percentage": percent,
                "status": status(&j),
                "timeleft": time_left(progress.get(&j.id).and_then(|(_, p)| p.eta)),
                "mb": mib(j.total_bytes.into()),
                "mbleft": mib(left),
                "size": sab_size(j.total_bytes.into()),
                "sizeleft": sab_size(left),
                "time_added": j.created_at / 1000,
                "unpackopts": match j.post_processing {
                    1 => "1",
                    2 => "2",
                    3 => "3",
                    _ => "0", // Includes the 1.x default (-1).
                },
                "avg_age": "-",
                "script": "None",
                "labels": [],
                "password": "",
                "mbmissing": "0.00",
                "direct_unpack": null,
                "indexer": null,
                "providers": null,
            })
        })
        .collect();
    let paused = state.queue.is_paused();
    let limit = limit.unwrap_or(0);
    let queue_status = if paused {
        "Paused"
    } else if importing {
        "Downloading"
    } else {
        "Idle"
    };
    // Disk, quota and cache have no counterpart here: SAB's neutral values.
    Ok(json!({ "status": true, "error": null, "queue": {
        "version": VERSION,
        "status": queue_status,
        "paused": paused,
        "start": start,
        "limit": limit,
        "finish": start as u64 + limit as u64,
        "noofslots_total": count,
        "mb": mib(bytes),
        "mbleft": mib(left),
        "size": sab_size(bytes),
        "sizeleft": sab_size(left),
        "diskspace1": "0.00",
        "diskspace2": "0.00",
        "diskspacetotal1": "0.00",
        "diskspacetotal2": "0.00",
        "diskspace1_norm": "0 ",
        "diskspace2_norm": "0 ",
        "quota": "0 ",
        "left_quota": "0 ",
        "have_quota": false,
        "paused_all": false,
        "have_warnings": "0",
        "cache_art": "0",
        "cache_size": "0 B",
        "finishaction": null,
        "slots": slots,
        "noofslots": total,
        "speedlimit": "0",
        "speedlimit_abs": "0",
        "pause_int": "0",
        "speed": "0 ",
        "kbpersec": "0.00",
        "timeleft": time_left(longest),
    }}))
}

/// SAB's `H:MM:SS`, `D:HH:MM:SS` from a day on.
fn time_left(eta: Option<Duration>) -> String {
    let s = eta.map_or(0, |d| d.as_secs());
    let (days, h, m, s) = (s / 86_400, s % 86_400 / 3600, s % 3600 / 60, s % 60);
    if days > 0 {
        format!("{days}:{h:02}:{m:02}:{s:02}")
    } else {
        format!("{h}:{m:02}:{s:02}")
    }
}

/// Applies SAB's `sort`/`dir` to the queue. Without a known `sort` the caller's order
/// (importing first, in start order) stays.
fn sort_jobs(jobs: &mut [QueueEntry], sort: Option<&str>, desc: bool) {
    match sort.map(str::to_ascii_lowercase).as_deref() {
        Some("name") => jobs.sort_by(|a, b| {
            a.job_name
                .to_lowercase()
                .cmp(&b.job_name.to_lowercase())
                .then_with(|| a.file_name.cmp(&b.file_name))
        }),
        Some("size") => jobs.sort_by_key(|j| j.total_bytes),
        Some("age") => jobs.sort_by_key(|j| j.created_at),
        _ => return,
    }
    if desc {
        jobs.reverse();
    }
}

async fn resolve_job_id(db: &infinidysk_db::Db, token: &str) -> Result<Option<JobId>, Fail> {
    let token = token.trim();
    if token.is_empty() {
        return Ok(None);
    }
    if let Ok(uuid) = Uuid::parse_str(token) {
        return Ok(Some(JobId(uuid)));
    }
    Ok(db.legacy_job_id_by_external(token).await?)
}

async fn resolve_job_ids<'a>(
    db: &infinidysk_db::Db,
    tokens: impl Iterator<Item = &'a str>,
) -> Result<Vec<JobId>, Fail> {
    let mut seen = HashSet::new();
    let mut out = Vec::new();
    for token in tokens {
        if let Some(id) = resolve_job_id(db, token).await?
            && seen.insert(id)
        {
            out.push(id);
        }
    }
    Ok(out)
}

async fn delete_queue(state: &Sab, p: &Params) -> Result<Value, Fail> {
    let db = state.queue.db();
    let ids = if p.values().any(|v| v.eq_ignore_ascii_case("all")) {
        let category = p
            .get("cat")
            .or_else(|| p.get("category"))
            .filter(|c| *c != "*");
        db.queue()
            .await?
            .into_iter()
            .filter(|j| category.is_none_or(|c| j.category == c))
            .map(|j| j.id)
            .collect()
    } else {
        resolve_job_ids(db, p.values()).await?
    };
    for id in ids {
        state.queue.remove_job(id).await?;
    }
    Ok(json!({ "status": true, "error": null }))
}

/// Whether the external SABnzbd holds the result: a forwarded job's files are not in the
/// tree, so `storage` alone makes it complete.
fn external_result(entry: &HistoryEntry) -> bool {
    entry.external_id.is_some() && entry.storage.is_some()
}

/// Status as reported: a completed job whose folder is gone counts as failed.
fn reported(entry: &HistoryEntry, dir: Option<&String>) -> (&'static str, String) {
    match entry.status {
        JobStatus::Completed if dir.is_some() || external_result(entry) => {
            ("Completed", String::new())
        }
        JobStatus::Completed => ("Failed", FOLDER_GONE.to_owned()),
        JobStatus::Failed => ("Failed", entry.fail_message.clone().unwrap_or_default()),
    }
}

async fn list_history(state: &Sab, view: &SabView, p: &Params) -> Result<Value, Fail> {
    let start = p.start()?;
    // Like `limit`-ignoring SABnzbd setups: download clients ask for a short page and then
    // miss older jobs they still track, so only the explicit `pageSize` limits.
    let limit = p
        .limit("pageSize", "Invalid pageSize parameter")?
        .unwrap_or(HISTORY_CAP)
        .min(HISTORY_CAP);
    let ids = match p.get("nzo_ids") {
        None => None,
        Some(raw) => {
            let tokens: Vec<&str> = raw
                .split(',')
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .collect();
            let db = state.queue.db();
            let mut resolved = Vec::with_capacity(tokens.len());
            let mut seen = HashSet::new();
            let mut invalid = Vec::new();
            for token in tokens {
                match resolve_job_id(db, token).await? {
                    Some(id) => {
                        if seen.insert(id) {
                            resolved.push(id);
                        }
                    }
                    None => invalid.push(token),
                }
            }
            if !invalid.is_empty() {
                let shown: Vec<String> = invalid.iter().take(5).map(|t| format!("'{t}'")).collect();
                let more = invalid.len().saturating_sub(5);
                let suffix = if more > 0 {
                    format!(" ... ({more} more)")
                } else {
                    String::new()
                };
                return Err(Fail::Bad(format!(
                    "Invalid nzo_ids parameter: {}{suffix}",
                    shown.join(", ")
                )));
            }
            Some(resolved)
        }
    };
    let failed_only = matches!(p.get("failed_only"), Some("1" | "true" | "True"));
    let wanted = if failed_only {
        Some("failed".to_owned())
    } else {
        p.get("status").map(str::to_ascii_lowercase)
    };
    let status = match wanted.as_deref() {
        None => None,
        Some("completed") => Some(JobStatus::Completed),
        Some("failed") => Some(JobStatus::Failed),
        // No job is reported as anything else.
        Some(_) => {
            return Ok(json!({ "status": true, "error": null,
                "history": { "slots": [], "noofslots": 0 } }));
        }
    };
    let category = p.category(view);
    let search = p.search();

    let (rows, total) = state
        .queue
        .db()
        .history_page(&HistoryQuery {
            ids: ids.as_deref(),
            category: category.as_deref(),
            search: search.as_deref(),
            status,
            failed_since: None,
            finished_after: None,
            offset: start,
            limit: Some(limit),
        })
        .await?;
    let row_ids: Vec<JobId> = rows.iter().map(|(h, _)| h.id).collect();
    let external = state.queue.db().legacy_external_ids(&row_ids).await?;
    let slots: Vec<Value> = rows
        .into_iter()
        .map(|(h, dir)| {
            let (status, fail_message) = reported(&h, dir.as_ref());
            let storage = if external_result(&h) {
                // The folder the external SABnzbd wrote, as this host sees it.
                (status == "Completed").then(|| h.storage.clone()).flatten()
            } else {
                (status == "Completed").then_some(dir).flatten().map(|d| {
                    h.storage.clone().unwrap_or_else(|| {
                        format!(
                            "{}{}",
                            view.links_dir,
                            d.strip_prefix("/content").unwrap_or(&d)
                        )
                    })
                })
            };
            let nzo_id = external
                .get(&h.id)
                .cloned()
                .unwrap_or_else(|| h.id.to_string());
            json!({
                "nzo_id": nzo_id,
                "nzb_name": h.file_name,
                "name": h.job_name,
                "category": h.category,
                "status": status,
                "bytes": h.total_bytes,
                "storage": storage,
                "download_time": h.download_seconds,
                "completed": h.created_at / 1000,
                "fail_message": fail_message,
                "nzb_blob_id": h.nzb_blob.map(|b| b.0.to_string()),
                "indexer": null,
                "providers": null,
            })
        })
        .collect();
    Ok(json!({ "status": true, "error": null, "history": { "slots": slots, "noofslots": total } }))
}

async fn delete_history(state: &Sab, p: &Params) -> Result<Value, Fail> {
    let db = state.queue.db();
    let all = p.values().any(|v| v.eq_ignore_ascii_case("all"));
    let failed = p.values().any(|v| v.eq_ignore_ascii_case("failed"));
    let ids: Vec<JobId> = if all || failed {
        db.history_ids(!all).await?
    } else {
        resolve_job_ids(db, p.values()).await?
    };
    // Like SABnzbd, the files of a download go only when the caller asks. For a job the
    // external SABnzbd downloaded, they are in its completed folder.
    let del_files = matches!(p.get("del_files"), Some("1" | "true" | "True"));
    db.delete_history_with(&ids, Some(del_files)).await?;
    Ok(json!({ "status": true, "error": null }))
}

/// Queues failed jobs again from their stored NZB, as new jobs. A job that cannot be retried
/// is reported in `failed`; the call fails when none could be queued, or at once on an
/// internal error, which leaves jobs queued before it in place.
async fn retry(state: &Sab, p: &Params) -> Result<Value, Fail> {
    let db = state.queue.db();
    let ids = resolve_job_ids(db, p.values()).await?;
    if ids.is_empty() {
        return Err(bad("Missing or invalid value (nzo_id)."));
    }
    let external = db.legacy_external_ids(&ids).await?;
    let mut queued = Vec::new();
    let mut failed = Vec::new();
    for id in ids {
        match retry_one(state, id).await {
            Ok(new) => queued.push(new.to_string()),
            Err(Fail::Bad(error)) => {
                let nzo_id = external.get(&id).cloned().unwrap_or_else(|| id.to_string());
                failed.push(json!({ "nzo_id": nzo_id, "error": error }));
            }
            Err(fail) => return Err(fail),
        }
    }
    if queued.is_empty() {
        let first = failed.first().and_then(|f| f["error"].as_str());
        return Err(bad(first.unwrap_or_default()));
    }
    let single = match queued.as_slice() {
        [one] => Some(one.clone()),
        _ => None,
    };
    Ok(json!({
        "status": true,
        "error": null,
        "nzo_id": single,
        "nzo_ids": queued,
        "failed": (!failed.is_empty()).then_some(failed),
    }))
}

async fn retry_one(state: &Sab, id: JobId) -> Result<JobId, Fail> {
    state.queue.retry(id).await.map_err(queue_failed)
}

#[cfg(test)]
mod tests {
    use super::*;
    use infinidysk_core::BlobId;
    use infinidysk_core::trace::Outcome;
    use infinidysk_nntp::Workload;

    fn entry(name: &str, size: u64, created_at: i64) -> QueueEntry {
        QueueEntry {
            id: JobId(Uuid::new_v4()),
            created_at,
            file_name: format!("{name}.nzb"),
            job_name: name.to_owned(),
            category: "manual".to_owned(),
            priority: 0,
            post_processing: 0,
            nzb_blob: BlobId(Uuid::new_v4()),
            nzb_size: 0,
            total_bytes: size,
            paused: false,
            retry_at: None,
            attempts: 0,
            stuck_count: 0,
            last_error: None,
            content_hash: None,
            indexer_name: None,
            content_group_key: None,
        }
    }

    #[test]
    fn sort_jobs_orders_by_name_size_and_age_in_both_directions() {
        let mut jobs = vec![
            entry("Beta", 30, 2),
            entry("alpha", 10, 3),
            entry("Gamma", 20, 1),
        ];
        sort_jobs(&mut jobs, Some("name"), false);
        assert!(
            jobs.iter()
                .map(|j| j.job_name.as_str())
                .eq(["alpha", "Beta", "Gamma"])
        );
        sort_jobs(&mut jobs, Some("name"), true);
        assert!(
            jobs.iter()
                .map(|j| j.job_name.as_str())
                .eq(["Gamma", "Beta", "alpha"])
        );
        sort_jobs(&mut jobs, Some("size"), false);
        assert!(jobs.iter().map(|j| j.total_bytes).eq([10, 20, 30]));
        sort_jobs(&mut jobs, Some("age"), true);
        assert!(jobs.iter().map(|j| j.created_at).eq([3, 2, 1]));
        // Unknown or absent sort keys keep the caller's order.
        let mut jobs = vec![entry("b", 2, 2), entry("a", 1, 1)];
        sort_jobs(&mut jobs, Some("bogus"), false);
        sort_jobs(&mut jobs, None, true);
        assert!(jobs.iter().map(|j| j.job_name.as_str()).eq(["b", "a"]));
    }

    /// A settings snapshot as the binary hands it over.
    fn view() -> SabView {
        SabView {
            api_key: "key".to_owned(),
            unread_api_key: String::new(),
            categories: ["uncategorized".to_owned(), "tv".to_owned()].into(),
            manual_category: "uncategorized".to_owned(),
            completed_dir: "/mnt/x/completed-symlinks".to_owned(),
            links_dir: "/mnt/x/completed-symlinks".to_owned(),
            permissions: String::new(),
            providers: Vec::new(),
        }
    }

    #[test]
    fn get_config_reports_the_categories_and_the_reported_permissions() {
        let mut view = view();
        let body = get_config(&view);
        assert_eq!(
            body["config"]["misc"]["complete_dir"],
            "/mnt/x/completed-symlinks"
        );
        assert_eq!(body["config"]["misc"]["permissions"], "");
        let categories = body["config"]["categories"].as_array().unwrap();
        assert_eq!(categories[0]["name"], "*");
        let names: Vec<&str> = categories
            .iter()
            .skip(1)
            .filter_map(|c| c["name"].as_str())
            .collect();
        assert_eq!(names, ["uncategorized", "tv"]);
        // The permissions snapshot the binary reports goes out verbatim.
        view.permissions = "664".to_owned();
        assert_eq!(get_config(&view)["config"]["misc"]["permissions"], "664");
    }

    /// One provider that fetched `bytes` and had `retrieved` of `tried` articles hit.
    fn provider(key: &str, bytes: u64, retrieved: u64, missing: u64) -> ProviderStats {
        let mut attempts = [0_u64; Outcome::ALL.len()];
        attempts[Outcome::Retrieved.index()] = retrieved;
        attempts[Outcome::NotFound.index()] = missing;
        let mut workloads = std::array::from_fn(|_| WorkloadStats::default());
        workloads[Workload::Stream as usize] = WorkloadStats {
            attempts,
            bytes,
            ..WorkloadStats::default()
        };
        ProviderStats {
            id: 0,
            key: key.to_owned(),
            name: key.to_owned(),
            priority: 0,
            live: 2,
            busy: 1,
            active: 1,
            max_connections: 8,
            pipeline_depth: 1,
            connections: Vec::new(),
            connecting: 0,
            connect_failures: 0,
            trips: 0,
            hedge_rescued: 0,
            open_for: None,
            connected: true,
            connect_error: None,
            paused: None,
            workloads,
        }
    }

    fn at(iso: &str) -> i64 {
        iso.parse::<jiff::Timestamp>().unwrap().as_millisecond()
    }

    fn hour(hour: &str, bytes: u64, tried: u64, failed: u64) -> ProviderHour {
        ProviderHour {
            provider: "p1".to_owned(),
            hour_ms: at(hour),
            bytes,
            tried,
            failed,
        }
    }

    #[test]
    fn the_windows_start_at_local_midnight_monday_and_the_first_across_dst() {
        // Tuesday 2026-03-10 15:00 in New York; daylight saving time began on Sunday the 8th.
        let tz = TimeZone::get("America/New_York").unwrap();
        let win = Windows::of(at("2026-03-10T19:00:00Z"), &tz).unwrap();
        assert_eq!(win.day, at("2026-03-10T04:00:00Z"));
        assert_eq!(win.week, at("2026-03-09T04:00:00Z"));
        // March the 1st is still standard time.
        assert_eq!(win.month, at("2026-03-01T05:00:00Z"));
        // Thirty days with today make February the 9th.
        assert_eq!(win.first, at("2026-02-09T05:00:00Z"));
        assert_eq!(win.oldest(), win.first);

        // On a Sunday the week began six days ago, and the month can start before the list.
        let utc = Windows::of(at("2026-05-31T12:00:00Z"), &TimeZone::UTC).unwrap();
        assert_eq!(utc.day, at("2026-05-31T00:00:00Z"));
        assert_eq!(utc.week, at("2026-05-25T00:00:00Z"));
        assert_eq!(utc.month, at("2026-05-01T00:00:00Z"));
        assert_eq!(utc.first, at("2026-05-02T00:00:00Z"));
        assert_eq!(utc.oldest(), utc.month);
    }

    #[test]
    fn server_stats_sums_hours_into_local_windows_and_days() {
        let tz = TimeZone::get("America/New_York").unwrap();
        let now = at("2026-03-10T19:00:00Z");
        let win = Windows::of(now, &tz).unwrap();
        let rows = [
            // Today, 01:00 local.
            hour("2026-03-10T05:00:00Z", 100, 10, 1),
            // Monday 00:00 local: this week, not today.
            hour("2026-03-09T04:00:00Z", 200, 20, 2),
            // Sunday 23:00 local, although it is already Monday in UTC: this month only.
            hour("2026-03-09T03:00:00Z", 300, 30, 3),
            // March the 1st, 00:00 local.
            hour("2026-03-01T05:00:00Z", 400, 0, 0),
            // February the 28th, 23:00 local, already March in UTC: not this month.
            hour("2026-03-01T04:00:00Z", 500, 0, 0),
            // A clock that stepped back left a row ahead of now.
            hour("2026-03-10T21:00:00Z", 9_999, 99, 9),
            // Older than the 30 listed days: counts nowhere.
            hour("2026-02-01T12:00:00Z", 7_777, 7, 7),
        ];
        let refs: Vec<&ProviderHour> = rows.iter().collect();
        let stats = ServerStats::of(&refs, 12_345, now, &win, &tz);
        assert_eq!(
            (stats.day, stats.week, stats.month, stats.total),
            (100, 300, 1_000, 12_345)
        );
        assert_eq!(
            stats.daily,
            BTreeMap::from([
                ("2026-02-28".to_owned(), 500),
                ("2026-03-01".to_owned(), 400),
                ("2026-03-08".to_owned(), 300),
                ("2026-03-09".to_owned(), 200),
                ("2026-03-10".to_owned(), 100),
            ])
        );

        let body = stats.json();
        assert_eq!(body["total"], 12_345);
        assert_eq!(body["daily"]["2026-03-08"], 300);
        // Every day carries its own article counts; the provider delivered the rest.
        assert_eq!(body["articles_tried"]["2026-03-10"], 10);
        assert_eq!(body["articles_failed"]["2026-03-09"], 2);
        assert_eq!(body["articles_success"]["2026-03-08"], 27);
        assert_eq!(body["articles_success"]["2026-03-10"], 9);
    }

    #[test]
    fn server_stats_without_history_reports_no_window_traffic() {
        let now = at("2026-03-10T19:00:00Z");
        let win = Windows::of(now, &TimeZone::UTC).unwrap();
        let stats = ServerStats::of(&[], 0, now, &win, &TimeZone::UTC);
        assert_eq!(stats, ServerStats::default());
        let body = stats.json();
        for field in [
            "daily",
            "articles_tried",
            "articles_success",
            "articles_failed",
        ] {
            assert!(body[field].as_object().unwrap().is_empty(), "{field}");
        }
    }

    #[test]
    fn every_open_connection_counts_as_active() {
        let live = provider("p1", 0, 0, 0);
        // One of its two open connections is idle right now.
        assert_eq!((live.live, live.active), (2, 1));
        assert_eq!(connection_counts(Some(&live), live.max_connections), (2, 8));
        // Without a pool the provider has no connections and keeps its limit.
        assert_eq!(connection_counts(None, 3), (0, 3));
    }

    #[test]
    fn a_repeated_provider_name_keeps_both_entries() {
        let mut taken = HashSet::new();
        assert_eq!(
            unique_name(&mut taken, "news.example", "1234abcd-1"),
            "news.example"
        );
        assert_eq!(
            unique_name(&mut taken, "news.example", "5678ef90-2"),
            "news.example (5678ef90)"
        );
        assert_eq!(
            unique_name(&mut taken, "other.example", "0"),
            "other.example"
        );
        // A repeated id falls back to a counter, so a third entry never collides.
        assert_eq!(
            unique_name(&mut taken, "news.example", "5678ef90-2"),
            "news.example (2)"
        );
    }

    #[test]
    fn sab_units_matches_sabnzbd_notation() {
        assert_eq!(sab_units(0), "0");
        assert_eq!(sab_units(999), "999");
        assert_eq!(sab_units(2 * 1024), "2 K");
        // 1048575 would print as "1024 K"; SABnzbd moves it up a unit instead.
        assert_eq!(sab_units(1_048_575), "1.0 M");
        assert_eq!(sab_units(11 * 1024 * 1024), "11.0 M");
        assert_eq!(sab_units(3 * 1024 * 1024 * 1024), "3.0 G");
    }
}
