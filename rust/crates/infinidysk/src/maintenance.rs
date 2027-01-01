//! Maintenance jobs (`infinidysk-lab:docs/maintenance-policy.md`): each runs by hand, as a dry
//! run, or once per daily window; one runs at a time.

use std::collections::hash_map::Entry;
use std::collections::{HashMap, HashSet};
use std::fs;
use std::io;
use std::os::unix::fs::MetadataExt as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use axum::Json;
use axum::extract::{Path as UrlPath, Query, State};
use axum::http::StatusCode;
use infinidysk_arr::Arr;
use infinidysk_arr::library::{self as arr_library, Media, MediaFile};
use infinidysk_core::{ItemId, format_decimal_bytes};
use infinidysk_db::metrics::Metrics as Store;
use infinidysk_db::{BUSY_TIMEOUT, Db, SqliteStats, UnreadMember, UnreadRoot, now_ms};
use infinidysk_queue::Queue;
use infinidysk_vfs::Vfs;
use jiff::Timestamp;
use jiff::civil::Date;
use jiff::tz::TimeZone;
use percent_encoding::percent_decode_str;
use serde::{Deserialize, Serialize};
use tokio::sync::RwLock;
use tokio_util::sync::CancellationToken;
use tracing::{Instrument as _, info, info_span, warn};
use utoipa::{IntoParams, ToSchema};
use uuid::Uuid;

use crate::admin::{Admin, ApiError, Fail};
use crate::arr::Discovery;
use crate::config::{ConfigStore, LibraryDir, MaintenanceJob, Settings};
use crate::handoff::{self, MAX_STRM_BYTES};
use crate::library::{self, Library};
use crate::metrics::unread::{Activity, DAY_MS, Ready};

mod recovery;

const RUNS_KEY: &str = "maintenance.runs";
const WINDOW_KEY: &str = "maintenance.window";
const RUNS_KEPT: usize = 20;
const TICK: Duration = Duration::from_secs(30);
/// Fewer distinct pointers than this means the library folders are probably wrong.
const MIN_POINTERS: usize = 5;
/// A run that finds more than this share of the files it checked newly unlinked waits for
/// review.
const HOLD_PERCENT: u64 = 90;
/// A file goes only once two runs at least this far apart saw it unlinked. Under a day, so a
/// daily window that starts its run a little earlier still removes it the next day.
const UNLINKED_GRACE_MS: i64 = 20 * 60 * 60 * 1000;
/// A file no run saw unlinked for this long starts over: an old sighting says little now.
const UNLINKED_EXPIRE_MS: i64 = 30 * 24 * 60 * 60 * 1000;
/// A run that finds more newly unlinked files than this share of the files the last run kept
/// waits for review, when they are more than [`SHRINK_MIN_FILES`]: part of the library is
/// probably out of view.
const SHRINK_PERCENT: u64 = 10;
const SHRINK_MIN_FILES: u64 = 20;
/// What the last remove unlinked files run that finished saw, to compare the next one with.
const UNLINKED_BASELINE_KEY: &str = "maintenance.unlinked_baseline";
/// A remove dead links run that finds more than this share of the links dead waits for
/// review.
const DEAD_HOLD_PERCENT: u64 = 5;
/// Journal of Arr record removals started but not confirmed, replayed after a restart.
const DEAD_LINKS_KEY: &str = "maintenance.dead_links";
/// Config key set while remove dead links holds every dead link it finds for review.
/// An import from 1.x that skips files sets it with its done state, and migration 0027
/// sets it on installs whose import skipped files or never finished bringing them back:
/// library links to those files look dead, and removing them would delete the Arr's
/// records and search for the media again.
pub(crate) const DEAD_LINKS_REVIEW_KEY: &str = "maintenance.dead_links_review";
const DEAD_LINKS_REVIEW: &str = "Some may point at files the import from 1.x skipped, so nothing \\
                                 is removed until you review the list.";

/// One Arr record removal journaled after its link was removed but before the Arr ran
/// it, so a crash in between cannot leave the media in the Arr's Missing list without a
/// search.
#[derive(Clone, Serialize, Deserialize)]
struct DeadLinkNotice {
    arr: Uuid,
    file: MediaFile,
    ids: Vec<i64>,
}
const PAGE_MAX: usize = 1000;
const NO_LIBRARY: &str = "Set your library folders under Imports first.";
/// Downloads one remove unread downloads run removes at most; the next run goes on.
const UNREAD_LIMIT: usize = 100;
const UNREAD_UNSAVED: &str = "read times could not be saved, so recent playback is unknown; \
                              the job runs once they are saved again";
const UNREAD_SCOPE_CHANGED: &str = "settings were saved or the categories the Arrs use \
                                    changed during the run, so it stopped; run it again";
const UNREAD_UNSCHEDULED: &str = "it was taken off the schedule as the window started it, so it \
                                  removed nothing";
const UNREAD_OWNERS: &str = "not every enabled Arr was checked since its settings changed, or \
                             a check is still running, so the categories they use are unknown; \
                             run it again once the Arrs page shows them checked";
const MB: u64 = 1_000_000;
/// The window compacts a database once this share of it is unused, and at least
/// [`COMPACT_MIN_FREE_BYTES`].
const COMPACT_MIN_FREE_PERCENT: u64 = 25;
const COMPACT_MIN_FREE_BYTES: u64 = 100 * MB;
const IMPORTING: &str = "Imports are running; compacting waits until they finish.";
/// How long compacting waits for background work to pause before it skips.
const PAUSE_WAIT: Duration = Duration::from_mins(2);

/// Config key set once remove dead links was scheduled; turning it off afterwards sticks.
const DEAD_LINKS_SCHEDULED_KEY: &str = "maintenance.dead_links_scheduled";
/// Schedules remove dead links once on installs that saved their own job list before
/// it existed; new installs have it by default.
pub async fn schedule_dead_links(db: &Db, store: &mut ConfigStore) {
    match db.config().await {
        Ok(stored) if stored.iter().any(|(k, _)| k == DEAD_LINKS_SCHEDULED_KEY) => return,
        Ok(_) => {}
        Err(error) => {
            warn!(reason = %error, "could not read the maintenance schedule");
            return;
        }
    }
    let mut next = store.settings().clone();
    if !next
        .maintenance
        .scheduled
        .contains(&MaintenanceJob::RemoveDeadLinks)
    {
        next.maintenance
            .scheduled
            .push(MaintenanceJob::RemoveDeadLinks);
        match store.save(next).await {
            Ok(()) => info!("scheduled removing dead library links in the maintenance window"),
            Err(error @ crate::config::Error::Locked(_)) => {
                info!(reason = %error, "kept the configured maintenance schedule");
            }
            Err(error) => {
                warn!(reason = %error, "could not schedule removing dead library links");
                return;
            }
        }
    }
    if let Err(error) = db
        .write_config(&[(DEAD_LINKS_SCHEDULED_KEY, "true")], &[])
        .await
    {
        warn!(reason = %error, "could not record the maintenance schedule change");
    }
}

pub struct Parts {
    pub db: Db,
    pub repairs: Arc<crate::repair::Repairs>,
    pub client: Arc<infinidysk_nntp::Client>,
    pub health: Arc<infinidysk_health::Health>,
    pub vfs: Arc<Vfs>,
    pub handoff: Arc<handoff::Writer>,
    pub config: Arc<RwLock<ConfigStore>>,
    pub library: Arc<Library>,
    pub discovery: Arc<Discovery>,
    pub queue: Arc<Queue>,
    pub metrics: Arc<crate::metrics::Metrics>,
    /// The FUSE mount folder; never walked as a library folder.
    pub mount_dir: String,
    pub live: Arc<Tracker>,
    pub backups: Arc<crate::backup::Backups>,
}

pub struct Maintenance {
    parts: Parts,
    state: Mutex<MaintenanceState>,
}

#[derive(Default)]
struct MaintenanceState {
    /// Stops the running job; set while one runs.
    cancel: Option<CancellationToken>,
    /// The latest run of each job.
    reports: HashMap<MaintenanceJob, MaintenanceReport>,
    /// Newest first.
    runs: Vec<MaintenanceRun>,
}

/// The running job, for the live view.
#[derive(Default)]
pub struct Tracker(Mutex<TrackedJob>);

#[derive(Default)]
struct TrackedJob {
    running: Option<LiveMaintenance>,
    generation: u64,
}

impl Tracker {
    #[must_use]
    pub fn get(&self) -> Option<LiveMaintenance> {
        self.lock().running.clone()
    }

    pub(crate) fn sample(&self, previous: &mut u64) -> (Option<LiveMaintenance>, bool) {
        let job = self.lock();
        let started = std::mem::replace(previous, job.generation) != job.generation;
        (job.running.clone(), started)
    }

    fn start(&self, run: &Order) {
        let mut job = self.lock();
        job.generation = job.generation.wrapping_add(1);
        job.running = Some(LiveMaintenance {
            job: run.job,
            dry_run: run.dry_run,
            trigger: run.trigger,
            step: "Starting",
            done: 0,
            total: None,
            started_ms: now_ms(),
        });
    }

    fn lock(&self) -> MutexGuard<'_, TrackedJob> {
        self.0.lock().unwrap_or_else(PoisonError::into_inner)
    }

    pub(crate) fn step(&self, step: &'static str, total: Option<u64>) {
        if let Some(live) = self.lock().running.as_mut() {
            live.step = step;
            live.done = 0;
            live.total = total;
        }
    }

    pub(crate) fn done(&self, done: u64) {
        if let Some(live) = self.lock().running.as_mut() {
            live.done = done;
        }
    }
}

/// A maintenance job running now.
#[derive(Clone, Debug, Serialize, ToSchema)]
pub struct LiveMaintenance {
    job: MaintenanceJob,
    dry_run: bool,
    trigger: RunTrigger,
    /// What it is doing, for people.
    step: &'static str,
    done: u64,
    /// Absent while the amount of work is unknown.
    total: Option<u64>,
    /// Unix milliseconds.
    started_ms: i64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunTrigger {
    /// Started from the UI or API.
    Manual,
    /// Started by the daily window.
    Window,
    /// Removes the files of a reviewed report.
    Review,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, ToSchema)]
#[serde(rename_all = "snake_case")]
pub enum RunOutcome {
    Finished,
    /// Found more than the job removes on its own; confirm the report to go on.
    Held,
    /// A safety check failed; `reason` says which.
    Stopped,
    Cancelled,
    /// The window ended; the next window runs it again.
    Interrupted,
}

/// The latest run of a job.
#[derive(Clone, Serialize, ToSchema)]
pub struct MaintenanceReport {
    job: MaintenanceJob,
    dry_run: bool,
    trigger: RunTrigger,
    /// When the run started, Unix milliseconds; confirming names the report by it.
    at_ms: i64,
    finished_ms: i64,
    outcome: RunOutcome,
    /// Why the run stopped, or why a held run waits for review.
    reason: Option<String>,
    /// Problems a real run would stop on.
    warnings: Vec<String>,
    /// Files outside the download history when the run started; for dead links, the
    /// library links and STRM files read.
    checked: u64,
    /// Files no library pointer leads to; for dead links, links whose download is gone.
    unlinked: u64,
    unlinked_bytes: u64,
    /// Unlinked files no earlier run saw unlinked.
    newly_unlinked: u64,
    /// Unlinked files left for a later run because no run saw them unlinked at least 20
    /// hours earlier; each file's `removable_ms` says when it can go.
    deferred: u64,
    removed: u64,
    removed_bytes: u64,
    /// Left for the next run: open by a reader, or for dead links, the Arr searched the
    /// media too often lately.
    skipped_open: u64,
    folders_removed: u64,
    /// Compact database: each database it looked at, in order.
    databases: Vec<DatabaseCompaction>,
    /// Back up database: the copy it wrote.
    backup: Option<crate::backup::BackupReport>,
    /// Fetch recovery data: local inventory and progress under the run budget.
    recovery: Option<recovery::RecoveryReport>,
    #[serde(skip)]
    files: Vec<MaintenanceFile>,
}

impl MaintenanceReport {
    /// Copies report metadata without cloning the file list.
    fn header(&self) -> Self {
        Self {
            job: self.job,
            dry_run: self.dry_run,
            trigger: self.trigger,
            at_ms: self.at_ms,
            finished_ms: self.finished_ms,
            outcome: self.outcome,
            reason: self.reason.clone(),
            warnings: self.warnings.clone(),
            checked: self.checked,
            unlinked: self.unlinked,
            unlinked_bytes: self.unlinked_bytes,
            newly_unlinked: self.newly_unlinked,
            deferred: self.deferred,
            removed: self.removed,
            removed_bytes: self.removed_bytes,
            skipped_open: self.skipped_open,
            folders_removed: self.folders_removed,
            databases: self.databases.clone(),
            backup: self.backup.clone(),
            recovery: self.recovery.clone(),
            files: Vec::new(),
        }
    }

    /// Whether [`post_confirm`] can start a review run from this report.
    const fn reviewable(&self) -> bool {
        !matches!(self.job, MaintenanceJob::FetchRecoveryData)
            && (matches!(self.outcome, RunOutcome::Held)
                || (self.dry_run && matches!(self.outcome, RunOutcome::Finished)))
    }

    /// Releases duplicate filesystem `exact` paths once a report can no longer be confirmed,
    /// keeping the display list intact for the UI.
    fn compact(&mut self) {
        if !self.reviewable() {
            for file in &mut self.files {
                file.exact = PathBuf::new();
            }
        }
        self.files.shrink_to_fit();
    }
}

#[derive(Clone, Serialize, ToSchema)]
pub struct DatabaseCompaction {
    /// `library` or `metrics`.
    name: &'static str,
    size_bytes_before: u64,
    free_bytes_before: u64,
    /// Absent when it was skipped.
    size_bytes_after: Option<u64>,
    /// How long writes waited on it.
    duration_ms: Option<u64>,
    skipped_reason: Option<String>,
}

#[derive(Clone, Serialize, ToSchema)]
pub struct MaintenanceFile {
    /// The download's item; for dead links, the missing item the link names.
    id: Uuid,
    path: String,
    /// `path` as the filesystem has it; `path` may have replaced bytes that are not
    /// UTF-8. Review runs match on this.
    #[serde(skip)]
    exact: PathBuf,
    size_bytes: u64,
    /// Unix milliseconds.
    created_ms: i64,
    removed: bool,
    /// Unlinked files: from when a run can remove it, Unix milliseconds; absent until a
    /// real run sees it unlinked.
    removable_ms: Option<i64>,
    /// Dead links: the Arrs that list the link as a library file.
    arrs: Vec<String>,
    /// Dead links: what searching the media again needs, per Arr that lists the link.
    #[serde(skip)]
    owners: Vec<DeadLinkOwner>,
}

/// A dead link's Arr library file: enough to have the Arr search the media again without
/// dropping the record and the link it feeds.
#[derive(Clone)]
struct DeadLinkOwner {
    arr: Uuid,
    media: Media,
    file: i64,
}

