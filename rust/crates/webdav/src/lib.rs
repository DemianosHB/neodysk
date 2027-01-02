//! `WebDAV` over the virtual tree, plus `/view/<path>` downloads keyed by query string.
//!
//! Read-only except `/nzbs/<category>/<file>`, where `PUT` queues an NZB and `DELETE`
//! drops a queued one — and only for the admin credential; the optional read-only
//! credential gets 403 on mutating methods, and every refused write is logged and
//! reported to the event hook. Links under `/completed-symlinks` appear as
//! `<name>.rclonelink` files whose body is the link target.

mod body;
mod decypharr;
pub use decypharr::DecypharrStreams;

use infinidysk_db::{IpBlockPolicy, IpBlocker};
use std::fmt::Write as _;
use std::future::Future as _;
use std::io::SeekFrom;
use std::net::{IpAddr, Ipv4Addr, SocketAddr};
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError, RwLock, RwLockReadGuard};
use std::task::{Context, Poll};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use axum::Router;
use axum::body::{Body, to_bytes};
use axum::extract::{ConnectInfo, Query, Request, State};
use axum::http::{Extensions, HeaderMap, HeaderName, HeaderValue, Method, StatusCode, Uri, header};
use axum::response::{IntoResponse, Response};
use base64::Engine as _;
use base64::engine::general_purpose::{STANDARD, URL_SAFE_NO_PAD};
use bytes::Bytes;
use futures_util::{Stream, StreamExt as _, stream};
use hmac::{Hmac, KeyInit as _, Mac as _};
use infinidysk_core::link::{Refused, UNCOUNTED};
use infinidysk_core::secret::same;
use infinidysk_core::throttle::SharedThrottle;
use infinidysk_core::wait::{age, now_ns};
use infinidysk_queue::{Queue, Submission, service};
use infinidysk_vfs::{
    Delivery, Kind, Node, Origin, Removal, Session, Sessions, Vfs, admit_altmount_use,
};

pub use infinidysk_vfs::ALTMOUNT_RETIRED_BIT;
use percent_encoding::{AsciiSet, NON_ALPHANUMERIC, percent_decode_str, utf8_percent_encode};
use quick_xml::escape::escape;
use serde::Deserialize;
use sha2::{Digest as _, Sha256};
use tokio::io::{AsyncReadExt, AsyncSeekExt};

pub use infinidysk_core::proxy::{IpNet, client_ip, forwarded, parse_proxy};

const LINK_SUFFIX: &str = ".rclonelink";
const LINKS: &str = "/completed-symlinks";
/// Largest body accepted by `PUT`; the NZB inside is capped by the parser.
const MAX_NZB: usize = infinidysk_queue::nzb::MAX_UPLOAD;
/// Bytes per body chunk streamed to the client.
const CHUNK: usize = 256 * 1024;
/// Seconds a subtitle read waits for the first cue before it answers `503` with
/// `Retry-After`: the demuxer has to reach a subtitle block first, and a media server
/// should fail cleanly instead of holding the connection in silence (#473).
pub const SUBTITLE_GRACE_SECS: u64 = 5;
/// `Retry-After` on a subtitle read that has nothing to serve yet.
const RETRY_AFTER: HeaderValue = HeaderValue::from_static("5");
/// The `403` body of a refused write, so a client sees why it was refused.
const READ_ONLY: &str = "This WebDAV share is read-only; writes are refused.";
const ALLOW: &str = "OPTIONS, GET, HEAD, PROPFIND, PUT, DELETE";
/// Characters of a user agent kept in read history.
const MAX_USER_AGENT: usize = 200;
/// Unreserved characters (RFC 3986) and `/` stay literal in hrefs.
const PATH: &AsciiSet = &NON_ALPHANUMERIC
    .remove(b'-')
    .remove(b'.')
    .remove(b'_')
    .remove(b'~');

pub use infinidysk_core::password::{HASH_PREFIX, hash_bytes, hash_password, is_hashed};

/// One Basic credential.
pub struct Credential {
    pub user: String,
    /// The password, or [`hash_password`]'s output for it (env-set passwords stay plain).
    pub password: String,
    /// The install key of a hashed `password`; unused for a plain one.
    pub hash_key: String,
}

/// The credentials accepted on the router.
pub struct Basic {
    pub admin: Credential,
    /// Also accepted, but only for the read methods (`OPTIONS`, `PROPFIND`, `GET`, `HEAD`).
    pub read_only: Option<Credential>,
}

pub enum Auth {
    /// HTTP Basic with these credentials.
    Basic(Basic),
    Disabled,
}

/// What a request's credentials grant.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Clearance {
    /// Every method, including `PUT`/`DELETE`.
    Admin,
    /// Read methods only; mutating methods get 403.
    ReadOnly,
}

pub struct WebDav {
    pub vfs: Arc<Vfs>,
    pub queue: Arc<Queue>,
    /// Swapped when settings change.
    pub access: RwLock<Access>,
    /// Called once per refused write, on every attempt; the receiver throttles.
    pub events: RwLock<Option<EventHook>>,
    /// Seconds a streamed response may go unconsumed before the read is closed; 0 disables.
    /// Shared with the HTTP listener's write guard, so one setting drives both.
    pub idle_timeout_secs: Arc<AtomicU64>,
    /// Seconds a subtitle read waits for its first cue before answering `503`; 0 waits
    /// for as long as the extraction runs.
    pub subtitle_grace_secs: AtomicU64,
    /// Wrong Basic-auth passwords per client address. Its own instance, so a client with a
    /// stale password cannot lock the admin out of the web UI. Free while nothing is locked.
    pub login_throttle: SharedThrottle,
    /// The persistent block list, shared with the web login (#828): the second line after
    /// `login_throttle`, checked before any credential is looked at.
    pub ip_blocker: Arc<IpBlocker>,
}

/// A write the read-only share refused; the binary turns it into a notification.
pub struct WriteRejected {
    pub path: String,
    /// The user agent and address of the writer, as read history names it.
    pub client: String,
}

/// What [`WebDav::set_events`] installs.
pub type EventHook = Arc<dyn Fn(WriteRejected) + Send + Sync>;

/// Access for altmount's `/api/files/stream` STRM URLs, kept while migrated STRM files
/// still use them. Holds the SHA-256 hex of altmount's `download_key`, which is itself
/// `sha256(api_key)`, so the stored row cannot be replayed as a key, and counts every
/// request served so the route can retire once nothing uses it.
#[derive(Clone, Debug)]
pub struct AltmountStrm {
    /// Signed Decypharr stream links; when set, the altmount download key route is off.
    pub decypharr: Option<Arc<DecypharrStreams>>,
    /// Lowercase hex of `sha256(download_key)`, one per imported altmount API key.
    pub key_hashes: Vec<String>,
    pub uses: Arc<AtomicU64>,
}

pub struct Access {
    pub auth: Auth,
    /// `downloadKey` that `/view` requires; `/view` refuses everything when `None`.
    pub download_key: Option<String>,
    /// Key of [`sign_view`] tokens, which `/view` also accepts for their one path.
    pub link_key: Option<String>,
    /// Key of STRM URLs, which `/view/.ids/…` accepts per item ([`strm_key`]).
    pub strm_key: Option<String>,
    /// Keys `strm_key` replaced, still accepted during their grace period, counting uses.
    pub previous_strm: Vec<(String, Arc<AtomicU64>)>,
    /// Also accept C#'s earlier STRM key form, counting each use.
    pub legacy_strm: Option<Arc<AtomicU64>>,
    /// Also serve altmount's `/api/files/stream` STRM URLs, counting each use; the route
    /// answers 404 while this is `None`.
    pub altmount_strm: Option<AltmountStrm>,
    /// Peers whose `X-Forwarded-For` names the client in read history.
    pub trusted_proxies: Vec<IpNet>,
    /// When failed Basic-auth attempts block the client address (`auth.ip_block`).
    pub ip_block: IpBlockPolicy,
}

/// A `token` for `/view/<path>` alone, valid until `expires` (Unix seconds).
pub fn sign_view(key: &str, path: &str, expires: u64) -> String {
    let mac = view_mac(key, path, expires).finalize().into_bytes();
    format!("{expires}.{}", URL_SAFE_NO_PAD.encode(mac))
}

fn verify_view(key: &str, path: &str, token: &str, now: u64) -> bool {
    let Some((expires, mac)) = token.split_once('.') else {
        return false;
    };
    let (Ok(expires), Ok(mac)) = (expires.parse::<u64>(), URL_SAFE_NO_PAD.decode(mac)) else {
        return false;
    };
    now < expires && view_mac(key, path, expires).verify_slice(&mac).is_ok()
}

fn view_mac(key: &str, path: &str, expires: u64) -> Hmac<Sha256> {
    #[allow(clippy::expect_used)] // HMAC takes keys of any length.
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(format!("view\0{expires}\0{}", normalize(path)).as_bytes());
    mac
}

/// The `downloadKey` of a `/view/<path>` URL handed to one access link (#1383): it opens
/// only with the `link` and `stream` it was made for, so its limits cannot be stripped off.
pub fn link_view_key(key: &str, path: &str, link: uuid::Uuid, stream: &str) -> String {
    strm_key(key, &format!("link\0{link}\0{stream}\0{}", normalize(path)))
}

