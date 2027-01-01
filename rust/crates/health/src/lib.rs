//! Health monitoring and repair as specified in `infinidysk-lab:docs/health-policy.md`: check
//! stored files on an age-based schedule, confirm misses twice, and get broken files replaced
//! through the Arr that imported them.

mod availability;
mod check;
mod scan;
mod structure;

pub use availability::{Availability, AvailabilityOptions, AvailabilityProgress, Evidence};
pub use scan::{ScanOutcome, ScanProgress, ScanSummary};

use std::collections::HashMap;
use std::panic::AssertUnwindSafe;
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, Mutex, PoisonError};
use std::time::Duration;

use futures_util::FutureExt as _;
use futures_util::future::BoxFuture;
use infinidysk_arr as arr;
use infinidysk_core::{BlobId, FileMeta, ItemId, JobId, blob, gate::BenchmarkGate, media};
use infinidysk_db::repair_jobs::RERUN_MS;
use infinidysk_db::{
    Blocklisted, CheckVerdict, Db, Defect, Finish, FirstCheck, Guarded, HealthCheck,
    HealthMetadata, HealthResult, HealthState, HealthStatus, Item, MediaProbe, ProbeAttempt,
    ProbeOutcome, Recheck, Repair, Structural, UserAction, now_ms,
    replacements::{Admission, REPLACEMENT_LIMIT, REPLACEMENT_WINDOW_MS, RepairStep},
};
use infinidysk_nntp::{Articles, Client};
use tokio::sync::{Notify, OwnedRwLockReadGuard, watch};

use check::Outcome;
pub use infinidysk_arr::{Arr, Profile};
use structure::Verdict;

/// Lets the mount and the first streams settle before checks compete for connections.
const STARTUP_DELAY: Duration = Duration::from_secs(20);
const IDLE_POLL: Duration = Duration::from_secs(60);
/// How often a paused health loop rechecks the benchmark gate.
const BENCHMARK_POLL: Duration = Duration::from_secs(5);
const MINUTE_MS: i64 = 60 * 1000;
const HOUR_MS: i64 = 60 * MINUTE_MS;
const DAY_MS: i64 = 24 * HOUR_MS;
const SUSPECT_RECHECK_MS: i64 = 15 * MINUTE_MS;
const INCONCLUSIVE_RECHECK_MS: i64 = 30 * MINUTE_MS;
const CADENCE_CAP_MS: i64 = 90 * DAY_MS;
/// Consecutive inconclusive checks of one file before a warning.
const INCONCLUSIVE_WARN: u32 = 3;
/// Probes in flight per file.
const CONCURRENCY_IDLE: usize = 16;
const CONCURRENCY_STREAMING: usize = 4;
const ARR_WAIT: Duration = Duration::from_secs(120);
const HIDDEN_WAIT_MS: i64 = DAY_MS;
/// Slack for the Arr's clock when telling grabs made after a replacement request.
const GRAB_SLACK_MS: i64 = 10 * MINUTE_MS;
const ARR_RETRY_MS: i64 = HOUR_MS;
/// Retry delay for a repair held back by the shared search limit.
const SEARCH_WAIT_MS: i64 = infinidysk_db::SEARCH_WINDOW_MS;
const REPAIR_BUDGET: i16 = 3;
const BUDGET_SPENT: &str = "repeated replacements brought no working copy";
const REJECT_FOR_MS: i64 = 14 * DAY_MS;
const REJECT_IDS: usize = 200;
/// Identical `action_needed` results before checks go weekly.
const ACTION_NEEDED_SETTLE: i64 = 3;
const RETENTION_MS: i64 = 30 * DAY_MS;
/// Rounds of saving holes from a fresh read when every write of a round lost to a newer
/// metadata write.
const REPORT_ROUNDS: u32 = 2;
/// Pause between those rounds, so the competing writer can finish.
const REPORT_ROUND_PAUSE: Duration = Duration::from_millis(250);
/// Config key set once every enabled Arr was reconciled, so its owner backfill and link
/// adoption ran.
pub const BACKFILLED_KEY: &str = "reconcile.linked_at";

/// A health outcome an outbound notifier may care about.
#[derive(Clone, Debug)]
pub enum HealthEvent {
    /// Nothing could repair the file automatically.
    Failed { file: Box<Item>, reason: String },
    /// A replacement arrived and the broken file was deleted.
    Repaired { file: Box<Item> },
}

/// The outbound event callback [`Health::set_events`] installs.
pub type EventHook = Arc<dyn Fn(HealthEvent) + Send + Sync>;

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("health storage failed")]
    Db(#[from] infinidysk_db::Error),
    #[error("stored metadata is unreadable")]
    Meta(#[from] infinidysk_core::blob::Error),
    #[error("HTTP client setup failed")]
    Http(#[from] reqwest::Error),
    #[error("verification worker failed")]
    VerificationTask(#[from] tokio::task::JoinError),
}

/// The user-settable choices of §10.
#[allow(
    clippy::struct_excessive_bools,
    reason = "independent user toggles, mirrored from settings"
)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Settings {
    /// Run routine checks; rechecks and repairs run regardless.
    pub enabled: bool,
    /// Share of segments a check probes, 1 to 100.
    pub sample_percent: u8,
    pub auto_repair: bool,
    pub degraded_tolerance: bool,
    pub unowned_action: UnownedAction,
    /// Analyze good files' media automatically, and again as they age.
    pub media_probe: bool,
    /// Days until a healthy file is checked again; `None` follows its age.
    pub recheck_days: Option<u32>,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            enabled: true,
            sample_percent: media::SAMPLE_PERCENT,
            auto_repair: true,
            degraded_tolerance: true,
            unowned_action: UnownedAction::Delete,
            media_probe: true,
            recheck_days: None,
        }
    }
}

/// What one category does differently from [`Settings`] (#1263); `None` follows them.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CategoryRule {
    pub sample_percent: Option<u8>,
    pub auto_repair: Option<bool>,
    /// `false` turns PAR2 repair off; a rule cannot turn it on.
    pub par2_repair: Option<bool>,
    pub unowned_action: Option<UnownedAction>,
    pub recheck_days: Option<u32>,
}

impl Settings {
    /// These settings with `rule` applied over them.
    #[must_use]
    pub fn with_rule(self, rule: CategoryRule) -> Self {
        Self {
            sample_percent: rule.sample_percent.unwrap_or(self.sample_percent),
            auto_repair: rule.auto_repair.unwrap_or(self.auto_repair),
            unowned_action: rule.unowned_action.unwrap_or(self.unowned_action),
            recheck_days: rule.recheck_days.filter(|days| *days > 0),
            ..self
        }
    }
}

/// The rule of a category folder, if it has one.
type CategoryRules = Box<dyn Fn(&str) -> Option<CategoryRule> + Send + Sync>;

/// What happens to a broken file no Arr imported.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum UnownedAction {
    #[default]
    Delete,
    ActionNeeded,
}

type Gate = Box<dyn Fn() -> bool + Send + Sync>;
/// The write permit of one health step; `None` while it waits on an Arr or a provider.
type Writing = Option<OwnedRwLockReadGuard<()>>;

/// What one media analysis of a file found.
#[derive(Clone, Debug)]
pub enum Analysis {
    /// Metadata JSON, carrying its own schema version.
    Discovered(String),
    NoStreams,
    /// The analyzer does not read this container; why.
    Unsupported(String),
    /// The attempt proved nothing; why.
    Inconclusive(String),
    /// Foreground work started; the request stays pending.
    Preempted,
}

/// Analyzes one file's media (§5.7).
pub type Analyzer = Arc<dyn Fn(Item) -> BoxFuture<'static, Analysis> + Send + Sync>;

/// Writes the media server's sidecar for a file the analysis found streams in, from the
/// stored metadata JSON.
pub type Sidecar = Arc<dyn Fn(Item, String) -> BoxFuture<'static, ()> + Send + Sync>;

/// Whether a verified client protects a category during health checks.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum CategoryMatch {
    Owned,
    Other,
    /// Discovery or a settings update is in progress, or discovery can retry.
    Pending,
    /// A permanent discovery failure spends the normal repair budget.
    Failed(String),
}

type CategoryOwner = Box<dyn Fn(&Arr, &str) -> CategoryMatch + Send + Sync>;

pub struct Health {
    category_owner: CategoryOwner,
    category_rules: CategoryRules,
    db: Db,
    client: Arc<Client>,
    arr: watch::Receiver<Vec<Arr>>,
    settings: watch::Receiver<Settings>,
    importing: Gate,
    streaming: Arc<dyn Fn() -> bool + Send + Sync>,
    repair_delay: Box<dyn Fn(ItemId, bool) -> Option<Duration> + Send + Sync>,
    analyzer: Option<Analyzer>,
    sidecar: Option<Sidecar>,
    /// Outbound event callback (user notifications); `None` sends nothing.
    events: Mutex<Option<EventHook>>,
    http: reqwest::Client,
    arr_wait: Duration,
    counters: [AtomicU64; 4],
    inconclusive: Mutex<HashMap<ItemId, u32>>,
    wake: Notify,
    par2: bool,
    /// Pauses new health work while a provider test runs, so the test gets the full
    /// connection budget; a check already running finishes.
    benchmark: BenchmarkGate,
}

/// Checks since start, by result.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    /// Healthy or degraded.
    pub healthy: u64,
    pub unhealthy: u64,
    /// A provider failed, so the check proved nothing.
    pub inconclusive: u64,
    /// Replacements requested from an Arr.
    pub repaired: u64,
}

const HEALTHY: usize = 0;
const UNHEALTHY: usize = 1;
const INCONCLUSIVE: usize = 2;
const REPAIRED: usize = 3;

/// Who can replace a broken file.
enum Lookup {
    Found {
        arr: Arr,
        owner: Box<arr::Owner>,
        /// The download it came from, when known.
        job: Option<JobId>,
        job_name: String,
    },
    /// No Arr imported it; the reason why.
    Unowned(String),
    /// An Arr owns it but cannot be asked for a replacement; the reason why.
    Unrepairable(String),
    /// An Arr failed; `transient` when retrying later may work.
    Failed { message: String, transient: bool },
}

impl Health {
    /// `arr` carries the enabled Arr instances and `settings` the §10 choices; both follow
    /// settings edits.
    pub fn new(
        db: Db,
        client: Arc<Client>,
        arr: watch::Receiver<Vec<Arr>>,
        settings: watch::Receiver<Settings>,
    ) -> Result<Self, Error> {
        #[allow(clippy::disallowed_methods)]
        // The Arr API client is built once, for configured Arr hosts that are usually on the LAN (#630).
        let http = reqwest::Client::builder()
            // The S3 client turns on reqwest's HTTP/2; this one stays on HTTP/1.1.
            .http1_only()
            .timeout(Duration::from_secs(30))
            .build()?;
        Ok(Self {
            db,
            client,
            arr,
            settings,
            category_owner: Box::new(|_, _| CategoryMatch::Other),
            category_rules: Box::new(|_| None),
            importing: Box::new(|| false),
            streaming: Arc::new(|| false),
            repair_delay: Box::new(|_, _| None),
            analyzer: None,
            sidecar: None,
            events: Mutex::new(None),
            http,
            arr_wait: ARR_WAIT,
            counters: Default::default(),
            inconclusive: Mutex::default(),
            wake: Notify::new(),
            par2: false,
            benchmark: BenchmarkGate::new(),
        })
    }

    /// Shares the benchmark gate with the provider tests; while one holds it, no new
    /// health work starts.
    #[must_use]
    pub fn with_benchmark_gate(mut self, gate: BenchmarkGate) -> Self {
        self.benchmark = gate;
        self
    }

    /// Looks up the health rule of a category folder, the first one below `/content`.
    #[must_use]
    pub fn with_category_rules(
        mut self,
        lookup: impl Fn(&str) -> Option<CategoryRule> + Send + Sync + 'static,
    ) -> Self {
        self.category_rules = Box::new(lookup);
        self
    }

    /// The rule of the category `item` was downloaded into.
    fn rule_for(&self, item: &Item) -> Option<CategoryRule> {
        let (category, _) = item.path.strip_prefix("/content/")?.split_once('/')?;
        (self.category_rules)(category)
    }

    /// Whether PAR2 repair may run for `item`.
    fn par2_for(&self, item: &Item) -> bool {
        self.par2
            && self
                .rule_for(item)
                .is_none_or(|rule| rule.par2_repair != Some(false))
    }

    /// Checks whether a verified client uses the given category folder.
    #[must_use]
    pub fn with_category_owner(
        mut self,
        lookup: impl Fn(&Arr, &str) -> CategoryMatch + Send + Sync + 'static,
    ) -> Self {
        self.category_owner = Box::new(lookup);
        self
    }

    /// Pauses health work while `importing` and lowers probe concurrency while
    /// `streaming`.
    #[must_use]
    pub fn with_gates(
        mut self,
        importing: impl Fn() -> bool + Send + Sync + 'static,
        streaming: impl Fn() -> bool + Send + Sync + 'static,
    ) -> Self {
        self.importing = Box::new(importing);
        self.streaming = Arc::new(streaming);
        self
    }

    pub fn playback_active(&self) -> bool {
        (self.streaming)()
    }

