//! Indexer RSS/Atom feeds (#580), phase 1: poll the configured feeds, list the releases that
//! pass each feed's filters and are new, and queue one on request. Nothing downloads by
//! itself.
//!
//! Every due feed is polled on its own task, so a slow or failing feed warns and does not
//! hold up the others. A poll records what it listed in `feed_items`; a release the list
//! showed once stays out of later lists once it was queued from there, and one already
//! queued by name never lists at all.

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::{Duration, Instant};

use axum::extract::{Path, Query, State};
use axum::{Json, Router, routing::get, routing::post};
use infinidysk_db::{Db, now_ms};
use infinidysk_indexer::feed::{self, FeedItem, Filter};
use serde::{Deserialize, Serialize};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use utoipa::ToSchema;

use crate::admin::{Admin, Fail, Queued};
use crate::config::FeedSource;
use infinidysk_http::policy::Policy;

/// How often the scheduler looks for feeds that are due.
const TICK: Duration = Duration::from_secs(30);
/// Listed items that were never queued are forgotten after this long.
const KEEP_UNQUEUED: Duration = Duration::from_hours(30 * 24);

type Key = (String, String);

fn key(source: &FeedSource) -> Key {
    (source.category.clone(), source.url.0.clone())
}

#[derive(Default)]
struct FeedState {
    /// When the feed is polled next; `None` until it was scheduled once.
    next_due: Option<Instant>,
    next_poll_ms: Option<i64>,
    last_polled_ms: Option<i64>,
    /// Why the last poll failed, in words that never carry the URL.
    error: Option<String>,
    items: Vec<FeedItem>,
}

/// The poller and its latest results.
pub struct Feeds {
    db: Db,
    state: Mutex<HashMap<Key, FeedState>>,
    wake: tokio::sync::Notify,
}

impl Feeds {
    #[must_use]
    pub fn new(db: Db) -> Self {
        Self {
            db,
            state: Mutex::new(HashMap::new()),
            wake: tokio::sync::Notify::new(),
        }
    }