/// `body` as the access link of `slot` may receive it: counted, held to the link's
/// bandwidth, and ended once the link is revoked. The slot is freed with the body.
pub fn metered_body(body: Body, slot: infinidysk_core::link::Slot) -> Body {
    let chunks = body.into_data_stream();
    Body::from_stream(stream::try_unfold(
        (chunks, slot),
        |(mut chunks, slot)| async move {
            let Some(chunk) = chunks.next().await.transpose()? else {
                return Ok::<_, axum::Error>(None);
            };
            let bytes = chunk.len() as u64;
            let wait = slot
                .meter()
                .take(
                    slot.link(),
                    bytes,
                    unix_ms(),
                    tokio::time::Instant::now().into_std(),
                )
                .ok_or_else(|| axum::Error::new(std::io::Error::other("the access link ended")))?;
            if !wait.is_zero() {
                // A player that seeks or leaves drops this mid-wait.
                let mut unsent = Unsent { slot: &slot, bytes };
                tokio::time::sleep(wait).await;
                unsent.bytes = 0;
                // The link may have been revoked or have ended while the chunk waited.
                if !slot.meter().usable(slot.link(), unix_ms()) {
                    return Err(axum::Error::new(std::io::Error::other(
                        "the access link ended",
                    )));
                }
            }
            // After the wait: a player that left during it got nothing.
            slot.meter().served(slot.link(), bytes);
            Ok(Some((chunk, (chunks, slot))))
        },
    ))
}

/// Bandwidth charged for a chunk that is still waiting: returned if it is dropped.
struct Unsent<'a> {
    slot: &'a infinidysk_core::link::Slot,
    bytes: u64,
}

impl Drop for Unsent<'_> {
    fn drop(&mut self) {
        if self.bytes > 0 {
            self.slot.meter().refund(self.slot.link(), self.bytes);
        }
    }
}

fn unix_ms() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| i64::try_from(d.as_millis()).unwrap_or(i64::MAX))
}

/// The answer to a request an access link may not make.
pub fn link_refused(refused: Refused) -> Response {
    if refused == Refused::Gone {
        return StatusCode::NOT_FOUND.into_response();
    }
    let mut response = (StatusCode::TOO_MANY_REQUESTS, refused.message()).into_response();
    response
        .headers_mut()
        .insert(header::RETRY_AFTER, HeaderValue::from_static("30"));
    response
}

/// The `downloadKey` of a STRM URL for `path` (`.ids/…`, no leading slash):
/// `hex(HMAC-SHA256(key, path))`, as C# wrote it.
pub fn strm_key(key: &str, path: &str) -> String {
    #[allow(clippy::expect_used)] // HMAC takes keys of any length.
    let mut mac =
        Hmac::<Sha256>::new_from_slice(key.as_bytes()).expect("HMAC accepts keys of any length");
    mac.update(path.as_bytes());
    hex(&mac.finalize().into_bytes())
}

/// C#'s earlier STRM key form: `hex(SHA-256(path + "_" + key))`.
pub fn legacy_strm_key(key: &str, path: &str) -> String {
    hex(&Sha256::digest(format!("{path}_{key}")))
}

fn hex(bytes: &[u8]) -> String {
    bytes
        .iter()
        .fold(String::with_capacity(bytes.len() * 2), |mut s, b| {
            let _ = write!(s, "{b:02x}");
            s
        })
}

/// When a refused request last logged C#'s retired STRM key form, Unix seconds.
static LEGACY_WARNED: AtomicU64 = AtomicU64::new(0);

/// Whether `got` is the STRM key of `path` (`/.ids/…`).
fn strm_allowed(access: &Access, path: &str, got: &str) -> bool {
    let (Some(path), Some(key)) = (
        path.strip_prefix('/').filter(|p| p.starts_with(".ids/")),
        &access.strm_key,
    ) else {
        return false;
    };
    if same(strm_key(key, path).as_bytes(), got.as_bytes()) {
        return true;
    }
    if let Some((_, uses)) = access
        .previous_strm
        .iter()
        .find(|(old, _)| same(strm_key(old, path).as_bytes(), got.as_bytes()))
    {
        uses.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let legacy = std::iter::once(key)
        .chain(access.previous_strm.iter().map(|(old, _)| old))
        .any(|k| same(legacy_strm_key(k, path).as_bytes(), got.as_bytes()));
    if !legacy {
        return false;
    }
    if let Some(uses) = &access.legacy_strm {
        uses.fetch_add(1, Ordering::Relaxed);
        return true;
    }
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs();
    let last = LEGACY_WARNED.load(Ordering::Relaxed);
    if now >= last + 3600
        && LEGACY_WARNED
            .compare_exchange(last, now, Ordering::Relaxed, Ordering::Relaxed)
            .is_ok()
    {
        tracing::warn!(
            reason = "STRM link in a pre-migration format; rescan the media server library",
            "refused a STRM playback link"
        );
    }
    false
}

/// Lock-free shutdown signal for `WebDAV`, `/view` and legacy STRM playback streams.
///
/// Hot-path checks read a single atomic boolean with no mutex contention; pending opens,
/// seeks, fence waits and chunk reads wake asynchronously via [`tokio::sync::Notify`].
#[derive(Clone, Default)]
pub struct Shutdown {
    stopped: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
}

impl Shutdown {
    #[must_use]
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks shutdown active and wakes every pending open, read or stream wait.
    pub fn trigger(&self) {
        self.stopped.store(true, Ordering::Release);
        self.notify.notify_waiters();
    }

    /// Whether shutdown has been triggered (single atomic load, no lock).
    #[must_use]
    pub fn is_stopped(&self) -> bool {
        self.stopped.load(Ordering::Acquire)
    }

    /// Resolves once [`trigger`](Self::trigger) has been called.
    pub async fn wait(&self) {
        if self.is_stopped() {
            return;
        }
        let notified = self.notify.notified();
        tokio::pin!(notified);
        notified.as_mut().enable();
        if self.is_stopped() {
            return;
        }
        notified.await;
    }
}

/// Response extension set on a `GET` whose body streams a tracked playback read (an item
/// file under `/content`, `/.ids` or an imported legacy path). Layers use it to tell playback
/// apart from small fixed bodies such as a queued NZB or a shutdown `503`.
#[derive(Clone, Copy, Debug)]
pub struct PlaybackBody;

/// Runs a `GET` path lookup, or gives up with `None` once shutdown starts, so a pending
/// database lookup cannot hold a playback request past the drain. `HEAD` always finishes.
async fn unless_stopped<T>(
    shutdown: &Shutdown,
    head: bool,
    lookup: impl std::future::Future<Output = T>,
) -> Option<T> {
    if head {
        return Some(lookup.await);
    }
    tokio::select! {
        biased;
        () = shutdown.wait() => None,
        found = lookup => Some(found),
    }
}

#[derive(Clone)]
struct RouterState {
    dav: Arc<WebDav>,
    shutdown: Shutdown,
}

impl WebDav {
    fn signed_stream(&self, uri: &Uri) -> Option<(AltmountStrm, ImportedTarget)> {
        if !uri.path().contains("/stream/") {
            return None;
        }
        let strm = self.access().altmount_strm.clone()?;
        let item = strm.decypharr.as_ref()?.resolve(uri)?;
        Some((strm, ImportedTarget::Item(item)))
    }

    fn access(&self) -> RwLockReadGuard<'_, Access> {
        self.access.read().unwrap_or_else(PoisonError::into_inner)
    }

    /// Installs the hook every refused write is reported to.
    pub fn set_events(&self, on_event: EventHook) {
        *self.events.write().unwrap_or_else(PoisonError::into_inner) = Some(on_event);
    }

    /// Reports a refused write to the hook, when one is installed.
    fn rejected(&self, path: &str, client: &str) {
        let events = self
            .events
            .read()
            .unwrap_or_else(PoisonError::into_inner)
            .clone();
        if let Some(events) = events {
            events(WriteRejected {
                path: path.to_owned(),
                client: client.to_owned(),
            });
        }
    }

    /// Sets the idle timeout for streamed reads, in seconds; 0 disables it.
    pub fn set_idle_timeout(&self, seconds: u64) {
        self.idle_timeout_secs.store(seconds, Ordering::Relaxed);
    }

    /// The idle timeout in seconds, shared with the HTTP listener.
    pub fn idle_timeout_handle(&self) -> Arc<AtomicU64> {
        Arc::clone(&self.idle_timeout_secs)
    }

    /// The idle timeout for streamed reads, if enabled.
    pub fn idle_timeout(&self) -> Option<Duration> {
        match self.idle_timeout_secs.load(Ordering::Relaxed) {
            0 => None,
            secs => Some(Duration::from_secs(secs)),
        }
    }

    /// Sets how long a subtitle read waits for its first cue, in seconds; 0 waits for as
    /// long as the extraction runs.
    pub fn set_subtitle_grace(&self, seconds: u64) {
        self.subtitle_grace_secs.store(seconds, Ordering::Relaxed);
    }

    /// How long a subtitle read waits for its first cue, if bounded.
    pub fn subtitle_grace(&self) -> Option<Duration> {
        match self.subtitle_grace_secs.load(Ordering::Relaxed) {
            0 => None,
            secs => Some(Duration::from_secs(secs)),
        }
    }
}

