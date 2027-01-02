//! v1-fork search routes, ported from `backend/Api/Controllers/SearchIndexers` and
//! `backend/Api/Controllers/Profiles`:
//! - `GET /api/search-indexers?q&limit` — raw Newznab search across all enabled indexers
//!   (admin API key, like v1's `BaseApiController`).
//! - `GET /adapters/newznab/{token}/api` — Newznab adapter for a profile (token-scoped, public).
//! - `GET|OPTIONS /adapters/addon/{token}/manifest.json` — Stremio-style addon manifest
//!   (token-scoped, public, CORS).
//! - `GET|PUT|OPTIONS /adapters/addon/{token}/configure/{profiles,selection}` — the profile
//!   pick behind the addon's `/configure` page (#316).
//! - `GET|OPTIONS /adapters/addon/{token}/catalog/{type}/{id}.json` — Stremio `catalog`
//!   resource (#318): search the profile's indexers from inside the player. Each meta id
//!   carries its query (`search:{query}`), so a click resolves in the stream route with no
//!   server-side session.
//! - `GET /api/search/{token}/nzb/{playToken}.nzb` — NZB proxy (v1 `NzbProxyController`).
//! - `GET|OPTIONS /api/search/{token}/lookup` — JSON search (v1 `JsonSearchController`).
//! - `POST|OPTIONS /adapters/addon/{token}/failover_order` — reported stream order
//!   (v1 `FailoverOrderController`).
//!
//! The `stream/{type}/{id}.json` and `play/{nzbToken}.mkv` routes need the Phase-3
//! stream-state/preflight services and land with Phase 3.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Path, Query, Request, State};
use axum::http::{HeaderMap, StatusCode, Uri, header};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use jiff::Timestamp;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use serde::{Deserialize, Serialize};
use tokio_util::sync::CancellationToken;

use infinidysk_indexer::NewznabClient;
use infinidysk_indexer::models::IndexerConfig;
use infinidysk_profiles::cache::Candidate;
use infinidysk_profiles::filename;
use infinidysk_profiles::health;
use infinidysk_profiles::hits::HitType;
use infinidysk_profiles::preferred::{self, PreferredOrderStore};
use infinidysk_profiles::{IndexerHit, Resolved, SearchService};
use infinidysk_search::language;
use infinidysk_search::profile::Profile;
use infinidysk_search::quality;
use infinidysk_search::rules::Rejection;

use crate::{ForkContext, NzbFetchError, NzbFetchRequest, VerdictDto as Verdict, play};

/// Shared state for the search routes. Config/auth/NZB-fetch access goes through the
/// [`ForkContext`] seam; the service and the preferred-order store are shared handles.
pub struct Search {
    pub service: Arc<SearchService>,
    ctx: Arc<dyn ForkContext>,
    pub preferred_order: Arc<PreferredOrderStore>,
}

/// Builds the router state: service from the current settings, via the seam.
pub async fn build(ctx: Arc<dyn ForkContext>) -> Arc<Search> {
    build_with_hooks(ctx, None, None).await
}

/// [`build`] with the Phase-3 hooks: Warden dead-filter and the preflight starter.
pub async fn build_with_hooks(
    ctx: Arc<dyn ForkContext>,
    is_dead: Option<infinidysk_profiles::IsDeadHook>,
    on_preflight: Option<infinidysk_profiles::PreflightHook>,
) -> Arc<Search> {
    let service = Arc::new(
        ctx.boot_search_service()
            .await
            .with_hooks(is_dead, on_preflight),
    );
    build_with_service(ctx, service)
}

/// [`build`] around an already-built service (so Phase-3 services can share it).
pub fn build_with_service(ctx: Arc<dyn ForkContext>, service: Arc<SearchService>) -> Arc<Search> {
    Arc::new(Search {
        service,
        ctx,
        preferred_order: Arc::new(PreferredOrderStore::new()),
    })
}

/// What the `{token}` of an addon, Newznab or play URL stands for (#794): the profile it
/// searches with and, for an access token, who it is for. `None` answers 404 whether the token
/// is unknown, revoked, or a bare profile token while access tokens are required.
pub(crate) async fn resolve_url_token(state: &Search, url_token: &str) -> Option<Resolved> {
    state.sync_settings().await;
    state.service.resolve(url_token).await
}

pub fn router(state: Arc<Search>) -> Router {
    Router::new()
        .route("/api/search-indexers", get(search_indexers))
        .route_layer(axum::middleware::from_fn_with_state(
            Arc::clone(&state),
            require_api_key,
        ))
        .route("/adapters/newznab/{token}/api", get(newznab_api))
        .route(
            "/adapters/addon/{token}/manifest.json",
            get(manifest).options(manifest_options),
        )
        // Same shape as the stream route: no static suffix on a parameter segment, so the
        // `.json` suffix and the `{id}/{extra}` split are checked in the handler.
        .route(
            "/adapters/addon/{token}/catalog/{type}/{*file}",
            get(catalog).options(catalog_options),
        )
        // The Stremio install flow (#316): Stremio shows `.../configure` while the addon is
        // installed, and that SPA page reads and writes the profile pick here.
        .route(
            "/adapters/addon/{token}/configure/profiles",
            get(configure_profiles).options(configure_options),
        )
        .route(
            "/adapters/addon/{token}/configure/selection",
            put(configure_selection).options(configure_options),
        )
        // axum allows no static suffix on a parameter segment, so the `.nzb` suffix is
        // matched via a wildcard and checked in the handler (v1 route: `{playToken}.nzb`).
        .route("/api/search/{token}/nzb/{*file}", get(nzb_proxy))
        .route(
            "/api/search/{token}/lookup",
            get(lookup).options(lookup_options),
        )
        .route(
            "/adapters/addon/{token}/failover_order",
            post(failover_order).options(failover_options),
        )
        .with_state(state)
}

impl Search {
    /// Pushes the current settings into the service when they changed since the last request.
    pub async fn sync_settings(&self) {
        let snapshot = self.ctx.search_settings_snapshot().await;
        self.service.apply_settings(snapshot).await;
    }
}

/// v1 `ApiKeyValidator` gate, via the seam (the binary implements it over `Auth` +
/// `ConfigStore`; the same rule backs the other fork routes).
async fn require_api_key(State(state): State<Arc<Search>>, req: Request, next: Next) -> Response {
    let allowed = state
        .ctx
        .auth()
        .api_key_allowed(req.headers(), req.extensions(), req.uri().query())
        .await;
    if allowed {
        return next.run(req).await;
    }
    (StatusCode::UNAUTHORIZED, "API Key Required").into_response()
}

// --- GET /api/search-indexers ---