impl DeadLinkOwner {
    /// What `Db::reserve_searches` names the media kind.
    fn kind(&self) -> &'static str {
        match self.media {
            Media::Series(_) => "episode",
            Media::Movie(_) => "movie",
        }
    }
}

/// One finished run, kept for the run history.
#[derive(Clone, Serialize, Deserialize, ToSchema)]
pub struct MaintenanceRun {
    job: MaintenanceJob,
    dry_run: bool,
    trigger: RunTrigger,
    started_ms: i64,
    finished_ms: i64,
    pub(crate) outcome: RunOutcome,
    pub(crate) reason: Option<String>,
    /// Files removed, or for dry runs and held runs the files found; databases
    /// compacted for compact database.
    files: u64,
    /// Bytes removed, found or reclaimed, like `files`.
    bytes: u64,
    /// Unlinked files left for a later run, see [`MaintenanceReport`].
    #[serde(default)]
    deferred: u64,
}

/// What the last finished remove unlinked files run saw.
#[derive(Serialize, Deserialize)]
struct UnlinkedBaseline {
    /// Files outside the download history that a library pointer kept.
    kept: u64,
    /// The library folders it walked.
    library_dirs: Vec<String>,
}

/// What the window has run so far.
#[derive(Default, Serialize, Deserialize)]
struct WindowRun {
    start_ms: i64,
    done: Vec<MaintenanceJob>,
}

struct Order {
    job: MaintenanceJob,
    dry_run: bool,
    trigger: RunTrigger,
    /// Review runs remove only these `(item, path)` pairs, so a file or link the report
    /// did not list stays, even when it shares an item with one it did.
    only: Option<HashSet<(ItemId, PathBuf)>>,
    /// Review runs remove only files that were due at the reviewed report's time, so the
    /// count the review showed is what goes; the rest keep waiting.
    due_by: Option<i64>,
}

pub enum Stop {
    Held,
    Cancelled,
    Reason(String),
}

impl From<infinidysk_db::Error> for Stop {
    fn from(error: infinidysk_db::Error) -> Self {
        Self::Reason(format!("database error: {error}"))
    }
}

/// The one running job; dropping it frees the slot.
pub(crate) struct Slot(Arc<Maintenance>);

impl Drop for Slot {
    fn drop(&mut self) {
        self.0.parts.live.lock().running = None;
        self.0.lock().cancel = None;
    }
}

impl Maintenance {
    pub async fn load(parts: Parts) -> Arc<Self> {
        let this = Self {
            parts,
            state: Mutex::default(),
        };
        let runs = this.stored(RUNS_KEY).await.unwrap_or_default();
        this.lock().runs = runs;
        Arc::new(this)
    }

    fn lock(&self) -> MutexGuard<'_, MaintenanceState> {
        self.state.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Runs the scheduled jobs in each window; never returns.
    pub async fn run(self: Arc<Self>) {
        loop {
            if let Some((job, start_ms, end_ms)) = self.due().await {
                self.scheduled(job, start_ms, end_ms).await;
            }
            tokio::time::sleep(TICK).await;
        }
    }

    /// The first scheduled job the current window has not run.
    async fn due(&self) -> Option<(MaintenanceJob, i64, i64)> {
        let settings = self.settings().await;
        let minutes = settings.maintenance.window.minutes()?;
        let (start_ms, end_ms, active) = window(Timestamp::now(), &TimeZone::system(), minutes)?;
        if !active {
            return None;
        }
        let done = self
            .stored::<WindowRun>(WINDOW_KEY)
            .await
            .filter(|w| w.start_ms == start_ms)
            .map_or_default(|w| w.done);
        // Compacting blocks writes, so it never starts under an import.
        let importing = !self.parts.queue.active().is_empty();
        let backup_off = self.parts.backups.unavailable().await.is_some();
        let job = MaintenanceJob::ALL.into_iter().find(|j| {
            (j.always_scheduled() || settings.maintenance.scheduled.contains(j))
                && !done.contains(j)
                && !(importing && *j == MaintenanceJob::CompactDatabase)
                && !(*j == MaintenanceJob::BackupDatabase && backup_off)
                && !(*j == MaintenanceJob::FetchRecoveryData
                    && (importing
                        || self.parts.health.playback_active()
                        || recovery::ready(
                            &settings,
                            self.parts.repairs.bucket_session().as_deref(),
                        )
                        .is_err()))
        })?;
        if job == MaintenanceJob::FetchRecoveryData
            && self.parts.db.par2_due(now_ms()).await.ok()?
        {
            return None;
        }
        Some((job, start_ms, end_ms))
    }

    async fn scheduled(self: &Arc<Self>, job: MaintenanceJob, start_ms: i64, end_ms: i64) {
        let run = Order {
            job,
            dry_run: false,
            trigger: RunTrigger::Window,
            only: None,
            due_by: None,
        };
        // A manual run holds the slot; try again on the next tick.
        let Ok((slot, cancel)) = self.begin(&run) else {
            return;
        };
        let interrupted = Arc::new(AtomicBool::new(false));
        let timer = tokio::spawn({
            let (interrupted, cancel) = (Arc::clone(&interrupted), cancel.clone());
            let left = u64::try_from(end_ms - now_ms()).unwrap_or(0);
            async move {
                tokio::time::sleep(Duration::from_millis(left)).await;
                interrupted.store(true, Ordering::Relaxed);
                cancel.cancel();
            }
        });
        let outcome = self
            .execute(run, &cancel, &interrupted)
            .instrument(info_span!("maintenance", task = job.id()))
            .await;
        timer.abort();
        drop(slot);
        if outcome != RunOutcome::Interrupted {
            let mut done = self
                .stored::<WindowRun>(WINDOW_KEY)
                .await
                .filter(|w| w.start_ms == start_ms)
                .unwrap_or(WindowRun {
                    start_ms,
                    done: Vec::new(),
                });
            done.done.push(job);
            self.store(WINDOW_KEY, &done).await;
        }
    }

    fn begin(self: &Arc<Self>, run: &Order) -> Result<(Slot, CancellationToken), Fail> {
        let mut state = self.lock();
        if state.cancel.is_some() {
            return Err(Fail::Conflict("a maintenance job is running".to_owned()));
        }
        let cancel = CancellationToken::new();
        state.cancel = Some(cancel.clone());
        drop(state);
        self.parts.live.start(run);
        Ok((Slot(Arc::clone(self)), cancel))
    }

    /// Takes the slot for backup work outside a job run (verify, restore); the live view
    /// shows it under the backup job with `step`.
    pub(crate) fn claim(
        self: &Arc<Self>,
        step: &'static str,
    ) -> Result<(Slot, CancellationToken), Fail> {
        let claimed = self.begin(&Order {
            job: MaintenanceJob::BackupDatabase,
            dry_run: false,
            trigger: RunTrigger::Manual,
            only: None,
            due_by: None,
        })?;
        self.parts.live.step(step, None);
        Ok(claimed)
    }

    /// Whether the slot holds backup work now.
    pub(crate) fn backup_busy(&self) -> bool {
        self.parts
            .live
            .get()
            .is_some_and(|l| l.job == MaintenanceJob::BackupDatabase)
    }

    /// The newest finished run of `job`.
    pub fn last_run(&self, job: MaintenanceJob) -> Option<MaintenanceRun> {
        self.lock().runs.iter().find(|r| r.job == job).cloned()
    }

    fn start(self: &Arc<Self>, run: Order) -> Result<(), Fail> {
        let (slot, cancel) = self.begin(&run)?;
        let this = Arc::clone(self);
        let span = info_span!("maintenance", task = run.job.id());
        tokio::spawn(
            async move {
                let _slot = slot;
                this.execute(run, &cancel, &AtomicBool::new(false)).await;
            }
            .instrument(span),
        );
        Ok(())
    }

    async fn execute(
        &self,
        run: Order,
        cancel: &CancellationToken,
        interrupted: &AtomicBool,
    ) -> RunOutcome {
        let mut report = MaintenanceReport {
            job: run.job,
            dry_run: run.dry_run,
            trigger: run.trigger,
            at_ms: now_ms(),
            finished_ms: 0,
            outcome: RunOutcome::Finished,
            reason: None,
            warnings: Vec::new(),
            checked: 0,
            unlinked: 0,
            unlinked_bytes: 0,
            newly_unlinked: 0,
            deferred: 0,
            removed: 0,
            removed_bytes: 0,
            skipped_open: 0,
            folders_removed: 0,
            databases: Vec::new(),
            backup: None,
            recovery: None,
            files: Vec::new(),
        };
        info!(dry_run = run.dry_run, trigger = ?run.trigger, "maintenance job started");
        let result = match run.job {
            MaintenanceJob::BackupDatabase => {
                let kind = if run.trigger == RunTrigger::Window {
                    crate::backup::Kind::Scheduled
                } else {
                    crate::backup::Kind::Manual
                };
                self.parts
                    .backups
                    .create(kind, cancel)
                    .await
                    .map(|backup| report.backup = Some(backup))
            }
            MaintenanceJob::RemoveUnlinked => self.remove_unlinked(&run, cancel, &mut report).await,
            MaintenanceJob::RemoveUnreadDownloads => {
                self.remove_unread_downloads(&run, cancel, &mut report)
                    .await
            }
            MaintenanceJob::RemoveDeadLinks => {
                self.remove_dead_links(&run, cancel, &mut report).await
            }
            MaintenanceJob::CompactDatabase => {
                self.compact_database(&run, cancel, &mut report).await
            }
            MaintenanceJob::FetchRecoveryData => {
                self.fetch_recovery(&run, cancel, &mut report).await
            }
        };
        report.outcome = match result {
            Ok(()) => RunOutcome::Finished,
            Err(Stop::Held) => RunOutcome::Held,
            Err(Stop::Cancelled) if interrupted.load(Ordering::Relaxed) => RunOutcome::Interrupted,
            Err(Stop::Cancelled) => RunOutcome::Cancelled,
            Err(Stop::Reason(reason)) => {
                report.reason = Some(reason);
                RunOutcome::Stopped
            }
        };
        report.finished_ms = now_ms();
        let duration_ms = report.finished_ms - report.at_ms;
        let (files, bytes) = if let Some(recovery) = &report.recovery {
            if run.dry_run {
                (recovery.packets, recovery.packet_bytes)
            } else {
                (recovery.saved_packets, recovery.used_bytes)
            }
        } else if run.job == MaintenanceJob::BackupDatabase {
            report
                .backup
                .as_ref()
                .map_or((0, 0), |b| (1, b.size_bytes()))
        } else if run.job == MaintenanceJob::CompactDatabase {
            let compacted = report.databases.iter().filter_map(|d| {
                d.size_bytes_after
                    .map(|after| d.size_bytes_before.saturating_sub(after))
            });
            compacted.fold((0, 0), |(n, sum), b| (n + 1, sum + b))
        } else if run.dry_run || report.outcome == RunOutcome::Held {
            (report.unlinked, report.unlinked_bytes)
        } else {
            (report.removed, report.removed_bytes)
        };
        match (&report.outcome, &report.reason) {
            (RunOutcome::Stopped, Some(reason)) => {
                warn!(
                    files,
                    bytes,
                    dry_run = run.dry_run,
                    reason,
                    duration_ms,
                    "maintenance job stopped"
                );
            }
            (RunOutcome::Held, _) => warn!(
                files,
                checked = report.checked,
                "maintenance job found more than it removes on its own; review the list"
            ),
            (outcome, _) => info!(
                outcome = ?outcome,
                files,
                bytes,
                deferred = report.deferred,
                duration_ms,
                "maintenance job ended"
            ),
        }
        let summary = MaintenanceRun {
            job: run.job,
            dry_run: run.dry_run,
            trigger: run.trigger,
            started_ms: report.at_ms,
            finished_ms: report.finished_ms,
            outcome: report.outcome,
            reason: report.reason.clone(),
            files,
            bytes,
            deferred: report.deferred,
        };
        let outcome = report.outcome;
        report.compact();
        let runs = {
            let mut state = self.lock();
            state.reports.insert(run.job, report);
            state.runs.insert(0, summary);
            state.runs.truncate(RUNS_KEPT);
            state.runs.clone()
        };
        self.store(RUNS_KEY, &runs).await;
        outcome
    }

