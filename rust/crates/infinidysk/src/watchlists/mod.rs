//! Watchlist sync (#800): titles on a Trakt, Plex, `MDBList`, Simkl or `AniList` list, or the approved requests
//! of an Overseerr or Jellyseerr instance (#901), are searched with a search profile and either
//! prepared (preflight, so the addon shows them as ready) or queued.
//!
//! A source runs on its own task every `poll_interval_minutes`; a slow or failing source
//! warns and does not hold up the others. What each run did is kept per title in
//! `watchlist_items`, so a title is handled once and a failed one is retried a few times
//! with growing pauses, then given up.

pub mod anilist;
mod api;
mod decline;
mod hook;
pub(crate) mod http;
pub mod item;
pub mod mdblist;
pub mod plex;
pub mod seerr;
pub mod simkl;
pub mod trakt;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use futures_util::future::BoxFuture;
use infinidysk_db::{Db, WatchlistAuthRow, now_ms};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;

pub use api::{router, *};
pub use decline::{DeclineError, request_of};
pub use hook::*;
use item::{ListItem, SourceError};

use crate::admin::Admin;
use crate::config::{WatchlistAction, WatchlistKind, WatchlistSource};

/// How often the scheduler looks for sources that are due.
const TICK: Duration = Duration::from_secs(30);
/// Titles the list stopped showing are forgotten after this long.
const KEEP_GONE: i64 = 30 * 24 * 3600 * 1000;
/// What a `slow_down` of a device login adds to the gap between polls.
const SLOW_DOWN: Duration = Duration::from_secs(10);
/// A title nothing was found for is searched this often before it is given up: the second
/// try a day later, the third two days after that.
const NOT_FOUND_TRIES: i32 = 3;
const DAY_MS: i64 = 24 * 3600 * 1000;
/// A title that failed for another reason is retried after an hour, up to this many times.
const ERROR_TRIES: i32 = 5;
const HOUR_MS: i64 = 3600 * 1000;
/// How the detail of a title that was given up for lack of a release begins; a decline
/// that happens on its own (#907) is limited to those.
const NO_RELEASE: &str = "No release found";
/// The status reported to Overseerr/Jellyseerr for a request that was queued.
const PROCESSING: &str = "processing";

/// Where the services live; the tests point them at a local server.
#[derive(Clone, Debug)]
pub struct Endpoints {
    pub trakt: String,
    /// plex.tv, for the PIN login.
    pub plex: String,
    /// Plex's discover service, which serves the watchlist.
    pub plex_discover: String,
    pub mdblist: String,
    pub simkl: String,
    /// `AniList`'s GraphQL endpoint.
    pub anilist: String,
}

impl Default for Endpoints {
    fn default() -> Self {
        Self {
            trakt: "https://api.trakt.tv".to_owned(),
            plex: "https://plex.tv".to_owned(),
            plex_discover: "https://discover.provider.plex.tv".to_owned(),
            mdblist: "https://api.mdblist.com".to_owned(),
            simkl: "https://api.simkl.com".to_owned(),
            anilist: "https://graphql.anilist.co".to_owned(),
        }
    }
}

/// What became of one title.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Handled {
    /// Candidates were found and their check was started: the addon shows the title ready.
    Ready,
    /// The best release is in the queue.
    Queued,
    /// The search found nothing.
    NotFound,
    /// Something stopped it, in words.
    Failed(String),
}

/// Does the work for one title. The server's own handler searches and queues; the tests
/// bring their own.
pub trait Handler: Send + Sync {
    fn handle<'a>(
        &'a self,
        source: &'a WatchlistSource,
        item: &'a ListItem,
    ) -> BoxFuture<'a, Handled>;
}

struct Device {
    code: String,
    until: Instant,
    /// Polls before this answer `pending` without asking the service.
    not_before: Instant,
    /// Added between two polls each time the service asks for slower polling.
    slowed: Duration,
    /// A poll is at the service; another one answers `pending` without asking.
    polling: bool,
}

#[derive(Default)]
struct SourceState {
    next_due: Option<Instant>,
    next_run_ms: Option<i64>,
    last_run_ms: Option<i64>,
    running: bool,
    /// Why the last run failed, in words that never carry a key.
    error: Option<String>,
    /// A service asked us to slow down until then.
    hold_until: Option<Instant>,
    device: Option<Device>,
    /// Simkl: the list as last read, and the account's last change then.
    simkl: Option<(String, Vec<ListItem>)>,
}