    /// Rechecks open handles and recent reads before each destructive action. The second
    /// argument lets an explicit request skip the startup grace.
    #[must_use]
    pub fn with_repair_delay(
        mut self,
        delay: impl Fn(ItemId, bool) -> Option<Duration> + Send + Sync + 'static,
    ) -> Self {
        self.repair_delay = Box::new(delay);
        self
    }

    /// Try PAR2 for degraded files and when Arr cannot replace a broken file or has exhausted its attempts.
    #[must_use]
    pub const fn with_par2(mut self) -> Self {
        self.par2 = true;
        self
    }

    /// How long an Arr gets to queue a replacement on its own after a blocklist.
    #[must_use]
    pub const fn with_arr_wait(mut self, wait: Duration) -> Self {
        self.arr_wait = wait;
        self
    }

    /// Runs pending media analyses with `analyzer` while nothing is importing or
    /// streaming.
    #[must_use]
    pub fn with_analyzer(mut self, analyzer: Analyzer) -> Self {
        self.analyzer = Some(analyzer);
        self
    }

    /// Writes `sidecar` beside each analyzed file's handoff once its analysis found
    /// streams; without one, nothing is written outside the tree.
    #[must_use]
    pub fn with_sidecar(mut self, sidecar: Sidecar) -> Self {
        self.sidecar = Some(sidecar);
        self
    }

    /// Whether media analysis is available.
    pub const fn analyzes(&self) -> bool {
        self.analyzer.is_some()
    }

    /// Calls `on_event` for health outcomes (failures, repairs), for outbound user
    /// notifications. Without one, nothing is sent.
    pub fn set_events(&self, on_event: EventHook) {
        *self.events.lock().unwrap_or_else(PoisonError::into_inner) = Some(on_event);
    }

    /// One health occurrence worth notifying about. Carries the file, never a
    /// credential; the notifier picks what of it may be shown.
    fn notify(&self, event: HealthEvent) {
        let guard = self.events.lock().unwrap_or_else(PoisonError::into_inner);
        if let Some(on_event) = guard.as_ref() {
            on_event(event);
        }
    }

    pub fn stats(&self) -> Stats {
        let get = |i: usize| self.counters[i].load(Ordering::Relaxed);
        Stats {
            healthy: get(HEALTHY),
            unhealthy: get(UNHEALTHY),
            inconclusive: get(INCONCLUSIVE),
            repaired: get(REPAIRED),
        }
    }

    fn count(&self, counter: usize) {
        self.counters[counter].fetch_add(1, Ordering::Relaxed);
    }

    /// Awaits Arr or provider `work` with the step's write permit released, so a database
    /// compaction need not wait for it, then takes the permit back for the writes after.
    async fn released<T>(&self, writing: &mut Writing, work: impl Future<Output = T>) -> T {
        *writing = None;
        let output = work.await;
        *writing = Some(self.db.write_permit().await);
        output
    }

    pub async fn run(&self) {
        tokio::time::sleep(STARTUP_DELAY).await;
        // Checked every turn, so a steady stream of due work cannot hold it off.
        let mut reconcile_at = tokio::time::Instant::now();
        loop {
            if self.benchmark.is_paused() {
                tokio::time::sleep(BENCHMARK_POLL).await;
                continue;
            }
            if tokio::time::Instant::now() >= reconcile_at {
                self.forget_deleted().await;
                reconcile_at = tokio::time::Instant::now() + IDLE_POLL;
            }
            match self.step().await {
                Ok(true) => {}
                Ok(false) => {
                    self.housekeep().await;
                    let woken = self.wake.notified();
                    let _ = tokio::time::timeout(IDLE_POLL, woken).await;
                }
                Err(error) => {
                    tracing::warn!(reason = %error, "health work failed");
                    tokio::time::sleep(IDLE_POLL).await;
                }
            }
        }
    }

    /// Drops the inconclusive streaks of items deleted since they were recorded. Item ids
    /// are never reused, so a missing item is gone for good.
    async fn forget_deleted(&self) {
        let ids: Vec<ItemId> = self
            .inconclusive
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .keys()
            .copied()
            .collect();
        let mut gone = Vec::new();
        for id in ids {
            match self.db.item(id).await {
                Ok(Some(_)) => {}
                Ok(None) => gone.push(id),
                Err(error) => {
                    tracing::warn!(reason = %error, "could not check health bookkeeping against the library");
                    return;
                }
            }
        }
        if gone.is_empty() {
            return;
        }
        let mut inconclusive = self
            .inconclusive
            .lock()
            .unwrap_or_else(PoisonError::into_inner);
        for id in &gone {
            inconclusive.remove(id);
        }
    }

    async fn housekeep(&self) {
        let _writing = self.db.write_permit().await;
        let now = now_ms();
        if let Err(error) = self.db.prune_health_checks(now - RETENTION_MS).await {
            tracing::warn!(reason = %error, "could not prune health check results");
        }
        if let Err(error) = self.db.prune_rejected_releases(now).await {
            tracing::warn!(reason = %error, "could not prune rejected releases");
        }
        let kept = RETENTION_MS.max(REPLACEMENT_WINDOW_MS);
        if let Err(error) = self.db.prune_replacements(now - kept).await {
            tracing::warn!(reason = %error, "could not prune replacement attempts");
        }
    }

    /// Does the most urgent due piece of health work; `false` when none is due or an
    /// import is running, which gets the connections first.
    pub async fn step(&self) -> Result<bool, Error> {
        if (self.importing)() {
            return Ok(false);
        }
        let mut writing = Some(self.db.write_permit().await);
        if let Some(analyzer) = &self.analyzer
            && !(self.streaming)()
            && let Some((item, requested)) = self.db.next_media_probe().await?
        {
            let found = self
                .analyze(analyzer, item, requested, &mut writing)
                .await?;
            if let Some((item, info)) = found {
                // The sidecar lands beside the STRM, not inside the write permit.
                writing.take();
                if let Some(sidecar) = &self.sidecar {
                    sidecar(item, info).await;
                }
            }
            return Ok(true);
        }
        let settings = *self.settings.borrow();
        let Some((item, status)) = self
            .db
            .due_health_work(now_ms(), settings.enabled, 1)
            .await?
            .pop()
        else {
            return Ok(false);
        };
        let request = status.repair_request;
        let settings = self
            .rule_for(&item)
            .map_or(settings, |rule| settings.with_rule(rule));
        let work = async {
            match status.state {
                HealthState::Repairing => self.repair(&item, status, &settings, &mut writing).await,
                HealthState::Hidden => self.reconcile(&item, status, &settings, &mut writing).await,
                _ if !media::is_checkable(&item.name) => {
                    let ignored = HealthStatus {
                        state: HealthState::Ignored,
                        next_check: None,
                        ..status
                    };
                    // Not written when the user asked for a repair meanwhile; it runs next.
                    self.db
                        .set_health(item.id, &ignored, status.recheck)
                        .await?;
                    Ok(())
                }
                _ => self.check(&item, status, &settings, &mut writing).await,
            }
        };
        // One file's failure must not keep it first in line and starve the rest.
        let reason = match AssertUnwindSafe(work).catch_unwind().await {
            Ok(Ok(())) => return Ok(true),
            Ok(Err(error)) => {
                std::iter::successors(Some(&error as &dyn std::error::Error), |e| e.source())
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join(": ")
            }
            Err(panic) => panic
                .downcast_ref::<&str>()
                .map(|s| (*s).to_owned())
                .or_else(|| panic.downcast_ref::<String>().cloned())
                .unwrap_or_else(|| "unknown panic".to_owned()),
        };
        tracing::warn!(item = %item.id, path = %item.path, reason = %reason, "health work on a file failed; retrying in an hour");
        // A panic during network work leaves `writing` released.
        drop(writing);
        let _writing = self.db.write_permit().await;
        // A repair the user asked for since the step read the file stays due.
        self.db
            .postpone_health(item.id, now_ms() + HOUR_MS, request)
            .await?;
        Ok(true)
    }

    /// The next `limit` files with health work, in the order [`Self::step`] takes them.
    pub async fn schedule(
        &self,
        limit: i64,
    ) -> Result<Vec<(Item, HealthStatus)>, infinidysk_db::Error> {
        let routine = self.settings.borrow().enabled;
        self.db.health_schedule(now_ms(), routine, limit).await
    }

    /// Asks for a check of `id` soon; an `action_needed` file starts over as unchecked, as
    /// [`Self::recheck_action_needed`] starts it, without recording the request (an earlier
    /// one from the Health page is cleared). `false` if there is no such file.
    pub async fn request_check(&self, id: ItemId) -> Result<bool, Error> {
        let Some((_, status)) = self.db.health(id).await? else {
            return Ok(false);
        };
        if status.state == HealthState::ActionNeeded {
            // The restart queues the check itself; asking again could make the file due
            // twice. A file that left the state meanwhile still gets the check below.
            match self.db.restart_action_needed(id, None).await? {
                Guarded::Applied => {
                    self.wake.notify_one();
                    return Ok(true);
                }
                Guarded::NotFound => return Ok(false),
                Guarded::LeftState => {}
            }
        }
        self.db.request_recheck(id, Recheck::User).await?;
        self.wake.notify_one();
        Ok(true)
    }

    /// Starts a repair of `id` now, whatever its checks found. It may ask the Arr for one
    /// replacement past the per-media limit (§7.4); the file's repair budget still
    /// applies. `false` if there is no such file.
    pub async fn request_repair(&self, id: ItemId) -> Result<bool, Error> {
        let found = self.db.request_repair(id, now_ms()).await?;
        if found {
            self.wake.notify_one();
        }
        Ok(found)
    }

    /// Starts `id` over as unchecked, its repair budget reset and a check due soon, as
    /// [`Self::request_check`] does for a file that needs action, only while it still does.
    pub async fn recheck_action_needed(&self, id: ItemId) -> Result<Guarded, Error> {
        let done = self
            .db
            .restart_action_needed(id, Some(UserAction::Recheck))
            .await?;
        if done == Guarded::Applied {
            self.wake.notify_one();
        }
        Ok(done)
    }

    /// [`Self::request_repair`] only while `id` still needs action.
    pub async fn repair_action_needed(&self, id: ItemId) -> Result<Guarded, Error> {
        let done = self
            .db
            .request_repair_in_state(id, now_ms(), HealthState::ActionNeeded)
            .await?;
        if done == Guarded::Applied {
            self.wake.notify_one();
        }
        Ok(done)
    }

    /// Asks for a media analysis of `id` soon. `false` if there is no such file.
    pub async fn request_analysis(&self, id: ItemId) -> Result<bool, Error> {
        let accepted = self.db.request_media_probe(id, now_ms()).await?;
        if accepted {
            self.wake.notify_one();
        }
        Ok(accepted)
    }

    /// Analyzes one file and stores what it found; a discovered analysis comes back with
    /// its metadata for the sidecar.
    async fn analyze(
        &self,
        analyzer: &Analyzer,
        item: Item,
        requested: i64,
        writing: &mut Writing,
    ) -> Result<Option<(Item, String)>, Error> {
        let (id, path) = (item.id, item.path.clone());
        let (outcome, reason, info) = match self.released(writing, analyzer(item.clone())).await {
            Analysis::Preempted => {
                tracing::debug!(path = %path, "media analysis yielded to foreground work");
                return Ok(None);
            }
            Analysis::Discovered(info) => (ProbeOutcome::Discovered, None, Some(info)),
            Analysis::NoStreams => (
                ProbeOutcome::NoStreams,
                Some("no audio or video stream".to_owned()),
                None,
            ),
            Analysis::Unsupported(reason) => (ProbeOutcome::Unsupported, Some(reason), None),
            Analysis::Inconclusive(reason) => {
                tracing::debug!(path = %path, reason = %reason, "media analysis inconclusive");
                (ProbeOutcome::Inconclusive, Some(reason), None)
            }
        };
        let attempt = ProbeAttempt {
            at: now_ms(),
            outcome,
            reason: reason.as_deref(),
            info: info.as_deref(),
        };
        self.db.finish_media_probe(id, requested, &attempt).await?;
        Ok(info
            .filter(|_| outcome == ProbeOutcome::Discovered)
            .map(|info| (item, info)))
    }

    /// Record playback damage and request a BODY recheck in the same write.
    pub async fn report(
        &self,
        id: ItemId,
        missing: &[usize],
        corrupt: &[usize],
    ) -> Result<(), Error> {
        let Some((item, _)) = self.db.health(id).await? else {
            return Ok(());
        };
        let mut saved = false;
        for round in 1..=REPORT_ROUNDS {
            let read = self.meta_generation(&item).await?;
            if self.save_holes(&item, read, missing, corrupt).await? {
                saved = true;
                break;
            }
            if round < REPORT_ROUNDS {
                tokio::time::sleep(REPORT_ROUND_PAUSE).await;
            }
        }
        if !saved {
            tracing::warn!(item = %item.id, path = %item.path, reason = "its stored metadata kept changing", "could not record the segments playback found damaged");
        }
        self.wake.notify_one();
        Ok(())
    }