    async fn remove_unlinked(
        &self,
        run: &Order,
        cancel: &CancellationToken,
        report: &mut MaintenanceReport,
    ) -> Result<(), Stop> {
        let live = &self.parts.live;
        live.step("Checking settings", None);
        let settings = self.settings().await;
        let dirs = &settings.imports.library_dirs;
        if dirs.is_empty() {
            return Err(Stop::Reason(NO_LIBRARY.to_owned()));
        }
        self.library_settled().await?;
        for arr in crate::app::arr_instances(&settings.arr_instances) {
            let roots = infinidysk_arr::library::root_folders(self.parts.discovery.http(), &arr)
                .await
                .map_err(|e| Stop::Reason(format!("{} did not answer: {e}", arr.name)))?;
            let dirs = dirs.clone();
            let look = tokio::task::spawn_blocking(move || -> Vec<String> {
                roots.iter().filter_map(|r| uncovered(&dirs, r)).collect()
            });
            let looked = tokio::select! {
                looked = look => looked,
                // A disk that hangs must not keep maintenance busy for good.
                () = cancel.cancelled() => return Err(Stop::Cancelled),
            };
            let uncovered = looked
                .map_err(|e| Stop::Reason(format!("checking the root folders failed: {e}")))?;
            for why in uncovered {
                let problem = format!("{}'s root folder {why}", arr.name);
                if !run.dry_run {
                    return Err(Stop::Reason(problem));
                }
                report.warnings.push(problem);
            }
        }

        live.step("Listing downloads", None);
        let files = self.parts.db.files_outside_history(report.at_ms).await?;
        report.checked = files.len() as u64;

        live.step("Reading library folders", None);
        let pointers = self.read_library(&settings, true, cancel).await?;
        // A file is seen unlinked when the walk ends, not when the run started, so a slow
        // walk does not shorten the wait.
        let seen_at = now_ms();
        if pointers.len() < MIN_POINTERS {
            return Err(Stop::Reason(format!(
                "found {} links or STRM files in your library folders; expected at least \
                 {MIN_POINTERS}",
                pointers.len()
            )));
        }
        let at = report.at_ms;
        let (last_kept, changed) = match self.unlinked_baseline().await? {
            Last::None => (None, None),
            Last::Unreadable(error) => (
                None,
                Some(format!("what the last run saw could not be read ({error})")),
            ),
            Last::Seen(last) => (Some(last.kept), removed_dir(&last, dirs)),
        };
        // Sightings made with library folders that are gone, or that cannot be compared,
        // prove nothing now: every file starts over.
        let sightings: HashMap<ItemId, i64> = if changed.is_some() {
            HashMap::new()
        } else {
            self.parts
                .db
                .unlinked_records()
                .await?
                .into_iter()
                .filter(|r| r.last_seen_at >= at - UNLINKED_EXPIRE_MS)
                .map(|r| (r.id, r.first_seen_at))
                .collect()
        };
        let mut unlinked: Vec<_> = files
            .into_iter()
            .filter(|f| !pointers.keep(f.id, &f.path))
            .collect();
        let new = unlinked
            .iter()
            .filter(|f| !sightings.contains_key(&f.id))
            .count() as u64;
        report.files = unlinked
            .iter()
            .filter(|f| {
                run.only
                    .as_ref()
                    .is_none_or(|only| only.contains(&(f.id, PathBuf::from(&f.path))))
            })
            .map(|f| MaintenanceFile {
                id: f.id.0,
                exact: PathBuf::from(&f.path),
                path: f.path.clone(),
                size_bytes: f.size.unwrap_or(0),
                created_ms: f.created_at,
                removed: false,
                removable_ms: sightings.get(&f.id).map(|first| first + UNLINKED_GRACE_MS),
                arrs: Vec::new(),
                owners: Vec::new(),
            })
            .collect();
        let due_at = run.due_by.map_or(at, |by| by.min(at));
        let due = |f: &MaintenanceFile| f.removable_ms.is_some_and(|ms| ms <= due_at);
        let count = |report: &mut MaintenanceReport| {
            report.unlinked = report.files.len() as u64;
            report.unlinked_bytes = report.files.iter().map(|f| f.size_bytes).sum();
            report.deferred = report.files.iter().filter(|f| !due(f)).count() as u64;
        };
        count(report);
        report.newly_unlinked = new;
        // A review accepts its files; the runs it confirmed held already.
        if run.only.is_none()
            && let Some(why) = hold(new, report.checked, last_kept, changed.as_deref())
        {
            report.reason = Some(why);
            return Err(Stop::Held);
        }
        // With no files left, a stopped run's empty folders still go.
        if run.dry_run {
            return Ok(());
        }
        self.library_settled().await?;

        // Files old enough to go are checked against a second walk, so a link put back
        // since the first one keeps its file and loses its sighting. The second walk only
        // keeps files: one that sees fewer links than the first changes nothing.
        if report.files.iter().any(due) {
            live.step("Reading library folders again", None);
            let again = self.read_library(&settings, true, cancel).await?;
            unlinked.retain(|f| !again.keep(f.id, &f.path));
            report.files.retain(|f| !again.keep(ItemId(f.id), &f.path));
            count(report);
            self.library_settled().await?;
        }
        if cancel.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        // Only a run that passed every check records what it saw.
        for file in report.files.iter_mut().filter(|f| f.removable_ms.is_none()) {
            file.removable_ms = Some(seen_at + UNLINKED_GRACE_MS);
        }
        let all: Vec<ItemId> = unlinked.iter().map(|f| f.id).collect();
        let stale_before = if changed.is_some() {
            i64::MAX
        } else {
            at - UNLINKED_EXPIRE_MS
        };
        let seen: Vec<ItemId> = report.files.iter().map(|f| ItemId(f.id)).collect();
        self.parts
            .db
            .note_unlinked(&all, &seen, seen_at, stale_before)
            .await?;

        live.step("Removing files", Some(report.unlinked - report.deferred));
        let baseline = UnlinkedBaseline {
            kept: report.checked - all.len() as u64,
            library_dirs: dirs.iter().map(|d| d.path.clone()).collect(),
        };
        let mut n = 0;
        for file in report.files.iter_mut().filter(|f| due(f)) {
            if cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            n += 1;
            let id = ItemId(file.id);
            if self
                .parts
                .vfs
                .sessions()
                .open()
                .iter()
                .any(|s| s.item == id)
            {
                report.skipped_open += 1;
            } else if self
                .parts
                .db
                .delete_unlinked(id, at, due_at - UNLINKED_GRACE_MS)
                .await?
            {
                info!(path = %file.path, "removed an unlinked file");
                file.removed = true;
                report.removed += 1;
                report.removed_bytes += file.size_bytes;
            }
            live.done(n);
        }
        live.step("Removing empty folders", None);
        loop {
            if cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            let removed = self.parts.db.delete_empty_dirs(report.at_ms).await?;
            if removed == 0 {
                break;
            }
            report.folders_removed += removed;
            live.done(report.folders_removed);
        }
        self.parts.handoff.sweep(&self.parts.db).await;
        // The baseline must be saved for a review to count: a run that cannot save it
        // fails, so the next run does not hold again on the old folder set.
        let value = serde_json::to_string(&baseline)
            .map_err(|e| Stop::Reason(format!("saving the unlinked baseline failed: {e}")))?;
        self.parts
            .db
            .write_config(&[(UNLINKED_BASELINE_KEY, &value)], &[])
            .await?;
        Ok(())
    }

    /// Removes eligible downloads once none of their files
    /// was read through FUSE or `WebDAV` for `maintenance.unread_days`, with their history.
    /// A download any library pointer, Arr owner or other job's history leads into stays
    /// whole. At most [`UNREAD_LIMIT`] per run, oldest first.
    async fn remove_unread_downloads(
        &self,
        run: &Order,
        cancel: &CancellationToken,
        report: &mut MaintenanceReport,
    ) -> Result<(), Stop> {
        let live = &self.parts.live;
        live.step("Checking settings", None);
        let (settings, revision) = {
            let store = self.parts.config.read().await;
            (store.settings().clone(), store.revision())
        };
        // The window chose this job with an earlier read of the settings.
        if run.trigger == RunTrigger::Window
            && (settings.maintenance.window.minutes().is_none()
                || !settings
                    .maintenance
                    .scheduled
                    .contains(&MaintenanceJob::RemoveUnreadDownloads))
        {
            return Err(Stop::Reason(UNREAD_UNSCHEDULED.to_owned()));
        }
        let days = settings.maintenance.unread_days;
        let at = run.due_by.map_or(report.at_ms, |by| by.min(report.at_ms));
        let cutoff = at.saturating_sub(i64::from(days) * DAY_MS);
        let unread = &self.parts.metrics.unread;
        if let ready @ (Ready::WarmingUp { .. } | Ready::Unsaved) = unread.ready(cutoff) {
            return not_ready(ready, days, report);
        }
        let scope = self.unread_scope(&settings)?;

        // Handoff STRM files are not library pointers: they wait for an Arr to import them.
        let pointers = if settings.imports.library_dirs.is_empty() {
            None
        } else {
            self.library_settled().await?;
            live.step("Reading library folders", None);
            let pointers = self.read_library(&settings, false, cancel).await?;
            self.library_settled().await?;
            Some(pointers)
        };

        live.step("Listing downloads", None);
        let roots = self.parts.db.unread_roots(cutoff).await?;
        report.checked = roots.len() as u64;
        let read_by = cutoff.saturating_sub(DAY_MS);
        let sessions = self.parts.vfs.sessions();
        // Published to the report only once collection ends, so a run that stops on the
        // way lists nothing to confirm.
        let (mut found, mut files) = (Vec::new(), Vec::new());
        for root in roots {
            if found.len() == UNREAD_LIMIT {
                break;
            }
            if cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            if !scope.allows(&root) {
                continue;
            }
            if run
                .only
                .as_ref()
                .is_some_and(|only| !only.contains(&(root.dir, PathBuf::from(&root.path))))
            {
                continue;
            }
            let members = self.parts.db.unread_members(&root).await?;
            let pointed =
                |m: &UnreadMember| pointers.as_ref().is_some_and(|p| p.keep(m.id, &m.path));
            let kept = members.iter().any(|m| {
                m.owned || m.other_history || m.read_ms.is_some_and(|ms| ms > read_by) || pointed(m)
            });
            if kept || members.iter().all(|m| m.is_dir) {
                continue;
            }
            let ids: HashSet<ItemId> = members.iter().map(|m| m.id).collect();
            match unread.activity(sessions, &ids, cutoff) {
                Activity::Clear => {}
                Activity::Busy => {
                    report.skipped_open += 1;
                    continue;
                }
                Activity::NotReady(ready) => return not_ready(ready, days, report),
            }
            files.push(MaintenanceFile {
                id: root.dir.0,
                path: root.path.clone(),
                exact: PathBuf::from(&root.path),
                size_bytes: members.iter().map(|m| m.size_bytes).sum(),
                created_ms: root.completed_ms,
                removed: false,
                removable_ms: None,
                arrs: Vec::new(),
                owners: Vec::new(),
            });
            found.push((root, members));
        }
        report.files = files;
        report.unlinked = report.files.len() as u64;
        report.unlinked_bytes = report.files.iter().map(|f| f.size_bytes).sum();
        if run.dry_run || found.is_empty() {
            return Ok(());
        }
        // A link made since the first walk keeps its download: a second walk, as remove
        // unlinked does, only drops downloads. One made after it is not seen; no walk can
        // be atomic with the removals, so protection is as of the last walk.
        if pointers.is_some() {
            // The walk below uses `settings`; a save since would walk old folders.
            self.unread_unchanged(revision, &scope).await?;
            live.step("Reading library folders again", None);
            let again = self.read_library(&settings, false, cancel).await?;
            self.library_settled().await?;
            let linked =
                |members: &[UnreadMember]| members.iter().any(|m| again.keep(m.id, &m.path));
            (found, report.files) = found
                .into_iter()
                .zip(std::mem::take(&mut report.files))
                .filter(|((_, members), _)| !linked(members))
                .unzip();
            report.unlinked = report.files.len() as u64;
            report.unlinked_bytes = report.files.iter().map(|f| f.size_bytes).sum();
        }

        let removed = self
            .remove_unread(&found, (revision, &scope), cutoff, days, cancel, report)
            .await;
        // Also when the run stopped after a removal: its STRM handoffs go now, not at the
        // daily sweep.
        if report.removed > 0 {
            self.parts.handoff.sweep(&self.parts.db).await;
        }
        removed
    }

    /// The scope remove unread downloads works in with `settings`, or why it cannot run.
    fn unread_scope(&self, settings: &Settings) -> Result<UnreadScope, Stop> {
        let enabled = crate::app::arr_instances(&settings.arr_instances);
        let owned = self
            .parts
            .discovery
            .unread_categories(&enabled, &settings.sab.api_key.0)
            .ok_or_else(|| Stop::Reason(UNREAD_OWNERS.to_owned()))?;
        Ok(UnreadScope {
            protected: crate::arr::protected_folders(&owned, &settings.sab.manual_category),
            targets: settings
                .maintenance
                .unread_categories
                .iter()
                .map(|c| c.to_lowercase())
                .collect(),
        })
    }

    /// Stops when settings were saved since `revision` was read, or the Arr categories
    /// changed since `scope` was built: the run chose its downloads with the old ones.
    async fn unread_unchanged(&self, revision: Uuid, scope: &UnreadScope) -> Result<(), Stop> {
        let settings = {
            let store = self.parts.config.read().await;
            if store.revision() != revision {
                return Err(Stop::Reason(UNREAD_SCOPE_CHANGED.to_owned()));
            }
            store.settings().clone()
        };
        if self.unread_scope(&settings)? == *scope {
            Ok(())
        } else {
            Err(Stop::Reason(UNREAD_SCOPE_CHANGED.to_owned()))
        }
    }
    /// at `revision` and the Arr categories in `scope` hold.
    async fn remove_unread(
        &self,
        found: &[(UnreadRoot, Vec<UnreadMember>)],
        (revision, scope): (Uuid, &UnreadScope),
        cutoff: i64,
        days: u16,
        cancel: &CancellationToken,
        report: &mut MaintenanceReport,
    ) -> Result<(), Stop> {
        let (live, unread) = (&self.parts.live, &self.parts.metrics.unread);
        let sessions = self.parts.vfs.sessions();
        // Settings saved or Arr categories found since the candidates were chosen. The
        // first check comes before the step shows, so a run shown removing passed it.
        self.unread_unchanged(revision, scope).await?;
        live.step("Removing downloads", Some(report.unlinked));
        let mut files = std::mem::take(&mut report.files);
        let mut result = Ok(());
        for (n, ((root, members), file)) in (1..).zip(found.iter().zip(files.iter_mut())) {
            if n > 1
                && let Err(stop) = self.unread_unchanged(revision, scope).await
            {
                result = Err(stop);
                break;
            }
            // After the check, which can wait for a settings save.
            if cancel.is_cancelled() {
                result = Err(Stop::Cancelled);
                break;
            }
            let ids: HashSet<ItemId> = members.iter().map(|m| m.id).collect();
            // ponytail: a file opened between this check and the delete's commit loses
            // its download under the reader (#341), the same check-then-act as remove
            // unlinked and health's `in_use`. The window is one transaction. Upgrade
            // path: a reservation in `Sessions` that opens wait on while a delete holds it.
            match unread.activity(sessions, &ids, cutoff) {
                Activity::Clear => {}
                Activity::Busy => {
                    report.skipped_open += 1;
                    continue;
                }
                Activity::NotReady(ready) => {
                    result = not_ready(ready, days, report);
                    break;
                }
            }
            match self
                .parts
                .db
                .delete_unread_download(root, members, cutoff)
                .await
            {
                Ok(true) => {
                    info!(id = %root.dir.0, files = members.iter().filter(|m| !m.is_dir).count(),
                        bytes = file.size_bytes, "removed an unread download");
                    file.removed = true;
                    report.removed += 1;
                    report.removed_bytes += file.size_bytes;
                }
                Ok(false) => {}
                Err(error) => {
                    result = Err(error.into());
                    break;
                }
            }
            live.done(n);
        }
        report.files = files;
        result
    }