pub fn router(state: Arc<WebDav>) -> Router {
    router_with_shutdown(state, Shutdown::new())
}

/// Like [`router`], ending active playback streams and refusing new ones once `shutdown`
/// is triggered.
pub fn router_with_shutdown(state: Arc<WebDav>, shutdown: Shutdown) -> Router {
    Router::new()
        .route("/view/{*path}", axum::routing::get(view).head(view))
        .route(
            "/api/files/stream",
            axum::routing::get(altmount_stream).head(altmount_stream),
        )
        .fallback(dav)
        .with_state(RouterState {
            dav: state,
            shutdown,
        })
}

#[derive(Deserialize)]
struct ViewQuery {
    #[serde(rename = "downloadKey")]
    download_key: Option<String>,
    /// From [`sign_view`].
    token: Option<String>,
    /// Tags the read so a player can find its own session.
    player: Option<String>,
    /// The access link the URL was handed to, and the stream it counts as; see
    /// [`link_view_key`].
    link: Option<uuid::Uuid>,
    stream: Option<String>,
}

async fn view(
    State(state): State<RouterState>,
    Query(query): Query<ViewQuery>,
    method: Method,
    headers: HeaderMap,
    extensions: Extensions,
    uri: Uri,
) -> Response {
    let dav = &state.dav;
    if let Some((strm, target)) = dav.signed_stream(&uri) {
        return serve_imported(state, method, &headers, &extensions, strm, target).await;
    }
    let Some(path) = decode(uri.path()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let path = path.strip_prefix("/view").unwrap_or(&path);
    let allowed = {
        let access = dav.access();
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .unwrap_or_default()
            .as_secs();
        if let (Some(link), Some(counted)) = (query.link, &query.stream) {
            let key = access.strm_key.as_ref().or(access.download_key.as_ref());
            matches!(
                (key, &query.download_key),
                (Some(key), Some(got))
                    if same(link_view_key(key, path, link, counted).as_bytes(), got.as_bytes())
            )
        } else {
            matches!(
                (&access.download_key, &query.download_key),
                (Some(want), Some(got)) if same(want.as_bytes(), got.as_bytes())
            ) || matches!(
                (&access.link_key, &query.token),
                (Some(key), Some(token)) if verify_view(key, path, token, now)
            ) || query
                .download_key
                .as_deref()
                .is_some_and(|got| strm_allowed(&access, path, got))
        }
    };
    if !allowed {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let player = query
        .player
        .filter(|p| p.len() <= 64 && p.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'));
    let client = client(&headers, peer(&extensions), &dav.access().trusted_proxies);
    let head = method == Method::HEAD;
    let Some(resolved) = unless_stopped(&state.shutdown, head, resolve(&dav.vfs, path)).await
    else {
        return shutting_down_response();
    };
    match resolved {
        Ok(Some(node)) => {
            let origin = Origin {
                delivery: Delivery::WebDav,
                client,
                player,
            };
            // A read for an access link counts against it; a probe serves no bytes.
            let mut slot = None;
            if let (Some(link), Some(counted), Some(meter)) =
                (query.link, &query.stream, dav.vfs.link_meter())
            {
                let now_ms = unix_ms();
                let refuse = |refused| {
                    meter.report_refused(link, refused, node.name());
                    link_refused(refused)
                };
                if !meter.usable(link, now_ms) {
                    return refuse(Refused::Gone);
                }
                if !head && counted != UNCOUNTED {
                    match meter.acquire(link, counted, now_ms, Instant::now()) {
                        Ok(taken) => slot = Some(taken),
                        Err(refused) => return refuse(refused),
                    }
                }
            }
            let response = get(
                &dav.vfs,
                &node,
                &headers,
                head,
                origin,
                dav.idle_timeout(),
                dav.subtitle_grace(),
                &state.shutdown,
            )
            .await;
            match slot {
                Some(slot) if response.status().is_success() => {
                    response.map(|body| metered_body(body, slot))
                }
                Some(slot) => {
                    slot.discard();
                    response
                }
                None => response,
            }
        }
        Ok(None) => StatusCode::NOT_FOUND.into_response(),
        Err(error) => failed(&error),
    }
}

/// The verifier stored for an altmount STRM `download_key`: its SHA-256, lowercase hex.
#[must_use]
pub fn altmount_download_key_verifier(download_key: &str) -> String {
    hex(&Sha256::digest(download_key.as_bytes()))
}

/// Whether `download_key` matches one of the stored altmount STRM verifiers
/// (`sha256(download_key)`, lowercase hex). Folds over every stored hash: the comparison time
/// must not depend on which one matched.
#[must_use]
pub fn verify_altmount_download_key(key_hashes: &[String], download_key: &str) -> bool {
    let hashed = altmount_download_key_verifier(download_key);
    key_hashes.iter().fold(false, |ok, want| {
        ok | same(want.as_bytes(), hashed.as_bytes())
    })
}

/// The `download_key` and the candidate `path` values of an altmount `/api/files/stream`
/// query, best candidate first (see [`path_candidates`]).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AltmountStream {
    pub download_key: Option<String>,
    pub paths: Vec<String>,
}

/// Parses the query of an altmount `/api/files/stream` URL, for callers that read a STRM
/// body instead of serving the request.
#[must_use]
pub fn parse_altmount_stream(query: &str) -> AltmountStream {
    let params = parse_altmount_stream_query(query);
    AltmountStream {
        download_key: params.download_key,
        paths: params.raw_path.map_or_default(path_candidates),
    }
}

/// Serves altmount's `/api/files/stream?path=<path>&download_key=<sha256>` STRM URLs while
/// `upgrade.altmount_strm` is on, and answers 404 while it is off.
async fn altmount_stream(
    State(state): State<RouterState>,
    method: Method,
    headers: HeaderMap,
    extensions: Extensions,
    uri: Uri,
) -> Response {
    let dav = &state.dav;
    let strm = dav.access().altmount_strm.clone();
    let Some(strm) = strm else {
        return StatusCode::NOT_FOUND.into_response();
    };
    if strm.decypharr.is_some() {
        return StatusCode::NOT_FOUND.into_response();
    }
    let params = parse_altmount_stream_query(uri.query().unwrap_or(""));
    let allowed = params
        .download_key
        .as_deref()
        .is_some_and(|got| verify_altmount_download_key(&strm.key_hashes, got));
    if !allowed {
        return StatusCode::UNAUTHORIZED.into_response();
    }
    let paths = params.raw_path.map_or_default(path_candidates);
    if paths.is_empty() {
        return StatusCode::BAD_REQUEST.into_response();
    }
    serve_imported(
        state,
        method,
        &headers,
        &extensions,
        strm,
        ImportedTarget::Paths(paths),
    )
    .await
}

/// What an imported stream link resolves to: altmount's virtual paths, or the one item a
/// signed Decypharr identity is bound to.
enum ImportedTarget {
    Paths(Vec<String>),
    Item(infinidysk_core::ItemId),
}

/// Serves an imported STRM target with ranges and HEAD, counting the use of the route.
async fn serve_imported(
    state: RouterState,
    method: Method,
    headers: &HeaderMap,
    extensions: &Extensions,
    strm: AltmountStrm,
    target: ImportedTarget,
) -> Response {
    let dav = &state.dav;
    let trusted = dav.access().trusted_proxies.clone();
    let head = method == Method::HEAD;
    let lookup = async {
        match target {
            ImportedTarget::Item(item) => resolve(&dav.vfs, &format!("/{}", item.ids_path())).await,
            ImportedTarget::Paths(paths) => {
                for candidate in &paths {
                    if let Some(node) = dav.vfs.lookup_legacy_stream(candidate).await? {
                        return Ok(Some(node));
                    }
                }
                Ok(None)
            }
        }
    };
    let Some(resolved) = unless_stopped(&state.shutdown, head, lookup).await else {
        return shutting_down_response();
    };
    let node = match resolved {
        Ok(Some(node)) => node,
        Ok(None) => return StatusCode::NOT_FOUND.into_response(),
        Err(error) => return failed(&error),
    };
    // A retired route answers like one that is off, also for a request that was in flight.
    if !admit_altmount_use(&strm.uses) {
        return StatusCode::NOT_FOUND.into_response();
    }
    let origin = Origin {
        delivery: Delivery::WebDav,
        client: client(headers, peer(extensions), &trusted),
        player: None,
    };
    get(
        &dav.vfs,
        &node,
        headers,
        head,
        origin,
        dav.idle_timeout(),
        dav.subtitle_grace(),
        &state.shutdown,
    )
    .await
}

/// What `/api/files/stream` carries.
#[derive(Debug, PartialEq, Eq)]
struct AltmountStreamQuery<'a> {
    download_key: Option<String>,
    /// The undecoded text after `path=`, up to a trailing `download_key`; see
    /// [`path_candidates`]. It is not decoded before the key is checked, so a request without
    /// a valid key costs no more than finding the key.
    raw_path: Option<&'a str>,
}

/// The most `&` cuts tried in a path: a name rarely holds more, and each costs a lookup.
const MAX_PATH_CUTS: usize = 16;

/// Candidate values of a raw `path`, best first: the whole percent-decoded text, which keeps a
/// `+` or `&` as altmount wrote it (it only escapes spaces); then the form-decoded one (`+` is
/// a space); then the same two cut at each `&` from the right, longest first, for extra
/// parameters after the name.
fn path_candidates(raw: &str) -> Vec<String> {
    let mut paths = Vec::new();
    let cuts = raw
        .match_indices('&')
        .rev()
        .take(MAX_PATH_CUTS)
        .map(|(at, _)| &raw[..at]);
    for text in std::iter::once(raw).chain(cuts) {
        for candidate in [decode(text), decode_form(text)].into_iter().flatten() {
            if !candidate.trim_matches('/').is_empty() && !paths.contains(&candidate) {
                paths.push(candidate);
            }
        }
    }
    paths
}

/// Splits altmount's query. Its writer escapes only spaces in `path`, so a file name may hold
/// a raw `&`, `=` or `+`, even the text `&download_key=`. The key is therefore taken from
/// before `path=` when it is there, and otherwise from the last `&download_key=`.
fn parse_altmount_stream_query(query: &str) -> AltmountStreamQuery<'_> {
    let (before, after) = if let Some(rest) = query.strip_prefix("path=") {
        ("", Some(rest))
    } else if let Some((before, rest)) = query.split_once("&path=") {
        (before, Some(rest))
    } else {
        (query, None)
    };
    let mut download_key = before
        .split('&')
        .filter_map(|pair| pair.split_once('='))
        .rfind(|(name, _)| *name == "download_key")
        .and_then(|(_, value)| decode_form(value));
    let raw_path = after.map(|after| match after.rsplit_once("&download_key=") {
        Some((raw, key)) if download_key.is_none() => {
            download_key = decode_form(key.split('&').next().unwrap_or(""));
            raw
        }
        _ => after,
    });
    AltmountStreamQuery {
        download_key,
        raw_path,
    }
}