#[derive(Debug, Deserialize)]
struct SearchIndexersQuery {
    q: Option<String>,
    limit: Option<String>,
    /// Ask only this profile's indexers and apply its exclusions and order.
    profile: Option<String>,
    /// `1` adds the parsed `resolution` to each result.
    quality: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchIndexersResponse {
    status: bool,
    results: Vec<ResultItem>,
    /// What the chosen profile's rules leave out, each with the reason (#1256).
    #[serde(skip_serializing_if = "Vec::is_empty")]
    left_out: Vec<LeftOut>,
    indexers: Vec<IndexerStatus>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LeftOut {
    #[serde(flatten)]
    result: ResultItem,
    reason: Rejection,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ResultItem {
    indexer: String,
    /// How many indexers list this release, when more than one does (#1375).
    #[serde(skip_serializing_if = "Option::is_none")]
    indexers: Option<usize>,
    title: String,
    nzb_url: String,
    size: i64,
    /// The summed pattern score, when the chosen profile has patterns (#1382).
    #[serde(skip_serializing_if = "Option::is_none")]
    score: Option<i32>,
    /// The names of the patterns that matched.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    matched: Vec<String>,
    posted: Option<Timestamp>,
    source_indexer: Option<String>,
    language: Option<String>,
    subs: Option<String>,
    info_hash: Option<String>,
    /// `available` when the preflight verifier recently confirmed the NZB (#314).
    availability: Option<String>,
    /// Only with `quality=1`: the resolution the release name states.
    #[serde(skip_serializing_if = "Option::is_none")]
    resolution: Option<&'static str>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct IndexerStatus {
    name: String,
    ok: bool,
    result_count: usize,
    error: Option<String>,
    elapsed_ms: u128,
}

async fn search_indexers(
    State(state): State<Arc<Search>>,
    Query(params): Query<SearchIndexersQuery>,
) -> Response {
    state.sync_settings().await;
    let q = params.q.unwrap_or_default();
    if q.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(serde_json::json!({"status": false, "error": "Query `q` is required"})),
        )
            .into_response();
    }
    // v1: int.TryParse && n is > 0 and <= 500, else 100.
    let limit: u32 = params
        .limit
        .as_deref()
        .and_then(|l| l.parse::<i64>().ok())
        .and_then(|n| u32::try_from(n).ok())
        .filter(|n| (1..=500).contains(n))
        .unwrap_or(100);

    let ct = CancellationToken::new();
    let view = state.ctx.search_view().await;
    let indexer_cfg = view.indexers;
    let global_proxy = indexer_cfg.proxy_url.clone();
    let search_ua_default = view.search_user_agent;
    let profile = params.profile.filter(|p| !p.is_empty());
    let chosen = match &profile {
        Some(token) => match state.service.profile_indexers(token).await {
            Some(names) => Some(names),
            None => {
                return (
                    StatusCode::BAD_REQUEST,
                    Json(serde_json::json!({"status": false, "error": "Unknown search profile"})),
                )
                    .into_response();
            }
        },
        None => None,
    };
    let quality = params.quality.as_deref() == Some("1");
    let indexers: Vec<_> = indexer_cfg
        .indexers
        .iter()
        .filter(|x| x.enabled && chosen.as_ref().is_none_or(|c| c.contains(&x.name)))
        .cloned()
        .collect();

    let per_indexer = futures_util::future::join_all(indexers.iter().map(|x| {
        let state = Arc::clone(&state);
        let indexer_cfg = indexer_cfg.clone();
        let global_proxy = global_proxy.clone();
        let ua_default = search_ua_default.clone();
        let q = q.clone();
        let ct = ct.clone();
        async move {
            let sw = Instant::now();
            let now = Timestamp::now();
            let hit_check = state
                .service
                .hit_tracker()
                .check(
                    &x.name,
                    HitType::Search,
                    x.hit_limit.map(i64::from),
                    x.hit_limit_reset_time.and_then(|h| i32::try_from(h).ok()),
                    now,
                )
                .await;
            if let Some(c) = &hit_check
                && !c.allowed
            {
                return (
                    IndexerStatus {
                        name: x.name.clone(),
                        ok: false,
                        result_count: 0,
                        error: Some(infinidysk_profiles::hits::HitTracker::format_skip_reason(
                            c,
                            HitType::Search,
                            now,
                        )),
                        elapsed_ms: sw.elapsed().as_millis(),
                    },
                    Vec::new(),
                );
            }
            let ua = IndexerConfig::per_indexer_search_user_agent(x).unwrap_or(ua_default);
            let proxy = if x.proxy_url.as_deref().is_none_or(|p| p.trim().is_empty()) {
                global_proxy.clone()
            } else {
                x.proxy_url.clone()
            };
            let timeout = indexer_cfg.effective_timeout_seconds(x);
            if state
                .service
                .rate_limiter()
                .wait(&x.name, x.max_requests_per_minute, &ct)
                .await
                .is_err()
            {
                tracing::warn!(indexer = %x.name, "Indexer search failed: rate limiter wait failed.");
                return (
                    IndexerStatus {
                        name: x.name.clone(),
                        ok: false,
                        result_count: 0,
                        error: Some("Indexer search failed unexpectedly.".to_owned()),
                        elapsed_ms: sw.elapsed().as_millis(),
                    },
                    Vec::new(),
                );
            }
            let client = match NewznabClient::with_options(
                &x.url,
                &x.api_key,
                indexer_cfg.effective_max_response_bytes(x),
                &ua,
                std::time::Duration::from_secs(timeout),
                x.skip_tls_verification,
            ) {
                Ok(c) => c.with_proxy(proxy.clone()).with_account(&x.url, x.account()),
                Err(e) => {
                    tracing::warn!(reason = %e, indexer = %x.name, "Indexer search failed: invalid indexer configuration.");
                    return (
                        IndexerStatus {
                            name: x.name.clone(),
                            ok: false,
                            result_count: 0,
                            error: Some(e.to_string()),
                            elapsed_ms: sw.elapsed().as_millis(),
                        },
                        Vec::new(),
                    );
                }
            };
            let health = state.service.indexer_health();
            let fingerprint = health::fingerprint(&x.url, &x.api_key);
            let items = match client.search(&q, limit, &ct).await {
                Ok(items) => {
                    health.succeeded(&x.name, fingerprint);
                    items
                }
                Err(e) => {
                    if let Some(failure) = health::classify(&e) {
                        health.failed(&x.name, Some(fingerprint), failure, Timestamp::now());
                    }
                    let msg = match &e {
                        infinidysk_indexer::Error::Indexer { message, .. } => {
                            // Newznab <error> protocol element (e.g. "[100] ..."): a
                            // known failure, logged like the response errors below.
                            tracing::warn!(reason = %e, indexer = %x.name, "Indexer search failed.");
                            message.clone()
                        }
                        other => {
                            if matches!(
                                other,
                                infinidysk_indexer::Error::Status(_)
                                    | infinidysk_indexer::Error::Refused { .. }
                                    | infinidysk_indexer::Error::TooLarge { .. }
                                    | infinidysk_indexer::Error::Format { .. }
                            ) {
                                // Known failure: one human-friendly warning with the
                                // controlled reason, no backtrace (the message carries
                                // safe response metadata but never URL/key/body).
                                tracing::warn!(reason = %other, indexer = %x.name, "Indexer search failed.");
                                other.to_string()
                            } else {
                                tracing::warn!(reason = %other, indexer = %x.name, "Indexer search failed unexpectedly.");
                                "Indexer search failed unexpectedly.".to_owned()
                            }
                        }
                    };
                    return (
                        IndexerStatus {
                            name: x.name.clone(),
                            ok: false,
                            result_count: 0,
                            error: Some(msg),
                            elapsed_ms: sw.elapsed().as_millis(),
                        },
                        Vec::new(),
                    );
                }
            };
            state
                .service
                .hit_tracker()
                .record(&x.name, HitType::Search, Timestamp::now())
                .await;
            let mapped: Vec<IndexerHit> = items
                .into_iter()
                .filter(|i| {
                    let strict = x.enable_strict_matching || x.account().is_some();
                    !strict || filename::matches(Some(&q), Some(&i.title))
                })
                .map(|item| IndexerHit {
                    indexer_name: x.name.clone(),
                    indexer_user_agent: ua.clone(),
                    indexer_proxy_url: proxy.clone(),
                    item,
                })
                .collect();
            let count = mapped.len();
            (
                IndexerStatus {
                    name: x.name.clone(),
                    ok: true,
                    result_count: count,
                    error: None,
                    elapsed_ms: sw.elapsed().as_millis(),
                },
                mapped,
            )
        }
    }))
    .await;

    let (statuses, hits): (Vec<IndexerStatus>, Vec<Vec<IndexerHit>>) =
        per_indexer.into_iter().unzip();
    let mut left_out = Vec::new();
    let mut merged = HashMap::new();
    let hits = if let Some(token) = &profile {
        // The token was known above; settings that changed since leave nothing to show.
        state
            .service
            .arrange_for_profile(token, &hits)
            .await
            .map_or_else(Vec::new, |(arranged, indexers)| {
                merged = indexers;
                left_out = arranged.left_out;
                arranged.kept
            })
    } else {
        // v1: GroupBy(NzbUrl).First().OrderByDescending(Posted ?? MinValue).
        let mut seen = std::collections::HashSet::new();
        let mut all: Vec<IndexerHit> = hits
            .into_iter()
            .flatten()
            .filter(|h| seen.insert(h.item.nzb_url.clone()))
            .collect();
        all.sort_by_key(|h| std::cmp::Reverse(h.item.posted.unwrap_or(Timestamp::MIN)));
        let (all, indexers) = state.service.merge_hits(all).await;
        merged = indexers;
        all
    };
    let rules = match &profile {
        Some(token) => state.service.get_profile(token).await.map(|p| p.rules),
        None => None,
    }
    .filter(|r| !r.patterns.is_empty());
    let item = |h: IndexerHit| {
        let i = h.item;
        let scored = rules.as_ref().map(|r| r.score(&i.title));
        ResultItem {
            score: scored.as_ref().map(|(score, _)| *score),
            matched: scored.map_or_else(Vec::new, |(_, names)| {
                names.into_iter().map(str::to_owned).collect()
            }),
            resolution: quality.then(|| resolution_name(&i.title)).flatten(),
            availability: state
                .ctx
                .preflight_cache_get(&i.nzb_url)
                .filter(|h| h.verdict == Verdict::Available)
                .map(|_| "available".to_owned()),
            indexers: merged.get(&i.nzb_url).copied(),
            indexer: h.indexer_name,
            title: i.title,
            nzb_url: i.nzb_url,
            size: i.size,
            posted: i.posted,
            source_indexer: i.source_indexer_name,
            language: i.language,
            subs: i.subs,
            info_hash: i.info_hash,
        }
    };
    let results: Vec<ResultItem> = hits.into_iter().map(item).collect();
    let left_out = left_out
        .into_iter()
        .map(|(hit, reason)| LeftOut {
            result: item(hit),
            reason,
        })
        .collect();

    Json(SearchIndexersResponse {
        status: true,
        results,
        left_out,
        indexers: statuses,
    })
    .into_response()
}

/// The resolution a release name states.
pub fn resolution_name(title: &str) -> Option<&'static str> {
    match quality::parse(Some(title)).resolution {
        quality::RESOLUTION_4320 => Some("4320p"),
        quality::RESOLUTION_2160 => Some("2160p"),
        quality::RESOLUTION_1080 => Some("1080p"),
        quality::RESOLUTION_720 => Some("720p"),
        quality::RESOLUTION_SD => Some("SD"),
        _ => None,
    }
}