    /// Removes library links and STRM files whose download is gone. An Arr listing one as
    /// a library file gets that record deleted and its monitored media searched; the link
    /// goes first, so the Arr never deletes a real file at that path. Each removal is
    /// journaled between those two steps and replayed after a restart.
    async fn remove_dead_links(
        &self,
        run: &Order,
        cancel: &CancellationToken,
        report: &mut MaintenanceReport,
    ) -> Result<(), Stop> {
        let live = &self.parts.live;
        live.step("Checking settings", None);
        let settings = self.settings().await;
        let dirs = &settings.imports.library_dirs;
        if dirs.is_empty() {
            return Err(Stop::Reason(NO_LIBRARY.to_owned()));
        }
        self.library_settled().await?;
        if !run.dry_run {
            self.replay_dead_link_notices(&settings).await;
        }
        let review = self
            .parts
            .db
            .config()
            .await?
            .iter()
            .any(|(k, _)| k == DEAD_LINKS_REVIEW_KEY);
        // An unmounted volume often leaves an empty folder behind. Finding no links there
        // would end the review, and the links would come back unreviewed with the volume.
        if review && let Some(empty) = empty_folder(dirs).await {
            return Err(Stop::Reason(format!(
                "library folder {empty} is empty; dead links wait for review until it has files"
            )));
        }

        live.step("Reading library folders", None);
        let links = self
            .parts
            .library
            // A pointer skipped while dead links wait for review could end the review
            // and come back unreviewed once it reads again.
            .pointers(&settings, review)
            .await
            .map_err(Stop::Reason)?;
        report.checked = links.len() as u64;
        if cancel.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        let items: HashSet<ItemId> = self.parts.db.item_ids().await?.into_iter().collect();
        let (dead, unseen): (Vec<library::Found>, Vec<library::Found>) = links
            .into_iter()
            .filter(|l| !items.contains(&l.item))
            .partition(|l| {
                run.only
                    .as_ref()
                    .is_none_or(|only| only.contains(&(l.item, l.path.clone())))
            });
        // A confirmed run ends the review only when no dead link it did not list is left;
        // otherwise a later run would remove links no one reviewed.
        let review_ends = review && unseen.is_empty();
        report.unlinked = dead.len() as u64;
        if dead.is_empty() {
            return if run.dry_run {
                Ok(())
            } else {
                self.end_review(review_ends).await
            };
        }

        live.step("Reading the Arr libraries", None);
        let http = self.parts.discovery.http();
        let wanted: HashSet<&Path> = dead.iter().map(|l| l.path.as_path()).collect();
        let mut listed: HashMap<PathBuf, Vec<(Arr, MediaFile)>> = HashMap::new();
        let arrs = crate::app::arr_instances(&settings.arr_instances);
        for arr in arrs.into_iter().filter(arr_library::converts) {
            let files = arr_library::media_files(http, &arr)
                .await
                .map_err(|e| Stop::Reason(format!("{} did not answer: {e}", arr.name)))?;
            for file in files {
                if let Some(local) = library::local(dirs, &file.path)
                    && wanted.contains(local.as_path())
                {
                    listed.entry(local).or_default().push((arr.clone(), file));
                }
            }
        }
        report.files = dead
            .iter()
            .map(|l| MaintenanceFile {
                id: l.item.0,
                path: l.path.display().to_string(),
                exact: l.path.clone(),
                size_bytes: 0,
                created_ms: 0,
                removed: false,
                removable_ms: None,
                arrs: listed
                    .get(&l.path)
                    .into_iter()
                    .flatten()
                    .map(|(arr, _)| arr.name.clone())
                    .collect(),
                owners: listed
                    .get(&l.path)
                    .into_iter()
                    .flatten()
                    .map(|(arr, file)| DeadLinkOwner {
                        arr: arr.id,
                        media: file.media,
                        file: file.id,
                    })
                    .collect(),
            })
            .collect();
        if run.only.is_none() && review {
            report.reason = Some(DEAD_LINKS_REVIEW.to_owned());
            return Err(Stop::Held);
        }
        if run.only.is_none() && report.unlinked * 100 > report.checked * DEAD_HOLD_PERCENT {
            return Err(Stop::Held);
        }
        if run.dry_run {
            return Ok(());
        }

        self.library_settled().await?;
        live.step("Removing links", Some(report.unlinked));
        let mut monitored: HashMap<(Uuid, Media), Vec<(i64, i64)>> = HashMap::new();
        'links: for (n, (link, file)) in (1..).zip(dead.into_iter().zip(report.files.iter_mut())) {
            if cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            live.done(n);
            // Searches are reserved before anything changes; without one the link waits.
            let mut replace = Vec::new();
            for (arr, arr_file) in listed.get(&link.path).into_iter().flatten() {
                let all = match monitored.entry((arr.id, arr_file.media)) {
                    Entry::Occupied(e) => e.into_mut(),
                    Entry::Vacant(e) => e.insert(
                        arr_library::monitored(http, arr, arr_file.media)
                            .await
                            .map_err(|e| {
                                Stop::Reason(format!("{} did not answer: {e}", arr.name))
                            })?,
                    ),
                };
                let ids: Vec<i64> = all
                    .iter()
                    .filter(|(_, f)| *f == arr_file.id)
                    .map(|(id, _)| *id)
                    .collect();
                let kind = match arr_file.media {
                    Media::Series(_) => "episode",
                    Media::Movie(_) => "movie",
                };
                if !self
                    .parts
                    .db
                    .reserve_searches(arr.id, kind, &ids, now_ms())
                    .await?
                {
                    report.skipped_open += 1;
                    continue 'links;
                }
                replace.push((arr, arr_file, ids));
            }
            let removed = tokio::task::spawn_blocking({
                let (link, folders) = (link.clone(), library::folders(&settings));
                move || library::unlink(&link, &folders)
            })
            .await
            .map_err(|e| Stop::Reason(format!("removing a library link failed: {e}")))?;
            match removed {
                Ok(true) => {}
                // Replaced or removed since the folders were read.
                Ok(false) => continue,
                Err(error) => {
                    warn!(path = %file.path, reason = %error, "could not remove a dead library link");
                    continue;
                }
            }
            info!(path = %file.path, "removed a dead library link");
            file.removed = true;
            report.removed += 1;
            // Journal the Arr notifications before they run: a crash after the link is
            // gone but before the Arr hears replays them on the next run.
            if !replace.is_empty() {
                let mut pending: Vec<DeadLinkNotice> =
                    self.stored(DEAD_LINKS_KEY).await.unwrap_or_default();
                pending.extend(replace.iter().map(|(arr, file, ids)| DeadLinkNotice {
                    arr: arr.id,
                    file: (*file).clone(),
                    ids: (*ids).clone(),
                }));
                self.store(DEAD_LINKS_KEY, &pending).await;
            }
            let mut confirmed: Vec<(Uuid, i64)> = Vec::new();
            for (arr, arr_file, ids) in replace {
                match arr_library::replace_file(http, arr, arr_file, &ids).await {
                    Ok(done) => {
                        confirmed.push((arr.id, arr_file.id));
                        if done {
                            info!(
                                arr = %arr.name,
                                path = %arr_file.path,
                                "removed the Arr's record of a dead library link and searched again"
                            );
                        }
                    }
                    Err(error) => warn!(
                        arr = %arr.name,
                        path = %arr_file.path,
                        reason = %error,
                        "could not remove the Arr's record of a dead library link; it stays journaled"
                    ),
                }
            }
            if !confirmed.is_empty() {
                let mut pending: Vec<DeadLinkNotice> =
                    self.stored(DEAD_LINKS_KEY).await.unwrap_or_default();
                pending.retain(|n| !confirmed.contains(&(n.arr, n.file.id)));
                self.store(DEAD_LINKS_KEY, &pending).await;
            }
        }
        self.end_review(review_ends).await
    }

    /// Lets remove dead links act on its own again after a run the admin reviewed, or
    /// one that found nothing dead. `review` is whether [`DEAD_LINKS_REVIEW_KEY`] was set
    /// and no dead link outside the run's list is left.
    async fn end_review(&self, review: bool) -> Result<(), Stop> {
        if review {
            self.parts
                .db
                .write_config(&[], &[DEAD_LINKS_REVIEW_KEY])
                .await?;
            info!("dead library links no longer wait for review");
        }
        Ok(())
    }

    /// Replays journaled Arr record removals from before a crash: the link is already
    /// gone, so only telling the Arr is left. Failed or unknown ones stay journaled.
    async fn replay_dead_link_notices(&self, settings: &Settings) {
        let pending: Vec<DeadLinkNotice> = self.stored(DEAD_LINKS_KEY).await.unwrap_or_default();
        if pending.is_empty() {
            return;
        }
        info!(
            count = pending.len(),
            "replaying journaled dead-link removals"
        );
        let http = self.parts.discovery.http();
        let arrs = crate::app::arr_instances(&settings.arr_instances);
        let mut left = Vec::with_capacity(pending.len());
        for notice in pending {
            let Some(arr) = arrs.iter().find(|a| a.id == notice.arr) else {
                warn!(
                    arr = %notice.arr,
                    path = %notice.file.path,
                    reason = "the Arr is not configured anymore",
                    "dropping a journaled dead-link notice"
                );
                continue;
            };
            match arr_library::replace_file(http, arr, &notice.file, &notice.ids).await {
                Ok(_) => info!(
                    arr = %arr.name,
                    path = %notice.file.path,
                    "replayed: removed the Arr's record of a dead library link and searched again"
                ),
                Err(error) => {
                    warn!(
                        arr = %arr.name,
                        path = %notice.file.path,
                        reason = %error,
                        "could not replay a journaled dead-link removal; keeping it for the next run"
                    );
                    left.push(notice);
                }
            }
        }
        self.store(DEAD_LINKS_KEY, &left).await;
    }

    /// `VACUUM`s the library database (SQLite only) and the metrics store when enough of
    /// them is unused and the disks have room for the copy.
    async fn compact_database(
        &self,
        run: &Order,
        cancel: &CancellationToken,
        report: &mut MaintenanceReport,
    ) -> Result<(), Stop> {
        let live = &self.parts.live;
        let manual = run.trigger != RunTrigger::Window;
        let mut databases = vec![("library", Database::Library(&self.parts.db))];
        if let Some(store) = self.parts.metrics.store() {
            databases.push(("metrics", Database::Metrics(store)));
        }
        live.step("Compacting databases", Some(databases.len() as u64));
        for (n, (name, database)) in (1..).zip(databases) {
            if cancel.is_cancelled() {
                return Err(Stop::Cancelled);
            }
            if !self.parts.queue.active().is_empty() {
                return Err(Stop::Reason(IMPORTING.to_owned()));
            }
            let Some(before) = database.stats().await? else {
                info!(
                    database = name,
                    reason = "PostgreSQL reclaims space on its own",
                    "skipped compacting the database"
                );
                live.done(n);
                continue;
            };
            let check = should_compact(
                &before,
                before.path.parent().and_then(infinidysk_stream::free_space),
                infinidysk_stream::free_space(&sqlite_temp_dir()),
                manual,
            );
            let mut entry = DatabaseCompaction {
                name,
                size_bytes_before: before.size_bytes,
                free_bytes_before: before.free_bytes,
                size_bytes_after: None,
                duration_ms: None,
                skipped_reason: None,
            };
            // The metrics store pauses its own writes.
            let paused = match (&check, &database) {
                (Ok(()), Database::Library(db)) => tokio::select! {
                    () = cancel.cancelled() => return Err(Stop::Cancelled),
                    paused = tokio::time::timeout(PAUSE_WAIT, db.pause_writes()) => paused
                        .map(Some)
                        .map_err(|_| "background work did not pause within 2 minutes".to_owned()),
                },
                _ => Ok(None),
            };
            match check.and(paused) {
                Err(reason) => {
                    info!(database = name, reason, "skipped compacting the database");
                    entry.skipped_reason = Some(reason);
                }
                Ok(paused) => {
                    let started = Instant::now();
                    database.compact().await?;
                    drop(paused);
                    let took = started.elapsed();
                    let after = database.stats().await?.map_or(0, |s| s.size_bytes);
                    let duration_ms = u64::try_from(took.as_millis()).unwrap_or(u64::MAX);
                    let reclaimed_bytes = before.size_bytes.saturating_sub(after);
                    if took >= BUSY_TIMEOUT && matches!(database, Database::Library(_)) {
                        warn!(
                            database = name,
                            duration_ms,
                            size_bytes_before = before.size_bytes,
                            size_bytes_after = after,
                            reclaimed_bytes,
                            reason = "UI and settings writes made while it ran may have failed",
                            "compacted the database"
                        );
                    } else {
                        info!(
                            database = name,
                            duration_ms,
                            size_bytes_before = before.size_bytes,
                            size_bytes_after = after,
                            reclaimed_bytes,
                            "compacted the database"
                        );
                    }
                    entry.size_bytes_after = Some(after);
                    entry.duration_ms = Some(duration_ms);
                }
            }
            report.databases.push(entry);
            live.done(n);
        }
        Ok(())
    }

    async fn library_settled(&self) -> Result<(), Stop> {
        match self.parts.library.moving().await? {
            Some(why) => Err(Stop::Reason(format!("{why}; run it again once it ends"))),
            None => Ok(()),
        }
    }

    /// Walks the library folders for pointers; with `include_handoff` also the STRM
    /// folder, which is otherwise skipped even inside a library folder.
    async fn read_library(
        &self,
        settings: &Settings,
        include_handoff: bool,
        cancel: &CancellationToken,
    ) -> Result<Pointers, Stop> {
        let roots: Vec<PathBuf> = settings
            .imports
            .library_dirs
            .iter()
            .map(|d| PathBuf::from(&d.path))
            .collect();
        let mut skip = vec![
            (PathBuf::from(&settings.mount.dir), "the mount"),
            (PathBuf::from(&self.parts.mount_dir), "the mount"),
        ];
        let strm_dir = if include_handoff {
            PathBuf::from(&settings.imports.strm_dir)
        } else {
            skip.push((PathBuf::from(&settings.imports.strm_dir), "the STRM folder"));
            PathBuf::new()
        };
        // An active altmount symlink or STRM file protects its item like a native one, so the
        // unlinked cleanup never removes a file the library still plays.
        let resolver = library::PointerResolver::load(&self.parts.db, settings)
            .await
            .map_err(Stop::Reason)?;
        let (cancel, live) = (cancel.clone(), Arc::clone(&self.parts.live));
        tokio::task::spawn_blocking(move || {
            read_folders(&roots, &strm_dir, &skip, &resolver, &cancel, &|n| {
                live.done(n);
            })
        })
        .await
        .map_err(|e| Stop::Reason(format!("reading the library folders failed: {e}")))?
    }

    async fn settings(&self) -> Settings {
        self.parts.config.read().await.settings().clone()
    }

    async fn stored<T: serde::de::DeserializeOwned>(&self, key: &str) -> Option<T> {
        match self.parts.db.config().await {
            Ok(config) => config
                .into_iter()
                .find(|(k, _)| k == key)
                .and_then(|(_, v)| serde_json::from_str(&v).ok()),
            Err(error) => {
                warn!(reason = %error, key, "could not read maintenance state");
                None
            }
        }
    }

    /// The last finished remove unlinked files run's baseline. A database error stops the
    /// run; a value that does not parse holds it, since nothing can be compared.
    async fn unlinked_baseline(&self) -> Result<Last, Stop> {
        let config = self.parts.db.config().await?;
        Ok(
            match config.into_iter().find(|(k, _)| k == UNLINKED_BASELINE_KEY) {
                None => Last::None,
                Some((_, value)) => match serde_json::from_str(&value) {
                    Ok(last) => Last::Seen(last),
                    Err(error) => Last::Unreadable(error),
                },
            },
        )
    }

    async fn store<T: Serialize>(&self, key: &str, value: &T) {
        let value = serde_json::to_string(value).unwrap_or_default();
        if let Err(error) = self.parts.db.write_config(&[(key, &value)], &[]).await {
            warn!(reason = %error, key, "could not save maintenance state");
        }
    }

    async fn view(&self) -> MaintenanceView {
        let settings = self.settings().await;
        let tz = TimeZone::system();
        let now = Timestamp::now();
        let time_zone = zone_label(&tz, now);
        let local = |ms: i64| {
            Timestamp::from_millisecond(ms)
                .map_or_default(|t| t.to_zoned_datetime(tz.clone()).datetime().to_string())
        };
        let window = settings
            .maintenance
            .window
            .minutes()
            .and_then(|m| window(now, &tz, m))
            .map(|(start_ms, end_ms, active)| MaintenanceWindowView {
                start_ms,
                end_ms,
                start_local: local(start_ms),
                end_local: local(end_ms),
                active,
            });
        let backup_unavailable = self.parts.backups.unavailable().await.map(str::to_owned);
        let session = self.parts.repairs.bucket_session();
        let recovery_blocked = recovery::ready(&settings, session.as_deref()).err();
        let state = self.lock();
        let jobs = MaintenanceJob::ALL
            .into_iter()
            .filter(|job| {
                *job != MaintenanceJob::FetchRecoveryData
                    || infinidysk_core::experiment(crate::repair::bucket::EXPERIMENT)
            })
            .map(|job| {
                let unavailable_reason = match job {
                    MaintenanceJob::BackupDatabase => backup_unavailable.clone(),
                    MaintenanceJob::RemoveUnreadDownloads => None,
                    MaintenanceJob::RemoveUnlinked | MaintenanceJob::RemoveDeadLinks => settings
                        .imports
                        .library_dirs
                        .is_empty()
                        .then(|| NO_LIBRARY.to_owned()),
                    MaintenanceJob::CompactDatabase => {
                        (!self.parts.queue.active().is_empty()).then(|| IMPORTING.to_owned())
                    }
                    MaintenanceJob::FetchRecoveryData => recovery_blocked.map(str::to_owned),
                };
                MaintenanceJobView {
                    job,
                    scheduled: job.always_scheduled()
                        || settings.maintenance.scheduled.contains(&job),
                    always_scheduled: job.always_scheduled(),
                    has_dry_run: job.has_dry_run(),
                    unavailable_reason,
                    report: state
                        .reports
                        .get(&job)
                        .filter(|r| {
                            r.recovery
                                .as_ref()
                                .is_none_or(|e| e.current(session.as_deref()))
                        })
                        .map(MaintenanceReport::header),
                }
            })
            .collect();
        MaintenanceView {
            time_zone,
            window,
            running: self.parts.live.get(),
            jobs,
            runs: state.runs.clone(),
        }
    }
}