/// Percent-decodes `value`, reading `+` as a space as a form does.
fn decode_form(value: &str) -> Option<String> {
    if value.contains('+') {
        decode(&value.replace('+', " "))
    } else {
        decode(value)
    }
}

async fn dav(State(state): State<RouterState>, request: Request) -> Response {
    let dav = &state.dav;
    if matches!(*request.method(), Method::GET | Method::HEAD)
        && let Some((strm, target)) = dav.signed_stream(request.uri())
    {
        let (method, headers, extensions) = (
            request.method().clone(),
            request.headers().clone(),
            request.extensions().clone(),
        );
        return serve_imported(state, method, &headers, &extensions, strm, target).await;
    }
    let throttled = matches!(dav.access().auth, Auth::Basic(_));
    // The closure borrows the headers, not the request, whose body is not `Sync`: it lives
    // across the await that saves a block.
    let headers = request.headers();
    let peer_ip = peer(request.extensions()).unwrap_or(IpAddr::V4(Ipv4Addr::UNSPECIFIED));
    let real_ip = || client_ip(headers, peer_ip, &dav.access().trusted_proxies).unwrap_or(peer_ip);
    let throttle_ip = || throttle_key(real_ip());
    // A locked-out client is refused before its credentials are looked at, so the answer
    // does not tell whether a guess was right.
    if throttled && let Some(wait) = dav.ip_blocker.check(throttle_ip()) {
        tracing::debug!(
            client = %throttle_ip(), retry_after = wait.as_secs(), surface = "webdav",
            "blocked address refused"
        );
        return too_many(wait);
    }
    if throttled && let Some(wait) = dav.login_throttle.check(throttle_ip, Instant::now()) {
        // The lockout itself was logged once when it started; a client retrying with the
        // wrong password must not flood the log.
        tracing::debug!(
            client = %throttle_ip(), retry_after = wait.as_secs(), surface = "webdav",
            "webdav login throttled"
        );
        return too_many(wait);
    }
    let Some(clearance) = authorized(&dav.access().auth, request.headers()) else {
        // A request without credentials is the normal Basic challenge, not a wrong guess.
        if throttled && request.headers().contains_key(header::AUTHORIZATION) {
            let ip = throttle_ip();
            let user = basic_credentials(headers).map_or_else(String::new, |(user, _)| {
                String::from_utf8_lossy(&user).into_owned()
            });
            let real = real_ip();
            let policy = dav.access().ip_block;
            if let Err(error) = infinidysk_db::ip_blocks::record_failure(
                &dav.ip_blocker,
                real,
                &user,
                "webdav",
                policy,
            )
            .await
            {
                tracing::warn!(reason = %error, "could not save an address block");
            }
            if let Some(wait) = dav.login_throttle.failure(ip, Instant::now()) {
                tracing::warn!(
                    client = %ip, retry_after = wait.as_secs(), surface = "webdav",
                    "webdav client locked out after repeated wrong passwords"
                );
            }
        }
        return (
            StatusCode::UNAUTHORIZED,
            [(header::WWW_AUTHENTICATE, "Basic realm=\"infinidysk\"")],
        )
            .into_response();
    };
    if throttled {
        dav.login_throttle.success(throttle_ip);
        dav.ip_blocker.success(throttle_ip());
    }
    let Some(path) = decode(request.uri().path()) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    if clearance == Clearance::ReadOnly
        && !matches!(
            request.method().as_str(),
            "OPTIONS" | "PROPFIND" | "GET" | "HEAD"
        )
    {
        let path = normalize(&path);
        let client = client(
            request.headers(),
            peer(request.extensions()),
            &dav.access().trusted_proxies,
        );
        tracing::warn!(
            path, %client, surface = "webdav", op = request.method().as_str(),
            reason = "the read-only credential may not write",
            "refused a write over WebDAV"
        );
        dav.rejected(&path, &client);
        return read_only();
    }
    let path = normalize(&path);
    let method = request.method().clone();
    let result = match method.as_str() {
        "OPTIONS" => Ok(([
            (HeaderName::from_static("dav"), "1"),
            (header::ALLOW, ALLOW),
            (HeaderName::from_static("ms-author-via"), "DAV"),
        ],)
            .into_response()),
        "PROPFIND" => {
            let base = request
                .extensions()
                .get::<infinidysk_core::url::UrlBase>()
                .map_or("", |b| b.0.as_str());
            propfind(dav, &path, base, request.headers()).await
        }
        "GET" | "HEAD" => {
            let head = method == Method::HEAD;
            let headers = request.headers();
            let peer = peer(request.extensions());
            let client = client(headers, peer, &dav.access().trusted_proxies);
            let Some(resolved) =
                unless_stopped(&state.shutdown, head, resolve(&dav.vfs, &path)).await
            else {
                return shutting_down_response();
            };
            match resolved {
                Ok(Some(node)) => Ok(get(
                    &dav.vfs,
                    &node,
                    headers,
                    head,
                    Origin {
                        delivery: Delivery::WebDav,
                        client,
                        player: None,
                    },
                    dav.idle_timeout(),
                    dav.subtitle_grace(),
                    &state.shutdown,
                )
                .await),
                Ok(None) => Ok(StatusCode::NOT_FOUND.into_response()),
                Err(error) => Err(error),
            }
        }
        "PUT" => put(&dav.queue, &path, request.into_body()).await,
        "DELETE" => {
            let client = client(
                request.headers(),
                peer(request.extensions()),
                &dav.access().trusted_proxies,
            );
            delete(dav, &path, &client).await
        }
        "MKCOL" => match resolve(&dav.vfs, &path).await {
            Ok(Some(_)) => Ok(StatusCode::METHOD_NOT_ALLOWED.into_response()),
            Ok(None) => Ok(StatusCode::FORBIDDEN.into_response()),
            Err(error) => Err(error),
        },
        _ => Ok(StatusCode::FORBIDDEN.into_response()),
    };
    result.unwrap_or_else(|error| failed(&error))
}

fn peer(extensions: &Extensions) -> Option<IpAddr> {
    extensions
        .get::<ConnectInfo<SocketAddr>>()
        .map(|info| info.0.ip())
}

/// Who a read is for in read history: the user agent and the peer address, or the
/// forwarded client when the peer is a trusted proxy.
pub fn client(headers: &HeaderMap, peer: Option<IpAddr>, trusted: &[IpNet]) -> String {
    let agent: String = headers
        .get(header::USER_AGENT)
        .and_then(|v| v.to_str().ok())
        .unwrap_or_default()
        .trim()
        .chars()
        .filter(|c| !c.is_control())
        .take(MAX_USER_AGENT)
        .collect();
    let address = peer.map(|peer| {
        let peer = peer.to_canonical();
        match forwarded(headers, peer, trusted) {
            Some(client) => format!("{client} via {peer}"),
            None => peer.to_string(),
        }
    });
    match address {
        Some(address) if agent.is_empty() => address,
        Some(address) => format!("{agent} · {address}"),
        None => agent,
    }
}