    async fn save_holes(
        &self,
        item: &Item,
        mut read: Option<(BlobId, i64, FileMeta)>,
        missing: &[usize],
        corrupt: &[usize],
    ) -> Result<bool, Error> {
        while let Some((id, generation, mut meta)) = read {
            let changed = check::mark(&mut meta, missing, corrupt)
                .then(|| blob::encode_meta(&meta))
                .transpose()?;
            let observed = HealthMetadata {
                id,
                generation,
                changed: changed.as_deref(),
            };
            if self.db.report_playback(item.id, Some(observed)).await? {
                return Ok(true);
            }
            // A check or another report got there first. Only merge flat indices
            // into the same article layout. The VFS lease excludes publication.
            let Some((current, _)) = self.db.health(item.id).await? else {
                return Ok(true);
            };
            read = self.meta_generation(&current).await?;
            if read.as_ref().is_none_or(|(new_id, _, new)| {
                *new_id != id || structure::source(new) != structure::source(&meta)
            }) {
                break;
            }
        }
        self.db.report_playback(item.id, None).await?;
        Ok(false)
    }

    async fn check(
        &self,
        item: &Item,
        status: HealthStatus,
        settings: &Settings,
        writing: &mut Writing,
    ) -> Result<(), Error> {
        let Some((blob_id, generation, mut meta)) = self.meta_generation(item).await? else {
            tracing::warn!(item = %item.id, path = %item.path, reason = "its stored metadata is gone", "cannot check a file; retrying tomorrow");
            self.db
                .postpone_health(item.id, now_ms() + DAY_MS, status.repair_request)
                .await?;
            return Ok(());
        };
        let opts = check::Options {
            percent: settings.sample_percent,
            tolerant: settings.degraded_tolerance,
            concurrency: if (self.streaming)() {
                CONCURRENCY_STREAMING
            } else {
                CONCURRENCY_IDLE
            },
            proven: false,
        };
        let repair_epoch = self.db.repair_epoch();
        // Replaced metadata is stale work: the pending recheck stays for the next step.
        let Some(source) = self.omitted_source(item, blob_id, &meta).await? else {
            return Ok(());
        };
        let original = source.map(|source| (source, meta.clone()));
        let client = check::Direct {
            client: &self.client,
            source,
            meter: None,
        };
        let started = now_ms();
        let (outcome, changed, head, misplaced) = self
            .released(
                writing,
                check::check_placement(&client, &mut meta, &item.name, &opts),
            )
            .await;
        // Publication can change a patch without changing the metadata blob. A newer
        // write of the blob, such as a playback report, makes this check stale: skip the
        // container walk. The step's write still rejects a write that lands after this.
        // The epoch is read after the query, so an eviction during it is seen.
        if self.db.item_meta_generation(item.id).await? != Some((blob_id, generation))
            || self.db.repair_epoch() != repair_epoch
        {
            return Ok(());
        }
        if let Some((source, original)) = original {
            let current = self.meta(item).await?;
            if current
                .as_ref()
                .is_none_or(|(id, meta)| *id != blob_id || *meta != original)
                || self.omitted_source(item, blob_id, &original).await? != Some(Some(source))
            {
                return Ok(());
            }
        }
        let changed = changed.then(|| blob::encode_meta(&meta)).transpose()?;
        let metadata = Some(HealthMetadata {
            id: blob_id,
            generation,
            changed: changed.as_deref(),
        });
        let probe = self.db.media_probe(item.id).await?;
        let mut pending = Recheck::None;
        // The conclusive result, kept and reported to the files this one replaced in the
        // step's write.
        let mut kept = None;
        let mut history = None;
        // The container evidence the step leaves, written with its state.
        let mut structural = None;
        let now = now_ms();
        let mut next = HealthStatus {
            last_check: Some(now),
            ..status
        };
        let counter = match &outcome {
            Outcome::Inconclusive(_) => {
                next.next_check = Some(now + INCONCLUSIVE_RECHECK_MS);
                // A request stays until a check answers it, even with routine checks off.
                if status.recheck != Recheck::None {
                    pending = Recheck::Deferred;
                }
                INCONCLUSIVE
            }
            Outcome::Missing(message) => {
                // The second miss counts only 15 minutes after the first; `None` predates
                // the record and is old enough.
                let confirm_at = status.suspect_since.unwrap_or(0) + SUSPECT_RECHECK_MS;
                let message = match status.state {
                    HealthState::ActionNeeded => {
                        next.next_check = Some(now + self.action_needed_interval(item).await?);
                        Some(message.clone())
                    }
                    HealthState::Suspect if !probe.structural_hold && now < confirm_at => {
                        tracing::debug!(path = %item.path, "miss confirmed too soon after the first; confirming again later");
                        next.next_check = Some(confirm_at);
                        None
                    }
                    HealthState::Suspect if !probe.structural_hold => {
                        kept = Some(HealthResult::Missing);
                        next.state = HealthState::Repairing;
                        next.next_check = Some(now);
                        // Keep the playback reason pending so the repair it triggers is
                        // queued as streaming-triggered (issue #62).
                        pending = status.recheck;
                        Some(format!("{message}; confirmed, repairing"))
                    }
                    _ => {
                        if probe.structural_hold {
                            structural = Some(Structural {
                                defect: probe.defect,
                                hold: false,
                            });
                        }
                        next.state = HealthState::Suspect;
                        next.suspect_since = Some(now);
                        next.next_check = Some(now + SUSPECT_RECHECK_MS);
                        Some(format!("{message}; re-checking in 15 minutes"))
                    }
                };
                // Written with the state, so a superseded step publishes no message.
                history =
                    message.map(|m| history_row(item, HealthResult::Missing, Repair::None, &m));
                UNHEALTHY
            }
            Outcome::Healthy | Outcome::Degraded(_) => {
                let found = self
                    .released(writing, structure::walk(&client, &meta, &item.name, head))
                    .await;
                if self.db.repair_epoch() != repair_epoch {
                    return Ok(());
                }
                let source = structure::source(&meta);
                let verdict =
                    match structure::judge(probe.defect, &found, source, now, SUSPECT_RECHECK_MS) {
                        // Repair publication forgets the defect but leaves its hold.
                        Verdict::Nothing
                            if probe.structural_hold
                                && matches!(found, structure::Structure::Sound) =>
                        {
                            Verdict::Clear
                        }
                        verdict => verdict,
                    };
                if verdict == Verdict::Clear {
                    structural = Some(Structural {
                        defect: None,
                        hold: false,
                    });
                }
                if let Some(decided) = self
                    .structural(item, status, &mut next, verdict, now)
                    .await?
                {
                    structural = decided.structural;
                    history = decided.check;
                    kept = decided.verdict;
                    if structural.is_some() {
                        UNHEALTHY
                    } else {
                        INCONCLUSIVE
                    }
                } else {
                    let (state, result, message) = match &outcome {
                        Outcome::Degraded(m) => {
                            (HealthState::Degraded, HealthResult::Degraded, m.as_str())
                        }
                        _ => (HealthState::Healthy, HealthResult::Healthy, ""),
                    };
                    next.state = state;
                    next.repair_attempts = 0;
                    next.hidden_until = None;
                    next.next_check = Some(settings.recheck_days.map_or_else(
                        || cadence(item.release_date.unwrap_or(item.created_at), now),
                        |days| now + i64::from(days) * DAY_MS,
                    ));
                    history = Some(history_row(item, result, Repair::None, message));
                    kept = Some(result);
                    HEALTHY
                }
            }
        };
        // A file that passes needs no repair, so the repair it had (none was asked for
        // since this check read the file) has ended.
        let passed = matches!(kept, Some(HealthResult::Healthy | HealthResult::Degraded));
        // A shifted run can exceed playback tolerance even if only one part is
        // absent. Start verification now. The normal confirmation deadline still applies.
        let wants_par2 = (kept == Some(HealthResult::Degraded)
            || (misplaced && next.state == HealthState::Suspect))
            && self.par2_for(item)
            && settings.auto_repair
            && item.nzb_blob.is_some();
        // Analysis commits with the verdict. PAR2 admission follows it, so keep a
        // retry until admission succeeds even with routine checks off.
        let routine = next.next_check;
        if wants_par2 {
            pending = Recheck::Deferred;
            // The retry is due soon, so a restart before the work is queued does not
            // wait for the routine check. The routine date returns once it is queued.
            // Timed from now, not from before the container walk, so it is not due
            // already when it is written.
            next.next_check = Some(now_ms() + MINUTE_MS);
        }
        let finish = Finish {
            metadata,
            analyze: passed
                && settings.media_probe
                && self.analyzer.is_some()
                && media::is_analyzable(&item.name)
                && wants_analysis(&probe, item.release_date.unwrap_or(item.created_at), now),
            check: history.as_ref(),
            ends_repair: passed,
            verdict: kept.map(check_verdict),
            structural,
            ..Finish::default()
        };
        if !self
            .finish(item, &next, status.recheck, pending, finish)
            .await?
        {
            return Ok(());
        }
        self.count(counter);
        self.log_check(item, &outcome, next.state, history.as_ref());
        if wants_par2 {
            let owner = infinidysk_db::repair::Owner::Item(item.id);
            let check = infinidysk_db::repair_jobs::DegradedCheck {
                started,
                repair_request: status.repair_request,
                metadata: (blob_id, generation + i64::from(changed.is_some())),
            };
            let streaming = status.recheck == Recheck::Playback;
            let (date, retry) = match self
                .db
                .queue_repair(owner, now, Some(check), streaming)
                .await
            {
                Ok(Some(_)) => (routine, Recheck::None),
                // The source or check changed. Leave its retry or newer wake-up intact.
                Ok(None) => return Ok(()),
                Err(infinidysk_db::Error::RepairQueueFull) => {
                    (Some(now_ms() + MINUTE_MS), Recheck::Deferred)
                }
                Err(error) => return Err(error.into()),
            };
            // Restore only the schedule so a newer report or eviction stays due.
            self.db
                .reschedule_health(item.id, &next, date, retry)
                .await?;
        }
        Ok(())
    }

    /// Only committed checks contribute to the warning streak.
    fn log_check(
        &self,
        item: &Item,
        outcome: &Outcome,
        state: HealthState,
        history: Option<&HealthCheck>,
    ) {
        let streak = {
            let mut map = self
                .inconclusive
                .lock()
                .unwrap_or_else(PoisonError::into_inner);
            if matches!(outcome, Outcome::Inconclusive(_)) {
                let n = map.entry(item.id).or_default();
                *n += 1;
                *n
            } else {
                map.remove(&item.id);
                0
            }
        };
        if let Outcome::Inconclusive(error) = outcome {
            if streak == INCONCLUSIVE_WARN {
                tracing::warn!(path = %item.path, reason = %error, "cannot confirm file availability; retrying every 30 minutes");
            } else {
                tracing::debug!(path = %item.path, reason = %error, "health check inconclusive");
            }
        } else if state == HealthState::Suspect
            && let Some(reason) = history.and_then(|h| h.message.as_deref())
        {
            tracing::warn!(path = %item.path, reason, "file needs a confirming health check");
        }
    }

    /// Stores a step's result `next` with what `finish` names unless the user asked for a
    /// repair since the step read the file; see [`Db::finish_health`]. `false` when they
    /// did, and the requested repair runs instead. A verdict kept with it is reported to
    /// the files this one replaced in the same write. A successor linked after this reads
    /// the kept verdict in [`replacement_imported`].
    async fn finish(
        &self,
        item: &Item,
        next: &HealthStatus,
        handled: Recheck,
        pending: Recheck,
        mut finish: Finish<'_>,
    ) -> Result<bool, Error> {
        finish.from_repair = item.health_state == HealthState::Repairing;
        let written = self
            .db
            .finish_health_unless_playing(item.id, next, handled, pending, finish, || {
                self.playback_retry(item, *next)
            })
            .await?;
        if !written {
            tracing::debug!(path = %item.path, "newer work superseded this health step");
        }
        Ok(written)
    }

    /// Applies container evidence to a file whose articles are fine; `Some` when the
    /// evidence decided `next`, with what to write with it. A cleared defect decides
    /// nothing; the caller writes it with the state. A confirmed defect is a conclusive
    /// result in every state, also in `action_needed`, where it changes neither the state
    /// nor its cadence.
    async fn structural(
        &self,
        item: &Item,
        status: HealthStatus,
        next: &mut HealthStatus,
        verdict: Verdict,
        now: i64,
    ) -> Result<Option<Decided>, Error> {
        let defect = match verdict {
            Verdict::Nothing | Verdict::Clear => return Ok(None),
            Verdict::Keep(_) => {
                self.count(INCONCLUSIVE);
                next.next_check = Some(now + INCONCLUSIVE_RECHECK_MS);
                return Ok(Some(Decided::default()));
            }
            Verdict::First(d) | Verdict::Wait(d) | Verdict::Confirm(d) => d,
        };
        self.count(UNHEALTHY);
        let message = broken(&defect);
        let mut decided = Decided::default();
        if matches!(verdict, Verdict::Confirm(_)) {
            decided.verdict = Some(HealthResult::Damaged);
        }
        let (hold, message) = match (status.state, &verdict) {
            (HealthState::ActionNeeded, _) => {
                next.next_check = Some(now + self.action_needed_interval(item).await?);
                (false, Some(message))
            }
            (_, Verdict::Confirm(_)) => {
                next.state = HealthState::Repairing;
                next.next_check = Some(now);
                (false, Some(format!("{message}; confirmed, repairing")))
            }
            _ => {
                next.state = HealthState::Suspect;
                next.next_check = Some(defect.seen_at + SUSPECT_RECHECK_MS);
                let first = matches!(verdict, Verdict::First(_));
                if first {
                    tracing::warn!(path = %item.path, reason = %message, "file has a broken container; re-checking in 15 minutes");
                }
                (
                    true,
                    first.then(|| format!("{message}; re-checking in 15 minutes")),
                )
            }
        };
        decided.structural = Some(Structural {
            defect: Some(defect),
            hold,
        });
        decided.check = message.map(|m| history_row(item, HealthResult::Damaged, Repair::None, &m));
        Ok(Some(decided))
    }