    /// Looks for due feeds now; a save of the settings calls it, so a new feed lists at once.
    pub fn wake(&self) {
        self.wake.notify_one();
    }

    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<Key, FeedState>> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Polls feeds until `cancel`; the configuration is read afresh on every tick, so a
    /// saved change applies without a restart.
    pub async fn run(
        self: Arc<Self>,
        config: Arc<tokio::sync::RwLock<crate::config::ConfigStore>>,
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
            let store = config.read().await;
            let settings = store.settings();
            let (feeds, policy) = (
                settings.feeds.clone(),
                crate::fetch::policy_from_settings(settings),
            );
            drop(store);
            self.poll_due(&feeds, &policy, Instant::now(), &cancel)
                .await;
        }
    }

    /// Polls every feed of `feeds` that is due at `now` and waits for those polls. A feed
    /// that left the configuration is forgotten.
    pub async fn poll_due(
        self: &Arc<Self>,
        feeds: &[FeedSource],
        policy: &Policy,
        now: Instant,
        cancel: &CancellationToken,
    ) {
        let due: Vec<FeedSource> = {
            let mut state = self.lock();
            let configured: HashSet<Key> = feeds.iter().map(key).collect();
            state.retain(|k, _| configured.contains(k));
            let due: Vec<FeedSource> = feeds
                .iter()
                .filter(|source| {
                    let entry = state.entry(key(source)).or_default();
                    if entry.next_due.is_some_and(|due| due > now) {
                        return false;
                    }
                    let interval =
                        Duration::from_secs(u64::from(source.poll_interval_minutes) * 60);
                    entry.next_due = Some(now + interval);
                    entry.next_poll_ms =
                        Some(now_ms() + i64::try_from(interval.as_millis()).unwrap_or(i64::MAX));
                    true
                })
                .cloned()
                .collect();
            drop(state);
            due
        };
        let mut polls = JoinSet::new();
        for source in due {
            let (this, policy, cancel) = (Arc::clone(self), policy.clone(), cancel.clone());
            polls.spawn(async move { this.poll(&source, &policy, &cancel).await });
        }
        while polls.join_next().await.is_some() {}
    }

    async fn poll(&self, source: &FeedSource, policy: &Policy, cancel: &CancellationToken) {
        let result = feed::fetch(&source.url.0, crate::fetch::USER_AGENT, policy, cancel).await;
        let outcome = match result {
            Ok(items) => self.accept(source, items).await,
            Err(error) => Err(error.to_string()),
        };
        if let Err(reason) = &outcome {
            tracing::warn!(category = %source.category, %reason, "could not poll an indexer feed");
        }
        let mut state = self.lock();
        if let Some(entry) = state.get_mut(&key(source)) {
            entry.last_polled_ms = Some(now_ms());
            match outcome {
                Ok(items) => {
                    entry.error = None;
                    entry.items = items;
                }
                Err(reason) => entry.error = Some(reason),
            }
        }
    }

    /// Records what the poll listed; the items to keep for the list.
    async fn accept(
        &self,
        source: &FeedSource,
        items: Vec<FeedItem>,
    ) -> Result<Vec<FeedItem>, String> {
        let listed: Vec<(&str, &str)> = items
            .iter()
            .map(|i| (i.guid.as_str(), i.title.as_str()))
            .collect();
        let now = now_ms();
        let keep = i64::try_from(KEEP_UNQUEUED.as_millis()).unwrap_or(i64::MAX);
        let recorded = async {
            self.db
                .record_feed_items(&source.category, &listed, now)
                .await?;
            self.db.prune_feed_items(now.saturating_sub(keep)).await
        }
        .await;
        match recorded {
            Ok(_) => Ok(items),
            Err(error) => {
                tracing::debug!(reason = %error, "feed items were not recorded");
                Err("The listed releases could not be recorded.".to_owned())
            }
        }
    }

    /// The releases of `category` to list: they pass the include and exclude patterns of the
    /// feed that listed them, were not queued from a feed before, and are not queued under
    /// the same name now. The same guid in two feeds of the category lists once.
    pub async fn matches(
        &self,
        feeds: &[FeedSource],
        category: &str,
    ) -> Result<Vec<MatchView>, infinidysk_db::Error> {
        let queued = self.queued_names().await?;
        self.matches_in(feeds, category, &queued).await
    }

    /// The lowercase job names in the queue now. A caller listing several categories reads
    /// them once and passes them to [`Self::matches_in`].
    pub async fn queued_names(&self) -> Result<HashSet<String>, infinidysk_db::Error> {
        Ok(self
            .db
            .queue()
            .await?
            .into_iter()
            .map(|entry| entry.job_name.to_lowercase())
            .collect())
    }

    /// Like [`Self::matches`], against `queued` names already read.
    pub async fn matches_in(
        &self,
        feeds: &[FeedSource],
        category: &str,
        queued: &HashSet<String>,
    ) -> Result<Vec<MatchView>, infinidysk_db::Error> {
        let seen = self.db.feed_item_states(category).await?;
        let state = self.lock();
        let mut listed = HashSet::new();
        let mut out = Vec::new();
        for source in feeds
            .iter()
            .filter(|s| s.category.eq_ignore_ascii_case(category))
        {
            let Ok(filter) = Filter::new(&source.include_regex, &source.exclude_regex) else {
                continue;
            };
            let Some(entry) = state.get(&key(source)) else {
                continue;
            };
            for item in &entry.items {
                let known = seen.get(&item.guid);
                if known.is_some_and(|s| s.enqueued)
                    || !filter.matches(&item.title)
                    || queued
                        .contains(&infinidysk_queue::names::job_name(&item.title).to_lowercase())
                    || !listed.insert(item.guid.clone())
                {
                    continue;
                }
                out.push(MatchView {
                    category: source.category.clone(),
                    guid: item.guid.clone(),
                    title: item.title.clone(),
                    size: item.size,
                    published_ms: item.published_ms,
                    first_seen_ms: known.map(|s| s.first_seen),
                    enqueued: false,
                });
            }
        }
        drop(state);
        out.sort_by(|a, b| {
            b.published_ms
                .cmp(&a.published_ms)
                .then(a.title.cmp(&b.title))
        });
        Ok(out)
    }

    /// The item behind a listed release, from the latest poll of any feed of its category.
    fn find(&self, feeds: &[FeedSource], category: &str, guid: &str) -> Option<FeedItem> {
        let state = self.lock();
        feeds
            .iter()
            .filter(|s| s.category.eq_ignore_ascii_case(category))
            .filter_map(|s| state.get(&key(s)))
            .flat_map(|entry| entry.items.iter())
            .find(|item| item.guid == guid)
            .cloned()
    }

    /// The configured feeds with how their last poll went.
    #[must_use]
    pub fn views(&self, feeds: &[FeedSource]) -> Vec<FeedView> {
        let state = self.lock();
        feeds
            .iter()
            .map(|source| {
                let entry = state.get(&key(source));
                FeedView {
                    category: source.category.clone(),
                    host: reqwest::Url::parse(&source.url.0)
                        .ok()
                        .and_then(|u| u.host_str().map(str::to_owned))
                        .unwrap_or_default(),
                    poll_interval_minutes: source.poll_interval_minutes,
                    include_regex: source.include_regex.clone(),
                    exclude_regex: source.exclude_regex.clone(),
                    last_polled_ms: entry.and_then(|e| e.last_polled_ms),
                    next_poll_ms: entry.and_then(|e| e.next_poll_ms),
                    error: entry.and_then(|e| e.error.clone()),
                    items: entry.map_or(0, |e| e.items.len()),
                }
            })
            .collect()
    }
}