enum Database<'a> {
    Library(&'a Db),
    Metrics(&'a Store),
}

impl Database<'_> {
    /// `None` on PostgreSQL.
    async fn stats(&self) -> Result<Option<SqliteStats>, infinidysk_db::Error> {
        match self {
            Self::Library(db) => db.sqlite_stats().await,
            Self::Metrics(store) => store.stats().await.map(Some),
        }
    }

    async fn compact(&self) -> Result<(), infinidysk_db::Error> {
        match self {
            Self::Library(db) => db.compact().await,
            Self::Metrics(store) => store.compact().await,
        }
    }
}

/// Why a database is not compacted now. The window waits for enough unused space; a
/// manual run compacts any. Both need room for `VACUUM`'s copy: twice the file next to
/// it (the new file goes through the WAL) and once in SQLite's temp folder.
fn should_compact(
    stats: &SqliteStats,
    free_dir: Option<u64>,
    free_tmp: Option<u64>,
    manual: bool,
) -> Result<(), String> {
    let (size, free) = (stats.size_bytes, stats.free_bytes);
    if free == 0 {
        return Err("nothing to reclaim".to_owned());
    }
    if !manual && (free * 100 < size * COMPACT_MIN_FREE_PERCENT || free < COMPACT_MIN_FREE_BYTES) {
        return Err(format!(
            "{} of its {} can be reclaimed; the window compacts at \
             {COMPACT_MIN_FREE_PERCENT}% and {} MB",
            format_decimal_bytes(free),
            format_decimal_bytes(size),
            COMPACT_MIN_FREE_BYTES / MB
        ));
    }
    for (free_disk, need, place) in [
        (free_dir, size * 2, "its folder"),
        (free_tmp, size, "the temp folder"),
    ] {
        match free_disk {
            None => return Err(format!("could not read the free space in {place}")),
            Some(f) if f < need => {
                return Err(format!(
                    "{place} has {} free; compacting needs {} more",
                    format_decimal_bytes(f),
                    format_decimal_bytes(round_up(need - f))
                ));
            }
            Some(_) => {}
        }
    }
    Ok(())
}

/// `bytes` rounded up to the decimal [`format_decimal_bytes`] shows, so freeing the
/// amount in the message is enough.
fn round_up(bytes: u64) -> u64 {
    let unit = 10_u64.pow(bytes.max(1).ilog10() / 3 * 3);
    bytes.next_multiple_of((unit / 10).max(1))
}

/// Where SQLite writes `VACUUM`'s temporary copy on Unix.
fn sqlite_temp_dir() -> PathBuf {
    ["SQLITE_TMPDIR", "TMPDIR"]
        .into_iter()
        .filter_map(std::env::var_os)
        .map(PathBuf::from)
        .chain(["/var/tmp", "/usr/tmp", "/tmp"].map(PathBuf::from))
        .find(|dir| dir.is_dir())
        .unwrap_or_else(|| PathBuf::from("/tmp"))
}

/// The zone's IANA name, else `UTC` or `UTC±HH[:MM]`; says so when `TZ` was not detected.
fn zone_label(tz: &TimeZone, now: Timestamp) -> String {
    if tz.is_unknown() {
        return "UTC (TZ not set)".to_owned();
    }
    if let Some(name) = tz.iana_name() {
        return name.to_owned();
    }
    let offset = tz.to_offset(now);
    if offset.seconds() == 0 {
        "UTC".to_owned()
    } else {
        format!("UTC{offset}")
    }
}

/// The window containing `now` (`active`) or else the next one, as Unix milliseconds
/// `(start, end, active)`. `start` and `end` are minutes after midnight in `tz`.
fn window(now: Timestamp, tz: &TimeZone, (start, end): (u16, u16)) -> Option<(i64, i64, bool)> {
    let at = |date: Date, minutes: u16| {
        let (h, m) = (
            i8::try_from(minutes / 60).ok()?,
            i8::try_from(minutes % 60).ok()?,
        );
        let zoned = date.at(h, m, 0, 0).to_zoned_datetime(tz.clone()).ok()?;
        Some(zoned.timestamp().as_millisecond())
    };
    let today = now.to_zoned_datetime(tz.clone()).date();
    let now = now.as_millisecond();
    for day in [today.yesterday().ok()?, today, today.tomorrow().ok()?] {
        let start_ms = at(day, start)?;
        let end_day = if end > start {
            day
        } else {
            day.tomorrow().ok()?
        };
        let end_ms = at(end_day, end)?;
        if now < end_ms {
            return Some((start_ms, end_ms, start_ms <= now));
        }
    }
    None
}

/// The category folders remove unread downloads may work in.
#[derive(Debug, PartialEq, Eq)]
struct UnreadScope {
    /// Lowercased folders an Arr may download into; see [`crate::arr::protected_folders`].
    protected: HashSet<String>,
    /// Lowercased folders chosen for the job; empty for every folder.
    targets: HashSet<String>,
}

impl UnreadScope {
    /// Shared category folders require explicit consent from every submitter.
    fn allows(&self, root: &UnreadRoot) -> bool {
        let folder = root.folder_category.to_lowercase();
        let arr_folder = self.protected.contains(&folder)
            || root
                .history_category
                .as_ref()
                .is_some_and(|c| self.protected.contains(&c.to_lowercase()));
        (!arr_folder || root.unread_consent)
            && (self.targets.is_empty() || self.targets.contains(&folder))
    }
}

/// Ends a remove unread downloads run whose read times cannot be trusted for its window:
/// still warming up finishes with a warning that says from when it can remove; unsaved
/// reads stop it.
fn not_ready(ready: Ready, days: u16, report: &mut MaintenanceReport) -> Result<(), Stop> {
    match ready {
        Ready::Yes => Ok(()),
        Ready::Unsaved => Err(Stop::Reason(UNREAD_UNSAVED.to_owned())),
        Ready::WarmingUp { since_ms } => {
            let date = |ms: i64| {
                Timestamp::from_millisecond(ms)
                    .map_or_default(|t| t.to_zoned_datetime(TimeZone::system()).date().to_string())
            };
            let from = since_ms.saturating_add(i64::from(days) * DAY_MS);
            report.warnings.push(format!(
                "Playback is recorded since {}; downloads can be removed from {} on, once \
                 {days} days of playback are known.",
                date(since_ms),
                date(from)
            ));
            Ok(())
        }
    }
}

/// What the last finished remove unlinked files run saw, as far as it can be read.
enum Last {
    None,
    Seen(UnlinkedBaseline),
    Unreadable(serde_json::Error),
}

/// Why the walk may not read the Arr's root folder `root`, starting with its path. The walk
/// does not enter linked folders, so a root counts by where it leads, and a missing one by
/// where the last part of its path that is there leads: in every library folder that can
/// hold it.
fn uncovered(dirs: &[LibraryDir], root: &str) -> Option<String> {
    let walked: Vec<PathBuf> = dirs
        .iter()
        .filter_map(|dir| fs::canonicalize(&dir.path).ok())
        .collect();
    let mut inside = false;
    for dir in dirs {
        let Some(local) = crate::library::local(std::slice::from_ref(dir), root) else {
            continue;
        };
        inside = true;
        let there = local
            .ancestors()
            .take_while(|at| at.starts_with(&dir.path))
            .find(|at| {
                let looked = at.symlink_metadata();
                !looked.is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
            });
        let Some(there) = there else {
            return Some(format!(
                "{root} cannot be checked: library folder {} is missing",
                dir.path
            ));
        };
        match fs::canonicalize(there) {
            Ok(real) if walked.iter().any(|dir| real.starts_with(dir)) => {}
            Ok(real) => {
                return Some(format!(
                    "{root} leads into {}, which is not inside a library folder",
                    real.display()
                ));
            }
            Err(error) => {
                return Some(format!(
                    "{root} leads through {}, which neodysk cannot follow: {error}",
                    there.display()
                ));
            }
        }
    }
    (!inside).then(|| format!("{root} is not inside a library folder"))
}

/// A library folder `last` walked that is no longer set, as a reason to hold.
fn removed_dir(last: &UnlinkedBaseline, dirs: &[crate::config::LibraryDir]) -> Option<String> {
    let gone = last
        .library_dirs
        .iter()
        .find(|old| !dirs.iter().any(|d| &d.path == *old))?;
    Some(format!(
        "library folder {gone} was removed since the last run"
    ))
}

/// Why a remove unlinked files run that found `new` newly unlinked files out of `checked`
/// waits for review, if it does. `last_kept` is how many files the last finished run found
/// linked; `changed` says why the last run's sightings no longer count. Files earlier runs
/// or a review accepted do not count, so a run with nothing new never holds.
fn hold(new: u64, checked: u64, last_kept: Option<u64>, changed: Option<&str>) -> Option<String> {
    if new == 0 {
        return None;
    }
    if let Some(why) = changed {
        return Some(format!("{why}; {new} files are newly unlinked"));
    }
    if new * 100 > checked * HOLD_PERCENT {
        return Some(format!(
            "{new} of the {checked} files checked are newly unlinked, more than \
             {HOLD_PERCENT}%"
        ));
    }
    let kept = last_kept?;
    (new > SHRINK_MIN_FILES && new * 100 > kept * SHRINK_PERCENT).then(|| {
        format!(
            "{new} files are newly unlinked, more than {SHRINK_PERCENT}% of the {kept} the \
             last run found linked; part of a library folder may be out of view"
        )
    })
}

/// What the library's symlinks and STRM files lead to.
#[derive(Default)]
pub struct Pointers {
    /// Ids a pointer names; `true` when one pointer file named only this entry.
    ids: HashMap<ItemId, bool>,
    /// `/content` paths; a file under one is kept. `true` as for `ids`.
    paths: HashMap<String, bool>,
    /// The entries of each pointer file that named several (an ambiguous altmount STRM, or
    /// an altmount symlink whose target is also under `/content/`). Every entry is
    /// protected, but each file counts at most once toward [`Self::len`].
    groups: HashSet<Vec<Named>>,
}

/// One thing a pointer file names.
#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
enum Named {
    Id(ItemId),
    Path(String),
}

impl Pointers {
    /// Records one STRM URL. Its query and fragment are cut off before the path is
    /// decoded, so an encoded `#` stays part of a name.
    #[cfg(test)]
    fn add_url(&mut self, url: &str) {
        self.add_strm(Vec::new(), url);
    }

    /// Records one symlink target, as it is: `#` and `?` are part of a name.
    #[cfg(test)]
    fn add_path(&mut self, target: &str) {
        self.add_link(None, target);
    }

    /// Records one symlink: the item its altmount target maps to, if any, and what the
    /// target names.
    fn add_link(&mut self, altmount_id: Option<ItemId>, target: &str) {
        let mut found: Vec<Named> = altmount_id.into_iter().map(Named::Id).collect();
        path_entries(target, &mut found);
        self.add(found);
    }

    /// Records one STRM file: its altmount candidate ids and what its URL names.
    fn add_strm(&mut self, altmount_ids: Vec<ItemId>, url: &str) {
        let mut found: Vec<Named> = altmount_ids.into_iter().map(Named::Id).collect();
        let path = url.split(['?', '#']).next().unwrap_or_default();
        path_entries(&percent_decode_str(path).decode_utf8_lossy(), &mut found);
        self.add(found);
    }

    /// Protects every entry one pointer file names. A file naming one entry is evidence for
    /// that entry; a file naming several is kept as a group, so the count does not depend
    /// on the order the walk meets the files in.
    fn add(&mut self, mut found: Vec<Named>) {
        found.sort();
        found.dedup();
        if let [only] = found.as_slice() {
            match only.clone() {
                Named::Id(id) => *self.ids.entry(id).or_default() = true,
                Named::Path(path) => *self.paths.entry(path).or_default() = true,
            }
            return;
        }
        for entry in &found {
            match entry {
                Named::Id(id) => {
                    self.ids.entry(*id).or_default();
                }
                Named::Path(path) => {
                    self.paths.entry(path.clone()).or_default();
                }
            }
        }
        if found.len() > 1 {
            self.groups.insert(found);
        }
    }

    /// How many distinct pointers the walk saw: each entry a file named alone, plus each
    /// group of entries none of which another file named alone.
    fn len(&self) -> usize {
        let alone = |entry: &Named| match entry {
            Named::Id(id) => self.ids.get(id).copied().unwrap_or(false),
            Named::Path(path) => self.paths.get(path).copied().unwrap_or(false),
        };
        self.ids.values().filter(|alone| **alone).count()
            + self.paths.values().filter(|alone| **alone).count()
            + self
                .groups
                .iter()
                .filter(|group| !group.iter().any(alone))
                .count()
    }