    /// Daily, weekly once the last few results were identical.
    async fn action_needed_interval(&self, item: &Item) -> Result<i64, Error> {
        let recent = self.db.item_checks(item.id, ACTION_NEEDED_SETTLE).await?;
        let settled = i64::try_from(recent.len()) == Ok(ACTION_NEEDED_SETTLE)
            && recent
                .windows(2)
                .all(|w| (w[0].result, &w[0].message) == (w[1].result, &w[1].message));
        Ok(if settled { 7 * DAY_MS } else { DAY_MS })
    }

    /// One step of §7.1 for a `repairing` file. `status` may be older than a reset of the
    /// file, so its blocklist marker is never written back; see [`Db::set_blocklisted`].
    /// When playback lets `item` be repaired again, or `None` when it may go ahead now.
    fn playback_retry(&self, item: &Item, status: HealthStatus) -> Option<i64> {
        let delay = (self.repair_delay)(item.id, status.manual_repair)?;
        let ms = i64::try_from(delay.as_millis()).unwrap_or(i64::MAX).max(1);
        Some(now_ms().saturating_add(ms))
    }

    /// Leaves the file as it is and tries again at `until`. A newer repair request stays
    /// due, so the postponement never swallows it.
    async fn defer_repair(
        &self,
        item: &Item,
        status: HealthStatus,
        until: i64,
    ) -> Result<(), Error> {
        tracing::debug!(path = %item.path, reason = "playback hold", retry_at = until, "repair waits");
        self.db
            .postpone_health(item.id, until, status.repair_request)
            .await?;
        Ok(())
    }

    async fn repair(
        &self,
        item: &Item,
        status: HealthStatus,
        settings: &Settings,
        writing: &mut Writing,
    ) -> Result<(), Error> {
        if !settings.auto_repair {
            return self.give_up(item, status, "automatic repair is off").await;
        }
        let exhausted = status.repair_attempts >= REPAIR_BUDGET;
        if !self.par2_for(item) && exhausted && status.hidden_until.is_none() {
            return self.give_up(item, status, BUDGET_SPENT).await;
        }
        let now = now_ms();
        // PAR2 repair keeps the file in place, so only the destructive paths wait.
        if !self.par2_for(item)
            && let Some(until) = self.playback_retry(item, status)
        {
            return self.defer_repair(item, status, until).await;
        }
        if self.db.item_remap_pending(item.id).await? {
            let reason = "its Arr is rescanning a converted library file";
            return self.retry(item, status, reason, true).await;
        }
        // An accepted replacement can still be in the queue after playback
        // confirms the damage. Only a new request needs room in the budget.
        if exhausted && status.hidden_until.is_none() {
            return self.budget_spent(item, status).await;
        }
        let lookup = self.released(writing, self.owner(item)).await?;
        // A PAR2 repair that succeeded since the loss was found makes the verdict stale:
        // look again before asking anything of the Arr, whatever the lookup said.
        if self.repaired_since(item, status).await? {
            return self.check_again(item, status).await;
        }
        // The owner lookup can take a while, and PAR2 above may have been the first choice.
        if !matches!(lookup, Lookup::Unowned(_) | Lookup::Unrepairable(_))
            && let Some(until) = self.playback_retry(item, status)
        {
            return self.defer_repair(item, status, until).await;
        }
        let (arr, owner, job, job_name) = match lookup {
            Lookup::Found {
                arr,
                owner,
                job,
                job_name,
            } => (arr, owner, job, job_name),
            Lookup::Failed { message, transient } => {
                if exhausted && !transient {
                    return self.budget_spent(item, status).await;
                }
                return self.retry(item, status, &message, transient).await;
            }
            _ if exhausted => return self.budget_spent(item, status).await,
            Lookup::Unowned(_) | Lookup::Unrepairable(_) if self.try_par2(item, status).await? => {
                return Ok(());
            }
            // Deleting would throw away what a repair could still bring back, also
            // after PAR2 was turned off.
            Lookup::Unowned(reason)
                if settings.unowned_action == UnownedAction::Delete
                    && self.db.had_par2_repair(item.id).await? =>
            {
                let reason = format!("{reason}; kept because it had a PAR2 repair");
                return self.give_up(item, status, &reason).await;
            }
            Lookup::Unowned(reason) => {
                return match settings.unowned_action {
                    UnownedAction::Delete => {
                        if let Some(until) = self.playback_retry(item, status) {
                            return self.defer_repair(item, status, until).await;
                        }
                        let check = history_row(
                            item,
                            HealthResult::Missing,
                            Repair::Deleted,
                            &format!("{reason}; deleted"),
                        );
                        // The history row and the delete commit together, after a last
                        // look at playback and at the repair request this verdict read.
                        if self
                            .db
                            .delete_after_check(&check, status.repair_request, || {
                                self.playback_retry(item, status)
                            })
                            .await?
                        {
                            tracing::warn!(path = %item.path, reason = %reason, "deleted a broken file no Arr can replace");
                        }
                        Ok(())
                    }
                    UnownedAction::ActionNeeded => self.give_up(item, status, &reason).await,
                };
            }
            Lookup::Unrepairable(reason) => {
                return self.give_up(item, status, &reason).await;
            }
        };
        let (kind, ids) = owner.searches();
        let job_id = job.map(|j| j.to_string());
        let resume = status
            .blocklisted
            .and_then(|b| (b.arr == arr.id).then_some(b.since));
        // A file the Arr already replaced asks for nothing and counts against no limit.
        if owner.replaced() {
            if status.hidden_until.is_some() {
                return self.resume_wait(item, status).await;
            }
            // An unread history leaves the attempt waiting; the hourly look reads it again.
            let attempt = self
                .end_grab_wait(item, &arr, &owner, writing)
                .await?
                .linked();
            self.hide(item, status, &arr, &job_name, attempt, now)
                .await?;
            return match attempt {
                Some(attempt) => self.report_linked(attempt).await,
                None => Ok(()),
            };
        }
        // A fallback whose search may not have reached the Arr is finished on the attempt
        // that paid for it; it is not a new replacement.
        if !exhausted && let Some(attempt) = self.db.pending_fallback(item.id, arr.id).await? {
            let finished = self
                .finish_fallback(
                    item,
                    status,
                    &arr,
                    &owner,
                    job_id.as_deref(),
                    attempt,
                    writing,
                )
                .await?;
            return match finished {
                Fallback::Deferred(until) => self.defer_repair(item, status, until).await,
                Fallback::Sent(attempt) => {
                    self.hide(item, status, &arr, &job_name, Some(attempt), now_ms())
                        .await
                }
                Fallback::Capped(until) => self.give_up(item, status, &capped(until)).await,
                Fallback::SearchLimited => self.search_limited(item, &arr, status).await,
                Fallback::Failed(error) => {
                    let message = format!("{}: {error}", arr.name);
                    self.retry(item, status, &message, error.is_transient())
                        .await
                }
            };
        }
        // What the Arr already has and what a request would send are read before anything
        // is charged, so a failed read costs no slot. Neither limit keeps the file visible
        // while a replacement the Arr already has arrives (health policy §7.1 step 1).
        let checked = self
            .released(writing, async {
                let replacement = arr::Replacement::open(
                    &self.http,
                    &arr,
                    job_id.as_deref(),
                    &owner,
                    self.arr_wait,
                )
                .await?;
                let next = match replacement.underway().await? {
                    Some(underway) => Next::Underway(underway),
                    None if exhausted || status.hidden_until.is_some() => Next::Resume,
                    None => Next::Ask(replacement.plan(resume).await?),
                };
                Ok::<_, arr::Error>((replacement, next))
            })
            .await;
        let (replacement, plan) = match checked {
            Ok((replacement, Next::Ask(plan))) => (replacement, plan),
            // Only an accepted wait gets here. Its download left the queue,
            // so the hidden look checks whether it failed and searches on the same attempt.
            Ok((_, Next::Resume)) => return self.resume_wait(item, status).await,
            Ok((_, Next::Underway(underway))) => {
                let download = match &underway {
                    arr::Underway::Queued { download } => download.as_deref(),
                    arr::Underway::Imported => None,
                };
                if let Some(until) = status.hidden_until
                    && let Some(attempt) = self
                        .db
                        .queued_replacement(
                            item.id,
                            arr.id,
                            kind,
                            until.saturating_sub(HIDDEN_WAIT_MS),
                            download,
                        )
                        .await?
                {
                    self.resume_wait(item, status).await?;
                    return self.report_linked(attempt).await;
                }
                if exhausted {
                    return self.budget_spent(item, status).await;
                }
                if let Some(until) = self.playback_retry(item, status) {
                    return self.defer_repair(item, status, until).await;
                }
                let attempt = self.awaiting(item, &arr, kind, ids, download, now).await?;
                self.hide(item, status, &arr, &job_name, Some(attempt), now)
                    .await?;
                return self.report_linked(attempt).await;
            }
            Err(error) => {
                if exhausted && !error.is_transient() {
                    return self.budget_spent(item, status).await;
                }
                let message = format!("{}: {error}", arr.name);
                return self
                    .retry(item, status, &message, error.is_transient())
                    .await;
            }
        };
        // A blocklist or delete counts against the replacement limit; either makes the Arr
        // search, so the shared search limit applies in the same decision. A resumed
        // blocklist sends nothing until its wait ends without a grab, so it is admitted
        // only then: media the file newly covers is charged only by a call that covers it.
        let defer = || self.playback_retry(item, status);
        let (attempt, mut unsent) = if matches!(plan, arr::Plan::Resume { .. }) {
            (None, None)
        } else {
            // The Arr's own search after the blocklist may grab a replacement. Until the
            // wait tells which download that is, no import links the attempt, so the
            // wait starts with the admission.
            let step = if matches!(plan, arr::Plan::Blocklist { since: Some(_), .. }) {
                RepairStep::Wait
            } else {
                RepairStep::Replace(None)
            };
            let admission = self
                .db
                .admit_repair(item, arr.id, kind, ids, step, defer)
                .await?;
            match admission {
                Admission::Allowed {
                    attempt,
                    reservation,
                    ..
                } => (Some(attempt), reservation),
                limited => return self.limited(item, status, &arr, limited).await,
            }
        };
        let mut stored = Ok(false);
        let mut admitted = Ok(None);
        let mut ended = Ok(());
        let asked: Result<Asked, arr::Error> = self
            .released(writing, async {
                if let Some(until) = defer() {
                    return Ok(Asked::Deferred(until));
                }
                let since = replacement.blocklist(plan).await?;
                // A blocklist itself triggers a search. Even if playback stops the
                // delete that follows, the Arr has already used this slot.
                if matches!(plan, arr::Plan::Blocklist { .. }) {
                    unsent = None;
                }
                if since != resume {
                    // Stored before the wait, so a restart during it does not blocklist again.
                    // The permit is held for this write only. A publish or patch eviction
                    // since `status` was read has reset the repair; the write then stores
                    // nothing, so the reset stands.
                    let marker = since.map(|since| Blocklisted { arr: arr.id, since });
                    let _writing = self.db.write_permit().await;
                    stored = self.db.set_blocklisted(item.id, marker).await;
                    if stored.is_err() {
                        // Returned below, before the result counts.
                        return Ok(Asked::Stopped);
                    }
                }
                if let Some(grabbed) = replacement.grabbed(since).await? {
                    return Ok(Asked::Grabbed(grabbed));
                }
                if since.is_some()
                    && let Some(until) = defer()
                {
                    return Ok(Asked::Deferred(until));
                }
                let attempt = if let Some(attempt) = attempt {
                    attempt
                } else {
                    // The delete is the resumed repair's first call; the permit is held for
                    // its admission only.
                    let _writing = self.db.write_permit().await;
                    admitted = self
                        .db
                        .admit_repair(item, arr.id, kind, ids, RepairStep::Replace(None), defer)
                        .await
                        .map(Some);
                    let Ok(Some(Admission::Allowed {
                        attempt,
                        reservation,
                        ..
                    })) = admitted
                    else {
                        return Ok(Asked::Stopped);
                    };
                    unsent = reservation;
                    attempt
                };
                if since.is_some() {
                    // The wait found no grab; only a file the delete's search brings
                    // replaces this one. The permit is held for this write only.
                    let _writing = self.db.write_permit().await;
                    ended = self.db.found_no_grab(attempt, now_ms()).await;
                    if ended.is_err() {
                        // Returned below, before the result counts.
                        return Ok(Asked::Stopped);
                    }
                }
                if let Some(until) = defer() {
                    // A blocklist with no grab wait has no `since` marker. Resume at the
                    // delete instead of sending the blocklist again.
                    if matches!(plan, arr::Plan::Blocklist { since: None, .. }) {
                        let _writing = self.db.write_permit().await;
                        ended = self.db.start_fallback(attempt, now_ms()).await;
                    }
                    return Ok(Asked::Deferred(until));
                }
                replacement.delete().await?;
                if let Some(until) = defer() {
                    // The delete reached the Arr. Its search still belongs to this attempt.
                    let _writing = self.db.write_permit().await;
                    ended = self.db.start_fallback(attempt, now_ms()).await;
                    return Ok(Asked::Deferred(until));
                }
                replacement.search().await?;
                Ok(Asked::Deleted(attempt))
            })
            .await;
        stored?;
        let admitted = admitted?;
        ended?;
        let asked = match asked {
            Ok(asked) => asked,
            Err(error) => {
                let message = format!("{}: {error}", arr.name);
                return self
                    .retry(item, status, &message, error.is_transient())
                    .await;
            }
        };
        let now = now_ms();
        match asked {
            Asked::Grabbed(grabbed) => {
                // The Arr's own search brought a replacement, so nothing more is sent. Only
                // a file from the download it grabbed replaces this one, when that is known.
                let download = grabbed.download.as_deref();
                let attempt = match attempt {
                    Some(attempt) => {
                        self.db.await_download(attempt, download).await?;
                        attempt
                    }
                    None => self.awaiting(item, &arr, kind, ids, download, now).await?,
                };
                self.hide(item, status, &arr, &job_name, Some(attempt), now)
                    .await?;
                self.report_linked(attempt).await
            }
            Asked::Deleted(attempt) => {
                self.hide(item, status, &arr, &job_name, Some(attempt), now)
                    .await
            }
            Asked::Deferred(until) => {
                if let Some(reservation) = unsent {
                    self.db.release_unsent_search(reservation).await?;
                }
                self.defer_repair(item, status, until).await
            }
            Asked::Stopped => match admitted {
                Some(limited) => self.limited(item, status, &arr, limited).await,
                // Only a failed write stops without an admission; returned above.
                None => Ok(()),
            },
        }
    }