/// The scheduler and what it knows about each source.
pub struct Watchlists {
    db: Db,
    endpoints: Endpoints,
    state: Mutex<HashMap<String, SourceState>>,
    wake: tokio::sync::Notify,
}

impl Watchlists {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self::with_endpoints(db, Endpoints::default())
    }

    #[must_use]
    pub fn with_endpoints(db: Db, endpoints: Endpoints) -> Self {
        Self {
            db,
            endpoints,
            state: Mutex::new(HashMap::new()),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// Looks for due sources now.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, SourceState>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs the source on the next tick, whatever its schedule.
    pub fn run_soon(&self, id: &str) {
        {
            let mut state = self.lock();
            let entry = state.entry(id.to_owned()).or_default();
            entry.next_due = Some(Instant::now());
            entry.hold_until = None;
            drop(state);
        }
        self.wake();
    }

    /// Runs the source on the next tick unless a service asked us to slow down: a webhook
    /// burst must not get past a rate limit.
    pub fn poke(&self, id: &str) {
        self.lock().entry(id.to_owned()).or_default().next_due = Some(Instant::now());
        self.wake();
    }

    /// Runs sources until `cancel`; the settings are read afresh on every tick, so a saved
    /// change applies without a restart.
    pub async fn run(
        self: Arc<Self>,
        config: Arc<tokio::sync::RwLock<crate::config::ConfigStore>>,
        handler: Arc<dyn Handler>,
        cancel: CancellationToken,
    ) {
        let mut tick = tokio::time::interval(TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            tokio::select! {
                () = cancel.cancelled() => return,
                () = self.wake.notified() => {}
                _ = tick.tick() => {}
            }
            let sources = config.read().await.settings().watchlists.clone();
            self.forget_removed(&sources).await;
            self.run_due(&sources, &handler, Instant::now(), &cancel)
                .await;
        }
    }

    /// Drops what a source that left the settings held.
    async fn forget_removed(&self, sources: &[WatchlistSource]) {
        let configured: HashSet<&str> = sources.iter().map(|s| s.id.as_str()).collect();
        self.lock().retain(|id, _| configured.contains(id.as_str()));
        match self.db.watchlist_source_ids().await {
            Ok(ids) => {
                for id in ids.iter().filter(|id| !configured.contains(id.as_str())) {
                    if let Err(error) = self.db.watchlist_forget(id).await {
                        tracing::warn!(reason = %error, "could not forget a removed watchlist");
                    }
                }
            }
            Err(error) => tracing::warn!(reason = %error, "could not list watchlist state"),
        }
    }

    /// Runs every enabled source that is due at `now` and waits for those runs.
    pub async fn run_due(
        self: &Arc<Self>,
        sources: &[WatchlistSource],
        handler: &Arc<dyn Handler>,
        now: Instant,
        cancel: &CancellationToken,
    ) {
        let due: Vec<WatchlistSource> = {
            let mut state = self.lock();
            sources
                .iter()
                .filter(|source| {
                    let entry = state.entry(source.id.clone()).or_default();
                    if !source.enabled || entry.running {
                        entry.next_run_ms = None;
                        return false;
                    }
                    if entry.next_due.is_some_and(|due| due > now)
                        || entry.hold_until.is_some_and(|until| until > now)
                    {
                        return false;
                    }
                    let interval =
                        Duration::from_secs(u64::from(source.poll_interval_minutes) * 60);
                    entry.next_due = Some(now + interval);
                    entry.next_run_ms =
                        Some(now_ms() + i64::try_from(interval.as_millis()).unwrap_or(i64::MAX));
                    entry.running = true;
                    true
                })
                .cloned()
                .collect()
        };
        let mut runs = JoinSet::new();
        for source in due {
            let (this, handler, cancel) = (Arc::clone(self), Arc::clone(handler), cancel.clone());
            runs.spawn(async move {
                let result = this.run_source(&source, handler.as_ref(), &cancel).await;
                this.finish(&source, result);
            });
        }
        while runs.join_next().await.is_some() {}
    }

    fn finish(&self, source: &WatchlistSource, result: Result<(), SourceError>) {
        let mut state = self.lock();
        let Some(entry) = state.get_mut(&source.id) else {
            return;
        };
        entry.running = false;
        entry.last_run_ms = Some(now_ms());
        match result {
            Ok(()) => entry.error = None,
            Err(error) => {
                if let SourceError::RateLimited(secs) = error {
                    entry.hold_until = Some(Instant::now() + Duration::from_secs(secs));
                }
                tracing::warn!(source = %source.name, reason = %error, "watchlist run failed");
                entry.error = Some(error.to_string());
            }
        }
        drop(state);
    }

    /// One run of one source: read the list, note what it shows, handle the titles that
    /// are due, up to the source's cap.
    pub async fn run_source(
        &self,
        source: &WatchlistSource,
        handler: &dyn Handler,
        cancel: &CancellationToken,
    ) -> Result<(), SourceError> {
        let at = now_ms();
        let items = self.fetch(source, at).await?;
        let first = !self
            .db
            .watchlist_synced(&source.id)
            .await
            .map_err(|e| db_error(&e))?;
        let mut on_list = HashSet::new();
        for item in &items {
            let Some(key) = item.key() else { continue };
            if !on_list.insert(key.clone()) {
                continue;
            }
            self.db
                .watchlist_seen(&source.id, &key, &item.to_string(), item.media.as_str(), at)
                .await
                .map_err(|e| db_error(&e))?;
            if let Some(media) = item.media_id.and_then(|id| i64::try_from(id).ok()) {
                self.db
                    .watchlist_media(&source.id, &key, media)
                    .await
                    .map_err(|e| db_error(&e))?;
            }
            if first && !source.backlog {
                self.db
                    .watchlist_outcome(
                        &source.id,
                        &key,
                        "skipped",
                        "Already on the list when it was first read",
                        0,
                        at,
                    )
                    .await
                    .map_err(|e| db_error(&e))?;
            }
        }
        self.db
            .set_watchlist_synced(&source.id, at)
            .await
            .map_err(|e| db_error(&e))?;
        let mut rows = self
            .db
            .watchlist_items(&source.id, i64::MAX)
            .await
            .map_err(|e| db_error(&e))?;
        // A request declined here that shows up as approved again was approved anew in
        // Overseerr: it is a fresh title.
        let mut approved_again = false;
        for row in rows
            .iter()
            .filter(|r| r.state == decline::DECLINED && on_list.contains(&r.item_key))
        {
            approved_again |= self
                .db
                .watchlist_retry(&source.id, &row.item_key)
                .await
                .map_err(|e| db_error(&e))?;
        }
        if approved_again {
            rows = self
                .db
                .watchlist_items(&source.id, i64::MAX)
                .await
                .map_err(|e| db_error(&e))?;
        }
        let by_key: HashMap<String, &ListItem> = items
            .iter()
            .filter_map(|item| item.key().map(|key| (key, item)))
            .collect();
        let mut due: Vec<_> = rows
            .iter()
            .filter(|row| on_list.contains(&row.item_key) && is_due(row, source.backlog, at))
            .collect();
        due.sort_by_key(|row| (row.first_seen, row.item_key.clone()));
        let mut reported_now = HashSet::new();
        for row in due.into_iter().take(source.limit_per_run as usize) {
            if cancel.is_cancelled() {
                break;
            }
            let Some(item) = by_key.get(&row.item_key) else {
                continue;
            };
            let handled = handler.handle(source, item).await;
            let (state, detail, attempts) = outcome(&handled, row.attempts);
            self.db
                .watchlist_outcome(
                    &source.id,
                    &row.item_key,
                    state,
                    &detail,
                    attempts,
                    now_ms(),
                )
                .await
                .map_err(|e| db_error(&e))?;
            if handled == Handled::Queued {
                reported_now.insert(row.item_key.clone());
                self.report_processing(source, item, &row.item_key).await;
            }
        }
        // A report that failed earlier (Seerr down, key refused) is tried again on the
        // next run, for as long as the title is still queued.
        for row in rows.iter().filter(|r| {
            r.state == "queued"
                && r.reported.is_empty()
                && on_list.contains(&r.item_key)
                && !reported_now.contains(&r.item_key)
        }) {
            if cancel.is_cancelled() {
                break;
            }
            if let Some(item) = by_key.get(&row.item_key) {
                self.report_processing(source, item, &row.item_key).await;
            }
        }
        self.decline_given_up(source, &on_list).await;
        self.db
            .watchlist_prune(&source.id, at - KEEP_GONE)
            .await
            .map_err(|e| db_error(&e))?;
        Ok(())
    }

    /// Tells Overseerr/Jellyseerr a request was queued (#908), so it shows as processing
    /// before its own media-server sync sees the file. A failure is logged and does not
    /// touch the title: it is queued either way. Marking it available is left to the media
    /// server sync of Overseerr/Jellyseerr; a prepared (preflight) title is never reported.
    async fn report_processing(&self, source: &WatchlistSource, item: &ListItem, key: &str) {
        let (WatchlistKind::Seerr, Some(media)) = (source.kind, item.media_id) else {
            return;
        };
        let seerr = seerr::Seerr {
            base: &source.seerr_url,
            api_key: &source.seerr_api_key.0,
            keep_4k: false,
        };
        match seerr.report(media, PROCESSING, item.is_4k).await {
            Ok(()) => {
                if let Err(error) = self
                    .db
                    .watchlist_reported(&source.id, key, PROCESSING)
                    .await
                {
                    tracing::warn!(reason = %error, "could not note a reported watchlist status");
                }
            }
            Err(error) => tracing::warn!(
                source = %source.name,
                reason = %error,
                "could not report a queued request to Overseerr/Jellyseerr"
            ),
        }
    }

    /// The list, with the login refreshed first when it is about to end.
    async fn fetch(&self, source: &WatchlistSource, at: i64) -> Result<Vec<ListItem>, SourceError> {
        match source.kind {
            WatchlistKind::Mdblist => {
                mdblist::Mdblist {
                    base: &self.endpoints.mdblist,
                    api_key: &source.mdblist_api_key.0,
                }
                .items(&source.list)
                .await
            }
            WatchlistKind::Seerr => {
                seerr::Seerr {
                    base: &source.seerr_url,
                    api_key: &source.seerr_api_key.0,
                    keep_4k: !source.profile_token_4k.is_empty(),
                }
                .items()
                .await
            }
            WatchlistKind::Plex => {
                let auth = self
                    .db
                    .watchlist_auth(&source.id)
                    .await
                    .map_err(|e| db_error(&e))?
                    .ok_or(SourceError::NeedsReconnect)?;
                // The token does not expire; a refused one means connecting again.
                self.plex(source).items(&auth.access_token).await
            }
            WatchlistKind::Anilist => {
                anilist::Anilist {
                    base: &self.endpoints.anilist,
                }
                .items(&source.list)
                .await
            }
            WatchlistKind::Simkl => self.fetch_simkl(source, at).await,
            WatchlistKind::Trakt => {
                let trakt = self.trakt(source);
                let mut auth = self
                    .db
                    .watchlist_auth(&source.id)
                    .await
                    .map_err(|e| db_error(&e))?
                    .ok_or(SourceError::NeedsReconnect)?;
                let mut fresh = false;
                if auth.expires_at - trakt::REFRESH_MARGIN_MS <= at {
                    auth = self.refresh(source, &trakt, &auth, at).await?;
                    fresh = true;
                }
                match trakt.items(&auth.access_token, &source.list).await {
                    // A token that ended early: one refresh, then one more try.
                    Err(SourceError::NeedsReconnect) if !fresh => {
                        let auth = self.refresh(source, &trakt, &auth, at).await?;
                        trakt.items(&auth.access_token, &source.list).await
                    }
                    other => other,
                }
            }
        }
    }

    /// The plan-to-watch list, read again only when the account changed since the last
    /// run: Simkl asks clients to check that first.
    async fn fetch_simkl(
        &self,
        source: &WatchlistSource,
        at: i64,
    ) -> Result<Vec<ListItem>, SourceError> {
        let simkl = self.simkl(source);
        let mut auth = self
            .db
            .watchlist_auth(&source.id)
            .await
            .map_err(|e| db_error(&e))?
            .ok_or(SourceError::NeedsReconnect)?;
        let mut fresh = false;
        if auth.expires_at - trakt::REFRESH_MARGIN_MS <= at {
            auth = self
                .store_tokens(source, simkl.refresh(&auth.refresh_token, at).await?, at)
                .await?;
            fresh = true;
        }
        let changed = match simkl.last_activity(&auth.access_token).await {
            // A token that ended early: one refresh, then one more try.
            Err(SourceError::NeedsReconnect) if !fresh => {
                auth = self
                    .store_tokens(source, simkl.refresh(&auth.refresh_token, at).await?, at)
                    .await?;
                simkl.last_activity(&auth.access_token).await?
            }
            other => other?,
        };
        let seen = self
            .lock()
            .get(&source.id)
            .and_then(|state| state.simkl.clone());
        if let Some((last, items)) = seen
            && last == changed
        {
            return Ok(items);
        }
        let items = simkl.plan_to_watch(&auth.access_token).await?;
        self.lock().entry(source.id.clone()).or_default().simkl = Some((changed, items.clone()));
        Ok(items)
    }

    fn simkl<'a>(&'a self, source: &'a WatchlistSource) -> simkl::Simkl<'a> {
        simkl::Simkl {
            base: &self.endpoints.simkl,
            client_id: &source.simkl_client_id,
        }
    }

    fn plex<'a>(&'a self, source: &WatchlistSource) -> plex::Plex<'a> {
        plex::Plex {
            account: &self.endpoints.plex,
            discover: &self.endpoints.plex_discover,
            client_id: format!("neodysk-{}", source.id),
        }
    }

    fn trakt<'a>(&'a self, source: &'a WatchlistSource) -> trakt::Trakt<'a> {
        trakt::Trakt {
            base: &self.endpoints.trakt,
            client_id: &source.trakt_client_id,
            client_secret: &source.trakt_client_secret.0,
        }
    }

    async fn refresh(
        &self,
        source: &WatchlistSource,
        trakt: &trakt::Trakt<'_>,
        auth: &WatchlistAuthRow,
        at: i64,
    ) -> Result<WatchlistAuthRow, SourceError> {
        let tokens = trakt.refresh(&auth.refresh_token, at).await?;
        self.store_tokens(source, tokens, at).await
    }

    async fn store_tokens(
        &self,
        source: &WatchlistSource,
        tokens: trakt::Tokens,
        at: i64,
    ) -> Result<WatchlistAuthRow, SourceError> {
        let stored = WatchlistAuthRow {
            access_token: tokens.access_token,
            refresh_token: tokens.refresh_token,
            expires_at: tokens.expires_at,
        };
        self.db
            .set_watchlist_auth(&source.id, &stored, at)
            .await
            .map_err(|e| db_error(&e))?;
        Ok(stored)
    }
}