    pub fn keep(&self, id: ItemId, path: &str) -> bool {
        if self.ids.contains_key(&id) {
            return true;
        }
        let mut path = path;
        loop {
            if self.paths.contains_key(path) {
                return true;
            }
            match path.rfind('/') {
                Some(at) if at > 0 => path = &path[..at],
                _ => return false,
            }
        }
    }
}

/// What a symlink target or decoded STRM path names: an id under `/.ids/`, and paths under
/// `/content/` or `/completed-symlinks/`.
fn path_entries(target: &str, out: &mut Vec<Named>) {
    if let Some((_, rest)) = target.rsplit_once("/.ids/")
        && let Some(name) = Path::new(rest).file_stem().and_then(|name| name.to_str())
        && let Ok(id) = name.parse()
    {
        out.push(Named::Id(id));
    }
    for root in ["/content/", "/completed-symlinks/"] {
        for (at, _) in target.match_indices(root) {
            let rest = target[at + root.len()..].trim_end_matches('/');
            if !rest.is_empty() {
                out.push(Named::Path(format!("/content/{rest}")));
            }
        }
    }
}

/// The first library folder that reads as empty, as configured. One that cannot be read
/// is left to the walk, which stops on it.
async fn empty_folder(dirs: &[LibraryDir]) -> Option<String> {
    let paths: Vec<String> = dirs.iter().map(|d| d.path.clone()).collect();
    tokio::task::spawn_blocking(move || {
        paths
            .into_iter()
            .find(|p| fs::read_dir(p).is_ok_and(|mut entries| entries.next().is_none()))
    })
    .await
    .ok()
    .flatten()
}

/// Walks the library folders and the STRM folder for pointers, not entering the `skip`
/// folders, each with what it is. Stops on any read error, an empty or missing library
/// folder, or one inside a `skip` folder.
fn read_folders(
    roots: &[PathBuf],
    strm_dir: &Path,
    skip: &[(PathBuf, &str)],
    resolver: &library::PointerResolver,
    cancel: &CancellationToken,
    tick: &dyn Fn(u64),
) -> Result<Pointers, Stop> {
    let mount_paths: Vec<(PathBuf, &str)> = skip
        .iter()
        .filter(|(m, _)| !m.as_os_str().is_empty())
        .flat_map(|(m, what)| {
            [fs::canonicalize(m).ok(), Some(m.clone())]
                .into_iter()
                .flatten()
                .map(move |m| (m, *what))
        })
        .collect();
    let mut walk = Walk {
        skip: mount_paths
            .iter()
            .filter_map(|(m, _)| fs::metadata(m).ok())
            .map(|m| (m.dev(), m.ino()))
            .collect(),
        pointers: Pointers::default(),
        resolver,
        seen: 0,
        cancel,
        tick,
    };
    for root in roots {
        let shown = root.display();
        let unreadable = |e: io::Error| Stop::Reason(format!("library folder {shown}: {e}"));
        let resolved = fs::canonicalize(root).map_err(unreadable)?;
        if let Some((_, what)) = mount_paths.iter().find(|(m, _)| resolved.starts_with(m)) {
            return Err(Stop::Reason(format!(
                "library folder {shown} is inside {what}"
            )));
        }
        if fs::read_dir(&resolved)
            .map_err(unreadable)?
            .next()
            .is_none()
        {
            return Err(Stop::Reason(format!("library folder {shown} is empty")));
        }
        // Walk the configured spelling, so relative links resolve as the sweep does.
        walk.dir(root)?;
    }
    if strm_dir.is_dir() && !roots.iter().any(|r| strm_dir.starts_with(r)) {
        walk.dir(strm_dir)?;
    }
    Ok(walk.pointers)
}

struct Walk<'a> {
    /// `(device, inode)` of folders not to enter.
    skip: Vec<(u64, u64)>,
    pointers: Pointers,
    resolver: &'a library::PointerResolver,
    seen: u64,
    cancel: &'a CancellationToken,
    tick: &'a dyn Fn(u64),
}

impl Walk<'_> {
    fn dir(&mut self, dir: &Path) -> Result<(), Stop> {
        if self.cancel.is_cancelled() {
            return Err(Stop::Cancelled);
        }
        let failed = |e: io::Error, path: &Path| {
            Stop::Reason(format!("could not read {}: {e}", path.display()))
        };
        for entry in fs::read_dir(dir).map_err(|e| failed(e, dir))? {
            let path = entry.map_err(|e| failed(e, dir))?.path();
            let meta = fs::symlink_metadata(&path).map_err(|e| failed(e, &path))?;
            self.seen += 1;
            if self.seen.is_multiple_of(1000) {
                (self.tick)(self.seen);
            }
            if meta.is_symlink() {
                let target = fs::read_link(&path).map_err(|e| failed(e, &path))?;
                let resolved = self
                    .resolver
                    .resolve_link(&path, &target.to_string_lossy())
                    .map_err(|e| failed(e, &path))?;
                let imported = self.resolver.imported_link(&resolved);
                self.pointers
                    .add_link(imported, &resolved.to_string_lossy());
            } else if meta.is_dir() {
                if !self.skip.contains(&(meta.dev(), meta.ino())) {
                    self.dir(&path)?;
                }
            } else if meta.is_file()
                && meta.len() <= MAX_STRM_BYTES
                && path
                    .extension()
                    .is_some_and(|e| e.eq_ignore_ascii_case("strm"))
            {
                let bytes = fs::read(&path).map_err(|e| failed(e, &path))?;
                let url = String::from_utf8_lossy(&bytes);
                self.pointers
                    .add_strm(self.resolver.altmount_strm(&url), url.trim());
            }
        }
        Ok(())
    }
}

#[derive(Serialize, ToSchema)]
pub struct MaintenanceView {
    /// The server's time zone, which the window follows.
    time_zone: String,
    /// The current window, else the next; absent when the window setting is invalid.
    window: Option<MaintenanceWindowView>,
    running: Option<LiveMaintenance>,
    jobs: Vec<MaintenanceJobView>,
    /// Newest first; the last 20.
    runs: Vec<MaintenanceRun>,
}

#[derive(Serialize, ToSchema)]
struct MaintenanceWindowView {
    start_ms: i64,
    end_ms: i64,
    /// `start_ms` as wall-clock time in the server's zone, `YYYY-MM-DDTHH:MM:SS`.
    start_local: String,
    /// `end_ms` as wall-clock time in the server's zone.
    end_local: String,
    active: bool,
}

#[derive(Serialize, ToSchema)]
struct MaintenanceJobView {
    job: MaintenanceJob,
    /// Runs in the window.
    scheduled: bool,
    /// Runs in every window; `scheduled` cannot be turned off.
    always_scheduled: bool,
    has_dry_run: bool,
    /// Why the job cannot run now.
    unavailable_reason: Option<String>,
    /// The latest run since start; its files come from the report endpoint.
    report: Option<MaintenanceReport>,
}

#[derive(Deserialize, ToSchema)]
pub struct MaintenanceRunRequest {
    /// List what the job would do without changing anything.
    #[serde(default)]
    dry_run: bool,
}

#[derive(Deserialize, ToSchema)]
pub struct MaintenanceConfirm {
    /// The report's `at_ms`.
    at_ms: i64,
}

#[derive(Deserialize, ToSchema)]
pub struct DeadLinkSearchRequest {
    /// The report's `at_ms`.
    at_ms: i64,
    /// The missing item the link names.
    item: Uuid,
    /// The link or STRM file, as the report lists it.
    path: String,
}

#[derive(Serialize, ToSchema)]
pub struct DeadLinkSearch {
    /// The Arrs asked to search the media again, by name.
    arrs: Vec<String>,
    /// Why nothing was searched, when nothing was; absent when every Arr was asked.
    reason: Option<String>,
}

#[derive(Deserialize, IntoParams)]
#[into_params(parameter_in = Query)]
pub struct PageQuery {
    offset: Option<usize>,
    /// At most 1000; default 100.
    limit: Option<usize>,
}

#[derive(Serialize, ToSchema)]
pub struct MaintenanceReportPage {
    report: MaintenanceReport,
    files: Vec<MaintenanceFile>,
    total: usize,
}

/// Maintenance jobs, the window and recent runs.
#[utoipa::path(get, path = "/api/v1/maintenance", tag = "maintenance",
    responses((status = 200, body = MaintenanceView)))]
pub async fn get_maintenance(State(admin): State<Arc<Admin>>) -> Json<MaintenanceView> {
    Json(admin.maintenance.view().await)
}

/// Starts a job now, outside the window.
#[utoipa::path(post, path = "/api/v1/maintenance/{job}/run", tag = "maintenance",
    params(("job" = MaintenanceJob, Path)), request_body = MaintenanceRunRequest,
    responses((status = 200, body = MaintenanceView),
        (status = 400, body = ApiError, description = "the job cannot run now"),
        (status = 409, body = ApiError, description = "a job is running")))]
pub async fn post_run(
    State(admin): State<Arc<Admin>>,
    UrlPath(job): UrlPath<MaintenanceJob>,
    Json(body): Json<MaintenanceRunRequest>,
) -> Result<Json<MaintenanceView>, Fail> {
    let view = admin.maintenance.view().await;
    // A job the view leaves out, such as one behind an experiment that is off, cannot run.
    let Some(listed) = view.jobs.iter().find(|j| j.job == job) else {
        return Err(Fail::Bad("this job is not available".to_owned()));
    };
    if let Some(reason) = listed.unavailable_reason.clone() {
        return Err(Fail::Bad(reason));
    }
    if body.dry_run && !job.has_dry_run() {
        return Err(Fail::Bad("this job has no dry run".to_owned()));
    }
    admin.maintenance.start(Order {
        job,
        dry_run: body.dry_run,
        trigger: RunTrigger::Manual,
        only: None,
        due_by: None,
    })?;
    Ok(Json(admin.maintenance.view().await))
}

/// Stops the running job; files it already removed stay removed.
#[utoipa::path(post, path = "/api/v1/maintenance/cancel", tag = "maintenance",
    responses((status = 204), (status = 409, body = ApiError, description = "nothing runs")))]
pub async fn post_cancel(State(admin): State<Arc<Admin>>) -> Result<StatusCode, Fail> {
    match &admin.maintenance.lock().cancel {
        Some(cancel) => {
            cancel.cancel();
            Ok(StatusCode::NO_CONTENT)
        }
        None => Err(Fail::Conflict("no maintenance job is running".to_owned())),
    }
}

/// The latest run's report with a page of its files, in path order.
#[utoipa::path(get, path = "/api/v1/maintenance/{job}/report", tag = "maintenance",
    params(("job" = MaintenanceJob, Path), PageQuery),
    responses((status = 200, body = MaintenanceReportPage), (status = 404, body = ApiError)))]
pub async fn get_report(
    State(admin): State<Arc<Admin>>,
    UrlPath(job): UrlPath<MaintenanceJob>,
    Query(page): Query<PageQuery>,
) -> Result<Json<MaintenanceReportPage>, Fail> {
    let state = admin.maintenance.lock();
    let report = state.reports.get(&job).ok_or(Fail::NotFound)?;
    let offset = page.offset.unwrap_or(0);
    let limit = page.limit.unwrap_or(100).min(PAGE_MAX);
    let files = report
        .files
        .iter()
        .skip(offset)
        .take(limit)
        .cloned()
        .collect();
    let total = report.files.len();
    let head = report.header();
    drop(state);
    Ok(Json(MaintenanceReportPage {
        report: head,
        files,
        total,
    }))
}

/// Removes the files a held run or a dry run listed that are still unlinked.
#[utoipa::path(post, path = "/api/v1/maintenance/{job}/report/confirm", tag = "maintenance",
    params(("job" = MaintenanceJob, Path)), request_body = MaintenanceConfirm,
    responses((status = 200, body = MaintenanceView),
        (status = 404, body = ApiError),
        (status = 409, body = ApiError, description = "a job is running or the report changed")))]
pub async fn post_confirm(
    State(admin): State<Arc<Admin>>,
    UrlPath(job): UrlPath<MaintenanceJob>,
    Json(body): Json<MaintenanceConfirm>,
) -> Result<Json<MaintenanceView>, Fail> {
    let report = admin.maintenance.lock().reports.get(&job).cloned();
    let report = report.ok_or(Fail::NotFound)?;
    if report.at_ms != body.at_ms || !report.reviewable() || report.files.is_empty() {
        return Err(Fail::Conflict(
            "this report changed or has nothing to remove".to_owned(),
        ));
    }
    let only = report
        .files
        .iter()
        .map(|f| (ItemId(f.id), f.exact.clone()))
        .collect();
    admin.maintenance.start(Order {
        job,
        dry_run: false,
        trigger: RunTrigger::Review,
        only: Some(only),
        due_by: Some(report.at_ms),
    })?;
    Ok(Json(admin.maintenance.view().await))
}

/// Has the Arrs that list a reported dead link search its media again and keeps the link,
/// so nothing on disk changes. The entry leaves the report, so a later confirm cannot
/// remove a link that is on its way back.
#[utoipa::path(post, path = "/api/v1/maintenance/{job}/report/search", tag = "maintenance",
    params(("job" = MaintenanceJob, Path)), request_body = DeadLinkSearchRequest,
    responses((status = 200, body = DeadLinkSearch),
        (status = 400, body = ApiError, description = "no Arr lists this link"),
        (status = 404, body = ApiError),
        (status = 409, body = ApiError, description = "the report changed or the link is gone")))]