    /// The Arr already accepted this request. Keep its deadline, charge and history.
    async fn resume_wait(&self, item: &Item, status: HealthStatus) -> Result<(), Error> {
        let next = HealthStatus {
            state: HealthState::Hidden,
            next_check: Some(now_ms()),
            ..status
        };
        self.wait(item, &next, status.recheck).await
    }

    async fn budget_spent(&self, item: &Item, status: HealthStatus) -> Result<(), Error> {
        if self.try_par2(item, status).await? {
            return Ok(());
        }
        self.give_up(item, status, BUDGET_SPENT).await
    }

    /// Sends a `repairing` file back to be checked.
    async fn check_again(&self, item: &Item, status: HealthStatus) -> Result<(), Error> {
        let next = HealthStatus {
            state: HealthState::Unchecked,
            next_check: Some(now_ms()),
            ..status
        };
        let finish = Finish::default();
        self.finish(item, &next, status.recheck, Recheck::User, finish)
            .await?;
        Ok(())
    }

    /// Whether a PAR2 repair succeeded after the loss of `item` was found, with no
    /// replacement asked for by the user or already under way.
    async fn repaired_since(&self, item: &Item, status: HealthStatus) -> Result<bool, Error> {
        if status.manual_repair || status.hidden_until.is_some() || status.blocklisted.is_some() {
            return Ok(false);
        }
        let owner = infinidysk_db::repair::Owner::Item(item.id);
        let repaired = self.db.par2_result(owner, false).await?.is_some_and(|job| {
            matches!(job.state, 2 | 3) && status.last_check.unwrap_or(0) <= job.updated_at
        });
        Ok(repaired && !self.db.owes_fallback_search(item.id).await?)
    }

    /// Whether the PAR2 fallback scheduled another step for the file.
    async fn try_par2(&self, item: &Item, status: HealthStatus) -> Result<bool, Error> {
        if !self.par2_for(item) {
            return Ok(false);
        }
        let now = now_ms();
        let owner = infinidysk_db::repair::Owner::Item(item.id);
        let result = self.db.par2_result(owner, false).await?;
        let pending = match result {
            Some(job) if job.pending() => true,
            Some(job)
                if matches!(job.state, 2 | 3 | 5 | 6)
                    && status.last_check.unwrap_or(0) <= job.updated_at =>
            {
                self.check_again(item, status).await?;
                return Ok(true);
            }
            // A loss confirmed after a success is new damage; failures and cancels stand.
            // It waits, unless the user asked, so a repair cannot run over and over.
            Some(job)
                if matches!(job.state, 2 | 3)
                    && !status.manual_repair
                    && now < job.updated_at.saturating_add(RERUN_MS) =>
            {
                let next = HealthStatus {
                    next_check: Some(job.updated_at.saturating_add(RERUN_MS)),
                    ..status
                };
                self.wait(item, &next, status.recheck).await?;
                return Ok(true);
            }
            Some(job) if matches!(job.state, 2 | 3) => {
                match self.db.retry_par2(job.claim(), now).await {
                    Ok(_) | Err(infinidysk_db::Error::RepairQueueFull) => true,
                    Err(error) => return Err(error.into()),
                }
            }
            Some(_) => false,
            None => {
                let request = if status.recheck == Recheck::Playback {
                    self.db.request_par2_streaming(owner, now).await
                } else {
                    self.db.request_par2(owner, false, now).await
                };
                match request {
                    Ok(job) => job.is_some(),
                    Err(infinidysk_db::Error::RepairQueueFull) => true,
                    Err(error) => return Err(error.into()),
                }
            }
        };
        if pending {
            let next = HealthStatus {
                next_check: Some(now + MINUTE_MS),
                ..status
            };
            self.wait(item, &next, status.recheck).await?;
            return Ok(true);
        }
        Ok(false)
    }

    /// Ends a repair step that a limit stopped: `action_needed` at the replacement limit,
    /// a wait at the search limit.
    async fn limited(
        &self,
        item: &Item,
        status: HealthStatus,
        arr: &Arr,
        admission: Admission,
    ) -> Result<(), Error> {
        match admission {
            Admission::Allowed { .. } => Ok(()),
            Admission::Deferred { until } => self.defer_repair(item, status, until).await,
            Admission::Capped { until } => self.give_up(item, status, &capped(until)).await,
            Admission::SearchLimited => self.search_limited(item, arr, status).await,
        }
    }

    /// The repair waits for the search limit.
    async fn search_limited(
        &self,
        item: &Item,
        arr: &Arr,
        status: HealthStatus,
    ) -> Result<(), Error> {
        tracing::info!(path = %item.path, arr = %arr.name, "search limit reached; repair waits");
        let next = HealthStatus {
            next_check: Some(now_ms() + SEARCH_WAIT_MS),
            ..status
        };
        self.wait(item, &next, status.recheck).await
    }

    /// Finishes the fallback of `attempt`, whose search may not have reached the Arr
    /// ([`infinidysk_db::Db::pending_fallback`]): deletes the file if the Arr still holds
    /// it, then searches. A search alone is not destructive, so it charges nothing and
    /// needs only the search limit; a delete needs room for media the attempt has not
    /// charged, as any continued attempt does. Every read, the session's included, is done
    /// before anything is charged, so a failed read costs no slot, and nothing is charged
    /// while the Arr already searches the media or has a replacement queued.
    #[allow(clippy::too_many_arguments)] // The owner and its pending attempt share the playback guard.
    async fn finish_fallback(
        &self,
        item: &Item,
        status: HealthStatus,
        arr: &Arr,
        owner: &arr::Owner,
        job: Option<&str>,
        attempt: uuid::Uuid,
        writing: &mut Writing,
    ) -> Result<Fallback, Error> {
        let read = arr::resume_search(&self.http, arr, job, owner);
        let pending = match self.released(writing, read).await {
            Ok(Some(pending)) => pending,
            Ok(None) => {
                tracing::info!(path = %item.path, arr = %arr.name, "the Arr already searches for a fallback that had not reached it");
                return Ok(Fallback::Sent(attempt));
            }
            Err(error) => return Ok(Fallback::Failed(error)),
        };
        let (kind, ids) = owner.searches();
        let defer = || self.playback_retry(item, status);
        let step = if owner.holds_file() {
            RepairStep::Replace(Some(attempt))
        } else {
            RepairStep::Search(attempt)
        };
        let admission = self
            .db
            .admit_repair(item, arr.id, kind, ids, step, defer)
            .await?;
        let sent = self
            .send_fallback(writing, &pending, admission, defer)
            .await?;
        if matches!(sent, Fallback::Sent(_)) {
            tracing::info!(path = %item.path, arr = %arr.name, "finished a fallback search that had not reached the Arr");
        }
        Ok(sent)
    }

    /// A hold leaves a new or resumed fallback pending, and returns only its search
    /// reservation. On resume the Arr tells us whether the file is already gone.
    async fn send_fallback(
        &self,
        writing: &mut Writing,
        pending: &arr::FailedReplacement<'_>,
        admission: Admission,
        defer: impl Fn() -> Option<i64>,
    ) -> Result<Fallback, Error> {
        let (attempt, reservation) = match admission {
            Admission::Allowed {
                attempt,
                reservation,
                ..
            } => (attempt, reservation),
            Admission::Deferred { until } => return Ok(Fallback::Deferred(until)),
            Admission::Capped { until } => return Ok(Fallback::Capped(until)),
            Admission::SearchLimited => return Ok(Fallback::SearchLimited),
        };
        let sent = self
            .released(writing, async {
                if let Some(until) = defer() {
                    return Ok(Some(until));
                }
                pending.delete().await?;
                if let Some(until) = defer() {
                    return Ok(Some(until));
                }
                pending.search().await?;
                Ok(None)
            })
            .await;
        Ok(match sent {
            Ok(Some(until)) => {
                if let Some(reservation) = reservation {
                    self.db.release_unsent_search(reservation).await?;
                }
                Fallback::Deferred(until)
            }
            Ok(None) => Fallback::Sent(attempt),
            Err(error) => Fallback::Failed(error),
        })
    }

    /// The attempt that waits for the replacement Arr `arr` already has for `item`. A
    /// request this repair sent earlier may have caused it, even one whose reply was lost
    /// before its blocklist marker was stored, so the repair's unfinished attempt is
    /// finished: its charge is spent, and no later repair continues it. Media the file
    /// covers since is added uncharged, as no call covered it. Otherwise the replacement
    /// is tracked without a charge, so the file it brings still reports to `item`.
    /// Neither charges anything. `download` is the replacement's download, when known.
    #[allow(clippy::too_many_arguments)] // One decision; the arguments name what it covers.
    async fn awaiting(
        &self,
        item: &Item,
        arr: &Arr,
        kind: &str,
        ids: &[i64],
        download: Option<&str>,
        now: i64,
    ) -> Result<uuid::Uuid, Error> {
        if let Some(attempt) = self
            .db
            .resume_replacement(item.id, arr.id, kind, ids, download, now)
            .await?
        {
            return Ok(attempt);
        }
        Ok(self
            .db
            .track_replacement(item.id, &item.path, arr.id, kind, ids, download, now)
            .await?)
    }

    /// Hides `item` while `arr` brings its replacement, and finishes `attempt`, the
    /// replacement attempt that asked for it, if one did.
    ///
    /// The state is not written when the user asked for a repair since `status` was read,
    /// which the Arr calls before this can outlast: the request keeps its state and due
    /// time, and its repair runs next. That repair finds what this step left at the Arr
    /// (a queued or imported replacement, a deleted file) and goes on from there;
    /// `attempt` stays unfinished for it, as after a restart. If playback took over
    /// after a patch reset, the attempt and its history still commit once and
    /// the file stays visible for the recheck. The release is remembered once
    /// however often it is rejected ([`Db::reject_release`]).
    async fn hide(
        &self,
        item: &Item,
        status: HealthStatus,
        arr: &Arr,
        job_name: &str,
        attempt: Option<uuid::Uuid>,
        now: i64,
    ) -> Result<(), Error> {
        // The Arr was asked, so the release is refused from now on, whoever hides the file.
        self.reject(item, job_name).await?;
        let message = format!("{} is searching for a replacement", arr.name);
        let check = history_row(
            item,
            HealthResult::Missing,
            Repair::ReplacementRequested,
            &message,
        );
        let next = HealthStatus {
            state: HealthState::Hidden,
            next_check: Some(now + HOUR_MS),
            repair_attempts: status.repair_attempts + 1,
            hidden_until: Some(now + HIDDEN_WAIT_MS),
            ..status
        };
        let finish = Finish {
            check: Some(&check),
            replaced: attempt.map(|attempt| (attempt, now)),
            ..Finish::default()
        };
        if self
            .finish(item, &next, status.recheck, Recheck::None, finish)
            .await?
        {
            self.count(REPAIRED);
            tracing::info!(path = %item.path, arr = %arr.name, "replacement requested");
        } else {
            tracing::debug!(path = %item.path, arr = %arr.name, "newer health work superseded the replacement request");
        }
        Ok(())
    }