/// The address failed logins are counted under: IPv6 clients by their /64 network, since
/// one host usually holds a whole /64 and could otherwise rotate through it.
fn throttle_key(ip: IpAddr) -> IpAddr {
    infinidysk_core::throttle::client_key(ip)
}

/// The `429` for a locked-out client; `Retry-After` is the rest of the lockout in seconds.
fn too_many(wait: Duration) -> Response {
    (
        StatusCode::TOO_MANY_REQUESTS,
        [(header::RETRY_AFTER, wait.as_secs().max(1).to_string())],
    )
        .into_response()
}

/// The `403` for a mutating request, stating why it was refused.
fn read_only() -> Response {
    (
        StatusCode::FORBIDDEN,
        [(header::CONTENT_TYPE, "text/plain; charset=utf-8")],
        READ_ONLY,
    )
        .into_response()
}

fn shutting_down_response() -> Response {
    (
        StatusCode::SERVICE_UNAVAILABLE,
        [(header::RETRY_AFTER, RETRY_AFTER)],
    )
        .into_response()
}

fn failed(error: &infinidysk_vfs::Error) -> Response {
    if matches!(error, infinidysk_vfs::Error::ShuttingDown) {
        return shutting_down_response();
    }
    tracing::warn!(reason = %error, "webdav request failed");
    StatusCode::INTERNAL_SERVER_ERROR.into_response()
}

/// Whether `headers` carry one of `auth`'s credentials, and the clearance it grants.
pub fn authorized(auth: &Auth, headers: &HeaderMap) -> Option<Clearance> {
    let Auth::Basic(basic) = auth else {
        return Some(Clearance::Admin);
    };
    let (user, password) = basic_credentials(headers)?;
    if matches(&basic.admin, &user, &password) {
        return Some(Clearance::Admin);
    }
    if let Some(read_only) = &basic.read_only
        && matches(read_only, &user, &password)
    {
        return Some(Clearance::ReadOnly);
    }
    None
}

/// The `Authorization: Basic …` credentials of `headers` as `(user, password)`.
fn basic_credentials(headers: &HeaderMap) -> Option<(Vec<u8>, Vec<u8>)> {
    let encoded = headers
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.split_once(' '))
        .filter(|(scheme, _)| scheme.eq_ignore_ascii_case("basic"))
        .map(|(_, rest)| rest.trim())?;
    let decoded = STANDARD.decode(encoded).ok()?;
    let colon = decoded.iter().position(|&b| b == b':')?;
    Some((decoded[..colon].to_vec(), decoded[colon + 1..].to_vec()))
}

/// Whether `credential` matches, both parts compared in full so timing does not reveal
/// which one was wrong.
fn matches(credential: &Credential, user: &[u8], password: &[u8]) -> bool {
    let password_ok = if is_hashed(&credential.password) {
        let given = hash_bytes(&credential.hash_key, password);
        same(given.as_bytes(), credential.password.as_bytes())
    } else {
        same(password, credential.password.as_bytes())
    };
    same(user, credential.user.as_bytes()) & password_ok
}

fn decode(path: &str) -> Option<String> {
    percent_decode_str(path)
        .decode_utf8()
        .ok()
        .map(std::borrow::Cow::into_owned)
}

/// `/a/b` without empty components; `/` for the root.
fn normalize(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for part in path.split('/').filter(|p| !p.is_empty()) {
        out.push('/');
        out.push_str(part);
    }
    if out.is_empty() {
        out.push('/');
    }
    out
}

/// The node at a `WebDAV` path, where links carry [`LINK_SUFFIX`].
async fn resolve(vfs: &Vfs, path: &str) -> Result<Option<Node>, infinidysk_vfs::Error> {
    let path = normalize(path);
    if path.starts_with(LINKS)
        && let Some(stripped) = path.strip_suffix(LINK_SUFFIX)
        && let Some(node @ (Node::Link { .. } | Node::PackLink { .. })) =
            vfs.lookup(stripped).await?
    {
        return Ok(Some(node));
    }
    Ok(vfs
        .lookup(&path)
        .await?
        .filter(|n| !matches!(n, Node::Link { .. } | Node::PackLink { .. })))
}

fn display_name(node: &Node) -> String {
    match node {
        Node::Link { .. } | Node::PackLink { .. } => format!("{}{LINK_SUFFIX}", node.name()),
        _ => node.name(),
    }
}

async fn propfind(
    dav: &WebDav,
    path: &str,
    base: &str,
    headers: &HeaderMap,
) -> Result<Response, infinidysk_vfs::Error> {
    let vfs = &dav.vfs;
    // RFC 4918 depth tokens match without regard to case.
    let depth = match headers.get("depth").map(HeaderValue::as_bytes) {
        Some(b"0") => Depth::Zero,
        // Missing means infinity (RFC 4918), but clients that omit it expect a listing.
        Some(b"1") | None => Depth::One,
        Some(v) if v.eq_ignore_ascii_case(b"infinity") => Depth::Infinity,
        Some(_) => return Ok(finite_depth_required()),
    };
    // Infinity lists one download folder, `/content/<category>/<job>`, and nothing wider.
    if depth == Depth::Infinity && !(path.starts_with("/content/") && path.split('/').count() == 4)
    {
        return Ok(finite_depth_required());
    }
    let Some(node) = resolve(vfs, path).await? else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    if depth == Depth::Infinity {
        // A download folder keeps its job after the history row is pruned or cleared.
        let download = match &node {
            Node::Item(item) if node.kind() == Kind::Dir => {
                dav.queue.db().job_at(&item.path).await?.is_some()
            }
            _ => false,
        };
        if !download {
            return Ok(finite_depth_required());
        }
    }
    let recursive = depth == Depth::Infinity;
    let children = depth != Depth::Zero;
    let mut xml = String::from(
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\n<D:multistatus xmlns:D=\"DAV:\">",
    );
    // Clients resolve hrefs against the host, so they carry the URL base the app is below.
    let href = format!("{base}{}", encode(path));
    response(&mut xml, &href, &node);
    if children {
        let mut pending = vec![(href, node)];
        while let Some((base, parent)) = pending.pop() {
            let base = base.trim_end_matches('/');
            for child in vfs.list(&parent).await? {
                let name = display_name(&child);
                let href = format!("{base}/{}", utf8_percent_encode(&name, PATH));
                response(&mut xml, &href, &child);
                if recursive && child.kind() == Kind::Dir {
                    pending.push((href, child));
                }
            }
        }
    }
    xml.push_str("</D:multistatus>");
    Ok((
        StatusCode::MULTI_STATUS,
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        xml,
    )
        .into_response())
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Depth {
    Zero,
    One,
    Infinity,
}

fn finite_depth_required() -> Response {
    (
        StatusCode::FORBIDDEN,
        [(header::CONTENT_TYPE, "application/xml; charset=utf-8")],
        "<?xml version=\"1.0\" encoding=\"utf-8\"?>\
         <D:error xmlns:D=\"DAV:\"><D:propfind-finite-depth/></D:error>",
    )
        .into_response()
}

fn encode(path: &str) -> String {
    if path == "/" {
        return "/".to_owned();
    }
    let mut out = String::with_capacity(path.len());
    for part in path.split('/').filter(|p| !p.is_empty()) {
        out.push('/');
        out.extend(utf8_percent_encode(part, PATH));
    }
    out
}

fn response(xml: &mut String, href: &str, node: &Node) {
    let name = display_name(node);
    let modified = http_date(node.modified());
    let _ = write!(
        xml,
        "<D:response><D:href>{}</D:href><D:propstat><D:prop>\
         <D:displayname>{}</D:displayname><D:getlastmodified>{modified}</D:getlastmodified>",
        escape(href),
        escape(&name),
    );
    if node.kind() == Kind::Dir {
        xml.push_str(
            "<D:resourcetype><D:collection/></D:resourcetype>\
             <D:getcontentlength>0</D:getcontentlength><D:iscollection>1</D:iscollection>",
        );
    } else {
        // A virtual subtitle file's size is unknown until its track is extracted, so its
        // length is left out; PROPFIND makes it optional.
        let length = match node.size_opt() {
            Some(size) => format!("<D:getcontentlength>{size}</D:getcontentlength>"),
            None => String::new(),
        };
        let _ = write!(
            xml,
            "<D:resourcetype/>{length}\
             <D:getcontenttype>{}</D:getcontenttype><D:iscollection>0</D:iscollection>",
            content_type(&name),
        );
    }
    xml.push_str("</D:prop><D:status>HTTP/1.1 200 OK</D:status></D:propstat></D:response>");
}

fn http_date(ms: i64) -> String {
    let at = UNIX_EPOCH + Duration::from_millis(u64::try_from(ms).unwrap_or(0));
    httpdate::fmt_http_date(at)
}

/// One satisfiable `bytes` range as `start..end`; `Err` when unsatisfiable. Anything
/// else (missing, malformed, several ranges) serves the whole file. Several ranges are a
/// decision, not an oversight: RFC 9110 §14.2 lets a server ignore a multi-range request and
/// answer `200 OK` with the full body, and no media player asks for a multipart response (#729).
///
/// # Errors
///
/// The range starts at or past the end of the file.
#[allow(
    clippy::result_unit_err,
    reason = "the only error is 416, which needs no detail"
)]
pub fn range(headers: &HeaderMap, size: u64) -> Result<Option<(u64, u64)>, ()> {
    let Some(spec) = headers
        .get(header::RANGE)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.trim().strip_prefix("bytes="))
        .filter(|v| !v.contains(','))
    else {
        return Ok(None);
    };
    let Some((first, last)) = spec.trim().split_once('-') else {
        return Ok(None);
    };
    let (first, last) = (first.trim(), last.trim());
    let parsed = if first.is_empty() {
        let Ok(suffix) = last.parse::<u64>() else {
            return Ok(None);
        };
        if suffix == 0 || size == 0 {
            return Err(());
        }
        (size.saturating_sub(suffix), size)
    } else {
        let Ok(start) = first.parse::<u64>() else {
            return Ok(None);
        };
        let end = if last.is_empty() {
            size
        } else {
            match last.parse::<u64>() {
                Ok(last) if last >= start => last.saturating_add(1).min(size),
                _ => return Ok(None),
            }
        };
        if start >= size {
            return Err(());
        }
        (start, end)
    };
    Ok(Some(parsed))
}