pub async fn post_search(
    State(admin): State<Arc<Admin>>,
    UrlPath(job): UrlPath<MaintenanceJob>,
    Json(body): Json<DeadLinkSearchRequest>,
) -> Result<Json<DeadLinkSearch>, Fail> {
    if job != MaintenanceJob::RemoveDeadLinks {
        return Err(Fail::Bad(
            "only remove dead links can search a file again".to_owned(),
        ));
    }
    let link = {
        let state = admin.maintenance.lock();
        let report = state.reports.get(&job).ok_or(Fail::NotFound)?;
        if report.at_ms != body.at_ms {
            return Err(Fail::Conflict(
                "this report changed; run the job again".to_owned(),
            ));
        }
        let link = report
            .files
            .iter()
            .find(|f| f.id == body.item && f.path == body.path)
            .cloned()
            .ok_or(Fail::NotFound)?;
        drop(state);
        link
    };
    if link.removed {
        return Err(Fail::Conflict("this link is already removed".to_owned()));
    }
    if link.owners.is_empty() {
        return Err(Fail::Bad(
            "no Arr lists this link as a library file".to_owned(),
        ));
    }

    let maintenance = &admin.maintenance;
    let settings = maintenance.settings().await;
    let http = maintenance.parts.discovery.http();
    let arrs = crate::app::arr_instances(&settings.arr_instances);
    let mut monitored: HashMap<(Uuid, Media), Vec<(i64, i64)>> = HashMap::new();
    let mut searched = Vec::new();
    let mut reason = None;
    for owner in &link.owners {
        let Some(arr) = arrs.iter().find(|a| a.id == owner.arr) else {
            warn!(
                arr = %owner.arr,
                path = %body.path,
                reason = "the Arr is not configured anymore",
                "could not search a dead library link again"
            );
            reason = Some("an Arr that listed this link is not configured anymore".to_owned());
            continue;
        };
        let all = match monitored.entry((arr.id, owner.media)) {
            Entry::Occupied(e) => e.into_mut(),
            Entry::Vacant(e) => match arr_library::monitored(http, arr, owner.media).await {
                Ok(all) => e.insert(all),
                Err(error) => {
                    warn!(
                        arr = %arr.name,
                        path = %body.path,
                        reason = %error,
                        "could not search a dead library link again"
                    );
                    reason = Some(format!("{} did not answer", arr.name));
                    continue;
                }
            },
        };
        let ids: Vec<i64> = all
            .iter()
            .filter(|(_, file)| *file == owner.file)
            .map(|(id, _)| *id)
            .collect();
        if ids.is_empty() {
            reason = Some(format!("{} does not monitor this file", arr.name));
            continue;
        }
        if !maintenance
            .parts
            .db
            .reserve_searches(arr.id, owner.kind(), &ids, now_ms())
            .await?
        {
            reason = Some(format!(
                "{} searched this media too often lately; try again later",
                arr.name
            ));
            continue;
        }
        match arr_library::search_media(http, arr, owner.media, &ids).await {
            Ok(()) => {
                info!(
                    arr = %arr.name,
                    path = %body.path,
                    "had an Arr search a dead library link again"
                );
                searched.push(arr.name.clone());
            }
            Err(error) => {
                warn!(
                    arr = %arr.name,
                    path = %body.path,
                    reason = %error,
                    "could not search a dead library link again"
                );
                reason = Some(format!("{} did not answer", arr.name));
            }
        }
    }

    if !searched.is_empty() {
        let mut state = maintenance.lock();
        if let Some(report) = state.reports.get_mut(&job)
            && report.at_ms == body.at_ms
            && let Some(index) = report
                .files
                .iter()
                .position(|f| f.id == body.item && f.path == body.path)
        {
            report.files.remove(index);
            report.unlinked = report.unlinked.saturating_sub(1);
        }
    }
    Ok(Json(DeadLinkSearch {
        arrs: searched,
        reason,
    }))
}

/// Forgets the latest report.
#[utoipa::path(delete, path = "/api/v1/maintenance/{job}/report", tag = "maintenance",
    params(("job" = MaintenanceJob, Path)), responses((status = 204)))]
pub async fn delete_report(
    State(admin): State<Arc<Admin>>,
    UrlPath(job): UrlPath<MaintenanceJob>,
) -> StatusCode {
    admin.maintenance.lock().reports.remove(&job);
    StatusCode::NO_CONTENT
}

#[cfg(test)]
mod tests {
    #[test]
    fn a_root_folder_counts_by_where_it_leads() {
        use super::{LibraryDir, uncovered};
        use infinidysk_core::ItemId;
        use std::fs;
        use std::os::unix::fs::symlink;
        let tmp = std::env::temp_dir().join(format!("infinidysk-roots-{}", ItemId::new()));
        let at = |path: &str| tmp.join(path);
        for dir in ["media/movies", "media/.pool/anime", "disk/tv", "other"] {
            fs::create_dir_all(at(dir)).unwrap();
        }
        symlink(at("media/.pool/anime"), at("media/anime")).unwrap();
        symlink(at("disk/tv"), at("media/tv")).unwrap();
        symlink(at("unmounted/tv"), at("media/shows")).unwrap();
        symlink(at("media"), at("alias")).unwrap();
        let dir = |path: &str, arr_path: &str| LibraryDir {
            path: at(path).display().to_string(),
            arr_path: arr_path.to_owned(),
        };
        // A library folder may be a link itself.
        for dirs in [[dir("media", "/data")], [dir("alias", "/data")]] {
            for root in ["/data", "/data/movies/", "/data/anime", "/data/anime/new"] {
                assert_eq!(uncovered(&dirs, root), None, "{root}");
            }
            for root in ["/data/shows/", "/data/shows/en"] {
                let why = uncovered(&dirs, root).expect("the link leads nowhere");
                let through = format!("{root} leads through {}/shows, which", dirs[0].path);
                assert!(why.starts_with(&through), "{why}");
            }
            for root in ["/other", "/data/../other"] {
                let why = uncovered(&dirs, root);
                assert_eq!(why, Some(format!("{root} is not inside a library folder")));
            }
            assert!(uncovered(&dirs, "/data/tv").is_some());
            let both = [dirs[0].clone(), dir("disk/tv", "")];
            assert_eq!(uncovered(&both, "/data/tv"), None);
            // The Arr can mean either folder, also when only one of them is there.
            for other in ["other", "gone"] {
                let shared = [dir(other, "/data"), dirs[0].clone()];
                assert!(uncovered(&shared, "/data/tv").is_some(), "{other}");
            }
        }
        fs::remove_dir_all(tmp).unwrap();
    }

    #[test]
    fn report_header_omits_files_and_compact_clears_exact_only_when_not_reviewable() {
        use std::path::PathBuf;

        let make = |dry_run: bool, outcome: super::RunOutcome| super::MaintenanceReport {
            job: super::MaintenanceJob::RemoveUnlinked,
            dry_run,
            trigger: super::RunTrigger::Window,
            at_ms: 1,
            finished_ms: 2,
            outcome,
            reason: Some("held for review".into()),
            warnings: vec!["the library folders changed".into()],
            checked: 1,
            unlinked: 1,
            unlinked_bytes: 10,
            newly_unlinked: 1,
            deferred: 0,
            removed: 1,
            removed_bytes: 10,
            skipped_open: 0,
            folders_removed: 0,
            databases: vec![super::DatabaseCompaction {
                name: "library",
                size_bytes_before: 100,
                free_bytes_before: 10,
                size_bytes_after: Some(50),
                duration_ms: Some(3),
                skipped_reason: None,
            }],
            backup: None,
            recovery: None,
            files: vec![super::MaintenanceFile {
                id: uuid::Uuid::nil(),
                path: "/content/tv/a.mkv".to_owned(),
                exact: PathBuf::from("/content/tv/a.mkv"),
                size_bytes: 10,
                created_ms: 1,
                removed: !dry_run,
                removable_ms: None,
                arrs: Vec::new(),
                owners: Vec::new(),
            }],
        };

        let finished = make(false, super::RunOutcome::Finished);
        let header = finished.header();
        assert!(header.files.is_empty(), "the header carries no files");
        // Every metadata field survives, not just the counters the overview shows.
        assert_eq!(header.job, finished.job);
        assert_eq!(header.dry_run, finished.dry_run);
        assert_eq!(header.trigger, finished.trigger);
        assert_eq!(header.at_ms, finished.at_ms);
        assert_eq!(header.finished_ms, finished.finished_ms);
        assert_eq!(header.outcome, finished.outcome);
        assert_eq!(header.reason, finished.reason);
        assert_eq!(header.warnings, finished.warnings);
        assert_eq!(header.checked, finished.checked);
        assert_eq!(header.unlinked, finished.unlinked);
        assert_eq!(header.unlinked_bytes, finished.unlinked_bytes);
        assert_eq!(header.newly_unlinked, finished.newly_unlinked);
        assert_eq!(header.deferred, finished.deferred);
        assert_eq!(header.removed, finished.removed);
        assert_eq!(header.removed_bytes, finished.removed_bytes);
        assert_eq!(header.skipped_open, finished.skipped_open);
        assert_eq!(header.folders_removed, finished.folders_removed);
        assert_eq!(header.databases.len(), 1, "a database stays in the header");
        assert_eq!(header.databases[0].name, "library");
        assert_eq!(header.databases[0].size_bytes_after, Some(50));
        assert!(header.backup.is_none());

        let mut finished = make(false, super::RunOutcome::Finished);
        finished.compact();
        assert_eq!(finished.files.len(), 1, "the display list stays");
        assert!(
            finished.files[0].exact.as_os_str().is_empty(),
            "the duplicate path is released"
        );
        // The visible file data survives the compaction.
        assert_file(&finished.files[0], true);

        let mut held = make(false, super::RunOutcome::Held);
        held.compact();
        assert_eq!(held.files[0].exact, PathBuf::from("/content/tv/a.mkv"));
        assert_file(&held.files[0], true);
        assert!(held.reviewable());

        let mut dry = make(true, super::RunOutcome::Finished);
        dry.compact();
        assert_eq!(dry.files[0].exact, PathBuf::from("/content/tv/a.mkv"));
        assert_file(&dry.files[0], false);
        assert!(dry.reviewable());
        assert!(!make(false, super::RunOutcome::Finished).reviewable());

        // Every outcome that cannot be confirmed releases the duplicate path as well.
        for outcome in [
            super::RunOutcome::Stopped,
            super::RunOutcome::Cancelled,
            super::RunOutcome::Interrupted,
        ] {
            let mut report = make(false, outcome);
            assert!(!report.reviewable(), "{outcome:?} cannot be confirmed");
            report.compact();
            assert!(
                report.files[0].exact.as_os_str().is_empty(),
                "{outcome:?} releases the duplicate path"
            );
            assert_file(&report.files[0], true);
        }
    }

    /// The fields the report page shows for one file, apart from the filesystem-only `exact`.
    fn assert_file(file: &super::MaintenanceFile, removed: bool) {
        assert_eq!(file.id, uuid::Uuid::nil());
        assert_eq!(file.path, "/content/tv/a.mkv");
        assert_eq!(file.size_bytes, 10);
        assert_eq!(file.created_ms, 1);
        assert_eq!(file.removed, removed, "a dry run removes nothing");
        assert_eq!(file.arrs.len(), 0);
        assert_eq!(file.owners.len(), 0);
    }

    #[test]
    fn completed_maintenance_is_seen_once_between_samples() {
        let tracker = super::Tracker::default();
        let mut generation = 0;
        let sample = |previous: &mut u64| {
            let (running, started) = tracker.sample(previous);
            (running.is_some(), started)
        };
        let dry_run = super::Order {
            job: super::MaintenanceJob::RemoveUnlinked,
            dry_run: true,
            trigger: super::RunTrigger::Manual,
            only: None,
            due_by: None,
        };
        assert_eq!(sample(&mut generation), (false, false));
        tracker.start(&dry_run);
        tracker.lock().running = None;
        assert!(tracker.get().is_none());
        assert_eq!(sample(&mut generation), (false, true));
        assert_eq!(sample(&mut generation), (false, false));
        tracker.start(&dry_run);
        assert_eq!(sample(&mut generation), (true, true));
        assert_eq!(sample(&mut generation), (true, false));
    }

    use std::os::unix::fs::symlink;

    use super::*;

    #[tokio::test]
    async fn a_database_stop_says_what_the_database_reported() {
        let reason = |e: sqlx::Error| match Stop::from(infinidysk_db::Error::from(e)) {
            Stop::Reason(r) => r,
            _ => unreachable!("a database error is a reason"),
        };
        let timeout = reason(sqlx::Error::PoolTimedOut);
        let closed = reason(sqlx::Error::PoolClosed);
        assert!(timeout.contains("pool timed out"), "{timeout}");
        assert!(closed.contains("closed pool"), "{closed}");

        let pool = sqlx::SqlitePool::connect("sqlite::memory:")
            .await
            .expect("open");
        let missing = sqlx::query("SELECT * FROM missing")
            .execute(&pool)
            .await
            .expect_err("no such table");
        let missing = reason(missing);
        assert!(missing.contains("(code: 1)"), "{missing}");
        assert!(missing.contains("no such table"), "{missing}");
    }

    #[test]
    fn windows_cross_midnight_and_find_the_next() {
        let tz = TimeZone::UTC;
        let at = |s: &str| s.parse::<Timestamp>().unwrap().as_millisecond();
        let now = |s: &str| s.parse::<Timestamp>().unwrap();
        assert_eq!(
            window(now("2026-01-02T04:00:00Z"), &tz, (180, 360)),
            Some((at("2026-01-02T03:00:00Z"), at("2026-01-02T06:00:00Z"), true))
        );
        assert_eq!(
            window(now("2026-01-02T07:00:00Z"), &tz, (180, 360)),
            Some((
                at("2026-01-03T03:00:00Z"),
                at("2026-01-03T06:00:00Z"),
                false
            ))
        );
        assert_eq!(
            window(now("2026-01-02T01:00:00Z"), &tz, (22 * 60, 120)),
            Some((at("2026-01-01T22:00:00Z"), at("2026-01-02T02:00:00Z"), true))
        );
    }

    #[test]
    fn zone_labels_never_show_a_bare_offset() {
        let now = Timestamp::UNIX_EPOCH;
        let fixed = |s| TimeZone::fixed(jiff::tz::Offset::from_seconds(s).unwrap());
        assert_eq!(zone_label(&TimeZone::unknown(), now), "UTC (TZ not set)");
        assert_eq!(zone_label(&TimeZone::UTC, now), "UTC");
        assert_eq!(zone_label(&fixed(0), now), "UTC");
        assert_eq!(zone_label(&fixed(5 * 3600 + 1800), now), "UTC+05:30");
    }

    #[test]
    fn compacting_needs_unused_space_and_room_on_disk() {
        let stats = |size_bytes, free_bytes| SqliteStats {
            path: PathBuf::from("/data/db.sqlite"),
            size_bytes,
            free_bytes,
        };
        let gb = 1000 * MB;
        let room = (Some(10 * gb), Some(10 * gb));
        let check = |s: &SqliteStats, (dir, tmp): (Option<u64>, Option<u64>), manual| {
            should_compact(s, dir, tmp, manual)
        };
        assert!(check(&stats(gb, 300 * MB), room, false).is_ok());
        // Under 25% or under 100 MB waits for the window, but not by hand.
        assert!(check(&stats(gb, 200 * MB), room, false).is_err());
        assert!(check(&stats(200 * MB, 90 * MB), room, false).is_err());
        assert!(check(&stats(gb, 200 * MB), room, true).is_ok());
        assert!(check(&stats(gb, 0), room, true).is_err());
        // Twice the file next to it, once in the temp folder.
        assert!(check(&stats(gb, 300 * MB), (Some(2 * gb - 1), Some(gb)), true).is_err());
        assert!(check(&stats(gb, 300 * MB), (Some(2 * gb), Some(gb - 1)), true).is_err());
        assert!(check(&stats(gb, 300 * MB), (Some(2 * gb), Some(gb)), true).is_ok());
        assert!(check(&stats(gb, 300 * MB), (None, Some(gb)), true).is_err());
        // The shortfall is rounded up: freeing exactly what the message says is enough.
        assert_eq!(
            check(
                &stats(gb, 300 * MB),
                (Some(2 * gb - 1_090_000_001), Some(gb)),
                true
            ),
            Err("its folder has 909.9 MB free; compacting needs 1.1 GB more".to_owned())
        );
    }