// --- GET /adapters/newznab/{token}/api ---

#[derive(Debug, Deserialize)]
struct NewznabQuery {
    t: Option<String>,
    q: Option<String>,
    imdbid: Option<String>,
    #[allow(dead_code)]
    tvdbid: Option<String>,
    season: Option<i32>,
    ep: Option<i32>,
    #[allow(dead_code)]
    offset: Option<i32>,
    #[allow(dead_code)]
    limit: Option<i32>,
}

const NEWZNAB_NS: &str = "http://www.newznab.com/DTD/2010/feeds/attributes/";
const ATOM_NS: &str = "http://www.w3.org/2005/Atom";

fn xml_escape(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
        .replace('\'', "&apos;")
}

/// RFC 1123 (`"R"`) date like v1's `DateTimeOffset.ToString("R")`.
pub(crate) fn rfc1123(ts: Timestamp) -> String {
    let secs = u64::try_from(ts.as_second()).unwrap_or(0);
    httpdate::fmt_http_date(
        std::time::SystemTime::UNIX_EPOCH + std::time::Duration::from_secs(secs),
    )
}

/// A `host[:port]` that is safe to embed in an absolute URL (same charset rule as the
/// OIDC redirect host check).
fn valid_host(host: &str) -> bool {
    !host.is_empty()
        && !host.contains(|c: char| c.is_whitespace() || matches!(c, '/' | '\\' | '?' | '#' | '@'))
}

/// First entry of a possibly comma-separated forwarded header, trimmed.
fn forwarded_value(value: &str) -> &str {
    value.split(',').next().unwrap_or("").trim()
}

pub fn public_base_url(headers: &HeaderMap, uri: &Uri, configured: &str) -> String {
    let trimmed = configured.trim_end_matches('/');
    let mut base = if !trimmed.is_empty() && trimmed != "http://localhost:3000" {
        trimmed.to_owned()
    } else {
        // v1 `GetPublicBaseUrl` uses the request's own scheme/host. Origin-form request
        // URIs carry no authority, so the `Host` header (or `X-Forwarded-Host` behind a
        // proxy) is the host the client actually used; `localhost` is only a last resort.
        let scheme = headers
            .get("x-forwarded-proto")
            .and_then(|v| v.to_str().ok())
            .map(forwarded_value)
            .filter(|s| s.eq_ignore_ascii_case("http") || s.eq_ignore_ascii_case("https"))
            .map(str::to_ascii_lowercase)
            .or_else(|| uri.scheme_str().map(str::to_owned))
            .unwrap_or_else(|| "http".to_owned());
        let host = ["x-forwarded-host", header::HOST.as_str()]
            .into_iter()
            .filter_map(|name| headers.get(name))
            .filter_map(|v| v.to_str().ok())
            .map(forwarded_value)
            .find(|h| valid_host(h))
            .or_else(|| {
                uri.authority()
                    .map(axum::http::uri::Authority::as_str)
                    .filter(|h| valid_host(h))
            });
        match host {
            Some(host) => format!("{scheme}://{host}"),
            None => format!("{scheme}://localhost"),
        }
    };
    // The frontend proxy supplies its validated URL_BASE as this prefix (v1
    // GetPublicBaseUrl + X-Forwarded-Prefix).
    if let Some(raw) = headers
        .get("x-forwarded-prefix")
        .and_then(|v| v.to_str().ok())
    {
        let prefix = raw.trim().trim_end_matches('/');
        if !prefix.is_empty() && !base.ends_with(prefix) {
            base.push_str(prefix);
        }
    }
    base
}

/// The largest result count this instance can return (global default, raised by any
/// per-indexer override) — advertised in `t=caps`.
fn advertised_limit(cfg: &IndexerConfig) -> u32 {
    let global = cfg
        .search_result_limit
        .filter(|g| *g > 0)
        .unwrap_or(infinidysk_indexer::models::DEFAULT_SEARCH_RESULT_LIMIT);
    cfg.indexers
        .iter()
        .filter_map(|i| i.search_result_limit.filter(|p| *p > 0))
        .fold(global, u32::max)
}

fn caps_xml(limit: u32) -> String {
    use std::fmt::Write as _;
    let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    let _ = write!(
        xml,
        concat!(
            r#"<caps><server appversion="{}" version="0.1" title="NzbDav Search Profile" strapline="Newznab adapter for a NzbDav Search Profile"/>"#,
            r#"<limits max="{limit}" default="{limit}"/>"#,
            "<searching>",
            r#"<search available="no" supportedParams=""/>"#,
            r#"<tv-search available="yes" supportedParams="imdbid,season,ep"/>"#,
            r#"<movie-search available="yes" supportedParams="imdbid"/>"#,
            r#"<audio-search available="no" supportedParams=""/>"#,
            r#"<book-search available="no" supportedParams=""/>"#,
            "</searching>",
            r#"<categories><category id="2000" name="Movies"/><category id="5000" name="TV"/></categories>"#,
            "</caps>"
        ),
        xml_escape(env!("CARGO_PKG_VERSION")),
        limit = limit,
    );
    xml
}