    /// Ends the grab wait of the attempt to replace `item` through `arr`, whose owner now
    /// holds another file. A repair that stopped after its blocklist (a search that
    /// outlasted the wait, a restart) left the attempt waiting, so the import of the file
    /// the Arr holds now was recorded but not linked. The Arr's history names the download
    /// that file came from, and only a file from that download is linked. When no attempt
    /// waits, or the Arr does not name the download, no other import of the media is
    /// accepted in its place, and the outcome stays unknown. A history that could not be
    /// read leaves the attempt waiting.
    async fn end_grab_wait(
        &self,
        item: &Item,
        arr: &Arr,
        owner: &arr::Owner,
        writing: &mut Writing,
    ) -> Result<GrabWait, Error> {
        let Some(attempt) = self.db.waiting_replacement(item.id, arr.id).await? else {
            return Ok(GrabWait::Unknown);
        };
        let read = arr::current_download(&self.http, arr, owner);
        let download = match self.released(writing, read).await {
            Ok(Some(download)) => download,
            Ok(None) => {
                tracing::debug!(path = %item.path, arr = %arr.name, "the Arr does not name the download of its replacement; its health stays unknown");
                return Ok(GrabWait::Unknown);
            }
            Err(error) => {
                tracing::debug!(path = %item.path, arr = %arr.name, reason = %error, "could not read the download of the Arr's replacement");
                return Ok(GrabWait::Unread(error));
            }
        };
        self.db.await_download(attempt, Some(&download)).await?;
        Ok(GrabWait::Linked(attempt))
    }

    /// Reports the first check of the file linked as `attempt`'s successor, if one is
    /// linked and its check ran: it may have been imported before `attempt` was recorded.
    async fn report_linked(&self, attempt: uuid::Uuid) -> Result<(), Error> {
        let Some(successor) = self.db.replacement_successor(attempt).await? else {
            return Ok(());
        };
        if let Some(result) = self.db.replacement_result(successor).await?
            && let Some(file) = self.db.item(successor).await?
        {
            report_replacement(&self.db, &file, result).await?;
        }
        Ok(())
    }

    /// Reports to `item` the first check of every file linked as its successor whose
    /// outcome it has not got yet, where that check ran. Safe to repeat: each outcome is
    /// claimed once.
    async fn report_successors(&self, item: &Item) -> Result<(), Error> {
        for successor in self.db.unreported_successors(item.id).await? {
            if let Some(result) = self.db.replacement_result(successor).await?
                && let Some(file) = self.db.item(successor).await?
            {
                report_replacement(&self.db, &file, result).await?;
            }
        }
        Ok(())
    }

    /// Stores repair step result `next` without a history row, unless the user asked for
    /// a repair since the step read the file; see [`Self::finish`].
    async fn wait(&self, item: &Item, next: &HealthStatus, handled: Recheck) -> Result<(), Error> {
        let finish = Finish::default();
        self.finish(item, next, handled, Recheck::None, finish)
            .await?;
        Ok(())
    }

    /// After an Arr failure: a transient one retries in an hour for free, others spend
    /// budget and back off. Nothing is written if the user asked for a repair since
    /// `status` was read; that repair runs next instead.
    async fn retry(
        &self,
        item: &Item,
        status: HealthStatus,
        message: &str,
        transient: bool,
    ) -> Result<(), Error> {
        let now = now_ms();
        let mut next = status;
        let mut check = None;
        if transient {
            tracing::warn!(path = %item.path, reason = %message, "Arr unavailable for repair; retrying in an hour");
            next.next_check = Some(now + ARR_RETRY_MS);
        } else {
            next.repair_attempts += 1;
            if next.repair_attempts >= REPAIR_BUDGET && !self.par2_for(item) {
                return self.give_up(item, next, message).await;
            }
            if next.repair_attempts >= REPAIR_BUDGET {
                // Kept in history; the PAR2 fallback may replace the current reason.
                tracing::warn!(path = %item.path, reason = %message, "repair request failed; trying PAR2");
                next.next_check = Some(now);
            } else {
                let backoff = (HOUR_MS << (next.repair_attempts - 1)).min(DAY_MS);
                tracing::warn!(path = %item.path, reason = %message, "repair request failed");
                next.next_check = Some(now + backoff);
            }
            check = Some(history_row(
                item,
                HealthResult::Missing,
                Repair::None,
                message,
            ));
        }
        let finish = Finish {
            check: check.as_ref(),
            ..Finish::default()
        };
        self.finish(item, &next, status.recheck, Recheck::None, finish)
            .await?;
        Ok(())
    }

    /// Moves `item` to `action_needed`, ending its repair, unless the user asked for a
    /// repair since `status` was read; see [`Db::finish_health`].
    async fn give_up(&self, item: &Item, status: HealthStatus, reason: &str) -> Result<(), Error> {
        let next = HealthStatus {
            state: HealthState::ActionNeeded,
            next_check: Some(now_ms() + DAY_MS),
            hidden_until: None,
            ..status
        };
        let check = history_row(item, HealthResult::Missing, Repair::ActionNeeded, reason);
        let finish = Finish {
            check: Some(&check),
            ends_repair: true,
            ..Finish::default()
        };
        if self
            .finish(item, &next, status.recheck, Recheck::None, finish)
            .await?
        {
            tracing::warn!(path = %item.path, reason = %reason, "broken file needs action");
        }
        Ok(())
    }

    /// Hourly look at a `hidden` file: gone once the Arr has its replacement, searched
    /// again once that replacement failed, back to repairing (or `action_needed`) when the
    /// wait runs out.
    async fn reconcile(
        &self,
        item: &Item,
        status: HealthStatus,
        settings: &Settings,
        writing: &mut Writing,
    ) -> Result<(), Error> {
        let now = now_ms();
        let mut next = HealthStatus {
            next_check: Some(now + HOUR_MS),
            ..status
        };
        let lookup = self.released(writing, self.owner(item)).await?;
        let again = match &lookup {
            Lookup::Found {
                arr, owner, job, ..
            } if !owner.replaced() && settings.auto_repair => {
                self.search_again(item, status, arr, owner, *job, writing)
                    .await?
            }
            _ => Again::No,
        };
        match (again, lookup) {
            (Again::Searched, _) => return Ok(()),
            (Again::Deferred(until), _) => next.next_check = Some(until),
            (_, Lookup::Found { arr, owner, .. }) if owner.replaced() => {
                // A file imported while the attempt still waited for the Arr's grab is
                // linked now, so its outcome is known. A history the Arr could not give
                // now is read again in an hour; until then the file stays hidden, so its
                // outcome is not lost with it.
                match self.end_grab_wait(item, &arr, &owner, writing).await? {
                    GrabWait::Linked(attempt) => {
                        self.db.requested_replacement(attempt, now).await?;
                    }
                    GrabWait::Unread(error) if error.is_transient() => {
                        tracing::debug!(path = %item.path, arr = %arr.name, "deleting the replaced file waits for the Arr's history");
                        self.db.set_health(item.id, &next, Recheck::None).await?;
                        return Ok(());
                    }
                    GrabWait::Unread(_) | GrabWait::Unknown => {}
                }
                // Every linked successor reports before the file goes, also one whose
                // report an earlier step or its webhook did not finish after the link.
                self.report_successors(item).await?;
                tracing::info!(path = %item.path, arr = %arr.name, "replacement imported; deleting the broken file");
                let message = if self.db.replacement_linked(item.id).await? {
                    format!("{} imported a replacement", arr.name)
                } else {
                    format!("{} imported a replacement; its health is unknown", arr.name)
                };
                self.record(item, HealthResult::Missing, Repair::Replaced, &message)
                    .await?;
                return Ok(self.db.delete_item(item.id).await?);
            }
            // An Arr that could not be asked is asked again in an hour, whichever call
            // failed. So is a fallback that started: the wait running out does not end
            // the repair under it, as its delete may have gone through, and giving up
            // would leave the Arr without the file and without a search.
            (Again::Pending, _)
            | (
                _,
                Lookup::Failed {
                    transient: true, ..
                },
            ) => {}
            _ if status.hidden_until.is_some_and(|t| now >= t) => {
                let exhausted = status.repair_attempts >= REPAIR_BUDGET;
                if exhausted && !(self.par2_for(item) && settings.auto_repair) {
                    return self
                        .give_up(
                            item,
                            status,
                            "no replacement arrived after repeated requests",
                        )
                        .await;
                }
                self.record(
                    item,
                    HealthResult::Missing,
                    Repair::None,
                    if exhausted {
                        "no replacement arrived after repeated requests; checking PAR2 repair"
                    } else {
                        "no replacement arrived in time; asking again"
                    },
                )
                .await?;
                next.state = HealthState::Repairing;
                next.next_check = Some(now);
                next.hidden_until = None;
            }
            _ => {}
        }
        // Rechecks wait until the file is visible again.
        self.db.set_health(item.id, &next, Recheck::None).await?;
        Ok(())
    }

    /// When the replacement the Arr accepted for hidden `item` has since failed, deletes
    /// the file in the Arr and searches, the fallback the request would have taken had the
    /// Arr found nothing. The same attempt, so it spends no budget. A fallback whose search
    /// may not have reached the Arr is finished first, and stays pending while the search
    /// limit holds it. An Arr call that fails for now is tried again at the next look.
    async fn search_again(
        &self,
        item: &Item,
        status: HealthStatus,
        arr: &Arr,
        owner: &arr::Owner,
        job: Option<JobId>,
        writing: &mut Writing,
    ) -> Result<Again, Error> {
        let Some(hidden_until) = status.hidden_until else {
            return Ok(Again::No);
        };
        let pending = self.db.pending_fallback(item.id, arr.id).await?;
        let defer = || self.playback_retry(item, status);
        if let Some(until) = defer() {
            return Ok(Again::Deferred(until));
        }
        if self.db.item_remap_pending(item.id).await? {
            return Ok(if pending.is_some() {
                Again::Pending
            } else {
                Again::No
            });
        }
        let job = job.map(|j| j.to_string());
        if let Some(attempt) = pending {
            let finished = self
                .finish_fallback(item, status, arr, owner, job.as_deref(), attempt, writing)
                .await?;
            return match finished {
                Fallback::Deferred(until) => Ok(Again::Deferred(until)),
                Fallback::Sent(attempt) => {
                    self.searched_again(item, status, arr, attempt).await?;
                    Ok(Again::Searched)
                }
                // Its delete needs room, so nothing was sent; the file waits (§7.1).
                Fallback::Capped(_) => {
                    tracing::info!(path = %item.path, arr = %arr.name, "replacement limit reached; not searching again");
                    Ok(Again::No)
                }
                Fallback::SearchLimited => {
                    tracing::info!(path = %item.path, arr = %arr.name, "search limit reached; searching again waits");
                    Ok(Again::Pending)
                }
                Fallback::Failed(error) => {
                    tracing::warn!(path = %item.path, arr = %arr.name, reason = %error, "could not search again after a failed replacement");
                    Ok(Again::retry(&error))
                }
            };
        }
        // The Arr's search may grab during the wait before hiding; its clock may drift.
        let wait_ms = i64::try_from(self.arr_wait.as_millis()).unwrap_or(i64::MAX);
        let since = hidden_until
            .saturating_sub(HIDDEN_WAIT_MS)
            .saturating_sub(wait_ms)
            .saturating_sub(GRAB_SLACK_MS);
        // Every read, the session's included, is done before anything is charged.
        let failed = arr::replacement_failed(&self.http, arr, job.as_deref(), owner, since);
        let failed = match self.released(writing, failed).await {
            Ok(Some(failed)) => failed,
            Ok(None) => return Ok(Again::No),
            Err(error) => {
                tracing::debug!(path = %item.path, arr = %arr.name, reason = %error, "could not tell whether the replacement failed");
                return Ok(Again::retry(&error));
            }
        };
        let (kind, ids) = owner.searches();
        // Deleting is destructive. It continues the attempt that hid the file, which
        // charged nothing when the Arr had queued that replacement by itself; media the
        // file covers that the attempt has not charged needs room first (§7.4), or the
        // user's unused grant.
        let requested = hidden_until.saturating_sub(HIDDEN_WAIT_MS);
        // The search limit is part of the same decision.
        let prior = self
            .db
            .hiding_replacement(item.id, arr.id, requested)
            .await?;
        let admission = self
            .db
            .admit_repair(item, arr.id, kind, ids, RepairStep::Fallback(prior), defer)
            .await?;
        // Both limits admitted it: the fallback starts before its first call, and stays
        // pending until its search reached the Arr. A delete that went through before the
        // search failed is then not mistaken for a new replacement.
        let attempt = match self
            .send_fallback(writing, &failed, admission, defer)
            .await?
        {
            Fallback::Sent(attempt) => attempt,
            Fallback::Deferred(until) => return Ok(Again::Deferred(until)),
            Fallback::Capped(_) => {
                tracing::info!(path = %item.path, arr = %arr.name, "replacement limit reached; not searching again");
                return Ok(Again::No);
            }
            Fallback::SearchLimited => {
                tracing::info!(path = %item.path, arr = %arr.name, "search limit reached; searching again waits");
                return Ok(Again::No);
            }
            Fallback::Failed(error) => {
                tracing::warn!(path = %item.path, arr = %arr.name, reason = %error, "could not search again after a failed replacement");
                return Ok(Again::retry(&error));
            }
        };
        tracing::info!(path = %item.path, arr = %arr.name, "replacement failed; deleted the file in the Arr and searching again");
        self.searched_again(item, status, arr, attempt).await?;
        Ok(Again::Searched)
    }