/// One configured feed as the page shows it. The URL is left out: it can hold an API key.
#[derive(Serialize, ToSchema)]
pub struct FeedView {
    pub category: String,
    /// The host the feed is fetched from.
    pub host: String,
    pub poll_interval_minutes: u32,
    pub include_regex: String,
    pub exclude_regex: String,
    /// Unix milliseconds of the last poll that finished.
    pub last_polled_ms: Option<i64>,
    /// Unix milliseconds of the next scheduled poll.
    pub next_poll_ms: Option<i64>,
    /// Why the last poll failed.
    pub error: Option<String>,
    /// Releases the last successful poll listed, before filtering.
    pub items: usize,
}

#[derive(Serialize, ToSchema)]
pub struct FeedsView {
    pub feeds: Vec<FeedView>,
}

/// One release the feed list offers.
#[derive(Serialize, ToSchema)]
pub struct MatchView {
    pub category: String,
    pub guid: String,
    pub title: String,
    /// Bytes, when the feed says.
    pub size: Option<u64>,
    /// Unix milliseconds the indexer published the release.
    pub published_ms: Option<i64>,
    /// Unix milliseconds of the first poll that listed it.
    pub first_seen_ms: Option<i64>,
    /// Always false in a list: a release queued from the list leaves it.
    pub enqueued: bool,
}

#[derive(Serialize, ToSchema)]
pub struct MatchesView {
    pub items: Vec<MatchView>,
}

#[derive(Deserialize)]
pub struct MatchesQuery {
    /// The category to list; every category with a feed when absent.
    pub category: Option<String>,
}

#[derive(Deserialize)]
pub struct EnqueueQuery {
    /// The category the item was listed in; guids are only unique per category.
    pub category: String,
}

/// The configured feeds and the state of their last polls.
#[utoipa::path(get, path = "/api/v1/feeds", tag = "feeds",
    responses((status = 200, body = FeedsView)))]