fn db_error(error: &infinidysk_db::Error) -> SourceError {
    tracing::warn!(reason = %error, "watchlist database error");
    SourceError::Failed("The database could not be used".to_owned())
}

/// Whether a title is looked at in this run.
fn is_due(row: &infinidysk_db::WatchlistItemRow, backlog: bool, at: i64) -> bool {
    match row.state.as_str() {
        "pending" => true,
        "skipped" => backlog,
        "not_found" => at >= row.last_attempt + i64::from(row.attempts) * DAY_MS,
        "error" => at >= row.last_attempt + HOUR_MS,
        _ => false,
    }
}

/// The state, detail and attempt count to store after `handled`.
fn outcome(handled: &Handled, attempts: i32) -> (&'static str, String, i32) {
    let tries = attempts + 1;
    match handled {
        Handled::Ready => ("ready", String::new(), tries),
        Handled::Queued => ("queued", String::new(), tries),
        Handled::NotFound if tries >= NOT_FOUND_TRIES => (
            "gave_up",
            format!("{NO_RELEASE} after {tries} tries"),
            tries,
        ),
        Handled::NotFound => ("not_found", format!("{NO_RELEASE} yet"), tries),
        Handled::Failed(why) if tries >= ERROR_TRIES => ("gave_up", why.clone(), tries),
        Handled::Failed(why) => ("error", why.clone(), tries),
    }
}