/// Wraps a streaming response body so shutdown interrupts it promptly without rebuilding
/// a cancellation future on every chunk.
struct ShutdownStream<S> {
    inner: Option<Pin<Box<S>>>,
    shutdown: Shutdown,
    /// Armed lazily on the first `Poll::Pending` chunk and reused for the stream lifetime.
    wait: Option<Pin<Box<tokio::sync::futures::OwnedNotified>>>,
}

impl<S> ShutdownStream<S> {
    fn new(stream: S, shutdown: Shutdown) -> Self {
        Self {
            inner: Some(Box::pin(stream)),
            shutdown,
            wait: None,
        }
    }

    fn abort(&mut self) -> Poll<Option<std::io::Result<bytes::Bytes>>> {
        // Release the reader, session guard, read lease and read-ahead budget immediately,
        // even before hyper drops the Body.
        self.inner = None;
        self.wait = None;
        Poll::Ready(Some(Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "server shutting down",
        ))))
    }
}

impl<S> Stream for ShutdownStream<S>
where
    S: Stream<Item = std::io::Result<bytes::Bytes>>,
{
    type Item = std::io::Result<bytes::Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let Some(inner) = this.inner.as_mut() else {
            return Poll::Ready(None);
        };
        if this.shutdown.is_stopped() {
            return this.abort();
        }
        match inner.as_mut().poll_next(cx) {
            Poll::Ready(Some(Ok(data))) => Poll::Ready(Some(Ok(data))),
            Poll::Ready(Some(Err(error))) => {
                tracing::warn!(reason = %error, "webdav read failed mid-stream");
                this.inner = None;
                this.wait = None;
                Poll::Ready(Some(Err(error)))
            }
            Poll::Ready(None) => {
                this.inner = None;
                this.wait = None;
                Poll::Ready(None)
            }
            Poll::Pending => {
                let wait = this.wait.get_or_insert_with(|| {
                    Box::pin(Arc::clone(&this.shutdown.notify).notified_owned())
                });
                wait.as_mut().enable();
                if this.shutdown.is_stopped() || wait.as_mut().poll(cx).is_ready() {
                    return this.abort();
                }
                Poll::Pending
            }
        }
    }
}

#[allow(clippy::significant_drop_tightening)] // False positive: the reader moves into the body.
#[allow(clippy::too_many_arguments)] // One request: the open, its limits and the shutdown signal.
async fn get(
    vfs: &Vfs,
    node: &Node,
    headers: &HeaderMap,
    head: bool,
    origin: Origin,
    idle_timeout: Option<Duration>,
    grace: Option<Duration>,
    shutdown: &Shutdown,
) -> Response {
    if node.kind() == Kind::Dir {
        return (StatusCode::METHOD_NOT_ALLOWED, [(header::ALLOW, ALLOW)]).into_response();
    }
    // Only item files and virtual subtitles open a tracked read. Other files (a queued
    // NZB, the readme, a completed symlink target) are small memory bodies that keep the
    // normal HTTP drain, so shutdown neither refuses nor ends them.
    let playback = matches!(
        node,
        Node::Item(_) | Node::IdFile(_) | Node::LegacyFile(_) | Node::Subtitle(_)
    );
    let never = Shutdown::new();
    let shutdown = if playback { shutdown } else { &never };
    let size = node.size_opt();
    let mut out = HeaderMap::new();
    let name = display_name(node);
    out.insert(
        header::CONTENT_TYPE,
        HeaderValue::from_static(content_type(&name)),
    );
    if size.is_some() {
        out.insert(header::ACCEPT_RANGES, HeaderValue::from_static("bytes"));
    }
    if let Ok(modified) = HeaderValue::try_from(http_date(node.modified())) {
        out.insert(header::LAST_MODIFIED, modified);
    }
    if head {
        if let Some(size) = size {
            out.insert(header::CONTENT_LENGTH, HeaderValue::from(size));
        }
        return (StatusCode::OK, out).into_response();
    }
    // A size-unknown node (a virtual subtitle file) is served whole and chunked; ranges
    // need a known length.
    let (status, start, end) = match size {
        None => (StatusCode::OK, 0, u64::MAX),
        Some(size) => match range(headers, size) {
            Ok(None) => (StatusCode::OK, 0, size),
            Ok(Some((start, end))) => {
                if let Ok(value) =
                    HeaderValue::try_from(format!("bytes {start}-{}/{size}", end - 1))
                {
                    out.insert(header::CONTENT_RANGE, value);
                }
                (StatusCode::PARTIAL_CONTENT, start, end)
            }
            Err(()) => {
                if let Ok(value) = HeaderValue::try_from(format!("bytes */{size}")) {
                    out.insert(header::CONTENT_RANGE, value);
                }
                return (StatusCode::RANGE_NOT_SATISFIABLE, out).into_response();
            }
        },
    };
    if shutdown.is_stopped() {
        return shutting_down_response();
    }
    let mut reader = tokio::select! {
        biased;
        () = shutdown.wait() => return shutting_down_response(),
        opened = vfs.open(node, origin) => match opened {
            Ok(Some(reader)) => reader,
            Ok(None) => return StatusCode::NOT_FOUND.into_response(),
            Err(error) => return failed(&error),
        },
    };
    reader.set_end(end);
    if start > 0 {
        tokio::select! {
            biased;
            () = shutdown.wait() => return shutting_down_response(),
            seeked = reader.seek(SeekFrom::Start(start)) => {
                if let Err(error) = seeked {
                    tracing::warn!(reason = %error, "webdav seek failed");
                    return StatusCode::INTERNAL_SERVER_ERROR.into_response();
                }
            }
        }
    }
    if end != u64::MAX {
        out.insert(header::CONTENT_LENGTH, HeaderValue::from(end - start));
    }
    let fence = match node {
        Node::Item(item) | Node::IdFile(item) | Node::LegacyFile(item) => {
            vfs.coordinated_fence(item.id)
        }
        _ => None,
    };
    let session = reader.session().cloned();
    let mut reader = reader.take(end - start);
    let pool = Arc::new(Mutex::new(Vec::new()));
    // A sized read returns its first chunk before the status line, so a provider that
    // cannot serve it yields a retryable 503 instead of a body cut short. Missing
    // articles never fail here: they are zero-filled and reported to health.
    //
    // A size-unknown read (a virtual subtitle file not extracted yet) only has a chunk
    // once the demuxer reaches a subtitle block, which can lie minutes into the parent
    // read. It waits `grace` for that first cue and otherwise answers 503 with
    // `Retry-After`, so a media server fails cleanly instead of timing out on silence
    // (#473). The extraction runs on its own: the retry is a cache hit or a live stream.
    let first = match size {
        Some(_) => tokio::select! {
            biased;
            () = shutdown.wait() => return shutting_down_response(),
            chunk = body::chunk(&mut reader, fence.as_ref(), &pool) => match chunk {
                Ok(first) => first,
                Err(error) => {
                    tracing::warn!(
                        reason = %error,
                        "webdav read failed before the response started"
                    );
                    return shutting_down_response();
                }
            },
        },
        None => match tokio::time::timeout(
            grace.unwrap_or(Duration::ZERO),
            first_chunk(&mut reader, fence.as_ref(), &pool, shutdown),
        )
        .await
        {
            Ok(Ok(first)) => first,
            Ok(Err(error)) => {
                tracing::warn!(reason = %error, "webdav read failed before the response started");
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, RETRY_AFTER)],
                )
                    .into_response();
            }
            Err(_elapsed) => {
                tracing::info!(
                    seconds = grace.unwrap_or_default().as_secs(),
                    "subtitle is still being extracted, the client may retry"
                );
                return (
                    StatusCode::SERVICE_UNAVAILABLE,
                    [(header::RETRY_AFTER, RETRY_AFTER)],
                )
                    .into_response();
            }
        },
    };
    let chunks = stream::try_unfold(
        (reader, fence, first, pool),
        |(mut reader, fence, first, pool)| async move {
            let next = match first {
                Some(data) => Some(data),
                None => body::chunk(&mut reader, fence.as_ref(), &pool).await?,
            };
            Ok::<_, std::io::Error>(next.map(|data| (data, (reader, fence, None, pool))))
        },
    );
    let chunks = ShutdownStream::new(chunks, shutdown.clone());
    // A shared extraction keeps running whether or not this client consumes it, so an
    // idle subtitle response pins no provider read (#473); sized reads keep the guard.
    let limit = if size.is_none() { None } else { idle_timeout };
    let body = idle_guarded_body(chunks, session, vfs.sessions(), limit);
    let mut response = (status, out, body).into_response();
    if playback {
        response.extensions_mut().insert(PlaybackBody);
    }
    response
}