    /// Records that hidden `item` is searched again through `arr` as `attempt`, and
    /// restarts its wait.
    async fn searched_again(
        &self,
        item: &Item,
        status: HealthStatus,
        arr: &Arr,
        attempt: uuid::Uuid,
    ) -> Result<(), Error> {
        let now = now_ms();
        let message = format!("{}'s replacement failed; searching again", arr.name);
        let check = history_row(
            item,
            HealthResult::Missing,
            Repair::ReplacementRequested,
            &message,
        );
        let next = HealthStatus {
            next_check: Some(now + HOUR_MS),
            hidden_until: Some(now + HIDDEN_WAIT_MS),
            ..status
        };
        let finish = Finish {
            check: Some(&check),
            replaced: Some((attempt, now)),
            ..Finish::default()
        };
        // Rechecks wait until the file is visible again.
        self.finish(item, &next, Recheck::None, Recheck::None, finish)
            .await?;
        Ok(())
    }

    /// Finds the Arr instance and media that imported `item`.
    async fn owner(&self, item: &Item) -> Result<Lookup, Error> {
        // `/content/<category>/<job>/<file…>`; the Arr saw it under `<category>/<job>/<file…>`.
        let Some(dropped) = item.path.strip_prefix("/content") else {
            return Ok(Lookup::Unowned("not part of a download".to_owned()));
        };
        // A video handed off as a STRM was imported under `<stem>.strm` or `<name>.strm`.
        let mut dropped = vec![dropped.to_owned()];
        if media::is_video(&item.name) {
            if let Some((stem, _)) = dropped[0].rsplit_once('.') {
                dropped.push(format!("{stem}.strm"));
            }
            dropped.push(format!("{}.strm", dropped[0]));
        }
        let job_dir: String = item.path.split_inclusive('/').take(4).collect();
        let job_dir = job_dir.trim_end_matches('/');
        let stamped = self.db.job_at(job_dir).await?;
        // Files carried over from another install may know their download only from an Arr.
        let recorded_jobs = match stamped {
            Some(_) => Vec::new(),
            None => self.db.owner_jobs(item.id).await?,
        };
        let owners = self.db.item_owners(item.id).await?;
        let recorded: Vec<uuid::Uuid> = owners.iter().map(|(arr, _)| *arr).collect();
        let (mut instances, unrepairable): (Vec<Arr>, Vec<Arr>) = self
            .arr
            .borrow()
            .iter()
            .filter(|a| a.profile.repairs() || recorded.contains(&a.id))
            .cloned()
            .partition(|a| a.profile.repairs());
        // A recorded owner that cannot repair still owns it, so it is never unowned.
        let unrepairable = unrepairable.first().map(|a| {
            Lookup::Unrepairable(format!(
                "{} owns it but cannot be asked for a replacement",
                a.name
            ))
        });
        let dir_name = job_dir.rsplit('/').next().unwrap_or_default();
        // Instances whose webhook told us they own it go first.
        instances.sort_by_key(|a| !recorded.contains(&a.id));
        let (mut failures, mut transient) = (Vec::new(), true);
        for instance in instances {
            let job = stamped.clone().or_else(|| {
                let own = recorded_jobs.iter().find(|(i, _)| *i == instance.id);
                own.or_else(|| recorded_jobs.first())
                    .map(|&(_, job)| (job, dir_name.to_owned()))
            });
            let own = owners
                .iter()
                .find_map(|(arr, own)| (*arr == instance.id).then_some(own));
            let recorded_file = own.and_then(|own| own.file_id);
            let found = match &job {
                Some((job, _)) => {
                    let job_id = job.to_string();
                    arr::owner(&self.http, &instance, &job_id, &dropped, recorded_file).await
                }
                None => Ok(None),
            };
            // Without the download in its history, the file we recorded names the media. An Arr
            // with a new or restored database numbers its files anew: a repair by the id alone
            // would delete another file.
            let found = match (found, own, recorded_file) {
                (Ok(None), Some(own), Some(file)) => {
                    let named = arr::owner_of_file(&self.http, &instance, file).await;
                    named.map(|owner| owner.filter(|owner| owner.is_at(&own.path)))
                }
                (found, ..) => found,
            };
            match found {
                Ok(Some(owner)) => {
                    let (job, job_name) = job.unzip();
                    return Ok(Lookup::Found {
                        arr: instance,
                        owner: Box::new(owner),
                        job,
                        job_name: job_name.unwrap_or_else(|| dir_name.to_owned()),
                    });
                }
                // We recorded it as a file of this Arr, so it is not unowned.
                Ok(None) if own.is_some() => {
                    transient = false;
                    failures.push(format!(
                        "{}: it lists no file with this one's id and path",
                        instance.name
                    ));
                }
                Ok(None) => {}
                Err(error) => {
                    transient &= error.is_transient();
                    failures.push(format!("{}: {error}", instance.name));
                }
            }
        }
        if !failures.is_empty() {
            return Ok(Lookup::Failed {
                message: failures.join("; "),
                transient,
            });
        }
        if let Some(unrepairable) = unrepairable {
            return Ok(unrepairable);
        }
        if let Some(result) = self.category_fallback(item) {
            return Ok(result);
        }
        if self.arr.borrow().is_empty() {
            return Ok(Lookup::Unowned(
                "no Arr instance is configured to replace it".to_owned(),
            ));
        }
        if stamped.is_none() && recorded_jobs.is_empty() {
            // The owner backfill may still adopt it.
            let backfilled = self.db.config().await?;
            if !backfilled.iter().any(|(k, _)| k == BACKFILLED_KEY) {
                return Ok(Lookup::Failed {
                    message: "waiting for the Arrs to report which files they imported".to_owned(),
                    transient: true,
                });
            }
            return Ok(Lookup::Unowned(
                "the download it came from is unknown".to_owned(),
            ));
        }
        Ok(Lookup::Unowned(
            "no Arr instance imported this file".to_owned(),
        ))
    }

    /// Protect a download before its webhook or when the library is not mounted.
    /// This fallback never records an import.
    fn category_fallback(&self, item: &Item) -> Option<Lookup> {
        let folder = item.path.strip_prefix("/content/")?.split_once('/')?.0;
        let mut failure = None;
        for arr in self.arr.borrow().iter().filter(|a| a.profile.link_only()) {
            match (self.category_owner)(arr, folder) {
                CategoryMatch::Owned => {
                    return Some(Lookup::Unrepairable(format!(
                        "{} uses this category but cannot be asked for a replacement",
                        arr.name
                    )));
                }
                CategoryMatch::Other => {}
                CategoryMatch::Pending => {
                    failure.get_or_insert_with(|| Lookup::Failed {
                        message: format!("waiting to check {} category ownership", arr.name),
                        transient: true,
                    });
                }
                CategoryMatch::Failed(reason) => {
                    failure = Some(Lookup::Failed {
                        message: format!("{} discovery failed: {reason}", arr.name),
                        transient: false,
                    });
                }
            }
        }
        failure
    }

    /// Remembers the release so the queue refuses it if the Arr grabs it again.
    async fn reject(&self, item: &Item, job_name: &str) -> Result<(), Error> {
        let ids: Vec<String> = match self.meta(item).await? {
            Some((_, FileMeta::Nzb(f))) => f
                .segments
                .items
                .into_iter()
                .take(REJECT_IDS)
                .map(|s| s.id)
                .collect(),
            Some((_, meta @ (FileMeta::Multipart(_) | FileMeta::Sliced(_)))) => {
                // Each volume's first article, which the queue compares.
                let parts = meta.file_parts();
                let firsts = parts.iter().filter_map(|p| p.segments.items.first());
                let rest = parts.iter().flat_map(|p| &p.segments.items);
                firsts
                    .chain(rest)
                    .take(REJECT_IDS)
                    .map(|s| s.id.clone())
                    .collect()
            }
            Some((_, FileMeta::Archive(f))) => f
                .parts
                .iter()
                .flat_map(|p| &p.segments.items)
                .take(REJECT_IDS)
                .map(|s| s.id.clone())
                .collect(),
            None => Vec::new(),
        };
        let ids: Vec<&str> = ids
            .iter()
            .map(String::as_str)
            .filter(|id| !id.is_empty())
            .collect();
        let now = now_ms();
        self.db
            .reject_release(job_name, &ids, now, now + REJECT_FOR_MS)
            .await?;
        Ok(())
    }

    /// The NZB and generation that omitted placeholders in `meta` read from; `None` when
    /// the item's metadata or NZB was replaced while reading.
    async fn omitted_source(
        &self,
        item: &Item,
        metadata: BlobId,
        meta: &FileMeta,
    ) -> Result<Option<Option<(BlobId, i64)>>, Error> {
        if !self.db.may_have_repairs() || !meta.has_placeholders() {
            return Ok(Some(None));
        }
        let Some(nzb) = item.nzb_blob else {
            return Ok(Some(None));
        };
        let Some((generation, raw)) = self.db.repair_metadata(item.id, metadata, nzb).await? else {
            return Ok(None);
        };
        if blob::decode_meta(&raw)? != *meta {
            return Ok(None);
        }
        Ok(Some(Some((nzb, generation))))
    }

    /// Like [`Self::meta`], with the blob generation its bytes were read at.
    async fn meta_generation(&self, item: &Item) -> Result<Option<(BlobId, i64, FileMeta)>, Error> {
        let Some(id) = item.meta_blob else {
            return Ok(None);
        };
        let Some((generation, bytes)) = self.db.blob_with_generation(id).await? else {
            return Ok(None);
        };
        Ok(Some((id, generation, blob::decode_meta(&bytes)?)))
    }

    async fn meta(&self, item: &Item) -> Result<Option<(BlobId, FileMeta)>, Error> {
        let Some(id) = item.meta_blob else {
            return Ok(None);
        };
        // `None` when deleted between the query and the read.
        let Some(bytes) = self.db.blob(id).await? else {
            return Ok(None);
        };
        Ok(Some((id, blob::decode_meta(&bytes)?)))
    }

    async fn record(
        &self,
        item: &Item,
        result: HealthResult,
        repair: Repair,
        message: &str,
    ) -> Result<(), Error> {
        match (result, repair) {
            (_, Repair::ActionNeeded) => self.notify(HealthEvent::Failed {
                file: Box::new(item.clone()),
                reason: message.to_owned(),
            }),
            (_, Repair::Replaced) => self.notify(HealthEvent::Repaired {
                file: Box::new(item.clone()),
            }),
            _ => {}
        }
        let check = history_row(item, result, repair, message);
        Ok(self.db.record_health_check(&check).await?)
    }
}

/// The history row of a health result for `item`, now.
fn history_row(item: &Item, result: HealthResult, repair: Repair, message: &str) -> HealthCheck {
    HealthCheck {
        created_at: now_ms(),
        item_id: item.id,
        path: item.path.clone(),
        result,
        repair,
        message: (!message.is_empty()).then(|| message.to_owned()),
    }
}

/// What container evidence decided, to write with the file's state.
#[derive(Default)]
struct Decided {
    check: Option<HealthCheck>,
    verdict: Option<HealthResult>,
    structural: Option<Structural>,
}

/// How [`Health::end_grab_wait`] ended.
enum GrabWait {
    /// The waiting attempt is linked to the file of the download the Arr names.
    Linked(uuid::Uuid),
    /// No attempt waits, or the Arr does not name the download.
    Unknown,
    /// The Arr's history could not be read; the attempt still waits.
    Unread(arr::Error),
}

impl GrabWait {
    /// The attempt the wait linked, if it did.
    const fn linked(&self) -> Option<uuid::Uuid> {
        match self {
            Self::Linked(attempt) => Some(*attempt),
            Self::Unknown | Self::Unread(_) => None,
        }
    }
}

/// What a repair does after its reads: ask the Arr as planned, or wait for the
/// replacement it already has.
enum Next {
    /// The Arr has no replacement queued for the accepted wait; the hidden look goes on.
    Resume,
    Ask(arr::Plan),
    Underway(arr::Underway),
}

/// How a repair's calls after its admission ended.
enum Asked {
    /// Playback started again before the next call; try later.
    Deferred(i64),
    /// The Arr's own search grabbed or queued a replacement.
    Grabbed(arr::Grabbed),
    /// The file was deleted in the Arr and searched, as this attempt.
    Deleted(uuid::Uuid),
    /// A failed write or a limit stopped the repair before its delete.
    Stopped,
}

/// What [`Health::search_again`] did for a hidden file.
enum Again {
    /// Playback started again before the next call; try later.
    Deferred(i64),
    /// It searched again, and wrote the file's state.
    Searched,
    /// It could not tell or could not finish, and looks again in an hour: the Arr was
    /// unavailable for one of its calls, or a fallback that started waits for the search
    /// limit or for the file to close. The file's wait running out does not end the
    /// repair meanwhile: the replacement may have failed, or the fallback's delete may
    /// have gone through.
    Pending,
    /// Nothing to do.
    No,
}