    #[test]
    fn unlinked_runs_hold_when_the_library_looks_partly_out_of_view() {
        let held = |new, checked, kept, changed| hold(new, checked, kept, changed).is_some();
        let gone = Some("library folder /movies was removed since the last run");
        assert!(!held(0, 10, Some(1000), gone), "nothing new never holds");
        assert!(
            held(1, 2000, Some(1000), gone),
            "a removed folder holds any new file"
        );
        assert!(held(91, 100, None, None), "most files checked are new");
        assert!(!held(90, 100, None, None));
        assert!(
            !held(500, 2000, None, None),
            "no earlier run to compare with"
        );
        assert!(
            held(101, 2000, Some(1000), None),
            "over 10% of what was linked"
        );
        assert!(!held(100, 2000, Some(1000), None));
        assert!(!held(20, 2000, Some(50), None), "a few files never hold");
        assert!(held(21, 2000, Some(50), None));

        let dir = |path: &str| crate::config::LibraryDir {
            path: path.to_owned(),
            arr_path: String::new(),
        };
        let last = UnlinkedBaseline {
            kept: 1000,
            library_dirs: vec!["/tv".to_owned(), "/movies".to_owned()],
        };
        let why = removed_dir(&last, &[dir("/tv")]).expect("a library folder went");
        assert!(why.contains("/movies"), "{why}");
        assert_eq!(
            removed_dir(&last, &[dir("/movies"), dir("/tv"), dir("/new")]),
            None
        );
    }

    /// The delete loop compares the scope before each removal; a narrower target list or
    /// a newly found Arr category changes it and leaves the download alone.
    #[test]
    fn unread_scope_follows_targets_and_arr_categories() {
        let root = |folder: &str, history: Option<&str>| UnreadRoot {
            dir: ItemId(Uuid::nil()),
            job: infinidysk_core::JobId::new(),
            path: format!("/content/{folder}/job"),
            folder_category: folder.to_owned(),
            unread_consent: false,
            history_category: history.map(str::to_owned),
            completed_ms: 1,
        };
        let scope = |owned: &[&str], targets: &[&str]| {
            let owned: Vec<String> = owned.iter().map(|&c| c.to_owned()).collect();
            UnreadScope {
                protected: crate::arr::protected_folders(&owned, "manual"),
                targets: targets.iter().map(|&c| c.to_owned()).collect(),
            }
        };
        let all = scope(&["TV"], &[]);
        assert!(all.allows(&root("Old", None)));
        assert!(!all.allows(&root("tv", None)));
        assert!(
            !all.allows(&root("old", Some("TV"))),
            "its SAB category is an Arr's"
        );
        let mut opted_in = root("TV", Some("TV"));
        opted_in.unread_consent = true;
        assert!(all.allows(&opted_in));
        assert_eq!(scope(&["TV"], &[]), all);

        let narrowed = scope(&["TV"], &["other"]);
        assert_ne!(narrowed, all);
        assert!(!narrowed.allows(&root("old", None)));
        let owned = scope(&["TV", "Old"], &[]);
        assert_ne!(owned, all);
        assert!(!owned.allows(&root("old", None)));
    }

    #[test]
    fn unread_walk_skips_handoffs_but_keeps_library_pointers() {
        let root = std::env::temp_dir().join(format!("infinidysk-unread-{}", Uuid::new_v4()));
        let (library, handoff) = (root.join("library"), root.join("library/handoff"));
        fs::create_dir_all(library.join("show")).unwrap();
        fs::create_dir_all(&handoff).unwrap();
        let member = ItemId(Uuid::new_v4());
        let strm = format!("https://h/view/.ids/a/b/c/d/e/{}.strm", member.0);
        fs::write(handoff.join("a.strm"), &strm).unwrap();
        let path = "/content/movies/job/a.mkv";
        let cancel = CancellationToken::new();
        let resolver = library::PointerResolver::default();
        // As remove unread downloads reads: the handoff folder is skipped, even nested.
        let unread = || {
            read_folders(
                std::slice::from_ref(&library),
                Path::new(""),
                &[(handoff.clone(), "the STRM folder")],
                &resolver,
                &cancel,
                &|_| {},
            )
        };
        let Ok(found) = unread() else {
            panic!("walk stopped")
        };
        assert!(!found.keep(member, path), "a handoff does not protect");
        // As remove unlinked files reads, it does.
        let Ok(all) = read_folders(
            std::slice::from_ref(&library),
            &handoff,
            &[],
            &resolver,
            &cancel,
            &|_| {},
        ) else {
            panic!("walk stopped")
        };
        assert!(all.keep(member, path));
        // A library STRM to the same file protects it.
        fs::write(library.join("show/a.strm"), &strm).unwrap();
        let Ok(found) = unread() else {
            panic!("walk stopped")
        };
        assert!(found.keep(member, path));
        // A library folder reached through the STRM folder is refused, named as such.
        let into = root.join("into");
        symlink(&handoff, &into).unwrap();
        let refused = read_folders(
            &[into],
            Path::new(""),
            &[(handoff.clone(), "the STRM folder")],
            &resolver,
            &cancel,
            &|_| {},
        );
        let Err(Stop::Reason(why)) = refused else {
            panic!("walked a library folder inside the STRM folder")
        };
        assert!(why.ends_with("is inside the STRM folder"), "{why}");
        fs::remove_dir_all(root).unwrap();
    }

    #[test]
    fn library_pointers_keep_their_files() {
        let item = ItemId(Uuid::new_v4());
        for suffix in ["", ".mkv", ".strm?k=1", ".mkv#fragment"] {
            let mut pointers = Pointers::default();
            pointers.add_url(&format!("https://h/view/.ids/a/b/c/d/e/{}{suffix}", item.0));
            assert!(pointers.keep(item, "/content/job/file.mkv"), "{suffix}");
        }
        // A `#` in a name: literal in a symlink, encoded in a STRM URL.
        let member = "/content/tv/Show #1/x.mkv";
        let mut linked = Pointers::default();
        linked.add_path("/mnt/x/content/tv/Show #1");
        let mut streamed = Pointers::default();
        streamed.add_url("https://h/view/content/tv/Show%20%231/x.mkv?k=1#t=10");
        for pointers in [linked, streamed] {
            assert!(pointers.keep(ItemId(Uuid::nil()), member));
            assert!(!pointers.keep(ItemId(Uuid::nil()), "/content/tv/Show /x.mkv"));
        }
        let root = std::env::temp_dir().join(format!("infinidysk-maint-{}", Uuid::new_v4()));
        let (library, mount) = (root.join("library"), root.join("library/mount"));
        fs::create_dir_all(library.join("show")).unwrap();
        fs::create_dir_all(&mount).unwrap();
        let (linked, streamed, inside) = (
            ItemId(Uuid::new_v4()),
            ItemId(Uuid::new_v4()),
            ItemId(Uuid::new_v4()),
        );
        symlink(
            format!("/mnt/x/.ids/a/b/c/d/e/{}.mkv", linked.0),
            library.join("show/a.mkv"),
        )
        .unwrap();
        symlink(
            "../../mnt/x/completed-symlinks/tv/job",
            library.join("show/b"),
        )
        .unwrap();
        fs::write(
            library.join("show/c.STRM"),
            format!("https://h/view/.ids/a/b/c/d/e/{}.strm?k=1", streamed.0),
        )
        .unwrap();
        fs::write(
            library.join("show/d.strm"),
            "https://h/view/content/movies/My%20Job/f.mkv",
        )
        .unwrap();
        symlink("/mnt/x/content/other", library.join("e")).unwrap();
        // The mount is skipped even inside a library folder.
        symlink(format!("/mnt/x/.ids/{}", inside.0), mount.join("f")).unwrap();

        let cancel = CancellationToken::new();
        let resolver = library::PointerResolver::default();
        let read = |roots: &[PathBuf]| {
            read_folders(
                roots,
                Path::new(""),
                &[(mount.clone(), "the mount")],
                &resolver,
                &cancel,
                &|_| {},
            )
        };
        let Ok(found) = read(std::slice::from_ref(&library)) else {
            panic!("walk stopped")
        };
        assert!(found.keep(linked, "/content/a/x.mkv"));
        assert!(found.keep(streamed, "/content/b/x.mkv"));
        assert!(found.keep(ItemId(Uuid::nil()), "/content/tv/job/x.mkv"));
        assert!(found.keep(ItemId(Uuid::nil()), "/content/movies/My Job/f.mkv"));
        assert!(!found.keep(inside, "/content/tv/jobs/x.mkv"));
        assert!(!found.keep(ItemId(Uuid::nil()), "/content/movies/My Job/g.mkv"));

        fs::create_dir(root.join("empty")).unwrap();
        assert!(matches!(read(&[root.join("empty")]), Err(Stop::Reason(r)) if r.contains("empty")));
        assert!(matches!(
            read(&[root.join("missing")]),
            Err(Stop::Reason(_))
        ));
        assert!(
            matches!(read(std::slice::from_ref(&mount)), Err(Stop::Reason(r)) if r.contains("mount"))
        );
        fs::remove_dir_all(root).unwrap();
    }

    #[tokio::test]
    async fn active_altmount_pointers_protect_items_from_unlinked_cleanup() {
        use infinidysk_core::ItemKind;
        use infinidysk_db::{Db, HealthStatus, Item};

        let root =
            std::env::temp_dir().join(format!("infinidysk-altmount-maint-{}", Uuid::new_v4()));
        // The library and the saved mount share an alias; the walk must keep its spelling.
        let volume = root.join("volume");
        fs::create_dir_all(volume.join("library/100")).unwrap();
        let alias = root.join("alias");
        symlink(&volume, &alias).unwrap();
        let library = alias.join("library");
        let db = Db::connect("sqlite::memory:").await.unwrap();
        let content = db.item(ItemId::CONTENT).await.unwrap().unwrap();
        let link_item = Item::child(&content, "1.mkv", ItemKind::NzbFile).unwrap();
        let strm_item = Item::child(&content, "2.mkv", ItemKind::NzbFile).unwrap();
        db.import_items_with_legacy_paths(
            &[
                (link_item.clone(), HealthStatus::default()),
                (strm_item.clone(), HealthStatus::default()),
            ],
            &[],
            &[
                ("complete/movies/100/1.mkv".to_owned(), link_item.id),
                ("complete/movies/100/2.mkv".to_owned(), strm_item.id),
            ],
        )
        .await
        .unwrap();

        let download_key = "0123456789abcdef0123456789abcdef0123456789abcdef0123456789abcdef";
        let verifier = infinidysk_webdav::altmount_download_key_verifier(download_key);
        let paths_json = serde_json::to_string(&crate::upgrade::AltmountPaths {
            mount_dir: alias.join("old").display().to_string(),
            uses: 0,
            last_used_ms: None,
        })
        .unwrap();
        let strm_json = serde_json::to_string(&crate::upgrade::AltmountStrm {
            version: crate::upgrade::ALTMOUNT_STRM_VERSION,
            origin: "http://altmount:8080".to_owned(),
            decypharr_export: None,
            key_hashes: vec![verifier],
            uses: 0,
            last_used_ms: None,
        })
        .unwrap();
        db.write_config(
            &[
                (crate::upgrade::ALTMOUNT_PATHS_KEY, &paths_json),
                (crate::upgrade::ALTMOUNT_STRM_KEY, &strm_json),
            ],
            &[],
        )
        .await
        .unwrap();

        symlink(
            "../../old/complete/movies/100/1.mkv",
            library.join("100/1.mkv"),
        )
        .unwrap();
        fs::write(
            library.join("100/2.strm"),
            format!("http://altmount:8080/api/files/stream?path=/complete/movies/100/2.mkv&download_key={download_key}"),
        )
        .unwrap();

        let resolver = library::PointerResolver::load(&db, &Settings::default())
            .await
            .unwrap();
        let cancel = CancellationToken::new();
        let walk = |resolver: &library::PointerResolver| {
            read_folders(
                std::slice::from_ref(&library),
                Path::new(""),
                &[],
                resolver,
                &cancel,
                &|_| {},
            )
        };
        let Ok(found) = walk(&resolver) else {
            panic!("walk stopped");
        };
        assert!(found.keep(link_item.id, &link_item.path));
        assert!(found.keep(strm_item.id, &strm_item.path));
        assert!(!found.keep(ItemId::new(), "/content/other/3.mkv"));

        // Without the resolver the same files protect nothing: it is what keeps them.
        let Ok(bare) = walk(&library::PointerResolver::default()) else {
            panic!("walk stopped");
        };
        assert!(!bare.keep(link_item.id, &link_item.path));
        assert!(!bare.keep(strm_item.id, &strm_item.path));

        // An ambiguous altmount STRM (even under a `/content/` proxy prefix) protects every
        // candidate but counts as one pointer.
        let mut p = Pointers::default();
        let (a, b) = (ItemId::new(), ItemId::new());
        p.add_strm(
            vec![a, b],
            "http://altmount:8080/content/proxy/api/files/stream?path=complete/movies/a+b.mkv&download_key=k",
        );
        assert!(p.keep(a, "/content/a.mkv"));
        assert!(p.keep(b, "/content/b.mkv"));
        assert_eq!(p.len(), 1);
        let _ = fs::remove_dir_all(root);
    }

    #[test]
    fn the_pointer_count_does_not_depend_on_walk_order() {
        let ids: Vec<ItemId> = (0..5).map(|_| ItemId::new()).collect();
        let links = |p: &mut Pointers| {
            for id in &ids {
                p.add_path(&format!("/mnt/x/.ids/a/b/c/d/e/{}.mkv", id.0));
            }
        };
        let ambiguous = "http://h/api/files/stream?path=a&download_key=k";
        let mut strm_first = Pointers::default();
        strm_first.add_strm(vec![ids[0], ids[1]], ambiguous);
        links(&mut strm_first);
        let mut links_first = Pointers::default();
        links(&mut links_first);
        links_first.add_strm(vec![ids[0], ids[1]], ambiguous);
        assert_eq!(strm_first.len(), 5);
        assert_eq!(links_first.len(), 5);

        // An altmount symlink that maps to an id and also names a `/content/` path is one
        // pointer, and both entries stay protected.
        let mut p = Pointers::default();
        let item = ItemId::new();
        p.add_link(Some(item), "/old/mount/content/movies/a.mkv");
        assert_eq!(p.len(), 1);
        assert!(p.keep(item, "/content/other.mkv"));
        assert!(p.keep(ItemId::new(), "/content/movies/a.mkv"));
    }
}