/// The first body chunk of `reader`, for the grace window around it.
async fn first_chunk<R: tokio::io::AsyncRead + Unpin>(
    reader: &mut R,
    fence: Option<&infinidysk_vfs::ReadFence>,
    pool: &Arc<Mutex<Vec<bytes::BytesMut>>>,
    shutdown: &Shutdown,
) -> std::io::Result<Option<Bytes>> {
    tokio::select! {
        biased;
        () = shutdown.wait() => Err(std::io::Error::new(
            std::io::ErrorKind::ConnectionAborted,
            "server shutting down",
        )),
        chunk = body::chunk(reader, fence, pool) => chunk,
    }
}

/// Wraps a streamed response body so a client that stops consuming it for `limit` is cut
/// off on its next poll, and `session` is reaped from the vfs' active reads when no poll
/// arrives for `limit`: a stalled player must not pin the read while its connection stays
/// open. `limit = None` disables both. Used by the `WebDAV` GET path and the play stream.
pub fn idle_guarded_body<S>(
    stream: S,
    session: Option<Arc<Session>>,
    sessions: &Arc<Sessions>,
    limit: Option<Duration>,
) -> Body
where
    S: Stream<Item = std::io::Result<Bytes>> + Send + 'static,
{
    let last_poll = Arc::new(AtomicU64::new(now_ns()));
    let done = Arc::new(AtomicBool::new(false));
    if let Some(limit) = limit {
        let sessions = Arc::clone(sessions);
        let last_poll = Arc::clone(&last_poll);
        let done = Arc::clone(&done);
        tokio::spawn(async move {
            let Some(session) = session else { return };
            let tick = (limit / 2).max(Duration::from_millis(100));
            loop {
                tokio::time::sleep(tick).await;
                if done.load(Ordering::Relaxed) {
                    return;
                }
                if age(last_poll.load(Ordering::Relaxed)).is_some_and(|gap| gap >= limit) {
                    tracing::warn!(
                        seconds = limit.as_secs(),
                        "streamed read reaped: the client stopped consuming the response"
                    );
                    sessions.close(&session);
                    return;
                }
            }
        });
    }
    Body::from_stream(IdleWatch {
        inner: Box::pin(stream),
        limit,
        last_poll,
        done,
    })
}

/// Stamps every poll and, when one comes in after a gap of at least `limit`, ends the
/// stream with a timeout error instead of serving a client that stalled.
struct IdleWatch<S> {
    inner: Pin<Box<S>>,
    limit: Option<Duration>,
    last_poll: Arc<AtomicU64>,
    done: Arc<AtomicBool>,
}

impl<S> Stream for IdleWatch<S>
where
    S: Stream<Item = std::io::Result<Bytes>>,
{
    type Item = std::io::Result<Bytes>;

    fn poll_next(self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        let this = self.get_mut();
        let last = this.last_poll.swap(now_ns(), Ordering::Relaxed);
        if let Some(limit) = this.limit
            && age(last).is_some_and(|gap| gap >= limit)
        {
            tracing::warn!(
                seconds = limit.as_secs(),
                "webdav read closed: the client stopped consuming the response"
            );
            return Poll::Ready(Some(Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the client stopped consuming the response",
            ))));
        }
        this.inner.as_mut().poll_next(cx)
    }
}

impl<S> Drop for IdleWatch<S> {
    fn drop(&mut self) {
        self.done.store(true, Ordering::Relaxed);
    }
}

/// `/nzbs/<category>/<file>` as `(category, file)`.
fn nzb_target(path: &str) -> Option<(&str, &str)> {
    let mut parts = path.split('/').filter(|p| !p.is_empty());
    match (parts.next(), parts.next(), parts.next(), parts.next()) {
        (Some("nzbs"), Some(category), Some(file), None) => Some((category, file)),
        _ => None,
    }
}

async fn put(queue: &Queue, path: &str, body: Body) -> Result<Response, infinidysk_vfs::Error> {
    let Some((category, file_name)) = nzb_target(path) else {
        return Ok(StatusCode::FORBIDDEN.into_response());
    };
    let Ok(raw) = to_bytes(body, MAX_NZB).await else {
        return Ok(StatusCode::PAYLOAD_TOO_LARGE.into_response());
    };
    let job = Submission {
        file_name,
        category,
        priority: 0,
        post_processing: 3,
        indexer_name: None,
    };
    Ok(match queue.enqueue_owned(&job, Vec::from(raw)).await {
        Ok(_) => StatusCode::CREATED.into_response(),
        Err(error @ (service::Error::Nzb(_) | service::Error::Invalid { .. })) => {
            (StatusCode::BAD_REQUEST, error.to_string()).into_response()
        }
        Err(error) => {
            tracing::warn!(reason = %error, "could not queue an NZB put over webdav");
            StatusCode::INTERNAL_SERVER_ERROR.into_response()
        }
    })
}

async fn delete(dav: &WebDav, path: &str, client: &str) -> Result<Response, infinidysk_vfs::Error> {
    let (vfs, queue) = (&dav.vfs, &dav.queue);
    if nzb_target(path).is_some() {
        let Some(Node::Nzb(entry)) = vfs.lookup(path).await? else {
            return Ok(StatusCode::NOT_FOUND.into_response());
        };
        return Ok(if queue.remove_job(entry.id).await? {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::NOT_FOUND
        }
        .into_response());
    }
    let Some(node) = resolve(vfs, path).await? else {
        return Ok(StatusCode::NOT_FOUND.into_response());
    };
    if !matches!(node, Node::Item(_)) {
        return Ok(if vfs.delete_link(&node).await {
            StatusCode::NO_CONTENT
        } else {
            StatusCode::FORBIDDEN
        }
        .into_response());
    }
    // Without a login anyone who reaches the port could delete.
    let removal = if matches!(dav.access().auth, Auth::Disabled) {
        Removal::Refused("WebDAV has no login")
    } else {
        vfs.remove(&node, true, Delivery::WebDav, client).await?
    };
    Ok(match removal {
        Removal::Removed => StatusCode::NO_CONTENT.into_response(),
        Removal::NotFound => StatusCode::NOT_FOUND.into_response(),
        Removal::ReadOnly => {
            tracing::warn!(
                path,
                client,
                surface = "webdav",
                reason = "the file is read-only",
                "refused a WebDAV delete"
            );
            dav.rejected(path, client);
            StatusCode::FORBIDDEN.into_response()
        }
        Removal::Refused(reason) => {
            tracing::debug!(path, client, reason, "refused a WebDAV delete");
            StatusCode::FORBIDDEN.into_response()
        }
        Removal::NotEmpty => {
            tracing::debug!(
                path,
                client,
                reason = "folder is not empty",
                "refused a WebDAV delete"
            );
            StatusCode::CONFLICT.into_response()
        }
        Removal::NotReady => {
            tracing::debug!(
                path,
                client,
                reason = "which categories the Arrs use is not known yet",
                "refused a WebDAV delete"
            );
            (
                StatusCode::SERVICE_UNAVAILABLE,
                [(header::RETRY_AFTER, "60")],
            )
                .into_response()
        }
        Removal::Busy => {
            tracing::debug!(
                path,
                client,
                reason = "the file is being read",
                "refused a WebDAV delete"
            );
            StatusCode::LOCKED.into_response()
        }
    })
}