/// The search profile for an item: the 4K one for a 4K request, else the one mapped to the
/// user who made it (#909), else the source's own.
fn profile_of<'a>(source: &'a WatchlistSource, item: &ListItem) -> &'a str {
    if item.is_4k {
        return &source.profile_token_4k;
    }
    item.requested_by
        .and_then(|user| {
            source
                .seerr_user_profiles
                .iter()
                .find(|m| m.user_id == user)
        })
        .map_or(&source.profile_token, |m| &m.profile_token)
}

/// The server's handler: searches with the source's profile, then prepares or queues.
pub struct AdminHandler(pub Arc<Admin>);

impl Handler for AdminHandler {
    fn handle<'a>(
        &'a self,
        source: &'a WatchlistSource,
        item: &'a ListItem,
    ) -> BoxFuture<'a, Handled> {
        Box::pin(async move {
            let admin = &self.0;
            // A 4K request is searched with the source's 4K profile.
            let profile = profile_of(source, item);
            if profile.is_empty() || admin.search.get_profile(profile).await.is_none() {
                return Handled::Failed("The search profile no longer exists".to_owned());
            }
            let enqueue = source.action == WatchlistAction::Enqueue;
            if !enqueue && admin.config.read().await.settings().preflight.mode() == "off" {
                return Handled::Failed("Preflight is turned off in the settings".to_owned());
            }
            for (kind, id) in item.searches(enqueue) {
                let ct = admin.cancel.child_token();
                let Some(found) = admin
                    .search
                    .search_by_imdb(profile, kind, &id, &ct, None, false, !enqueue)
                    .await
                else {
                    continue;
                };
                let Some(best) = found.candidates.first() else {
                    continue;
                };
                if !enqueue {
                    return Handled::Ready;
                }
                let category = Some(source.category.clone()).filter(|c| !c.is_empty());
                return match crate::admin::queue_from_url(
                    admin,
                    &best.nzb_url,
                    Some(best.title.clone()),
                    category,
                    false,
                )
                .await
                {
                    Ok(_) => Handled::Queued,
                    Err(fail) => {
                        use crate::admin::Fail;
                        let reason = match fail {
                            Fail::Bad(m)
                            | Fail::Conflict(m)
                            | Fail::Unavailable(m)
                            | Fail::Failed(m) => m,
                            _ => "an internal error".to_owned(),
                        };
                        tracing::warn!(source = %source.name, %reason, "watchlist could not queue a release");
                        Handled::Failed(format!("Queueing the best release failed: {reason}"))
                    }
                };
            }
            Handled::NotFound
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn row(state: &str, attempts: i32, last_attempt: i64) -> infinidysk_db::WatchlistItemRow {
        infinidysk_db::WatchlistItemRow {
            source_id: "s".to_owned(),
            item_key: "imdb:tt1".to_owned(),
            title: "T".to_owned(),
            media_type: "movie".to_owned(),
            state: state.to_owned(),
            detail: String::new(),
            attempts,
            first_seen: 0,
            last_seen: 0,
            last_attempt,
            media_id: 0,
            reported: String::new(),
        }
    }

    #[test]
    fn a_title_is_due_by_its_state_and_how_long_ago_it_failed() {
        let at = 10 * DAY_MS;
        assert!(is_due(&row("pending", 0, 0), false, at));
        assert!(!is_due(&row("skipped", 0, 0), false, at));
        assert!(is_due(&row("skipped", 0, 0), true, at));
        assert!(!is_due(&row("ready", 1, 0), true, at));
        assert!(!is_due(&row("queued", 1, 0), true, at));
        assert!(!is_due(&row("gave_up", 3, 0), true, at));
        // Not found: a day after the first try, two days after the second.
        assert!(!is_due(&row("not_found", 1, at - DAY_MS + 1), false, at));
        assert!(is_due(&row("not_found", 1, at - DAY_MS), false, at));
        assert!(!is_due(&row("not_found", 2, at - DAY_MS), false, at));
        assert!(is_due(&row("not_found", 2, at - 2 * DAY_MS), false, at));
        assert!(!is_due(&row("error", 1, at - HOUR_MS + 1), false, at));
        assert!(is_due(&row("error", 1, at - HOUR_MS), false, at));
    }

    #[test]
    fn a_4k_request_is_searched_with_the_4k_profile() {
        let source = WatchlistSource {
            profile_token: "normal".to_owned(),
            profile_token_4k: "uhd".to_owned(),
            ..WatchlistSource::default()
        };
        let item = ListItem {
            media: item::Media::Movie,
            title: String::new(),
            year: None,
            imdb: None,
            tmdb: Some(1),
            tvdb: None,
            anilist: None,
            request: Some(1),
            is_4k: false,
            media_id: None,
            requested_by: None,
            season: None,
        };
        assert_eq!(profile_of(&source, &item), "normal");
        let uhd = ListItem {
            is_4k: true,
            ..item
        };
        assert_eq!(profile_of(&source, &uhd), "uhd");
    }

    #[test]
    fn a_title_is_given_up_after_its_last_try() {
        assert_eq!(outcome(&Handled::Ready, 0).0, "ready");
        assert_eq!(outcome(&Handled::NotFound, 0).0, "not_found");
        assert_eq!(outcome(&Handled::NotFound, 1).0, "not_found");
        assert_eq!(outcome(&Handled::NotFound, 2).0, "gave_up");
        let failed = Handled::Failed("why".to_owned());
        assert_eq!(outcome(&failed, 3).0, "error");
        assert_eq!(outcome(&failed, 4), ("gave_up", "why".to_owned(), 5));
    }
}