fn feed_xml(
    profile: &Profile,
    base_url: &str,
    token: &str,
    items: &[(infinidysk_profiles::cache::Candidate, String)],
) -> String {
    use std::fmt::Write as _;
    let mut xml = String::from(r#"<?xml version="1.0" encoding="UTF-8"?>"#);
    let _ = write!(
        xml,
        r#"<rss version="2.0" xmlns:atom="{ATOM_NS}" xmlns:newznab="{NEWZNAB_NS}"><channel>"#
    );
    let _ = write!(
        xml,
        "<title>{}</title><description>Newznab adapter for a NzbDav Search Profile</description><link>{}</link><language>en-us</language><category>search</category>",
        xml_escape(&format!("NzbDav Search Profile: {}", profile.name)),
        xml_escape(base_url),
    );
    let _ = write!(
        xml,
        r#"<atom:link href="{}/adapters/newznab/{}/api" rel="self" type="application/rss+xml"/>"#,
        xml_escape(base_url),
        xml_escape(token),
    );
    let _ = write!(
        xml,
        r#"<newznab:response offset="0" total="{}"/>"#,
        items.len()
    );
    for (c, play_token) in items {
        let nzb_url = format!("{base_url}/api/search/{token}/nzb/{play_token}.nzb");
        let _ = write!(xml, "<item>");
        let _ = write!(xml, "<title>{}</title>", xml_escape(&c.title));
        let _ = write!(
            xml,
            r#"<guid isPermaLink="false">{}</guid>"#,
            xml_escape(play_token)
        );
        let _ = write!(xml, "<link>{}</link>", xml_escape(&nzb_url));
        let _ = write!(xml, "<comments></comments>");
        let _ = write!(
            xml,
            "<pubDate>{}</pubDate>",
            rfc1123(c.posted.unwrap_or_else(Timestamp::now))
        );
        let _ = write!(xml, "<category>Movies</category>");
        let _ = write!(xml, "<description>{}</description>", xml_escape(&c.title));
        let _ = write!(
            xml,
            r#"<enclosure url="{}" length="{}" type="application/x-nzb"/>"#,
            xml_escape(&nzb_url),
            c.size,
        );
        let _ = write!(xml, r#"<newznab:attr name="size" value="{}"/>"#, c.size);
        let _ = write!(xml, r#"<newznab:attr name="category" value="2000"/>"#);
        if let Some(g) = c.grabs {
            let _ = write!(xml, r#"<newznab:attr name="grabs" value="{g}"/>"#);
        }
        if let Some(p) = c.password {
            let _ = write!(xml, r#"<newznab:attr name="password" value="{p}"/>"#);
        }
        if let Some(d) = c.usenet_date {
            let _ = write!(
                xml,
                r#"<newznab:attr name="usenetdate" value="{}"/>"#,
                xml_escape(&rfc1123(d))
            );
        }
        let display_indexer = c
            .source_indexer_name
            .as_deref()
            .filter(|s| !s.trim().is_empty())
            .unwrap_or(&c.indexer_name);
        if !display_indexer.trim().is_empty() {
            let _ = write!(
                xml,
                r#"<newznab:attr name="hydraIndexerName" value="{}"/>"#,
                xml_escape(display_indexer)
            );
            let _ = write!(
                xml,
                r#"<newznab:attr name="sourceIndexerName" value="{}"/>"#,
                xml_escape(display_indexer)
            );
        }
        if let Some(l) = c.language.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = write!(
                xml,
                r#"<newznab:attr name="language" value="{}"/>"#,
                xml_escape(l)
            );
        }
        if let Some(subs) = c.subs.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = write!(
                xml,
                r#"<newznab:attr name="subs" value="{}"/>"#,
                xml_escape(subs)
            );
        }
        if let Some(h) = c.info_hash.as_deref().filter(|s| !s.trim().is_empty()) {
            let _ = write!(
                xml,
                r#"<newznab:attr name="infohash" value="{}"/>"#,
                xml_escape(h)
            );
        }
        let _ = write!(xml, "</item>");
    }
    let _ = write!(xml, "</channel></rss>");
    xml
}

fn xml_response(body: String) -> Response {
    (
        StatusCode::OK,
        [
            (header::CONTENT_TYPE, "application/xml; charset=utf-8"),
            (header::CACHE_CONTROL, "no-store, no-cache, must-revalidate"),
        ],
        body,
    )
        .into_response()
}

async fn newznab_api(
    State(state): State<Arc<Search>>,
    Path(url_token): Path<String>,
    Query(params): Query<NewznabQuery>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    let profile = state.service.get_profile(&token).await;
    let Some(profile) = profile else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !state.service.is_adapter_enabled(&token, "newznab").await {
        return StatusCode::NOT_FOUND.into_response();
    }

    let op = params.t.unwrap_or_default().to_lowercase();
    let view = state.ctx.search_view().await;
    let indexer_cfg = view.indexers.clone();
    if op.is_empty() || op == "caps" {
        return xml_response(caps_xml(advertised_limit(&indexer_cfg)));
    }

    let base_url = public_base_url(&headers, &uri, &view.public_url);

    let ct = CancellationToken::new();
    let result = if op == "movie"
        && let Some(imdbid) = params.imdbid.as_deref().filter(|s| !s.trim().is_empty())
    {
        let id = if imdbid.starts_with("tt") {
            imdbid.to_owned()
        } else {
            format!("tt{imdbid}")
        };
        state
            .service
            .search_by_imdb(&token, "movie", &id, &ct, params.q.as_deref(), false, true)
            .await
    } else if op == "tvsearch"
        && let (Some(imdbid), Some(season), Some(ep)) =
            (params.imdbid.as_deref(), params.season, params.ep)
        && !imdbid.trim().is_empty()
    {
        let digits = imdbid.strip_prefix("tt").unwrap_or(imdbid);
        let id = format!("tt{digits}:{season}:{ep}");
        state
            .service
            .search_by_imdb(&token, "series", &id, &ct, params.q.as_deref(), false, true)
            .await
    } else {
        Some(infinidysk_profiles::SearchOutcome {
            profile_token: token.clone(),
            r#type: op.clone(),
            id: String::new(),
            candidates: Vec::new(),
            play_tokens: Vec::new(),
        })
    };

    let Some(result) = result else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let items: Vec<(infinidysk_profiles::cache::Candidate, String)> = result
        .candidates
        .into_iter()
        .zip(result.play_tokens.iter().cloned())
        .collect();
    xml_response(feed_xml(&profile, &base_url, &url_token, &items))
}

// --- GET|OPTIONS /adapters/addon/{token}/manifest.json ---

const ADDON_LOGO: &str =
    "https://raw.githubusercontent.com/infinidysk/infinidysk/main/docs/assets/logo.png";

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct AddonManifest {
    id: String,
    version: String,
    name: String,
    description: String,
    logo: String,
    resources: Vec<String>,
    types: Vec<String>,
    catalogs: Vec<ManifestCatalog>,
    id_prefixes: Vec<String>,
    behavior_hints: BehaviorHints,
}

/// Stremio catalog descriptor (#318). `extra` is what makes the catalog searchable from
/// inside the player: `search` carries the query and `skip` pages through the results.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestCatalog {
    r#type: String,
    id: String,
    name: String,
    extra: Vec<ManifestExtra>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ManifestExtra {
    name: String,
    is_required: bool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct BehaviorHints {
    configurable: bool,
    configuration_required: bool,
}

pub fn cors_headers(mut response: Response) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        "*".parse().expect("static header"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        "GET, OPTIONS".parse().expect("static header"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "*".parse().expect("static header"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        "no-store, no-cache, must-revalidate"
            .parse()
            .expect("static header"),
    );
    response
}

async fn manifest_options() -> Response {
    cors_headers(StatusCode::NO_CONTENT.into_response())
}

async fn manifest(State(state): State<Arc<Search>>, Path(url_token): Path<String>) -> Response {
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    let Some(profile) = state.service.get_profile(&token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if !state.service.is_adapter_enabled(&token, "addon").await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let name = if profile.name.trim().is_empty() {
        "neodysk search profile".to_owned()
    } else {
        profile.name.clone()
    };
    let catalog =
        |r#type: &str, id: String, label: &str, extras: &[(&str, bool)]| ManifestCatalog {
            r#type: r#type.to_owned(),
            id,
            name: format!("{name} {label}"),
            extra: extras
                .iter()
                .map(|(extra, is_required)| ManifestExtra {
                    name: (*extra).to_owned(),
                    is_required: *is_required,
                })
                .collect(),
        };
    let types = ["movie", "series"];
    let mut catalogs = Vec::new();
    // Titles first; `search` is required, so no client shows an empty row on its home.
    if state.ctx.titles_enabled().await {
        catalogs.extend(types.map(|t| {
            catalog(
                t,
                title_catalog_id(&url_token),
                "titles",
                &[("search", true)],
            )
        }));
    }
    catalogs.extend(types.map(|t| {
        let extras = [("search", false), ("skip", false)];
        catalog(t, catalog_id(&url_token), "search", &extras)
    }));
    let manifest = AddonManifest {
        id: format!("nzbdav.profile.{url_token}"),
        version: env!("CARGO_PKG_VERSION").to_owned(),
        name,
        description: "Playable Usenet streams and a searchable catalog from this neodysk search \
                      profile's configured indexers."
            .to_owned(),
        logo: ADDON_LOGO.to_owned(),
        resources: vec![
            "stream".to_owned(),
            "subtitles".to_owned(),
            "catalog".to_owned(),
        ],
        types: vec!["movie".to_owned(), "series".to_owned()],
        catalogs,
        // `search` is the meta id prefix of a catalog hit (#318); without it a client
        // never asks the stream route for the ids the catalog hands out.
        id_prefixes: [
            "tt",
            "tmdb",
            "tvdb",
            "kitsu",
            "mal",
            "anilist",
            CATALOG_ID_PREFIX,
        ]
        .iter()
        .map(|s| (*s).to_owned())
        .collect(),
        // The configure page exists for every profile (#316); `configurationRequired` is
        // the profile's own opt-in, so an installation nobody configured keeps installing
        // straight from the manifest URL.
        behavior_hints: BehaviorHints {
            configurable: true,
            configuration_required: profile.require_addon_configuration,
        },
    };
    cors_headers(Json(manifest).into_response())
}

// --- GET /adapters/addon/{token}/configure/profiles ---

/// What the configure page offers: every configured search profile, and which one the
/// installation searches with. `selected: null` means the addon's own profile.
#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigureProfiles {
    selected: Option<String>,
    profiles: Vec<ConfigureProfile>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigureProfile {
    token: String,
    name: String,
    indexer_names: Vec<String>,
}

#[derive(Debug, Deserialize)]
struct ConfigureSelectionBody {
    /// The profile to search with; absent, empty or the addon's own token clears the pick.
    token: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct ConfigureSelectionResponse {
    selected: Option<String>,
}

async fn configure_options() -> Response {
    cors_headers_with_methods(StatusCode::NO_CONTENT.into_response(), "GET, PUT, OPTIONS")
}

/// The pick as the addon route honours it: the stored selection while that profile exists,
/// else `None` (the installation searches with its own profile).
async fn effective_selection(state: &Search, token: &str) -> Option<String> {
    let selected = state.service.selections().get(token)?;
    let exists = state.service.get_profile(&selected).await.is_some();
    (selected != token && exists).then_some(selected)
}

/// Gates shared by both configure routes: the token must be a configured profile that
/// offers the `addon` adapter, exactly like the manifest.
async fn configure_allowed(state: &Search, token: &str) -> bool {
    state.service.get_profile(token).await.is_some()
        && state.service.is_adapter_enabled(token, "addon").await
}

async fn configure_profiles(
    State(state): State<Arc<Search>>,
    Path(url_token): Path<String>,
) -> Response {
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    if !configure_allowed(&state, &token).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let selected = effective_selection(&state, &token).await;
    let mut profiles: Vec<ConfigureProfile> = state
        .service
        .profiles()
        .await
        .into_iter()
        .map(|p| ConfigureProfile {
            token: p.token,
            name: p.name,
            indexer_names: p.indexer_names,
        })
        .collect();
    // The installation's own profile first: it is the "no pick" choice every other
    // profile is picked against.
    profiles.sort_by_key(|p| p.token != token);
    cors_headers(Json(ConfigureProfiles { selected, profiles }).into_response())
}

async fn configure_selection(
    State(state): State<Arc<Search>>,
    Path(url_token): Path<String>,
    body: Option<Json<ConfigureSelectionBody>>,
) -> Response {
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    if !configure_allowed(&state, &token).await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let selected = body
        .and_then(|Json(body)| body.token)
        .map(|t| t.trim().to_owned())
        .filter(|t| !t.is_empty() && *t != token);
    if let Some(selected) = &selected
        && state.service.get_profile(selected).await.is_none()
    {
        return cors_headers(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "Unknown search profile."})),
            )
                .into_response(),
        );
    }
    if let Err(e) = state
        .service
        .selections()
        .set(&token, selected.as_deref())
        .await
    {
        return cors_headers(
            (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(serde_json::json!({"error": e})),
            )
                .into_response(),
        );
    }
    cors_headers(Json(ConfigureSelectionResponse { selected }).into_response())
}

// --- GET|OPTIONS /adapters/addon/{token}/catalog/{type}/{id}[/{extra}].json (#318) ---

/// Meta id prefix of a catalog hit (#318). The id also carries the search query, and the
/// manifest lists this prefix in `idPrefixes`, so a client asks the stream route for the
/// ids the catalog hands out.
pub const CATALOG_ID_PREFIX: &str = "search";

/// Everything but RFC 3986's unreserved characters is escaped, so an encoded query carries
/// no `:`, `|` or `/`: the meta id stays one URL path segment, and the `:{season}:{episode}`
/// suffix Stremio appends to series ids stays unambiguous.
const CATALOG_QUERY_ESCAPE: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'_')
    .remove(b'.')
    .remove(b'~');

/// The catalog id of one profile: one catalog per token serves both types, so a client
/// keeps them apart by type (design of #318).
fn catalog_id(token: &str) -> String {
    format!("neodysk-{token}")
}

/// The catalog of movies and series (#1378), beside the release catalog.
fn title_catalog_id(token: &str) -> String {
    format!("neodysk-titles-{token}")
}

/// The Stremio id of a catalog tile: `search:{escaped query}`, plus `|{tile}` for every
/// tile after the first, so the tiles of one search keep distinct ids. The stream route
/// reads only the query.
#[must_use]
pub fn catalog_meta_id(query: &str, tile: usize) -> String {
    let escaped = utf8_percent_encode(query.trim(), CATALOG_QUERY_ESCAPE);
    if tile == 0 {
        format!("{CATALOG_ID_PREFIX}:{escaped}")
    } else {
        format!("{CATALOG_ID_PREFIX}:{escaped}|{tile}")
    }
}

/// A clicked catalog tile: the query it was built from and the season/episode Stremio
/// appends to series ids.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CatalogHit {
    pub query: String,
    pub episode: Option<(i32, i32)>,
}