impl Again {
    /// After a failed Arr call: pending while a retry can help.
    fn retry(error: &arr::Error) -> Self {
        if error.is_transient() {
            Self::Pending
        } else {
            Self::No
        }
    }
}

/// How [`Health::finish_fallback`] ended.
enum Fallback {
    /// Playback started again before the next call; try later.
    Deferred(i64),
    /// The search reached the Arr, or the Arr already searches; as this attempt.
    Sent(uuid::Uuid),
    /// Its delete needed room past the replacement limit; allowed from this time on.
    Capped(i64),
    SearchLimited,
    Failed(arr::Error),
}

/// Why a repair stopped at the per-media replacement limit; `until` is when the next
/// automatic attempt is allowed (Unix ms).
fn capped(until: i64) -> String {
    let days = REPLACEMENT_WINDOW_MS / DAY_MS;
    let when = jiff::Timestamp::from_millisecond(until).map_or_else(
        |_| until.to_string(),
        |t| t.strftime("%Y-%m-%d %H:%M UTC").to_string(),
    );
    format!(
        "{REPLACEMENT_LIMIT} automatic replacements in {days} days; the next automatic one \
         is allowed after {when}. Try another replacement allows one more now"
    )
}

/// Adds the outcome of `successor`'s health check to the history of each file it replaced
/// that has none yet. `result` is `Missing` or `Damaged` once its damage is confirmed.
async fn report_replacement(db: &Db, successor: &Item, result: HealthResult) -> Result<(), Error> {
    let message = |result| replacement_message(&successor.path, result);
    db.report_replacement(successor.id, result, message, now_ms())
        .await?;
    Ok(())
}

/// The history message of replacement `path`'s check outcome `result`. The verdict comes
/// before the path, so a row cut to its width still shows it. Rows written before this
/// order keep their old text.
fn replacement_message(path: &str, result: HealthResult) -> String {
    let outcome = match result {
        HealthResult::Healthy => "passed its sampled health check",
        HealthResult::Degraded => "passed its sampled health check with playable damage",
        _ => "failed its health check",
    };
    format!("Replacement {outcome}: {path}")
}

/// Conclusive check result `result`, to keep and report with the step's write.
fn check_verdict(result: HealthResult) -> CheckVerdict {
    CheckVerdict {
        result,
        message: replacement_message,
    }
}

/// Links `successor`, which Arr `instance` imported from `download` for media `ids` of
/// `kind`, to the files recent automatic replacements of that media removed, and reports
/// its first conclusive health check if one already ran. `deleted` are the library files
/// the Arr removed for it: an album or book keeps several files under one media id, so only
/// the attempt whose file is among them is linked (#361). Safe to repeat: a retried
/// delivery finishes a report an earlier one did not.
pub async fn replacement_imported(
    db: &Db,
    instance: uuid::Uuid,
    kind: &str,
    ids: &[i64],
    deleted: &[&str],
    successor: ItemId,
    download: &str,
) -> Result<(), Error> {
    let Some(item) = db.item(successor).await? else {
        return Ok(());
    };
    // The file's own creation time, not this delivery's: a webhook delivered again later
    // must not link attempts that started after the file arrived.
    db.link_replacement(
        instance,
        kind,
        ids,
        deleted,
        successor,
        item.created_at,
        download,
    )
    .await?;
    // Read after the link commits: a check that ran before it found nothing to report to.
    // The kept result is the check's own, never a state the user caused, and each outcome
    // is claimed once, so both may report.
    match db.replacement_result(successor).await? {
        Some(result) => report_replacement(db, &item, result).await,
        None => Ok(()),
    }
}

/// Whether a good file should be analyzed: metadata is missing and no attempt is
/// pending or found a lasting answer, or the last analysis is as old again as the file
/// has been posted (at least an hour, at most 90 days), like its checks; otherwise
/// re-analysis is a user action.
fn wants_analysis(probe: &MediaProbe, posted: i64, now: i64) -> bool {
    if probe.requested_at.is_some()
        || matches!(
            probe.outcome,
            Some(ProbeOutcome::NoStreams | ProbeOutcome::Unsupported)
        )
    {
        return false;
    }
    if probe.info.is_none() {
        return true;
    }
    // `None` predates the record and is old enough.
    let age = (now - posted).clamp(HOUR_MS, CADENCE_CAP_MS);
    now >= probe.info_at.unwrap_or(0) + age
}

/// When a good file is next checked: after as long again as it has been posted (Unix ms),
/// at least an hour and at most 90 days, ±10 %.
fn cadence(posted: i64, now: i64) -> i64 {
    let age = (now - posted).clamp(HOUR_MS, CADENCE_CAP_MS);
    let jitter = check::random_below((age / 5).cast_unsigned()).cast_signed() - age / 10;
    now + age + jitter
}

fn broken(defect: &Defect) -> String {
    format!(
        "the container is broken: the box at byte {} claims {} bytes",
        defect.offset, defect.size
    )
}

/// Why an import's check of a file cannot count as its first health check.
#[derive(Debug)]
pub enum Unverified {
    /// Confirmed missing or corrupt articles; what was found.
    Damaged(String),
    /// A provider failed, so the check proved nothing.
    Inconclusive(infinidysk_nntp::Error),
}

/// The first health check of file `name`, run by its import right after every article
/// answered STAT (a 100 % sample): the routine check's BODY reads and container walk,
/// through the import's `articles`. `posted` is when it was posted (Unix ms), and
/// `analyze` asks for a media analysis of a good file. `None` for files health never
/// checks.
pub async fn first_check(
    articles: &dyn Articles,
    meta: &FileMeta,
    name: &str,
    posted: Option<i64>,
    analyze: bool,
) -> Result<Option<FirstCheck>, Unverified> {
    if !media::is_checkable(name) {
        return Ok(None);
    }
    let opts = check::Options {
        percent: 100,
        tolerant: false,
        concurrency: CONCURRENCY_IDLE,
        proven: true,
    };
    let (outcome, _, head) = check::run(articles, &mut meta.clone(), name, &opts).await;
    match outcome {
        Outcome::Healthy => {}
        Outcome::Degraded(message) | Outcome::Missing(message) => {
            return Err(Unverified::Damaged(message));
        }
        Outcome::Inconclusive(error) => return Err(Unverified::Inconclusive(error)),
    }
    let found = structure::walk(articles, meta, name, head).await;
    let now = now_ms();
    let verdict = structure::judge(
        None,
        &found,
        structure::source(meta),
        now,
        SUSPECT_RECHECK_MS,
    );
    let mut status = HealthStatus {
        last_check: Some(now),
        ..HealthStatus::default()
    };
    Ok(Some(if let Verdict::First(defect) = verdict {
        let message = broken(&defect);
        tracing::warn!(file = %name, reason = %message, "imported file has a broken container; re-checking in 15 minutes");
        status.state = HealthState::Suspect;
        status.next_check = Some(defect.seen_at + SUSPECT_RECHECK_MS);
        FirstCheck {
            status,
            result: HealthResult::Damaged,
            message: Some(format!("{message}; re-checking in 15 minutes")),
            defect: Some(defect),
            analyze: false,
        }
    } else {
        status.state = HealthState::Healthy;
        status.next_check = Some(cadence(posted.unwrap_or(now), now));
        FirstCheck {
            status,
            result: HealthResult::Healthy,
            message: None,
            defect: None,
            analyze: analyze && media::is_analyzable(name),
        }
    }))
}

#[cfg(test)]
mod tests {
    use infinidysk_core::ItemKind;

    use super::*;

    // Compile-time guard: borrowed iterators in `stream::iter` once made this future `!Send`.
    #[allow(dead_code, reason = "only needs to type-check")]
    fn run_is_spawnable(health: Arc<Health>) {
        tokio::spawn(async move { health.run().await });
    }

    #[test]
    fn analysis_reruns_once_its_result_is_as_old_as_the_file() {
        let now = 1_800_000_000_000;
        let analyzed = MediaProbe {
            outcome: Some(ProbeOutcome::Discovered),
            info: Some("{}".to_owned()),
            info_at: Some(now - 2 * HOUR_MS),
            ..MediaProbe::default()
        };
        // Posted an hour ago, the analysis is two hours old: re-run after an hour.
        assert!(wants_analysis(&analyzed, now - HOUR_MS, now));
        // Posted ten days ago, it is re-run after ten days, not two hours.
        assert!(!wants_analysis(&analyzed, now - 10 * DAY_MS, now));
        // A pending request or a lasting answer keeps its place; no metadata runs now.
        assert!(!wants_analysis(
            &MediaProbe {
                requested_at: Some(now),
                ..analyzed
            },
            now - 10 * DAY_MS,
            now
        ));
        assert!(!wants_analysis(
            &MediaProbe {
                outcome: Some(ProbeOutcome::NoStreams),
                info: None,
                ..MediaProbe::default()
            },
            now - 10 * DAY_MS,
            now
        ));
        assert!(wants_analysis(&MediaProbe::default(), now - DAY_MS, now));
    }

    #[tokio::test]
    async fn deleted_items_leave_no_health_bookkeeping() {
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let kept = Item::child(&content, "kept.mkv", ItemKind::NzbFile).unwrap();
        let gone = Item::child(&content, "gone.mkv", ItemKind::NzbFile).unwrap();
        db.insert(&[kept.clone(), gone.clone()], &[]).await.unwrap();
        db.delete_item(gone.id).await.unwrap();
        let (_arr, arr) = watch::channel(Vec::new());
        let (_settings, settings) = watch::channel(Settings::default());
        let health = Health::new(db, Arc::new(Client::new([])), arr, settings).unwrap();
        for id in [kept.id, gone.id] {
            health.inconclusive.lock().unwrap().insert(id, 1);
        }

        health.forget_deleted().await;

        let inconclusive: Vec<ItemId> = health
            .inconclusive
            .lock()
            .unwrap()
            .keys()
            .copied()
            .collect();
        assert_eq!(inconclusive, [kept.id]);
        assert!(!health.request_analysis(gone.id).await.unwrap());
        assert!(health.request_analysis(kept.id).await.unwrap());
    }

    #[test]
    fn cadence_follows_age_within_jitter() {
        let now = 400 * DAY_MS;
        let next = cadence(now - 10 * DAY_MS, now) - now;
        assert!((9 * DAY_MS..=11 * DAY_MS).contains(&next));
        assert!(cadence(0, now) - now <= CADENCE_CAP_MS * 11 / 10);
        assert!(cadence(now, now) - now >= HOUR_MS * 9 / 10);
    }

    #[tokio::test]
    async fn concurrent_playback_reports_merge_only_on_the_same_layout() {
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let mut item = Item::child(&content, "a.mkv", ItemKind::NzbFile).unwrap();
        let blob_id = BlobId::new();
        item.meta_blob = Some(blob_id);
        let segment = infinidysk_core::Segment {
            id: "a@loopback".into(),
            size: 1,
            fallbacks: Vec::new(),
        };
        let meta = FileMeta::Nzb(infinidysk_core::NzbFile {
            segments: infinidysk_core::Segments {
                items: vec![segment; 3],
                sizes_trusted: true,
                missing: Vec::new(),
                corrupt: Vec::new(),
            },
            proof: None,
        });
        let encoded = blob::encode_meta(&meta).unwrap();
        db.insert(std::slice::from_ref(&item), &[(blob_id, &encoded)])
            .await
            .unwrap();
        let (_arr, arr) = watch::channel(Vec::new());
        let (_settings, settings) = watch::channel(Settings::default());
        let health = Health::new(db.clone(), Arc::new(Client::new([])), arr, settings).unwrap();

        let report_read = health.meta_generation(&item).await.unwrap();
        // Both reports read the same version. One commits before the other.
        health.report(item.id, &[0], &[]).await.unwrap();
        health
            .save_holes(&item, report_read, &[1], &[2])
            .await
            .unwrap();

        let (_, _, FileMeta::Nzb(saved)) = health.meta_generation(&item).await.unwrap().unwrap()
        else {
            panic!("plain file")
        };
        assert_eq!(saved.segments.missing, [0, 1]);
        assert_eq!(saved.segments.corrupt, [2]);

        let old = health.meta_generation(&item).await.unwrap();
        let FileMeta::Nzb(mut replacement) = meta else {
            panic!("plain file")
        };
        replacement.segments.items[1].id = "different@loopback".into();
        let bytes = blob::encode_meta(&FileMeta::Nzb(replacement)).unwrap();
        db.update_blob(blob_id, &bytes).await.unwrap();
        let (_, mut status) = db.health(item.id).await.unwrap().unwrap();
        status.state = HealthState::Healthy;
        db.set_health(item.id, &status, Recheck::Playback)
            .await
            .unwrap();
        health.save_holes(&item, old, &[2], &[]).await.unwrap();
        assert_eq!(db.blob(blob_id).await.unwrap().unwrap(), bytes);
        let (_, pending) = db.health(item.id).await.unwrap().unwrap();
        assert_eq!(pending.state, HealthState::Healthy);
        assert_eq!(pending.suspect_since, None);
        assert_eq!(pending.recheck, Recheck::Playback);
    }
}