pub async fn get_feeds(State(admin): State<Arc<Admin>>) -> Json<FeedsView> {
    let feeds = admin.config.read().await.settings().feeds.clone();
    Json(FeedsView {
        feeds: admin.feeds.views(&feeds),
    })
}

/// New releases from the feeds that pass their filters, newest first.
#[utoipa::path(get, path = "/api/v1/feeds/matches", tag = "feeds",
    params(("category" = Option<String>, Query, description = "Only this category")),
    responses((status = 200, body = MatchesView)))]
pub async fn get_matches(
    State(admin): State<Arc<Admin>>,
    Query(query): Query<MatchesQuery>,
) -> Result<Json<MatchesView>, Fail> {
    let feeds = admin.config.read().await.settings().feeds.clone();
    let mut categories: Vec<String> = feeds.iter().map(|f| f.category.clone()).collect();
    categories.sort();
    categories.dedup();
    if let Some(wanted) = query.category.filter(|c| !c.trim().is_empty()) {
        categories.retain(|c| c.eq_ignore_ascii_case(wanted.trim()));
    }
    let queued = admin.feeds.queued_names().await?;
    let mut items = Vec::new();
    for category in categories {
        items.extend(admin.feeds.matches_in(&feeds, &category, &queued).await?);
    }
    Ok(Json(MatchesView { items }))
}

/// Queues a listed release through the import path of `POST /api/v1/queue/from-url` and
/// marks it seen, so it leaves the list.
#[utoipa::path(post, path = "/api/v1/feeds/{guid}/enqueue", tag = "feeds",
    params(("guid" = String, Path, description = "The feed's guid, URL-encoded"),
           ("category" = String, Query, description = "The category it was listed in")),
    responses((status = 201, body = Queued), (status = 404, body = crate::admin::ApiError),
              (status = 400, body = crate::admin::ApiError)))]
pub async fn post_enqueue(
    State(admin): State<Arc<Admin>>,
    Path(guid): Path<String>,
    Query(query): Query<EnqueueQuery>,
) -> Result<(axum::http::StatusCode, Json<Queued>), Fail> {
    let feeds = admin.config.read().await.settings().feeds.clone();
    // The category as configured, so a differently cased request finds the same rows.
    let category = feeds
        .iter()
        .find(|f| f.category.eq_ignore_ascii_case(query.category.trim()))
        .ok_or(Fail::NotFound)?
        .category
        .clone();
    let item = admin
        .feeds
        .find(&feeds, &category, &guid)
        .ok_or(Fail::NotFound)?;
    if admin
        .queue
        .db()
        .feed_item_states(&category)
        .await?
        .get(&guid)
        .is_some_and(|s| s.enqueued)
    {
        return Err(Fail::Conflict(
            "The release was already queued from a feed".to_owned(),
        ));
    }
    let (queued, fetched) = crate::admin::queue_from_url(
        &admin,
        &item.url,
        Some(item.title.clone()),
        Some(category.clone()),
    )
    .await?;
    if !fetched {
        // The job is recorded as failed; the release stays listed so it can be tried again.
        return Err(Fail::Failed(
            "The NZB could not be fetched from the indexer".to_owned(),
        ));
    }
    let hash = match queued.ids.first() {
        Some(id) => admin
            .queue
            .db()
            .queue()
            .await?
            .into_iter()
            .find(|e| e.id.0 == *id)
            .and_then(|e| e.content_hash),
        None => None,
    };
    admin
        .queue
        .db()
        .mark_feed_item_enqueued(&category, &guid, &item.title, hash.as_deref(), now_ms())
        .await?;
    Ok((axum::http::StatusCode::CREATED, Json(queued)))
}

/// The feed routes, merged into the admin router.
pub fn router() -> Router<Arc<Admin>> {
    Router::new()
        .route("/api/v1/feeds", get(get_feeds))
        .route("/api/v1/feeds/matches", get(get_matches))
        .route("/api/v1/feeds/{guid}/enqueue", post(post_enqueue))
}