/// By extension; unknown types are `application/octet-stream`.
/// The served `Content-Type` for a file name's extension.
pub fn content_type(name: &str) -> &'static str {
    let ext = name
        .rsplit_once('.')
        .map_or_default(|(_, ext)| ext.to_ascii_lowercase());
    match ext.as_str() {
        "mkv" => "video/x-matroska",
        "mp4" | "m4v" => "video/mp4",
        "avi" => "video/x-msvideo",
        "mov" => "video/quicktime",
        "wmv" => "video/x-ms-wmv",
        "webm" => "video/webm",
        "ts" | "m2ts" => "video/mp2t",
        "mpg" | "mpeg" => "video/mpeg",
        "mp3" => "audio/mpeg",
        "flac" => "audio/flac",
        "m4a" | "m4b" => "audio/mp4",
        "aac" => "audio/aac",
        "ogg" | "opus" => "audio/ogg",
        "wav" => "audio/wav",
        "srt" => "application/x-subrip",
        "ass" | "ssa" => "text/x-ssa",
        "vtt" => "text/vtt",
        "nfo" | "txt" => "text/plain",
        "jpg" | "jpeg" => "image/jpeg",
        "png" => "image/png",
        "nzb" => "application/x-nzb",
        "epub" => "application/epub+zip",
        "pdf" => "application/pdf",
        _ => "application/octet-stream",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn basic(user: &str, password: &str) -> HeaderMap {
        let mut headers = HeaderMap::new();
        let token = STANDARD.encode(format!("{user}:{password}"));
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Basic {token}")).unwrap(),
        );
        headers
    }

    fn auth(password: String, hash_key: &str) -> Auth {
        Auth::Basic(Basic {
            admin: Credential {
                user: "user".to_owned(),
                password,
                hash_key: hash_key.to_owned(),
            },
            read_only: None,
        })
    }

    #[test]
    fn a_hashed_password_hides_the_password_and_depends_on_the_key() {
        let stored = hash_password("key-a", "s3cret-pass");
        assert!(is_hashed(&stored));
        assert!(!stored.contains("s3cret-pass"));
        assert_eq!(stored, hash_password("key-a", "s3cret-pass"));
        assert_ne!(stored, hash_password("key-b", "s3cret-pass"));
        assert_ne!(stored, hash_password("key-a", "s3cret-pasS"));
        assert!(!is_hashed("s3cret-pass"));
        assert!(
            !is_hashed("hmac-sha256:abc"),
            "a prefix alone is a password"
        );
    }

    #[test]
    fn a_hashed_credential_accepts_only_the_original_password() {
        let hashed = auth(hash_password("key-a", "s3cret-pass"), "key-a");
        assert_eq!(
            authorized(&hashed, &basic("user", "s3cret-pass")),
            Some(Clearance::Admin)
        );
        assert_eq!(authorized(&hashed, &basic("user", "wrong")), None);
        assert_eq!(authorized(&hashed, &basic("other", "s3cret-pass")), None);
        // Sending the stored hash itself is not a way in.
        let stored = hash_password("key-a", "s3cret-pass");
        assert_eq!(authorized(&hashed, &basic("user", &stored)), None);
        // A hash made with another key never matches.
        let wrong_key = auth(hash_password("key-b", "s3cret-pass"), "key-a");
        assert_eq!(authorized(&wrong_key, &basic("user", "s3cret-pass")), None);
    }

    #[test]
    fn invalid_utf8_is_not_folded_into_a_replacement_character() {
        // Lossy decoding would turn the byte 0xff into U+FFFD and let it match this password.
        let hashed = auth(hash_password("key-a", "ab\u{fffd}"), "key-a");
        let token = STANDARD.encode(b"user:ab\xff");
        let mut headers = HeaderMap::new();
        headers.insert(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Basic {token}")).unwrap(),
        );
        assert_eq!(authorized(&hashed, &headers), None);
        assert_eq!(
            authorized(&hashed, &basic("user", "ab\u{fffd}")),
            Some(Clearance::Admin)
        );
    }

    #[test]
    fn a_plain_credential_still_matches_for_env_set_passwords() {
        let auth = auth("from-env".to_owned(), "");
        assert_eq!(
            authorized(&auth, &basic("user", "from-env")),
            Some(Clearance::Admin)
        );
        assert_eq!(authorized(&auth, &basic("user", "nope")), None);
    }

    #[test]
    fn throttle_keys_group_ipv6_by_64_and_keep_ipv4() {
        let key = |s: &str| throttle_key(s.parse().unwrap());
        assert_eq!(key("2001:db8:1:2:aaaa::1"), key("2001:db8:1:2:bbbb::9"));
        assert_ne!(key("2001:db8:1:2::1"), key("2001:db8:1:3::1"));
        assert_eq!(key("203.0.113.7").to_string(), "203.0.113.7");
        assert_eq!(key("::ffff:203.0.113.7").to_string(), "203.0.113.7");
    }

    #[test]
    fn a_download_key_matches_any_stored_verifier_and_nothing_else() {
        let key = "download-key";
        let verifier = hex(&Sha256::digest(key.as_bytes()));
        let other = hex(&Sha256::digest(b"other"));
        assert!(verify_altmount_download_key(
            &[other.clone(), verifier.clone()],
            key
        ));
        assert!(!verify_altmount_download_key(&[other], key));
        // The stored verifier is not a key, and nothing stored accepts nothing.
        assert!(!verify_altmount_download_key(
            &[verifier],
            &verifier_of(key)
        ));
        assert!(!verify_altmount_download_key(&[], key));
    }

    fn verifier_of(key: &str) -> String {
        hex(&Sha256::digest(key.as_bytes()))
    }

    #[test]
    fn a_stream_query_parses_to_its_key_and_candidate_paths() {
        let parsed = parse_altmount_stream("path=/tv/a%20b+c&download_key=K");
        assert_eq!(parsed.download_key.as_deref(), Some("K"));
        // The literal text comes first, then the form-decoded one.
        assert_eq!(parsed.paths, ["/tv/a b+c", "/tv/a b c"]);
        let none = parse_altmount_stream("download_key=K");
        assert_eq!(none.download_key.as_deref(), Some("K"));
        assert_eq!(none.paths, Vec::<String>::new());
    }

    #[test]
    fn the_stream_query_defers_decoding_and_bounds_the_candidates() {
        // The parser finds the key and leaves the path text alone.
        let q = parse_altmount_stream_query("path=/tv/a%20b&x=1&download_key=K");
        assert_eq!(q.download_key.as_deref(), Some("K"));
        assert_eq!(q.raw_path, Some("/tv/a%20b&x=1"));
        assert_eq!(parse_altmount_stream_query("download_key=K").raw_path, None);

        // Longest name first, then each cut from the right; a repeat is listed once.
        assert_eq!(
            path_candidates("/tv/a&b&c"),
            ["/tv/a&b&c", "/tv/a&b", "/tv/a"]
        );
        assert_eq!(path_candidates("//"), Vec::<String>::new());

        // A path of thousands of `&` yields a bounded list.
        let many = format!("/tv/{}", "a&".repeat(8000));
        assert!(path_candidates(&many).len() <= 2 * (MAX_PATH_CUTS + 1));
    }

    #[test]
    fn ranges_follow_rfc_9110() {
        let with = |v: &'static str| {
            let mut h = HeaderMap::new();
            h.insert(header::RANGE, HeaderValue::from_static(v));
            range(&h, 100)
        };
        assert_eq!(range(&HeaderMap::new(), 100), Ok(None));
        assert_eq!(with("bytes=10-19"), Ok(Some((10, 20))));
        assert_eq!(with("bytes=90-"), Ok(Some((90, 100))));
        assert_eq!(with("bytes=95-500"), Ok(Some((95, 100))));
        assert_eq!(with("bytes=-5"), Ok(Some((95, 100))));
        assert_eq!(with("bytes=-500"), Ok(Some((0, 100))));
        assert_eq!(with("bytes=100-"), Err(()));
        assert_eq!(with("bytes=0-1,5-6"), Ok(None), "several ranges");
        assert_eq!(with("items=0-1"), Ok(None));
        assert_eq!(with("bytes=5-1"), Ok(None));
    }

    #[test]
    fn clients_name_the_peer_and_trust_only_configured_proxies() {
        let trusted: Vec<IpNet> = ["10.0.0.0/8", "fd00::1"]
            .iter()
            .filter_map(|p| parse_proxy(p))
            .collect();
        let ip = |s: &str| Some(s.parse::<IpAddr>().unwrap());
        let label = |agent: &str, forwarded: &[&'static str], peer: Option<IpAddr>| {
            let mut h = HeaderMap::new();
            if !agent.is_empty() {
                h.insert(header::USER_AGENT, HeaderValue::from_str(agent).unwrap());
            }
            for value in forwarded {
                h.append("x-forwarded-for", HeaderValue::from_static(value));
            }
            client(&h, peer, &trusted)
        };
        assert_eq!(label("VLC/3", &[], None), "VLC/3");
        assert_eq!(label("", &[], ip("192.0.2.1")), "192.0.2.1");
        assert_eq!(
            label("VLC/3", &[], ip("::ffff:192.0.2.1")),
            "VLC/3 \u{b7} 192.0.2.1"
        );
        // An untrusted peer cannot claim to forward.
        assert_eq!(label("", &["198.51.100.7"], ip("192.0.2.1")), "192.0.2.1");
        assert_eq!(
            label("", &["198.51.100.7"], ip("10.0.0.2")),
            "198.51.100.7 via 10.0.0.2"
        );
        // The rightmost untrusted hop wins; anything left of it is client-supplied.
        assert_eq!(
            label(
                "",
                &["203.0.113.9, 198.51.100.7", "10.0.0.3"],
                ip("10.0.0.2")
            ),
            "198.51.100.7 via 10.0.0.2"
        );
        assert_eq!(
            label("", &["10.0.0.4, fd00::1"], ip("10.0.0.2")),
            "10.0.0.4 via 10.0.0.2",
            "all hops trusted"
        );
        for bad in ["", "198.51.100.7:80", "unknown, 198.51.100.7"] {
            assert_eq!(label("", &[bad], ip("10.0.0.2")), "10.0.0.2", "{bad:?}");
        }
    }
}