/// Parses a catalog meta id (#318). `None` means the id is an external content id, which
/// the stream route resolves with `search_by_imdb` as before.
#[must_use]
pub fn parse_catalog_id(id: &str) -> Option<CatalogHit> {
    let rest = id.strip_prefix(CATALOG_ID_PREFIX)?.strip_prefix(':')?;
    let (rest, episode) = strip_episode_suffix(rest);
    let rest = strip_tile_suffix(rest);
    let query = percent_decode_str(rest)
        .decode_utf8_lossy()
        .trim()
        .to_owned();
    if query.is_empty() {
        return None;
    }
    Some(CatalogHit { query, episode })
}

/// Strips Stremio's `:{season}:{episode}` suffix. A `:` inside a query is escaped, so two
/// trailing integers are always that suffix.
fn strip_episode_suffix(rest: &str) -> (&str, Option<(i32, i32)>) {
    let Some((head, episode)) = rest.rsplit_once(':') else {
        return (rest, None);
    };
    let Some((head, season)) = head.rsplit_once(':') else {
        return (rest, None);
    };
    match (season.parse::<i32>(), episode.parse::<i32>()) {
        (Ok(season), Ok(episode)) => (head, Some((season, episode))),
        _ => (rest, None),
    }
}

/// Strips the `|{tile}` discriminator [`catalog_meta_id`] adds.
fn strip_tile_suffix(rest: &str) -> &str {
    match rest.rsplit_once('|') {
        Some((head, tile)) if !tile.is_empty() && tile.bytes().all(|b| b.is_ascii_digit()) => head,
        _ => rest,
    }
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogResponse {
    metas: Vec<CatalogMeta>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct CatalogMeta {
    id: String,
    r#type: String,
    name: String,
    poster: String,
    poster_shape: &'static str,
    #[serde(skip_serializing_if = "String::is_empty")]
    description: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    release_info: Option<String>,
}

async fn catalog_options() -> Response {
    cors_headers(StatusCode::NO_CONTENT.into_response())
}

/// Stremio's `catalog` resource (#318): the profile's indexers, searchable from inside the
/// player. `search` runs the query, `skip` pages through the releases. A request without a
/// query lists nothing, because browsing a catalog that has no content of its own would
/// mean searching the indexers without a term.
async fn catalog(
    State(state): State<Arc<Search>>,
    Path((url_token, r#type, file)): Path<(String, String, String)>,
) -> Response {
    let Some(path) = file.strip_suffix(".json") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    // A client appends the extras to the catalog id: `{id}` or `{id}/{key}={value}&…`.
    let (id, extras) = path
        .split_once('/')
        .map_or((path, ""), |(id, extras)| (id, extras));
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    let Some(profile) = state.service.get_profile(&token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let titles = id == title_catalog_id(&url_token);
    if !state.service.is_adapter_enabled(&token, "addon").await
        || !(titles && state.ctx.titles_enabled().await || id == catalog_id(&url_token))
        || !matches!(r#type.as_str(), "movie" | "series")
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let extras = parse_extras(extras);
    let skip = extras
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("skip"))
        .and_then(|(_, value)| value.trim().parse::<usize>().ok())
        .unwrap_or(0);
    let Some(query) = extras
        .iter()
        .find(|(key, _)| key.eq_ignore_ascii_case("search"))
        .map(|(_, value)| value.trim())
        .filter(|query| !query.is_empty())
    else {
        return cors_headers(Json(CatalogResponse { metas: Vec::new() }).into_response());
    };

    if titles {
        // One page: a title search has few hits.
        let language = tmdb_language(profile.preferred_audio_languages.as_deref());
        let metas = if skip == 0 {
            title_metas(&state, &r#type, query, language.as_deref()).await
        } else {
            Vec::new()
        };
        return cors_headers(Json(CatalogResponse { metas }).into_response());
    }

    let ct = CancellationToken::new();
    // The catalog only lists releases, so it does not start a preflight; the play URL a
    // click produces does.
    let meta_id = catalog_meta_id(query, 0);
    let Some(result) = state
        .service
        .search_text(&token, &r#type, &meta_id, query, None, &ct, false)
        .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let metas: Vec<CatalogMeta> = distinct_titles(result.candidates)
        .into_iter()
        .enumerate()
        .map(|(tile, candidate)| CatalogMeta {
            id: catalog_meta_id(query, tile),
            r#type: r#type.clone(),
            name: candidate.title.clone(),
            poster: ADDON_LOGO.to_owned(),
            poster_shape: "regular",
            description: catalog_description(&candidate),
            release_info: None,
        })
        .skip(skip)
        .collect();
    cors_headers(Json(CatalogResponse { metas }).into_response())
}

/// The tiles of the title catalog. Their `tt` ids make the client load the detail page
/// from its own metadata addon and ask this one for streams.
async fn title_metas(
    state: &Search,
    r#type: &str,
    query: &str,
    language: Option<&str>,
) -> Vec<CatalogMeta> {
    let found = state
        .ctx
        .title_search(r#type == "series", query, language)
        .await;
    found
        .into_iter()
        .map(|title| CatalogMeta {
            id: title.imdb_id,
            r#type: r#type.to_owned(),
            name: title.name,
            poster: title.poster.unwrap_or_else(|| ADDON_LOGO.to_owned()),
            poster_shape: "poster",
            description: String::new(),
            release_info: title.year.map(|year| year.to_string()),
        })
        .collect()
}

/// The two-letter code of the profile's first preferred audio language, which is what
/// TMDB takes; `None` without one it would know.
fn tmdb_language(preferred: Option<&[String]>) -> Option<String> {
    // The first word names the language; what follows is a region, as in `pt-BR`. The
    // parsed set has no order to pick from.
    let first = preferred?.first()?;
    let word = first
        .split(|c: char| !c.is_alphanumeric())
        .find(|w| !w.is_empty())?;
    let code = language::parse_languages(Some(word)).into_iter().next()?;
    let code = infinidysk_core::subs::lang2(&code);
    (code.len() == 2).then_some(code)
}

/// Splits Stremio's catalog extras (`key=value&key=value`); a client may omit any of them.
fn parse_extras(raw: &str) -> Vec<(String, String)> {
    raw.split('&')
        .filter_map(|pair| pair.split_once('='))
        .map(|(key, value)| (key.to_owned(), value.to_owned()))
        .collect()
}

/// One tile per distinct release title: a release every indexer lists is one result, in
/// the profile's quality order.
fn distinct_titles(candidates: Vec<Candidate>) -> Vec<Candidate> {
    let mut seen = std::collections::HashSet::new();
    candidates
        .into_iter()
        .filter(|candidate| candidate.copy_of.is_none())
        .filter(|candidate| seen.insert(candidate.title.to_lowercase()))
        .collect()
}

/// The second line of a catalog tile: size, parsed quality, age and the indexer.
fn catalog_description(candidate: &Candidate) -> String {
    let indexer = candidate
        .source_indexer_name
        .as_deref()
        .filter(|name| !name.trim().is_empty())
        .unwrap_or(&candidate.indexer_name);
    let mut parts = vec![format!("💾 {}", play::format_bytes(candidate.size))];
    if let Some(quality) = play::quality_label(&candidate.title) {
        parts.push(quality);
    }
    if let Some(posted) = play::release_date(candidate) {
        parts.push(format!(
            "📅 {}",
            play::format_age(Timestamp::now() - posted)
        ));
    }
    parts.push(format!("🌐 {indexer}"));
    parts.join(" | ")
}

// --- GET /api/search/{token}/nzb/{playToken}.nzb (v1 NzbProxyController) ---

/// v1 `ProfileReleaseName.SanitizeFileName`: invalid filename chars become `_`, trimmed,
/// empty → "untitled".
pub fn sanitize_file_name(title: &str) -> String {
    if title.trim().is_empty() {
        return "untitled".to_owned();
    }
    let clean: String = title
        .chars()
        .map(|c| {
            if c.is_control() || matches!(c, '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*') {
                '_'
            } else {
                c
            }
        })
        .collect::<String>()
        .trim()
        .to_owned();
    if clean.is_empty() {
        "untitled".to_owned()
    } else {
        clean
    }
}

/// v1 `ProfileReleaseName.ToNzbFileName`: `SanitizeFileName` plus `.nzb`.
pub fn to_nzb_file_name(title: &str) -> String {
    format!("{}.nzb", sanitize_file_name(title))
}

/// v1 `NzbProxyController.Get`: resolve the play token, then fetch (coalesced, bounded)
/// the NZB from the source indexer and serve it as an attachment.
async fn nzb_proxy(
    State(state): State<Arc<Search>>,
    Path((url_token, file)): Path<(String, String)>,
) -> Response {
    let Some(play_token) = file.strip_suffix(".nzb") else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let play_token = play_token.to_owned();
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    if state.service.get_profile(&token).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    // `addon` too: the stream listing's `nzbUrl` variant points here (#315), so a profile
    // that only enables the Stremio addon can hand the NZB to a native NNTP client.
    if !state.service.is_adapter_enabled(&token, "json").await
        && !state.service.is_adapter_enabled(&token, "newznab").await
        && !state.service.is_adapter_enabled(&token, "addon").await
    {
        return StatusCode::NOT_FOUND.into_response();
    }
    let Some(entry) = state.service.cache().get(&play_token) else {
        return (StatusCode::NOT_FOUND, "Link expired. Re-search to refresh.").into_response();
    };
    if entry.profile_token != token {
        return StatusCode::NOT_FOUND.into_response();
    }
    let candidate = entry.primary().clone();
    if candidate.nzb_url.trim().is_empty() {
        return StatusCode::NOT_FOUND.into_response();
    }

    let ct = CancellationToken::new();
    let result = state
        .ctx
        .nzb_fetch(
            NzbFetchRequest {
                url: candidate.nzb_url.clone(),
                indexer_name: candidate.indexer_name.clone(),
                proxy_url: candidate.proxy_url.clone().unwrap_or_default(),
                user_agent: candidate.indexer_user_agent.clone(),
                skip_tls_verification: state
                    .ctx
                    .search_view()
                    .await
                    .indexers
                    .should_skip_tls_verification(&candidate.indexer_name),
            },
            std::time::Duration::from_secs(60),
            true,
            ct,
        )
        .await;

    match result {
        Err(NzbFetchError::Cancelled) => StatusCode::OK.into_response(),
        Err(NzbFetchError::Failed(_)) => (
            StatusCode::BAD_GATEWAY,
            "Failed to fetch NZB from source indexer.",
        )
            .into_response(),
        Ok(None) => (
            StatusCode::BAD_GATEWAY,
            "Source indexer failed to return the NZB.",
        )
            .into_response(),
        Ok(Some(bytes)) => {
            let mut response = (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/x-nzb")],
                bytes,
            )
                .into_response();
            let disposition = axum::http::HeaderValue::from_str(&format!(
                "attachment; filename=\"{}\"",
                to_nzb_file_name(&candidate.title)
            ))
            .expect("header value");
            response
                .headers_mut()
                .insert(header::CONTENT_DISPOSITION, disposition);
            response
        }
    }
}

// --- GET|OPTIONS /api/search/{token}/lookup (v1 JsonSearchController) ---

#[derive(Debug, Deserialize)]
struct LookupQuery {
    r#type: Option<String>,
    id: Option<String>,
    season: Option<i32>,
    episode: Option<i32>,
    q: Option<String>,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
struct LookupItem {
    title: String,
    indexer: String,
    source_indexer: Option<String>,
    size_bytes: i64,
    posted_at: Option<Timestamp>,
    usenet_date: Option<Timestamp>,
    grabs: Option<i32>,
    password_flag: Option<i32>,
    language: Option<String>,
    subs: Option<String>,
    info_hash: Option<String>,
    play_url: String,
}

async fn lookup_options() -> Response {
    cors_headers(StatusCode::NO_CONTENT.into_response())
}

async fn lookup(
    State(state): State<Arc<Search>>,
    Path(url_token): Path<String>,
    Query(params): Query<LookupQuery>,
    headers: HeaderMap,
    uri: Uri,
) -> Response {
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    if state.service.get_profile(&token).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !state.service.is_adapter_enabled(&token, "json").await {
        return StatusCode::NOT_FOUND.into_response();
    }
    let (Some(r#type), Some(id)) = (params.r#type, params.id) else {
        return cors_headers(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "type and id are required (type=movie|series, id=tt1234567)."})),
            )
                .into_response(),
        );
    };
    if r#type.is_empty() || id.trim().is_empty() {
        return cors_headers(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"error": "type and id are required (type=movie|series, id=tt1234567)."})),
            )
                .into_response(),
        );
    }
    // v1: series with season+episode and a bare id becomes "{id}:{season}:{episode}".
    let id = if r#type.eq_ignore_ascii_case("series")
        && let (Some(season), Some(episode)) = (params.season, params.episode)
        && !id.contains(':')
    {
        format!("{id}:{season}:{episode}")
    } else {
        id
    };

    state.sync_settings().await;
    let ct = CancellationToken::new();
    let Some(result) = state
        .service
        .search_by_imdb(&token, &r#type, &id, &ct, params.q.as_deref(), false, true)
        .await
    else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let base_url = public_base_url(&headers, &uri, &state.ctx.search_view().await.public_url);
    let profile_name = state
        .service
        .get_profile(&token)
        .await
        .map_or_default(|p| p.name);
    let items: Vec<LookupItem> = result
        .candidates
        .iter()
        .zip(result.play_tokens.iter())
        .filter(|(c, _)| c.copy_of.is_none())
        .map(|(c, play_token)| LookupItem {
            title: c.title.clone(),
            indexer: c.indexer_name.clone(),
            source_indexer: c.source_indexer_name.clone(),
            size_bytes: c.size,
            posted_at: c.posted,
            usenet_date: c.usenet_date,
            grabs: c.grabs,
            password_flag: c.password,
            language: c.language.clone(),
            subs: c.subs.clone(),
            info_hash: c.info_hash.clone(),
            play_url: format!("{base_url}/api/search/{url_token}/play/{play_token}.mkv"),
        })
        .collect();
    let count = items.len();
    cors_headers(
        Json(serde_json::json!({
            "profile": profile_name,
            "type": result.r#type,
            "id": result.id,
            "count": count,
            "results": items,
        }))
        .into_response(),
    )
}

// --- POST|OPTIONS /adapters/addon/{token}/failover_order (v1 FailoverOrderController) ---

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FailoverOrderRequest {
    streams: Option<Vec<FailoverStream>>,
    order: Option<Vec<String>>,
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct FailoverStream {
    #[allow(dead_code)]
    name: Option<String>,
    failover_id: Option<String>,
}

fn cors_headers_with_methods(mut response: Response, methods: &'static str) -> Response {
    let headers = response.headers_mut();
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_ORIGIN,
        "*".parse().expect("static header"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_METHODS,
        methods.parse().expect("static header"),
    );
    headers.insert(
        header::ACCESS_CONTROL_ALLOW_HEADERS,
        "*".parse().expect("static header"),
    );
    headers.insert(
        header::CACHE_CONTROL,
        "no-store, no-cache, must-revalidate"
            .parse()
            .expect("static header"),
    );
    response
}

async fn failover_options() -> Response {
    cors_headers_with_methods(StatusCode::NO_CONTENT.into_response(), "POST, OPTIONS")
}

async fn failover_order(
    State(state): State<Arc<Search>>,
    Path(url_token): Path<String>,
    Json(body): Json<FailoverOrderRequest>,
) -> Response {
    let Some(resolved) = resolve_url_token(&state, &url_token).await else {
        return StatusCode::NOT_FOUND.into_response();
    };
    let token = resolved.profile_token;
    if state.service.get_profile(&token).await.is_none() {
        return StatusCode::NOT_FOUND.into_response();
    }
    if !state.service.is_adapter_enabled(&token, "addon").await {
        return StatusCode::NOT_FOUND.into_response();
    }
    // v1: `streams[*].failoverId` when `streams` is present, else `order`; blank entries dropped.
    let ids: Vec<String> = match &body.streams {
        Some(streams) => streams
            .iter()
            .filter_map(|s| s.failover_id.clone())
            .filter(|x| !x.trim().is_empty())
            .collect(),
        None => body
            .order
            .clone()
            .unwrap_or_default()
            .into_iter()
            .filter(|x| !x.trim().is_empty())
            .collect(),
    };
    if ids.is_empty() {
        return cors_headers_with_methods(
            (
                StatusCode::BAD_REQUEST,
                Json(serde_json::json!({"ok": false, "error": "no failoverIds in body"})),
            )
                .into_response(),
            "POST, OPTIONS",
        );
    }

    let mut groups: std::collections::HashMap<(String, String), Vec<String>> =
        std::collections::HashMap::new();
    let mut seen: std::collections::HashMap<(String, String), std::collections::HashSet<String>> =
        std::collections::HashMap::new();
    let mut matched = 0usize;
    for id in &ids {
        let Some(entry) = state.service.cache().get(id) else {
            continue;
        };
        if entry.profile_token != token {
            continue;
        }
        let c = entry.primary();
        let key = preferred::release_identity_key(
            c.size,
            c.poster.as_deref(),
            c.usenet_date,
            Some(&c.nzb_url),
        );
        let gk = (entry.r#type.clone(), entry.id.clone());
        let list = groups.entry(gk.clone()).or_default();
        let seen_set = seen.entry(gk).or_default();
        if seen_set.insert(key.clone()) {
            list.push(key);
            matched += 1;
        }
    }
    for ((r#type, id), keys) in &groups {
        state
            .preferred_order
            .report(&token, r#type, id, "aiostreams", keys);
    }
    if !groups.is_empty() {
        tracing::info!(
            profile_token = %token,
            matched,
            total = ids.len(),
            titles = groups.len(),
            "FailoverOrder reported"
        );
    }
    let titles: Vec<serde_json::Value> = groups
        .iter()
        .map(|((r#type, id), keys)| {
            serde_json::json!({"type": r#type, "id": id, "count": keys.len()})
        })
        .collect();
    cors_headers_with_methods(
        Json(serde_json::json!({
            "ok": true,
            "total": ids.len(),
            "matched": matched,
            "unmatched": ids.len() - matched,
            "titles": titles,
        }))
        .into_response(),
        "POST, OPTIONS",
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::http::HeaderValue;

    fn headers_language(value: &str) -> Option<String> {
        tmdb_language(Some(&[value.to_owned()]))
    }

    #[test]
    fn a_preferred_language_becomes_the_code_tmdb_takes() {
        for (preferred, code) in [
            ("eng", "en"),
            ("German", "de"),
            ("fra", "fr"),
            ("swe", "sv"),
            ("cze", "cs"),
            ("hun", "hu"),
            ("pt-BR", "pt"),
        ] {
            assert_eq!(
                headers_language(preferred).as_deref(),
                Some(code),
                "{preferred}"
            );
        }
        assert_eq!(headers_language("unheard of"), None);
        assert_eq!(tmdb_language(None), None);
    }

    fn headers(pairs: &[(&'static str, &str)]) -> HeaderMap {
        let mut h = HeaderMap::new();
        for (k, v) in pairs {
            h.insert(*k, HeaderValue::from_str(v).unwrap());
        }
        h
    }

    fn origin_form() -> Uri {
        "/adapters/addon/tok/stream/movie/tt123.json"
            .parse()
            .unwrap()
    }

    #[test]
    fn catalog_meta_ids_round_trip_to_their_query() {
        // A space, a colon and a pipe in the query survive the id, and the two characters
        // the id format itself uses stay escaped — that is what keeps the `:season:episode`
        // suffix and the `|tile` discriminator unambiguous.
        let query = "Star Trek: Discovery | 4K";
        let id = catalog_meta_id(query, 0);
        assert_eq!(id, "search:Star%20Trek%3A%20Discovery%20%7C%204K");
        let hit = parse_catalog_id(&id).unwrap();
        assert_eq!(hit.query, query);
        assert_eq!(hit.episode, None);

        // A tile after the first carries its discriminator; the stream route reads only
        // the query.
        let tile = catalog_meta_id(query, 3);
        assert_eq!(tile, format!("{id}|3"));
        assert_eq!(parse_catalog_id(&tile).unwrap().query, query);

        // Stremio appends the season/episode to series ids.
        let hit = parse_catalog_id(&format!("{tile}:2:07")).unwrap();
        assert_eq!(hit.query, query);
        assert_eq!(hit.episode, Some((2, 7)));
    }

    #[test]
    fn parse_catalog_id_leaves_external_ids_alone() {
        assert!(parse_catalog_id("tt0133093").is_none());
        assert!(parse_catalog_id("tmdb:603").is_none());
        assert!(parse_catalog_id("search").is_none());
        assert!(
            parse_catalog_id("search:").is_none(),
            "an empty query is not a catalog hit"
        );
        // A single trailing integer is part of the query, not an episode suffix.
        assert_eq!(
            parse_catalog_id("search:Blade%20Runner:2049")
                .unwrap()
                .query,
            "Blade Runner:2049"
        );
    }

    #[test]
    fn public_base_url_prefers_configured() {
        let h = headers(&[("host", "ignored.example")]);
        assert_eq!(
            public_base_url(&h, &origin_form(), "https://dysk.example.com/"),
            "https://dysk.example.com"
        );
    }

    #[test]
    fn public_base_url_treats_localhost_placeholder_as_unset() {
        let h = headers(&[("host", "umbrel.internal:30132")]);
        assert_eq!(
            public_base_url(&h, &origin_form(), "http://localhost:3000"),
            "http://umbrel.internal:30132"
        );
    }

    #[test]
    fn public_base_url_falls_back_to_host_header_when_unset() {
        // Origin-form request URIs carry no authority; the Host header is the host the
        // client actually used and must replace the old `localhost` fallback.
        let h = headers(&[("host", "umbrel.internal:30132")]);
        let uri = origin_form();
        assert!(uri.authority().is_none());
        assert_eq!(
            public_base_url(&h, &uri, ""),
            "http://umbrel.internal:30132"
        );
    }

    #[test]
    fn public_base_url_honors_forwarded_host_and_proto() {
        let h = headers(&[
            ("x-forwarded-host", "dysk.example.com:8443"),
            ("x-forwarded-proto", "HTTPS"),
            ("host", "10.0.0.5:3000"),
        ]);
        assert_eq!(
            public_base_url(&h, &origin_form(), ""),
            "https://dysk.example.com:8443"
        );
    }

    #[test]
    fn public_base_url_forwarded_host_list_first_entry_wins() {
        let h = headers(&[
            ("x-forwarded-host", "a.example, b.example"),
            ("host", "fallback.example"),
        ]);
        assert_eq!(public_base_url(&h, &origin_form(), ""), "http://a.example");
    }

    #[test]
    fn public_base_url_skips_unusable_host_values() {
        let h = headers(&[
            ("x-forwarded-host", "bad/host"),
            ("host", "fallback.example"),
        ]);
        assert_eq!(
            public_base_url(&h, &origin_form(), ""),
            "http://fallback.example"
        );
        let h = headers(&[("x-forwarded-proto", "gopher"), ("host", "h.example")]);
        assert_eq!(public_base_url(&h, &origin_form(), ""), "http://h.example");
    }

    #[test]
    fn public_base_url_uses_uri_authority_for_absolute_form() {
        let h = HeaderMap::new();
        let uri: Uri = "http://proxy.internal:8080/api".parse().unwrap();
        assert_eq!(public_base_url(&h, &uri, ""), "http://proxy.internal:8080");
    }

    #[test]
    fn public_base_url_localhost_only_when_no_host_at_all() {
        let h = HeaderMap::new();
        assert_eq!(public_base_url(&h, &origin_form(), ""), "http://localhost");
    }

    #[test]
    fn public_base_url_appends_forwarded_prefix() {
        let h = headers(&[("host", "h.example"), ("x-forwarded-prefix", "/dysk/")]);
        assert_eq!(
            public_base_url(&h, &origin_form(), ""),
            "http://h.example/dysk"
        );
        let h = headers(&[("x-forwarded-prefix", "/dysk")]);
        assert_eq!(
            public_base_url(&h, &origin_form(), "http://h.example/dysk"),
            "http://h.example/dysk"
        );
    }
}
