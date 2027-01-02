//! The import queue: stores submitted NZBs and imports a few at a time into
//! `/content/<category>/<job>`.

use std::borrow::Cow;
use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::panic::AssertUnwindSafe;
use std::pin::Pin;
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, OnceLock, PoisonError};
use std::time::{Duration, Instant};

use futures_util::FutureExt;
use infinidysk_core::{
    BlobId, FileMeta, ItemId, ItemKind, JobId, blob, gate::BenchmarkGate, media, name::fold,
};
use infinidysk_db::{
    Change, Db, FirstCheck, Handoff, HistoryEntry, Item, JobStatus, QueueEntry, Rejection, now_ms,
};
use infinidysk_nntp::Client;
use tokio::sync::{Notify, watch};
use tokio::task::JoinSet;
use tokio_util::sync::CancellationToken;
use uuid::Uuid;

use crate::import::{
    self, FailureKind, Imported, Inspection, Inspector, Level, Output, Progress, Snapshot, Step,
    Verifier,
};
use crate::{names, nzb};

/// Waits after each failed attempt in a row; the last one repeats forever.
const BACKOFF_MINUTES: [u64; 5] = [1, 2, 4, 8, 15];
/// Upper bound on idle sleeps, so jobs waiting to retry start without a wake-up.
const POLL: Duration = Duration::from_secs(5);
const MAX_DUPLICATES: u32 = 99;
/// Names remembered for notifications; less than 1 MB at the maximum component length.
const MAX_REPORT_NAMES: usize = 4096;
const REJECTED: &str =
    "Rejected: this NZB shares an article with a release that health recently replaced.";
/// Jobs importing at once unless configured.
pub const CONCURRENCY: usize = 2;
/// Config key holding the global pause, `true` or absent.
const PAUSED_KEY: &str = "queue.paused";
/// SAB priority meaning "add paused".
const PAUSED_PRIORITY: i16 = -2;
/// An attempt answering no request for this long, while download slots are free, is stuck.
const STALL: Duration = Duration::from_mins(5);
/// The stuck attempt that fails the job.
const STUCK_LIMIT: u32 = 3;
/// NZB files followed from a job's content to its release, as deep as nested archives.
const INNER_NZBS: usize = 3;
const NESTED_TOO_DEEP: &str = "The download contains NZB files nested too deep.";

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error(transparent)]
    Nzb(#[from] nzb::Error),
    /// The submission was invalid and is recorded as failed job `job`.
    #[error("{error}")]
    Invalid { job: JobId, error: nzb::Error },
    #[error("NZB blob failed")]
    Blob(#[from] blob::Error),
    #[error(transparent)]
    Db(#[from] infinidysk_db::Error),
    #[error("History item not found.")]
    NotInHistory,
    #[error("Only failed history items can be retried.")]
    NotFailed,
    #[error("The NZB file could not be found.")]
    NoNzb,
    /// Handing a finished job off failed; the job retries with the transient backoff.
    #[error("Could not write the files for the Arr: {0}")]
    Handoff(String),
}

/// A job's submission parameters.
#[derive(Debug, Clone)]
pub struct Submission<'a> {
    pub file_name: &'a str,
    pub category: &'a str,
    pub priority: i16,
    pub post_processing: i16,
    /// The indexer the NZB came from, when known (v1 `NzbSubmissionRequest.IndexerName`);
    /// carried into queue and history for the overview's indexer statistics.
    pub indexer_name: Option<&'a str>,
}

/// What an upload queued, split by outcome: a member that did not parse, or that health asked
/// an Arr to replace, is recorded as a failed history entry and lands in `rejected`, never in
/// `queued`.
#[derive(Debug, Default)]
pub struct Enqueued {
    /// The jobs that queued, one per NZB the upload carried.
    pub queued: Vec<JobId>,
    /// The members that were recorded as failed instead of queued.
    pub rejected: Vec<JobId>,
    /// The upload was one NZB rather than an archive holding several. The SAB route answers
    /// the rejected id too for that shape, as it did before archived uploads existed.
    pub single: bool,
}

/// An upload that stopped on an error after queuing some of its NZBs. The answer reports both,
/// so a client is never told nothing happened when part of the upload is already queued.
#[derive(Debug)]
pub struct Stopped {
    /// What queued before the error.
    pub queued: Enqueued,
    /// Why the upload stopped.
    pub error: Box<Error>,
}

/// What validating and storing one NZB ended in: it queued, or health asked an Arr to replace
/// the release and it was recorded as a failed history entry instead.
#[derive(Debug)]
enum Placement {
    Queued(JobId),
    Rejected(JobId),
}

/// Writes what an Arr imports a finished job from, outside the tree
/// (`infinidysk-lab:docs/strm-support-proposal.md` §4.2).
pub trait HandoffWriter: Send + Sync {
    /// Whether `<category>/<folder>` is already in use where jobs are handed off; an error
    /// keeps the job queued.
    fn taken<'a>(
        &'a self,
        category: &'a str,
        folder: &'a str,
    ) -> Pin<Box<dyn Future<Output = Result<bool, String>> + Send + 'a>>;
    /// Writes the handoff of a job about to complete; an error keeps the job queued.
    fn write<'a>(
        &'a self,
        job: HandoffJob<'a>,
    ) -> Pin<Box<dyn Future<Output = Result<Written, String>> + Send + 'a>>;
    /// Removes what [`write`](Self::write) wrote for a job that did not complete.
    fn discard(&self, written: &Written);
}

/// A job to hand off, in `/content/<category>/<folder>`.
pub struct HandoffJob<'a> {
    pub job: JobId,
    /// The exact NZB and generation used to read committed omissions during import.
    pub repair_source: Option<(BlobId, i64)>,
    pub category: &'a str,
    pub folder: &'a str,
    /// Media kinds the Arrs owning the category import.
    pub kinds: &'a [media::Kind],
    pub files: Vec<HandoffFile<'a>>,
}

pub struct HandoffFile<'a> {
    pub item: ItemId,
    /// Path components below the job folder.
    pub path: &'a [String],
    pub meta: &'a FileMeta,
}

/// A job's handoff: the SAB `storage` path, and the files written for it.
#[derive(Debug, Default)]
pub struct Written {
    pub storage: String,
    /// The folder `files` were written below, kept for removing them later.
    pub root: String,
    pub files: Vec<Handoff>,
}

pub struct Queue {
    db: Db,
    client: Arc<Client>,
    wake: Notify,
    /// Bumped every time a job reaches history (completed or failed); play's in-flight
    /// wait subscribes here instead of polling the database (#388).
    history: watch::Sender<u64>,
    /// Jobs importing right now, in start order.
    active: Mutex<Vec<(JobId, Running)>>,
    /// Ended attempts, by job, whose abandoned requests still hold download slots. Nobody
    /// waits for their answers.
    draining: Mutex<Vec<(JobId, Arc<Progress>)>>,
    /// Serializes claiming jobs, publishing results and removing jobs, so two jobs never
    /// claim the same row or folder, a claim never sees a row whose result is being written,
    /// and a removal never falls between a claim's read and its registration.
    serial: tokio::sync::Mutex<()>,
    /// Serializes the duplicate check with the insert, so the same NZB sent twice at once
    /// queues once.
    submit: tokio::sync::Mutex<()>,
    concurrency: AtomicUsize,
    /// No new job starts while set; running ones finish.
    paused: AtomicBool,
    stall: Duration,
    counters: [AtomicU64; 5],
    rules: Mutex<Arc<import::Rules>>,
    /// Lowercased categories whose unstreamable jobs move to the external SABnzbd.
    forward_categories: Mutex<Arc<HashSet<String>>>,
    handoff: OnceLock<Arc<dyn HandoffWriter>>,
    verifier: OnceLock<Arc<dyn Verifier>>,
    /// Outbound event callback (user notifications); set once, before [`Queue::run`].
    events: OnceLock<Arc<dyn Fn(QueueEvent) + Send + Sync>>,
    /// Ask for a media analysis of every file the STRM handoff wrote (`imports.strm_probe`).
    strm_probe: AtomicBool,
    par2: AtomicBool,
    /// An inspection is running; one at a time.
    inspecting: AtomicBool,
    /// Pauses new imports while a provider test runs, so the test gets the full
    /// connection budget; running imports finish.
    benchmark: OnceLock<BenchmarkGate>,
    metadata_sink: OnceLock<MetadataSink>,
    /// Only fresh submissions have the original spelling: a stored name may have lost
    /// its password markers when an inner NZB replaced the original.
    report_names: Mutex<BTreeMap<JobId, String>>,
    /// Files that took a verified job name during deobfuscation.
    verified_files: Mutex<BTreeSet<ItemId>>,
}

type MetadataSink = Box<dyn Fn(BlobId, u64, FileMeta) + Send + Sync>;

/// The one inspection that may run; dropping it admits the next.
pub struct InspectionSlot<'a>(&'a Queue);

impl Drop for InspectionSlot<'_> {
    fn drop(&mut self) {
        self.0.inspecting.store(false, Ordering::Release);
    }
}

impl InspectionSlot<'_> {
    /// Reports what an import of the NZB `raw` (plain, gzip or bzip2) submitted as `file_name`
    /// would publish, following an NZB file it holds as an import does. Nothing is stored,
    /// queued or published. `password` wins over one in `file_name` or in the NZB, and like
    /// the one in `file_name` opens only what `raw` posts. An NZB that does not parse is
    /// [`Error::Nzb`].
    pub async fn inspect(
        &self,
        file_name: &str,
        raw: &[u8],
        password: Option<&str>,
    ) -> Result<Inspection, Error> {
        let queue = self.0;
        let raw = raw.to_vec();
        let mut parsed =
            blocking(move || nzb::decompress(&raw).and_then(|xml| nzb::parse(&xml))).await?;
        let job_name = names::job_name(file_name);
        let rules = Arc::clone(&queue.rules.lock().unwrap_or_else(PoisonError::into_inner));
        let mut inspector = Inspector::default();
        tokio::time::timeout_at(inspector.deadline(), async {
            for level in 0..=INNER_NZBS {
                // A name match alone imports with a full check, which inspection does not run.
                if queue.rejected(&job_name, &parsed).await? == Rejection::Articles {
                    return Ok(inspector.failed(FailureKind::Rejected, REJECTED.to_owned()));
                }
                let named = password
                    .or_else(|| names::password(file_name))
                    .filter(|_| level == 0);
                let opens = named.or_else(|| parsed.meta("password").next());
                let raw = match inspector
                    .inspect(&queue.client, &parsed, &job_name, &rules, opens)
                    .await
                {
                    Level::Report(report) => return Ok(report),
                    Level::Nzb(raw) => raw,
                };
                parsed = match parse_inner(raw).await {
                    Ok((_, next)) => next,
                    Err(message) => return Ok(inspector.failed(FailureKind::Other, message)),
                };
            }
            Ok(inspector.failed(FailureKind::Other, NESTED_TOO_DEEP.to_owned()))
        })
        .await
        .unwrap_or_else(|_| Ok(inspector.timed_out()))
    }
}

/// Imports since start.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Stats {
    pub completed: u64,
    pub failed: u64,
    /// Attempts interrupted and retried later.
    pub retried: u64,
    /// NZB size of completed imports.
    pub bytes: u64,
    /// Time spent on finished imports.
    pub import_ms: u64,
}

const COMPLETED: usize = 0;
const FAILED: usize = 1;
const RETRIED: usize = 2;
const BYTES: usize = 3;
const IMPORT_MS: usize = 4;

/// Whether the submitted name may appear in a notification.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SubmissionName {
    /// As the user or their client sent it; still checked for password markers.
    Original,
    /// A generated name, or one that may have lost its password markers on the way.
    Unverified,
}

impl SubmissionName {
    fn report_name(self, job: &Submission<'_>) -> Option<String> {
        // WebDAV splits the decoded path into category and file name.
        if self == Self::Unverified || names::has_password_marker(job.category) {
            return None;
        }
        names::report_name(job.file_name)
    }
}

/// What a notification may say about an import: never a path, a password or an error.
#[derive(Clone, Debug)]
pub struct ImportDetails {
    /// The submitted NZB name, when it is safe to show.
    pub name: Option<String>,
    pub category: String,
    pub total_bytes: u64,
    /// Files published; `None` for an import that did not complete.
    pub files: Option<usize>,
}

/// A queue occurrence an outbound notifier may care about. Never carries credentials.
#[derive(Clone, Debug)]
pub enum QueueEvent {
    /// The job's files are stored and visible in the library (#568). `storage` is the folder
    /// handed to the Arr or written with STRM files, when there is one (#801).
    ImportCompleted {
        /// The files published.
        files: Vec<ItemId>,
        job: JobId,
        storage: Option<String>,
        details: ImportDetails,
    },
    /// The job moved to failed history with `reason`.
    ImportFailed {
        job: JobId,
        reason: String,
        details: ImportDetails,
    },
    /// The job cannot be streamed and moved to the external SABnzbd (#571).
    Forwarded {
        job: JobId,
        reason: String,
        name: Option<String>,
    },
    /// The external SABnzbd finished a forwarded job: `ok` when it completed, `false`
    /// when it failed or removed the job.
    ForwardFinished {
        job: JobId,
        ok: bool,
        name: Option<String>,
    },
}

enum Outcome {
    Done {
        outputs: Vec<Output>,
        /// First health checks by output index.
        checks: Vec<Option<FirstCheck>>,
        /// Posting time, Unix seconds.
        released: Option<i64>,
        nzb: PublishedNzb,
    },
    Failed(String),
    /// The content cannot be streamed (solid or compressed archives, discs, nothing
    /// importable). A job of an opted-in category moves to the external SABnzbd; every
    /// other job fails with the reason.
    Unstreamable(String),
    /// Failed after the attempt replaced the queued NZB; history names the replacement.
    FailedAs(Box<QueueEntry>, String),
    Retry(String),
    /// Waits for PAR2 repair `repair`, which wakes the job when it settles or is cancelled.
    AwaitRepair {
        repair: Uuid,
        reason: String,
    },
    /// The watchdog cancelled it.
    Stuck,
    /// The job was removed from the queue; nothing is recorded.
    Removed,
}

/// What an importing job shares with the rest of the queue.
#[derive(Clone, Default)]
struct Running {
    progress: Arc<Progress>,
    /// Cancelled when the job is removed from the queue, which ends its import.
    removed: CancellationToken,
}

/// An NZB a job held in place of its release.
struct Inner {
    xml: Vec<u8>,
    total_bytes: u64,
}

/// An inner NZB cannot inherit the wrapper's repair identity.
enum PublishedNzb {
    Queued(Option<(BlobId, i64)>),
    Inner(Inner),
}

/// Download slots held by imports in `now` that got no answer since `before`.
fn held_still(before: &[(Arc<Progress>, u64)], now: &[(Arc<Progress>, u64)]) -> usize {
    now.iter()
        .filter(|(p, answered)| {
            before
                .iter()
                .any(|(b, a)| Arc::ptr_eq(b, p) && a == answered)
        })
        .map(|(p, _)| p.held())
        .sum()
}

/// Removes a claimed job from [`Queue::active`] when its attempt ends, however it ends.
struct Claim<'a> {
    queue: &'a Queue,
    id: JobId,
}

impl Drop for Claim<'_> {
    fn drop(&mut self) {
        let mut active = self.queue.lock_active();
        let ended = active
            .iter()
            .position(|(id, _)| *id == self.id)
            .map(|at| active.remove(at).1.progress);
        drop(active);
        // Requests the attempt left behind still hold their download slots.
        let mut draining = self.queue.lock_draining();
        draining.retain(|(_, p)| p.held() > 0);
        draining.extend(ended.filter(|p| p.held() > 0).map(|p| (self.id, p)));
        drop(draining);
        self.queue.db.notify(Change::Queue);
    }
}

impl Queue {
    pub fn new(db: Db, client: Arc<Client>) -> Self {
        Self {
            db,
            client,
            wake: Notify::new(),
            history: watch::channel(0).0,
            active: Mutex::new(Vec::new()),
            draining: Mutex::new(Vec::new()),
            serial: tokio::sync::Mutex::new(()),
            submit: tokio::sync::Mutex::new(()),
            concurrency: AtomicUsize::new(CONCURRENCY),
            paused: AtomicBool::new(false),
            stall: STALL,
            counters: Default::default(),
            rules: Mutex::default(),
            forward_categories: Mutex::default(),
            handoff: OnceLock::new(),
            verifier: OnceLock::new(),
            events: OnceLock::new(),
            strm_probe: AtomicBool::new(false),
            par2: AtomicBool::new(false),
            inspecting: AtomicBool::new(false),
            benchmark: OnceLock::new(),
            metadata_sink: OnceLock::new(),
            report_names: Mutex::default(),
            verified_files: Mutex::default(),
        }
    }

    /// Shares the benchmark gate with the provider tests; while one holds it, no new
    /// import starts. Set once, before [`Queue::run`].
    pub fn set_benchmark_gate(&self, gate: BenchmarkGate) {
        let _ = self.benchmark.set(gate);
    }

    /// The benchmark gate, or a private never-paused one when none was set.
    fn benchmark(&self) -> &BenchmarkGate {
        self.benchmark.get_or_init(BenchmarkGate::new)
    }

    /// Takes the inspection slot; `None` while another inspection holds it.
    pub fn start_inspection(&self) -> Option<InspectionSlot<'_>> {
        self.inspecting
            .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
            .ok()
            .map(|_| InspectionSlot(self))
    }

    /// Hands finished jobs off through `writer`; without one, SAB derives each job's
    /// `storage` from the mount. Set once, before [`Queue::run`].
    pub fn set_handoff(&self, writer: Arc<dyn HandoffWriter>) {
        let _ = self.handoff.set(writer);
    }

    /// Pass each newly committed file's metadata to the reader cache, tagged with
    /// the blob epoch from before publication. Set once before starting the queue.
    pub fn set_metadata_sink(&self, sink: impl Fn(BlobId, u64, FileMeta) + Send + Sync + 'static) {
        let _ = self.metadata_sink.set(Box::new(sink));
    }

    /// Enable parked imports while their original articles are reconstructed.
    pub fn enable_par2(&self) {
        self.par2.store(true, Ordering::Release);
    }

    /// Counts an import at a 100 % sample as each file's first health check, run by
    /// `verifier`. Set once, before [`Queue::run`].
    pub fn set_verifier(&self, verifier: Arc<dyn Verifier>) {
        let _ = self.verifier.set(verifier);
    }

    /// Asks for a media analysis of each file an import's STRM handoff wrote, so the
    /// explorer and the `.nfo` beside the STRM carry duration and codecs before an Arr
    /// scans the folder. The caller passes `imports.strm_probe` for the STRM strategy.
    pub fn set_strm_probe(&self, on: bool) {
        self.strm_probe.store(on, Ordering::Relaxed);
    }

    /// Calls `on_event` for queue occurrences (e.g. import failures) that outbound
    /// notifiers may care about; without one, nothing is sent. Set once, before
    /// [`Queue::run`].
    pub fn set_events(&self, on_event: Arc<dyn Fn(QueueEvent) + Send + Sync>) {
        let _ = self.events.set(on_event);
    }

    /// Sets the categories whose unstreamable jobs move to the external SABnzbd instead of
    /// failing (compared without case). Empty turns forwarding off.
    pub fn set_forward_categories(&self, categories: impl IntoIterator<Item = String>) {
        let set = categories.into_iter().map(|c| c.to_lowercase()).collect();
        *self
            .forward_categories
            .lock()
            .unwrap_or_else(PoisonError::into_inner) = Arc::new(set);
    }

    /// Reports `event` to the callback set with [`Queue::set_events`].
    pub fn emit(&self, event: QueueEvent) {
        if let Some(on_event) = self.events.get() {
            on_event(event);
        }
    }

    /// A receiver that resolves whenever a job reaches history, completed or failed. The
    /// value only ever grows and a receiver that fell behind sees the change at once, so a
    /// waiter that reads the database before waiting cannot miss the row it waits for
    /// (#388).
    pub fn history_watch(&self) -> watch::Receiver<u64> {
        self.history.subscribe()
    }

    /// Tells [`Queue::history_watch`] waiters that a job reached history without an
    /// import, like a forwarded job the external SABnzbd finished.
    pub fn history_changed(&self) {
        self.history_bumped();
    }

    /// Marks one more job as reached history, waking every [`Queue::history_watch`] waiter.
    fn history_bumped(&self) {
        let next = *self.history.borrow() + 1;
        self.history.send_replace(next);
    }

    /// Overrides how long an attempt may go without progress, for tests.
    #[must_use]
    pub const fn with_stall_timeout(mut self, stall: Duration) -> Self {
        self.stall = stall;
        self
    }

    /// Loads the stored global pause and hashes jobs queued before content hashes existed.
    /// Call before [`Queue::run`] and before accepting submissions.
    pub async fn restore(&self) -> Result<(), Error> {
        let paused = self
            .db
            .config()
            .await?
            .iter()
            .any(|(k, v)| k == PAUSED_KEY && v == "true");
        self.paused.store(paused, Ordering::Relaxed);
        for (id, nzb_blob) in self.db.unhashed_jobs().await? {
            let hash = match self.db.blob(nzb_blob).await? {
                Some(raw) => {
                    blocking(move || {
                        let xml = blob::decode_nzb(&raw).ok()?;
                        Some(nzb::parse(&xml).ok()?.content_hash())
                    })
                    .await
                }
                None => None,
            };
            // An unreadable NZB fails when it runs; until then it matches nothing.
            if let Some(hash) = hash {
                self.db.set_content_hash(id, &hash).await?;
            }
        }
        Ok(())
    }

    pub fn is_paused(&self) -> bool {
        self.paused.load(Ordering::Relaxed)
    }

    /// Wakes the dispatcher so due work starts promptly after a benchmark gate released.
    pub fn wake_dispatcher(&self) {
        self.wake.notify_one();
    }

    /// Stops or restarts starting jobs, stored before it takes effect.
    pub async fn set_paused(&self, paused: bool) -> Result<(), Error> {
        if paused {
            self.db.write_config(&[(PAUSED_KEY, "true")], &[]).await?;
        } else {
            self.db.write_config(&[], &[PAUSED_KEY]).await?;
        }
        self.paused.store(paused, Ordering::Relaxed);
        self.db.notify(Change::Queue);
        self.wake.notify_one();
        Ok(())
    }

    /// Holds or releases queued jobs; a job already importing finishes. Returns how many
    /// were queued.
    pub async fn pause_jobs(&self, ids: &[JobId], paused: bool) -> Result<u64, Error> {
        let changed = self.db.pause_jobs(ids, paused).await?;
        self.wake.notify_one();
        Ok(changed)
    }

    /// Jobs importing at once, at least 1. Lowering it lets running jobs finish.
    pub fn set_concurrency(&self, n: usize) {
        self.concurrency.store(n.max(1), Ordering::Relaxed);
        self.wake.notify_one();
    }

    /// Changes the rules later attempts import with.
    pub fn update_rules(&self, f: impl FnOnce(&mut import::Rules)) {
        let mut rules = self.rules.lock().unwrap_or_else(PoisonError::into_inner);
        f(Arc::make_mut(&mut rules));
    }

    pub fn stats(&self) -> Stats {
        let get = |i: usize| self.counters[i].load(Ordering::Relaxed);
        Stats {
            completed: get(COMPLETED),
            failed: get(FAILED),
            retried: get(RETRIED),
            bytes: get(BYTES),
            import_ms: get(IMPORT_MS),
        }
    }

    fn count(&self, counter: usize, n: u64) {
        self.counters[counter].fetch_add(n, Ordering::Relaxed);
    }

    pub fn db(&self) -> &Db {
        &self.db
    }

    fn report_names(&self) -> std::sync::MutexGuard<'_, BTreeMap<JobId, String>> {
        self.report_names
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
    }

    /// The name a notification may show for job `id`, forgetting it.
    pub fn take_report_name(&self, id: JobId) -> Option<String> {
        self.report_names().remove(&id)
    }

    /// The name a notification may show for `file`. Deobfuscation copies a job name into
    /// the video and its sidecars, so such a name shows only if the submission was seen.
    pub fn file_report_name<'a>(&self, file: &'a Item) -> Option<&'a str> {
        let hidden = uses_job_name(file)
            && !self
                .verified_files
                .lock()
                .unwrap_or_else(PoisonError::into_inner)
                .contains(&file.id);
        (!hidden).then_some(&file.name)
    }

    /// The jobs being imported right now, in start order.
    pub fn active(&self) -> Vec<JobId> {
        self.lock_active().iter().map(|(id, _)| *id).collect()
    }

    /// Removes a queued job; one importing is cancelled at once, dropping its downloads
    /// and freeing its slot. `false` when no such job is queued.
    pub async fn remove_job(&self, id: JobId) -> Result<bool, infinidysk_db::Error> {
        // `serial` keeps the delete out of a claim: a claim that read the row has registered
        // its token by the time the row goes, and a later claim no longer sees the row.
        let _serial = self.serial.lock().await;
        let removed = self.db.remove_job(id).await?;
        if removed {
            self.take_report_name(id);
        }
        if removed && let Some((_, running)) = self.lock_active().iter().find(|(j, _)| *j == id) {
            running.removed.cancel();
        }
        Ok(removed)
    }

    /// How far each importing job got, in start order.
    pub fn progress(&self) -> Vec<(JobId, Snapshot)> {
        self.lock_active()
            .iter()
            .map(|(id, running)| (*id, running.progress.snapshot()))
            .collect()
    }

    /// The running jobs that only wait for a download slot which other work holds, such as
    /// playback, a health check or another import. They stand still, but nothing is wrong.
    pub fn waiting_for_slot(&self) -> Vec<JobId> {
        let active: Vec<_> = self
            .lock_active()
            .iter()
            .map(|(id, running)| (*id, Arc::clone(&running.progress)))
            .collect();
        active
            .into_iter()
            .filter(|(id, progress)| self.waits_for_slot(*id, progress))
            .map(|(id, _)| id)
            .collect()
    }

    /// Whether job `id` has requests out, every download slot is taken and none of them is
    /// its own. One that an earlier attempt left hanging is a fault, not a turn to wait for.
    fn waits_for_slot(&self, id: JobId, progress: &Progress) -> bool {
        progress.only_waiting_for_check()
            || (progress.held() == 0
                && progress.in_flight() > 0
                && self.client.free_permits() == Some(0)
                && self.abandoned(id).1 == 0)
    }

    fn lock_active(&self) -> std::sync::MutexGuard<'_, Vec<(JobId, Running)>> {
        self.active.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn lock_draining(&self) -> std::sync::MutexGuard<'_, Vec<(JobId, Arc<Progress>)>> {
        self.draining.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Like [`enqueue_owned`](Self::enqueue_owned), copying `raw`.
    pub async fn enqueue(&self, job: &Submission<'_>, raw: &[u8]) -> Result<JobId, Error> {
        self.enqueue_owned(job, raw.to_vec()).await
    }

    /// Validates and stores an NZB (plain, gzip or bzip2) and queues it; an identical stored
    /// NZB is reused. The same content already
    /// queued returns that job instead, before any rejection applies. An invalid NZB is
    /// recorded as failed and returns its error. An NZB in which some file's first article id
    /// matches one health remembers is recorded as failed and returns that job; a name-only
    /// match queues for a full availability check on import.
    pub async fn enqueue_owned(&self, job: &Submission<'_>, raw: Vec<u8>) -> Result<JobId, Error> {
        self.enqueue_with_unread_consent(job, raw, false, SubmissionName::Original)
            .await
    }

    /// Records explicit consent for unread cleanup in shared categories. A duplicate
    /// can withdraw consent, but cannot grant it to an existing job. The name source
    /// affects notifications only.
    pub async fn enqueue_with_unread_consent(
        &self,
        job: &Submission<'_>,
        raw: Vec<u8>,
        consent: bool,
        source: SubmissionName,
    ) -> Result<JobId, Error> {
        self.submit_nzb(job, raw, consent, None, source).await
    }

    /// Like [`enqueue_owned`](Self::enqueue_owned) for a play commit: `content_group` is
    /// stored with the job (#61), so a job the worker finishes at once still has it. An
    /// identical queued job gets the group too.
    pub async fn enqueue_for_play(
        &self,
        job: &Submission<'_>,
        raw: Vec<u8>,
        content_group: Option<&str>,
    ) -> Result<JobId, Error> {
        self.submit_nzb(job, raw, false, content_group, SubmissionName::Original)
            .await
    }

    async fn submit_nzb(
        &self,
        job: &Submission<'_>,
        raw: Vec<u8>,
        consent: bool,
        content_group: Option<&str>,
        source: SubmissionName,
    ) -> Result<JobId, Error> {
        let report_name = source.report_name(job);
        let decompressed = blocking(move || -> Result<Vec<u8>, nzb::Error> {
            // A plain NZB is not compressed, so it is used as it came instead of copied.
            let owned = match nzb::decompress(&raw)? {
                Cow::Owned(xml) => Some(xml),
                Cow::Borrowed(_) => None,
            };
            Ok(owned.unwrap_or(raw))
        })
        .await;
        let xml = match decompressed {
            Ok(xml) => xml,
            Err(error) => {
                let job = self.refuse(job, 0, error.to_string()).await?;
                return Err(Error::Invalid { job, error });
            }
        };
        Ok(
            match self
                .enqueue_parsed(job, xml, consent, content_group, report_name)
                .await?
            {
                Placement::Queued(id) | Placement::Rejected(id) => id,
            },
        )
    }

    /// Like [`enqueue_with_unread_consent`](Self::enqueue_with_unread_consent), but for NZB
    /// bytes that are already decompressed: the parts of an archived upload are decompressed
    /// and capped once in [`nzb::expand`], so they are validated here without a second
    /// decompression pass that would get a fresh [`nzb::MAX_NZB`] budget per part.
    async fn enqueue_parsed(
        &self,
        job: &Submission<'_>,
        xml: Vec<u8>,
        consent: bool,
        content_group: Option<&str>,
        report_name: Option<String>,
    ) -> Result<Placement, Error> {
        let checked = blocking(move || -> Result<_, nzb::Error> {
            let parsed = nzb::parse(&xml)?;
            let content_hash = parsed.content_hash();
            Ok((Arc::new(xml), parsed, content_hash))
        })
        .await;
        let (xml, parsed, content_hash) = match checked {
            Ok(valid) => valid,
            Err(error) => {
                let job = self.refuse(job, 0, error.to_string()).await?;
                return Err(Error::Invalid { job, error });
            }
        };
        let total_bytes = parsed.files.iter().map(nzb::File::bytes).sum();
        let job_name = names::job_name(job.file_name);
        // Keep the batched queries outside the submission lock. A queued duplicate
        // takes precedence over both a rejection and a lookup error.
        let rejection = self.rejected(&job_name, &parsed).await;
        let _submit = self.submit.lock().await;
        if let Some(id) = self.db.duplicate_submission(&content_hash, consent).await? {
            tracing::info!(job = %id, "same NZB already queued; returning that job");
            if content_group.is_some()
                && let Err(error) = self.db.set_queue_content_group(id, content_group).await
            {
                tracing::debug!(job = %id, %error, "could not record the content group");
            }
            return Ok(Placement::Queued(id));
        }
        // A name match alone queues; the import checks every article.
        if rejection? == Rejection::Articles {
            let id = self.refuse(job, total_bytes, REJECTED.to_owned()).await?;
            return Ok(Placement::Rejected(id));
        }
        let mut nzb_blob = BlobId::new();
        for id in self.db.nzbs_with_content(&content_hash).await? {
            let Some(stored) = self.db.blob(id).await? else {
                continue;
            };
            let xml = Arc::clone(&xml);
            if blocking(move || blob::decode_nzb(&stored).is_ok_and(|s| s == *xml)).await {
                nzb_blob = id;
                break;
            }
        }
        let paused = job.priority == PAUSED_PRIORITY;
        let entry = QueueEntry {
            id: JobId::new(),
            created_at: now_ms(),
            file_name: job.file_name.to_owned(),
            job_name,
            category: job.category.to_owned(),
            priority: if paused { 0 } else { job.priority },
            post_processing: job.post_processing,
            nzb_blob,
            nzb_size: xml.len() as u64,
            total_bytes,
            paused,
            retry_at: None,
            attempts: 0,
            stuck_count: 0,
            last_error: None,
            content_hash: Some(content_hash),
            indexer_name: job.indexer_name.map(str::to_owned),
            content_group_key: content_group.map(str::to_owned),
        };
        let encoded = blocking({
            let xml = Arc::clone(&xml);
            move || blob::encode_nzb(&xml)
        })
        .await?;
        // Registered before the row can be claimed. A miss only hides a name.
        if let Some(name) = report_name {
            let mut names = self.report_names();
            if names.len() >= MAX_REPORT_NAMES {
                names.pop_first();
            }
            names.insert(entry.id, name);
        }
        if let Err(error) = self
            .db
            .enqueue_with_unread_consent(&entry, &encoded, consent)
            .await
        {
            self.take_report_name(entry.id);
            return Err(error.into());
        }
        self.wake.notify_one();
        Ok(Placement::Queued(entry.id))
    }

    /// Validates and stores every NZB `raw` carries and queues each one: one job when the
    /// upload is one NZB (plain, gzip or bzip2), and one job per `.nzb` member when it is a
    /// ZIP, RAR or 7z archive holding them, as SABnzbd adds them, each named after its
    /// member. An upload that holds no NZB at all is refused as one invalid NZB is. A member
    /// that does not parse, or that health asked an Arr to replace, is recorded as a failed job
    /// and reported in [`Enqueued::rejected`], not as a queued one. An error after some NZBs
    /// queued is returned as [`Stopped`], carrying what queued with it.
    pub async fn enqueue_all(
        &self,
        job: &Submission<'_>,
        raw: Vec<u8>,
    ) -> Result<Enqueued, Stopped> {
        let parts = match blocking(move || nzb::expand(&raw)).await {
            Ok(parts) => parts,
            Err(error) => {
                let failed = match self.refuse(job, 0, error.to_string()).await {
                    Ok(failed) => failed,
                    Err(refused) => {
                        return Err(Stopped {
                            queued: Enqueued::default(),
                            error: Box::new(refused),
                        });
                    }
                };
                return Err(Stopped {
                    queued: Enqueued::default(),
                    error: Box::new(Error::Invalid { job: failed, error }),
                });
            }
        };
        let mut out = Enqueued {
            queued: Vec::with_capacity(parts.len()),
            rejected: Vec::new(),
            single: false,
        };
        for part in parts {
            let Some(name) = part.name else {
                // The upload is one NZB; `expand` already decompressed it within the cap.
                out.single = true;
                let report_name = SubmissionName::Original.report_name(job);
                return match self
                    .enqueue_parsed(job, part.data, false, None, report_name)
                    .await
                {
                    Ok(Placement::Queued(id)) => {
                        out.queued.push(id);
                        Ok(out)
                    }
                    Ok(Placement::Rejected(id)) => {
                        out.rejected.push(id);
                        Ok(out)
                    }
                    Err(error) => Err(Stopped {
                        queued: out,
                        error: Box::new(error),
                    }),
                };
            };
            let file_name =
                names::member_file_name(&name).unwrap_or_else(|| job.file_name.to_owned());
            let submission = Submission {
                file_name: &file_name,
                ..job.clone()
            };
            // The member's folders count too: they may hold a password marker.
            let report_name = names::report_name(&name)
                .and_then(|_| SubmissionName::Original.report_name(&submission));
            match self
                .enqueue_parsed(&submission, part.data, false, None, report_name)
                .await
            {
                Ok(Placement::Queued(id)) => out.queued.push(id),
                Ok(Placement::Rejected(id)) => out.rejected.push(id),
                Err(Error::Invalid { job, .. }) => out.rejected.push(job),
                Err(error) => {
                    return Err(Stopped {
                        queued: out,
                        error: Box::new(error),
                    });
                }
            }
        }
        Ok(out)
    }

    /// Records a submission that never queues as a failed job, without its NZB.
    pub async fn refuse(
        &self,
        job: &Submission<'_>,
        total_bytes: u64,
        reason: String,
    ) -> Result<JobId, Error> {
        let id = JobId::new();
        tracing::warn!(job = %id, %reason, "NZB refused");
        let history = HistoryEntry {
            id,
            created_at: now_ms(),
            file_name: job.file_name.to_owned(),
            job_name: names::job_name(job.file_name),
            category: job.category.to_owned(),
            status: JobStatus::Failed,
            total_bytes,
            download_seconds: 0,
            fail_message: Some(reason),
            download_dir: None,
            nzb_blob: None,
            storage: None,
            indexer_name: job.indexer_name.map(str::to_owned),
            external_id: None,
        };
        self.db.add_history(&history, &[], &[]).await?;
        self.count(FAILED, 1);
        Ok(id)
    }

    /// How this NZB matches a release health asked an Arr to replace. Called at
    /// submission, at inspection and at each worker attempt, including for inner NZBs.
    async fn rejected(&self, job_name: &str, parsed: &nzb::Nzb) -> Result<Rejection, Error> {
        // Compare just the first id of each file. A late file may be the only match.
        let ids: Vec<&str> = parsed
            .files
            .iter()
            .filter_map(|f| f.segments.first())
            .map(|s| s.id.as_str())
            .collect();
        Ok(self.db.rejection(job_name, &ids, now_ms()).await?)
    }

    /// Queues a failed history job again from its stored NZB, as a new job.
    pub async fn retry(&self, id: JobId) -> Result<JobId, Error> {
        let Some(job) = self.db.history_entry(id).await? else {
            return Err(Error::NotInHistory);
        };
        // A completed job whose folder is gone reports as failed, so it may be retried too.
        if job.status == JobStatus::Completed
            && let Some(dir) = job.download_dir
            && self.db.item(dir).await?.is_some()
        {
            return Err(Error::NotFailed);
        }
        let stored = match job.nzb_blob {
            Some(nzb) => self.db.blob(nzb).await?.ok_or(Error::NoNzb)?,
            None => return Err(Error::NoNzb),
        };
        let xml = blocking(move || blob::decode_nzb(&stored))
            .await
            .map_err(|_| Error::NoNzb)?;
        let resubmit = Submission {
            file_name: &job.file_name,
            category: &job.category,
            priority: 0,
            post_processing: 0,
            indexer_name: job.indexer_name.as_deref(),
        };
        // History can hold a rewritten file name, even one without a marker left.
        self.enqueue_with_unread_consent(&resubmit, xml, false, SubmissionName::Unverified)
            .await
    }

    /// Imports jobs as they become due, up to the concurrency limit at once, forever.
    pub async fn run(self: &Arc<Self>) {
        let mut running = JoinSet::new();
        loop {
            while running.len() < self.concurrency.load(Ordering::Relaxed) {
                let Some((job, claimed)) = self.claim().await else {
                    break;
                };
                let queue = Arc::clone(self);
                infinidysk_nntp::spawn_named_in(&mut running, "queue-job", async move {
                    queue.process(job, claimed).await;
                });
            }
            tokio::select! {
                Some(_) = running.join_next() => {}
                () = self.wake.notified() => {}
                () = tokio::time::sleep(POLL) => {}
            }
        }
    }

    /// Imports the next due job; `false` when none is due.
    pub async fn process_next(&self) -> bool {
        match self.claim().await {
            Some((job, running)) => {
                self.process(job, running).await;
                true
            }
            None => false,
        }
    }

    /// Whether a provider test should wait before holding the benchmark gate: an import
    /// is active, or due work is waiting while the queue is not paused. Due work gets
    /// its turn first and the dispatcher is woken so it claims promptly; a read error
    /// fails closed. Takes the same `serial` lock as [`claim`](Self::claim), so the
    /// check cannot race a claim.
    pub async fn diagnostic_wait(&self) -> bool {
        let _serial = self.serial.lock().await;
        if !self.lock_active().is_empty() {
            return true;
        }
        if self.is_paused() {
            return false;
        }
        match self.db.next_jobs(now_ms(), 1).await {
            Ok(jobs) if jobs.is_empty() => false,
            Ok(_) => {
                self.wake.notify_one();
                true
            }
            Err(error) => {
                tracing::warn!(reason = %error, "could not read the queue");
                true
            }
        }
    }

    /// The next due job not already importing, marked active; none while paused.
    async fn claim(&self) -> Option<(QueueEntry, Running)> {
        let _serial = self.serial.lock().await;
        if self.is_paused() || self.benchmark().is_paused() {
            return None;
        }
        let active = self.active();
        let jobs = match self.db.next_jobs(now_ms(), active.len() + 1).await {
            Ok(jobs) => jobs,
            Err(error) => {
                tracing::warn!(reason = %error, "could not read the queue");
                return None;
            }
        };
        let job = jobs.into_iter().find(|j| !active.contains(&j.id))?;
        let running = self.activate(job.id);
        Some((job, running))
    }

    /// Marks `id` active; the caller holds `serial` since it read the job's row.
    fn activate(&self, id: JobId) -> Running {
        let running = Running::default();
        self.lock_active().push((id, running.clone()));
        running
    }

    async fn process(&self, job: QueueEntry, running: Running) {
        let claim = Claim {
            queue: self,
            id: job.id,
        };
        let writing = self.db.write_permit().await;
        let started = Instant::now();
        let recorded = match AssertUnwindSafe(self.import(&job, started, running))
            .catch_unwind()
            .await
        {
            Ok(recorded) => recorded,
            Err(panic) => {
                let message = panic
                    .downcast_ref::<&str>()
                    .copied()
                    .or_else(|| panic.downcast_ref::<String>().map(String::as_str))
                    .unwrap_or("unknown");
                tracing::error!(job = %job.id, panic = message, "import crashed");
                let _serial = self.serial.lock().await;
                let reason = "internal error while importing".to_owned();
                match self.fail(&job, started, reason).await {
                    Ok(()) => true,
                    Err(error) => {
                        tracing::warn!(job = %job.id, reason = %error, "could not record the import result");
                        false
                    }
                }
            }
        };
        drop(writing);
        if !recorded {
            // No retry time was stored; holding the claim keeps the job from being re-run at once.
            let wait = u64::try_from(backoff(job.attempts)).unwrap_or(0);
            tokio::time::sleep(Duration::from_millis(wait)).await;
        }
        drop(claim);
    }

    /// `false` when neither the result nor a retry time could be written.
    async fn import(&self, job: &QueueEntry, started: Instant, running: Running) -> bool {
        self.db.notify(Change::Queue);
        let Running { progress, removed } = running;
        let outcome = match self.attempt(job, &progress, &removed).await {
            // Removed after the attempt ended: the row is gone, so nothing may be recorded.
            _ if removed.is_cancelled() => Outcome::Removed,
            Ok(outcome) => outcome,
            Err(error) => Outcome::Retry(error.to_string()),
        };
        progress.plan(Step::Saving, 0);
        let serial = self.serial.lock().await;
        let result = match outcome {
            Outcome::Retry(reason) => {
                tracing::warn!(job = %job.id, %reason, "import interrupted; retrying later");
                self.count(RETRIED, 1);
                self.db
                    .retry_job(job.id, retry_at(job.attempts), &reason)
                    .await
                    .map_err(Error::from)
            }
            Outcome::AwaitRepair { repair, reason } => {
                tracing::warn!(job = %job.id, %reason, "import interrupted; retrying later");
                self.count(RETRIED, 1);
                self.db
                    .retry_job_after_par2(job.id, repair, retry_at(job.attempts), &reason)
                    .await
                    .map_err(Error::from)
            }
            Outcome::Failed(reason) => self.fail(job, started, reason).await,
            Outcome::Unstreamable(reason) => self.unstreamable(job, started, reason).await,
            Outcome::FailedAs(failed, reason) => self.fail(&failed, started, reason).await,
            Outcome::Stuck if job.stuck_count.saturating_add(1) >= STUCK_LIMIT => {
                let reason = "Import stalled three times.".to_owned();
                self.fail(job, started, reason).await
            }
            Outcome::Stuck => {
                tracing::warn!(job = %job.id, reason = "no progress", "import stalled; requeued");
                self.count(RETRIED, 1);
                self.db
                    .requeue_stuck(job.id, "Import stalled; requeued.")
                    .await
                    .map_err(Error::from)
            }
            Outcome::Removed => {
                tracing::info!(job = %job.id, "job removed while importing; import cancelled");
                Ok(())
            }
            Outcome::Done {
                outputs,
                checks,
                released,
                nzb,
            } => {
                self.publish(job, started, outputs, &checks, released, nzb)
                    .await
            }
        };
        let result = match result {
            Err(error @ Error::Handoff(_)) => {
                tracing::warn!(job = %job.id, reason = %error, "could not hand off the import; retrying later");
                self.count(RETRIED, 1);
                self.db
                    .retry_job(job.id, retry_at(job.attempts), &error.to_string())
                    .await
                    .map_err(Error::from)
            }
            result => result,
        };
        let recorded = match result {
            Ok(()) => true,
            Err(error) => {
                tracing::warn!(job = %job.id, reason = %error, "could not record the import result");
                let reason = format!("Could not record the import result: {error}");
                self.db
                    .retry_job(job.id, retry_at(job.attempts), &reason)
                    .await
                    .is_ok()
            }
        };
        drop(serial);
        recorded
    }

    /// Hands a job that cannot be streamed to the external SABnzbd when its category opted
    /// in, otherwise fails it as before; the caller holds `serial`.
    async fn unstreamable(
        &self,
        job: &QueueEntry,
        started: Instant,
        reason: String,
    ) -> Result<(), Error> {
        let forward = self
            .forward_categories
            .lock()
            .unwrap_or_else(PoisonError::into_inner)
            .contains(&job.category.to_lowercase());
        if !forward {
            return self.fail(job, started, reason).await;
        }
        tracing::warn!(job = %job.id, %reason, "import cannot be streamed; forwarding it to the external SABnzbd");
        if self.db.start_forward(job.id, &reason, now_ms()).await? {
            let name = self.report_names().get(&job.id).cloned();
            self.emit(QueueEvent::Forwarded {
                job: job.id,
                reason,
                name,
            });
        }
        Ok(())
    }

    /// Moves `job` to failed history; the caller holds `serial`.
    async fn fail(&self, job: &QueueEntry, started: Instant, reason: String) -> Result<(), Error> {
        tracing::warn!(job = %job.id, %reason, "import failed");
        if let Some(on_event) = self.events.get() {
            on_event(QueueEvent::ImportFailed {
                job: job.id,
                reason: reason.clone(),
                details: ImportDetails {
                    name: self.take_report_name(job.id),
                    category: job.category.clone(),
                    total_bytes: job.total_bytes,
                    files: None,
                },
            });
        }
        let history = history(job, started, JobStatus::Failed, Some(reason), None);
        if self.db.finish_job(&history, &[], &[], &[], &[]).await? {
            self.count(FAILED, 1);
            self.count(IMPORT_MS, elapsed_ms(started));
            self.history_bumped();
        }
        Ok(())
    }

    /// Writes a successful import's folder, files and history; the caller holds `serial`,
    /// so the folder found free stays free until the write. An inner NZB replaces the job's.
    async fn publish(
        &self,
        job: &QueueEntry,
        started: Instant,
        outputs: Vec<Output>,
        checks: &[Option<FirstCheck>],
        released: Option<i64>,
        nzb: PublishedNzb,
    ) -> Result<(), Error> {
        let content = self
            .db
            .item(ItemId::CONTENT)
            .await?
            .ok_or(infinidysk_db::Error::Corrupt("/content is missing"))?;
        let category = names::sanitize(&job.category).unwrap_or_else(|| "default".to_owned());
        let category = self.dir(&content, &category).await?;
        let Some(dir) = self.free_dir(&category, &job.job_name).await? else {
            let reason = "Duplicate NZB: the download folder for this NZB already exists.";
            return self.fail(job, started, reason.to_owned()).await;
        };
        let (nzb_blob, repair_source) = match &nzb {
            PublishedNzb::Queued(source) => (job.nzb_blob, *source),
            PublishedNzb::Inner(_) => (BlobId::new(), None),
        };
        let (items, mut blobs, files) = tree(dir, nzb_blob, released, outputs)?;
        let count = files.len();
        let mut history = history(job, started, JobStatus::Completed, None, Some(items[0].id));
        if let PublishedNzb::Inner(inner) = nzb {
            // A retry from history must not open the inner NZB's files with the wrapper's password.
            history.file_name = names::without_password(&job.file_name);
            history.nzb_blob = Some(nzb_blob);
            history.total_bytes = inner.total_bytes;
            blobs.push((
                nzb_blob,
                blocking(move || blob::encode_nzb(&inner.xml)).await?,
            ));
        }
        let written = if let Some(writer) = self.handoff.get() {
            let rules = Arc::clone(&self.rules.lock().unwrap_or_else(PoisonError::into_inner));
            let kinds = rules.owners.get(&job.category.to_lowercase());
            let request = HandoffJob {
                job: job.id,
                repair_source,
                category: &category.name,
                folder: &items[0].name,
                kinds: kinds.map_or(&[], Vec::as_slice),
                files: files
                    .iter()
                    .map(|file| HandoffFile {
                        item: file.item,
                        path: &file.output.path,
                        meta: &file.output.meta,
                    })
                    .collect(),
            };
            Some(writer.write(request).await.map_err(Error::Handoff)?)
        } else {
            None
        };
        history.storage = written.as_ref().map(|w| w.storage.clone());
        let handoffs = written.as_ref().map_or(&[][..], |w| w.files.as_slice());
        let blobs: Vec<(BlobId, &[u8])> = blobs.iter().map(|(id, b)| (*id, b.as_slice())).collect();
        let checks: Vec<(ItemId, FirstCheck)> = files
            .iter()
            .filter_map(|file| Some((file.item, checks.get(file.index)?.clone()?)))
            .collect();
        // A health write can replace the blob as soon as finish_job commits.
        // Never tag the original metadata with a later epoch.
        let epoch = self.db.blob_epoch();
        let finished = self
            .db
            .finish_job(&history, &items, &blobs, &checks, handoffs)
            .await;
        // After an unconfirmed commit, history may point to these files.
        if !matches!(
            finished,
            Ok(true) | Err(infinidysk_db::Error::CommitUnconfirmed(_))
        ) && let (Some(writer), Some(written)) = (self.handoff.get(), &written)
        {
            writer.discard(written);
        }
        if finished? {
            if let Some(sink) = self.metadata_sink.get() {
                for file in files {
                    sink(file.blob, epoch, file.output.meta);
                }
            }
            tracing::info!(job = %job.id, files = count, "import completed");
            let name = self.take_report_name(job.id);
            if name.as_deref() == Some(job.job_name.as_str()) {
                let mut verified = self
                    .verified_files
                    .lock()
                    .unwrap_or_else(PoisonError::into_inner);
                for item in items
                    .iter()
                    .filter(|i| i.kind != ItemKind::Directory && uses_job_name(i))
                {
                    if verified.len() >= MAX_REPORT_NAMES {
                        verified.pop_first();
                    }
                    verified.insert(item.id);
                }
            }
            self.emit(QueueEvent::ImportCompleted {
                files: items
                    .iter()
                    .filter(|i| i.kind != ItemKind::Directory)
                    .map(|i| i.id)
                    .collect(),
                job: job.id,
                storage: history.storage.clone().filter(|s| !s.is_empty()),
                details: ImportDetails {
                    name,
                    category: history.category.clone(),
                    total_bytes: history.total_bytes,
                    files: Some(count),
                },
            });
            self.count(COMPLETED, 1);
            self.count(BYTES, history.total_bytes);
            self.count(IMPORT_MS, elapsed_ms(started));
            self.history_bumped();
            self.request_strm_probes(&items, written.as_ref()).await;
        } else {
            tracing::warn!(job = %job.id, reason = "removed from the queue while importing", "import result discarded");
        }
        Ok(())
    }

    /// Asks for a media analysis of every file the handoff wrote as a STRM, when
    /// `imports.strm_probe` is on; a copied subtitle is no such file. A failure here never
    /// fails the import, which is stored already.
    async fn request_strm_probes(&self, items: &[Item], written: Option<&Written>) {
        if !self.strm_probe.load(Ordering::Relaxed) {
            return;
        }
        let Some(written) = written else {
            return;
        };
        // A STRM is written without a size; a copied subtitle carries one.
        let strm: HashSet<ItemId> = written
            .files
            .iter()
            .filter(|f| f.size.is_none())
            .map(|f| f.item)
            .collect();
        let now = now_ms();
        for item in items
            .iter()
            .filter(|i| strm.contains(&i.id) && media::is_analyzable(&i.name))
        {
            // `false` means the item is gone; the stored import needs no analysis then.
            if let Err(error) = self.db.request_media_probe(item.id, now).await {
                tracing::warn!(item = %item.id, reason = %error, "could not ask for a media analysis");
                return;
            }
        }
    }

    /// Ends with [`Outcome::Removed`] as soon as `removed` is cancelled while importing.
    async fn attempt(
        &self,
        job: &QueueEntry,
        progress: &Arc<Progress>,
        removed: &CancellationToken,
    ) -> Result<Outcome, Error> {
        // Removed right after the claim: nothing is loaded or fetched.
        if removed.is_cancelled() {
            return Ok(Outcome::Removed);
        }
        let repair_owner = infinidysk_db::repair::Owner::Queue(job.id);
        let par2 = self.par2.load(Ordering::Acquire);
        let prior_success = if par2 {
            match self.db.par2_result(repair_owner, false).await? {
                Some(job) if job.pending() => {
                    return Ok(Outcome::AwaitRepair {
                        repair: job.id,
                        reason: "Waiting for PAR2 repair.".to_owned(),
                    });
                }
                Some(job) if matches!(job.state, 2 | 3) => Some(job.claim()),
                _ => None,
            }
        } else {
            None
        };
        let loaded = match self.db.queued_repair_nzb(job.id, job.nzb_blob).await? {
            Some((source, raw)) => Some((Some(source), raw)),
            None if !par2 => self.db.blob(job.nzb_blob).await?.map(|raw| (None, raw)),
            None => None,
        };
        let Some((saved, raw)) = loaded else {
            // The row may still be queued under a replacement NZB; only a missing one fails.
            if par2 && self.db.repair_source(repair_owner).await?.is_some() {
                return Ok(Outcome::Retry(
                    "The stored NZB changed before the import.".to_owned(),
                ));
            }
            return Ok(Outcome::Failed(
                "The NZB is missing from storage.".to_owned(),
            ));
        };
        // Without PAR2 no repair can replace the NZB or serve omitted articles.
        let source = saved.clone().filter(|_| par2);
        // What stored repairs rebuild: the import proves those files whole. Listed
        // articles are read from them even after PAR2 is turned off.
        let omitted = match source.as_ref().filter(|_| prior_success.is_some()) {
            Some(source) => self.db.omitted_ranges(source).await?,
            None => Vec::new(),
        };
        let rebuilt = match &saved {
            Some(saved) => self.db.patched_articles(saved).await?,
            None => infinidysk_db::repair::Patched::new(),
        };
        // An import cannot finish without its repairs, so try one before it downloads the
        // release again.
        if let Some(source) = &saved
            && let Some(patch) = self.db.sample_patch(source).await?
            && (par2 || patch.source.message_id.is_some())
        {
            let read = tokio::select! {
                biased;
                () = removed.cancelled() => return Ok(Outcome::Removed),
                () = self.stalled(job.id, progress) => return Ok(Outcome::Stuck),
                read = self.read_repair(source, &patch) => read,
            };
            if matches!(
                read,
                Err(infinidysk_nntp::Error::RepairUnavailable | infinidysk_nntp::Error::Repair(_))
            ) {
                return Ok(Outcome::Retry(
                    "The repaired articles cannot be read yet.".to_owned(),
                ));
            }
        }
        let decoded =
            blocking(move || -> Result<_, Error> { Ok(nzb::parse(&blob::decode_nzb(&raw)?)?) })
                .await;
        let mut parsed = match decoded {
            Ok(parsed) => parsed,
            Err(error) => return Ok(Outcome::Failed(error.to_string())),
        };
        let mut rules = Arc::clone(&self.rules.lock().unwrap_or_else(PoisonError::into_inner));
        let mut inner: Option<Inner> = None;
        for _ in 0..=INNER_NZBS {
            // Classified once per attempt and per inner NZB, before its import starts. A
            // rejection health records while the import runs does not stop its publication.
            match self.rejected(&job.job_name, &parsed).await? {
                // A job queued before health rejected its release.
                Rejection::Articles => return Ok(Outcome::Failed(REJECTED.to_owned())),
                // The same name may be a new upload: check every article, for this job only.
                Rejection::Name if rules.check_percent < 100 => {
                    tracing::info!(
                        job = %job.id,
                        "name matches a release health recently replaced; checking every article"
                    );
                    Arc::make_mut(&mut rules).check_percent = 100;
                }
                Rejection::Name | Rejection::None => {}
            }
            // The password in the job's name opens what the job posted, not an inner NZB's files.
            let named = names::password(&job.file_name).filter(|_| inner.is_none());
            let password = named.or_else(|| parsed.meta("password").next());
            let repair_source = source
                .as_ref()
                .filter(|_| inner.is_none())
                .map(|source| (source.nzb(), source.generation()));
            let imported = tokio::select! {
                // A removal wins before the import sends its first request.
                biased;
                () = removed.cancelled() => return Ok(Outcome::Removed),
                () = self.stalled(job.id, progress) => return Ok(Outcome::Stuck),
                imported = import::import(
                    &self.client,
                    &parsed,
                    &job.job_name,
                    &job.category,
                    &rules,
                    password,
                    Arc::clone(progress),
                    self.verifier.get().map(|v| &**v as &dyn Verifier),
                    repair_source,
                    source.is_some(),
                    if inner.is_none() { &omitted } else { &[] },
                    if inner.is_none() {
                        rebuilt.clone()
                    } else {
                        infinidysk_db::repair::Patched::new()
                    },
                ) => imported,
            };
            let raw = match imported {
                Ok(Imported::Files { outputs, checks }) => {
                    if let Some(source) = &source
                        && self.db.repair_source(repair_owner).await?.as_ref() != Some(source)
                    {
                        return Ok(Outcome::Retry(
                            "The stored NZB changed during the import.".to_owned(),
                        ));
                    }
                    if let Some(saved) = &saved
                        && self.db.patched_articles(saved).await? != rebuilt
                    {
                        return Ok(Outcome::Retry(
                            "A repair was saved during the import.".to_owned(),
                        ));
                    }
                    return Ok(Outcome::Done {
                        outputs,
                        checks,
                        released: parsed.files.iter().filter_map(|f| f.date).min(),
                        nzb: inner.map_or(PublishedNzb::Queued(repair_source), PublishedNzb::Inner),
                    });
                }
                Ok(Imported::Nzb(raw)) => raw,
                Err(import::Error::Retry(error)) => return Ok(Outcome::Retry(error.to_string())),
                // After an inner NZB was followed, the stored NZB is the wrapper: not forwardable.
                Err(import::Error::Unsupported(reason)) if inner.is_none() => {
                    return Ok(Outcome::Unstreamable(reason));
                }
                Err(
                    import::Error::Unrepairable(reason)
                    | import::Error::Password(reason)
                    | import::Error::Unsupported(reason),
                ) => return Ok(Outcome::Failed(reason)),
                Err(error) if let Some(source) = &source => {
                    let mut failed = job.clone();
                    if let Some(inner) = inner {
                        let nzb_size = inner.xml.len() as u64;
                        let file_name = names::without_password(&job.file_name);
                        let encoded = blocking(move || blob::encode_nzb(&inner.xml)).await?;
                        let Some(promoted) = self
                            .db
                            .replace_queued_repair_nzb(
                                source,
                                &encoded,
                                nzb_size,
                                inner.total_bytes,
                                &file_name,
                            )
                            .await?
                        else {
                            return Ok(Outcome::Retry(
                                "The stored NZB changed during the import.".to_owned(),
                            ));
                        };
                        // Failed history must name the NZB the queue row now holds.
                        failed.nzb_blob = promoted;
                        failed.nzb_size = nzb_size;
                        failed.total_bytes = inner.total_bytes;
                        failed.file_name = file_name;
                    } else if self.db.repair_source(repair_owner).await?.as_ref() != Some(source) {
                        return Ok(Outcome::Retry(
                            "The stored NZB changed during the import.".to_owned(),
                        ));
                    }
                    if let Some(result) = self.db.par2_result(repair_owner, false).await? {
                        if result.pending() {
                            return Ok(Outcome::AwaitRepair {
                                repair: result.id,
                                reason: "Waiting for PAR2 repair.".to_owned(),
                            });
                        }
                        // The repair has ended, so the park makes the job due at once.
                        if matches!(result.state, 2 | 3) && Some(result.claim()) != prior_success {
                            return Ok(Outcome::AwaitRepair {
                                repair: result.id,
                                reason: "PAR2 completed during the import.".to_owned(),
                            });
                        }
                    } else {
                        match self.db.request_par2(repair_owner, false, now_ms()).await {
                            Ok(Some(repair)) => {
                                return Ok(Outcome::AwaitRepair {
                                    repair,
                                    reason: format!("Waiting for PAR2 repair: {error}"),
                                });
                            }
                            Err(infinidysk_db::Error::RepairQueueFull) => {
                                return Ok(Outcome::Retry("The repair queue is full.".to_owned()));
                            }
                            Ok(None) => {}
                            Err(error) => return Err(error.into()),
                        }
                    }
                    return Ok(Outcome::FailedAs(Box::new(failed), error.to_string()));
                }
                Err(error) => return Ok(Outcome::Failed(error.to_string())),
            };
            let xml = match parse_inner(raw).await {
                Ok((xml, next)) => {
                    parsed = next;
                    xml
                }
                Err(message) => return Ok(Outcome::Failed(message)),
            };
            tracing::info!(job = %job.id, "the download is an NZB file; importing that NZB");
            inner = Some(Inner {
                xml,
                total_bytes: parsed.files.iter().map(nzb::File::bytes).sum(),
            });
        }
        Ok(Outcome::Failed(NESTED_TOO_DEEP.to_owned()))
    }

    async fn read_repair(
        &self,
        source: &infinidysk_db::repair::Source,
        patch: &infinidysk_core::repair::Patch,
    ) -> Result<(), infinidysk_nntp::Error> {
        let posted = &patch.source;
        if let Some(id) = &posted.message_id {
            return self.client.repaired(id, None).await.map(drop);
        }
        let key = infinidysk_core::repair::Omitted {
            nzb: source.nzb(),
            generation: source.generation(),
            set: posted.set,
            file: posted.file,
            range: posted.range,
            file_length: posted.file_length,
        };
        self.client.repaired_omitted(&key).await.map(drop)
    }

    /// Returns once `progress` stood still for the stall timeout. Time with a download slot
    /// free counts. Time with every slot taken counts only while hung requests hold every
    /// slot and some of them are job `id`'s own, from this attempt or an earlier one.
    /// Waiting behind playback, health checks, another job's hung requests or an import
    /// that still gets answers is not a stall.
    async fn stalled(&self, id: JobId, progress: &Progress) {
        let tick = (self.stall / 10).min(Duration::from_secs(5));
        let mut last = progress.answered();
        let mut seen = self.answers();
        let mut idle = Duration::ZERO;
        loop {
            tokio::time::sleep(tick).await;
            let now = progress.answered();
            let before = std::mem::replace(&mut seen, self.answers());
            if now != last {
                last = now;
                idle = Duration::ZERO;
            } else if progress.only_waiting_for_check() {
                // Queued behind other imports for a check slot: nothing of this job is out.
            } else if self.client.free_permits() != Some(0)
                || self.held_up(id, progress, &before, &seen)
            {
                idle += tick;
                if idle >= self.stall {
                    return;
                }
            }
        }
    }

    /// Whether hung requests hold every download slot while job `id` waits: requests of
    /// ended attempts, and of imports that got no answer since `before`. It counts only
    /// while some are the job's own (`progress` holds a slot, or an earlier attempt of the
    /// job left requests behind), so a job that only waits behind another job's hang never
    /// counts that hang as its own.
    fn held_up(
        &self,
        id: JobId,
        progress: &Progress,
        before: &[(Arc<Progress>, u64)],
        now: &[(Arc<Progress>, u64)],
    ) -> bool {
        let Some(total) = self.client.total_permits() else {
            return false;
        };
        let (abandoned, own) = self.abandoned(id);
        (progress.held() > 0 || own > 0) && abandoned + held_still(before, now) >= total
    }

    /// Download slots held by the requests ended attempts left behind: by every job, and
    /// by job `id`'s earlier attempts.
    fn abandoned(&self, id: JobId) -> (usize, usize) {
        let mut draining = self.lock_draining();
        draining.retain(|(_, p)| p.held() > 0);
        draining.iter().fold((0, 0), |(all, own), (job, p)| {
            let held = p.held();
            (all + held, if *job == id { own + held } else { own })
        })
    }

    /// Each importing job's progress with its answers so far.
    fn answers(&self) -> Vec<(Arc<Progress>, u64)> {
        self.lock_active()
            .iter()
            .map(|(_, running)| (Arc::clone(&running.progress), running.progress.answered()))
            .collect()
    }

    /// Creates the missing `/content/<category>` folders, so apps checking the folders SAB
    /// reports find them before the first download lands.
    pub async fn add_categories(&self, categories: &[&str]) -> Result<(), Error> {
        let _serial = self.serial.lock().await;
        let content = self
            .db
            .item(ItemId::CONTENT)
            .await?
            .ok_or(infinidysk_db::Error::Corrupt("/content is missing"))?;
        for category in categories {
            if let Some(category) = names::sanitize(category) {
                self.dir(&content, &category).await?;
            }
        }
        Ok(())
    }

    async fn dir(&self, parent: &Item, name: &str) -> Result<Item, Error> {
        let item = Item::child(parent, name, ItemKind::Directory)?;
        if let Some(found) = self.db.item_by_path(&item.path).await? {
            return Ok(found);
        }
        if let Err(error) = self.db.insert(std::slice::from_ref(&item), &[]).await {
            // Created meanwhile by someone else, such as a WebDAV client.
            return self
                .db
                .item_by_path(&item.path)
                .await?
                .ok_or_else(|| error.into());
        }
        Ok(item)
    }

    /// A not yet existing job directory: `name`, then `name (2)` … `name (99)`, compared
    /// case-insensitively as Windows clients do.
    // A WARN span so slow-query warnings name the caller even when logs are filtered to warnings.
    #[tracing::instrument(level = "warn", skip_all)]
    async fn free_dir(&self, parent: &Item, name: &str) -> Result<Option<Item>, Error> {
        // Candidates match case-insensitively (ASCII-only, like the search paths:
        // identical on SQLite and PostgreSQL). The probe hits `items_parent_folded`, so
        // it costs the candidate count, not the category's folder count.
        let candidates: Vec<String> = (1..=MAX_DUPLICATES)
            .map(|n| {
                if n == 1 {
                    name.to_owned()
                } else {
                    format!("{name} ({n})")
                }
            })
            .collect();
        let taken: HashSet<String> = self
            .db
            .taken_child_names(parent.id, &candidates)
            .await?
            .into_iter()
            .collect();
        let handoff = self.handoff.get();
        for display in &candidates {
            if taken.contains(&display.to_ascii_lowercase()) {
                continue;
            }
            if let Some(handoff) = handoff
                && handoff
                    .taken(&parent.name, display)
                    .await
                    .map_err(Error::Handoff)?
            {
                continue;
            }
            return Ok(Some(Item::child(parent, display, ItemKind::Directory)?));
        }
        Ok(None)
    }
}

type Blobs = Vec<(BlobId, Vec<u8>)>;

struct ImportedFile {
    item: ItemId,
    blob: BlobId,
    index: usize,
    output: Output,
}

/// The job directory, its subdirectories and files (parents first), metadata blobs and
/// files; `released` is the posting time in Unix seconds.
fn tree(
    mut dir: Item,
    nzb: BlobId,
    released: Option<i64>,
    outputs: Vec<Output>,
) -> Result<(Vec<Item>, Blobs, Vec<ImportedFile>), Error> {
    dir.nzb_blob = Some(nzb);
    let mut items = vec![dir];
    let mut dirs: HashMap<Vec<String>, usize> = HashMap::new();
    let mut blobs = Vec::with_capacity(outputs.len());
    let mut files = Vec::with_capacity(outputs.len());
    for (index, output) in outputs.into_iter().enumerate() {
        let Some((file, parents)) = output.path.split_last() else {
            continue;
        };
        let mut parent = 0;
        for depth in 1..=parents.len() {
            let key: Vec<String> = parents[..depth].iter().map(|p| fold(p)).collect();
            parent = if let Some(&at) = dirs.get(&key) {
                at
            } else {
                let item = Item::child(&items[parent], &parents[depth - 1], ItemKind::Directory)?;
                items.push(item);
                dirs.insert(key, items.len() - 1);
                items.len() - 1
            };
        }
        let kind = match output.meta {
            FileMeta::Nzb(_) => ItemKind::NzbFile,
            FileMeta::Multipart(_) | FileMeta::Archive(_) | FileMeta::Sliced(_) => {
                ItemKind::Multipart
            }
        };
        let mut item = Item::child(&items[parent], file, kind)?;
        let id = BlobId::new();
        item.size = Some(output.meta.size());
        item.encrypted = output.meta.encrypted();
        item.meta_blob = Some(id);
        item.nzb_blob = Some(nzb);
        item.release_date = released.map(|s| s.saturating_mul(1000));
        blobs.push((id, blob::encode_meta(&output.meta)?));
        files.push(ImportedFile {
            item: item.id,
            blob: id,
            index,
            output,
        });
        items.push(item);
    }
    Ok((items, blobs, files))
}

/// The job folder in `/content/<category>/<job>/…` and the file can each have their own
/// duplicate suffix. Sidecars can have several extensions.
fn uses_job_name(file: &Item) -> bool {
    fn without_duplicate(name: &str, max: u32) -> Option<&str> {
        let (stem, digits) = name.strip_suffix(')')?.rsplit_once(" (")?;
        if digits.starts_with(['0', '+']) {
            return None;
        }
        (2..=max).contains(&digits.parse().ok()?).then_some(stem)
    }

    let Some(folder) = file.path.split('/').nth(3) else {
        return false;
    };
    let duplicate = file
        .name
        .rsplit_once('.')
        .and_then(|(stem, _)| without_duplicate(stem, u32::MAX));
    let matches = |job: &str| {
        file.name
            .strip_prefix(job)
            .is_some_and(|s| s.starts_with('.'))
            || duplicate == Some(job)
    };
    matches(folder) || without_duplicate(folder, MAX_DUPLICATES).is_some_and(matches)
}

fn elapsed_ms(started: Instant) -> u64 {
    u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX)
}

/// An NZB file found in a download, as XML and parsed; the error is the job's failure.
async fn parse_inner(raw: Vec<u8>) -> Result<(Vec<u8>, nzb::Nzb), String> {
    blocking(move || -> Result<_, nzb::Error> {
        let xml = nzb::decompress(&raw)?.into_owned();
        let parsed = nzb::parse(&xml)?;
        Ok((xml, parsed))
    })
    .await
    .map_err(|error| format!("The NZB file in this download is not usable: {error}"))
}

/// Runs CPU-heavy NZB work (hundreds of ms for a large NZB) off the async runtime.
async fn blocking<T: Send + 'static>(f: impl FnOnce() -> T + Send + 'static) -> T {
    match tokio::task::spawn_blocking(f).await {
        Ok(value) => value,
        // Cancellation only happens at runtime shutdown.
        Err(error) => std::panic::resume_unwind(
            error
                .try_into_panic()
                .unwrap_or_else(|e| Box::new(e.to_string())),
        ),
    }
}

/// When a job with `attempts` earlier failed attempts may run again after failing once more.
fn retry_at(attempts: u32) -> i64 {
    now_ms().saturating_add(backoff(attempts))
}

/// Milliseconds to wait after the failed attempt following `attempts` earlier ones.
fn backoff(attempts: u32) -> i64 {
    let step = usize::try_from(attempts)
        .unwrap_or(usize::MAX)
        .min(BACKOFF_MINUTES.len() - 1);
    i64::try_from(Duration::from_mins(BACKOFF_MINUTES[step]).as_millis()).unwrap_or(i64::MAX)
}

fn history(
    job: &QueueEntry,
    started: Instant,
    status: JobStatus,
    fail_message: Option<String>,
    download_dir: Option<ItemId>,
) -> HistoryEntry {
    HistoryEntry {
        id: job.id,
        created_at: now_ms(),
        file_name: job.file_name.clone(),
        job_name: job.job_name.clone(),
        category: job.category.clone(),
        status,
        total_bytes: job.total_bytes,
        download_seconds: i32::try_from(started.elapsed().as_secs()).unwrap_or(i32::MAX),
        fail_message,
        download_dir,
        nzb_blob: Some(job.nzb_blob),
        storage: None,
        indexer_name: job.indexer_name.clone(),
        external_id: None,
    }
}

#[cfg(test)]
mod tests {
    use super::{Item, ItemId, ItemKind, uses_job_name};
    use std::fmt::Write as _;
    use std::sync::Arc;
    use std::time::Duration;

    #[test]
    fn a_file_named_after_its_job_folder_is_recognised() {
        let file = |path: &str| Item {
            id: ItemId::CONTENT,
            parent: None,
            name: path.rsplit('/').next().unwrap_or(path).to_owned(),
            path: path.to_owned(),
            kind: ItemKind::NzbFile,
            size: None,
            meta_blob: None,
            nzb_blob: None,
            created_at: 0,
            release_date: None,
            health_state: infinidysk_db::HealthState::Unchecked,
            encrypted: false,
            pinned: false,
        };
        for path in [
            "/content/tv/job/job.mkv",
            "/content/tv/job (2)/job.en.srt",
            "/content/tv/job/job (2).mkv",
        ] {
            assert!(uses_job_name(&file(path)), "{path}");
        }
        for path in ["/content/tv/job/other.mkv", "/content/tv/job/jobs.mkv"] {
            assert!(!uses_job_name(&file(path)), "{path}");
        }
    }

    use infinidysk_db::{Db, now_ms};
    use infinidysk_nntp::{Client, Downloads, Endpoint, Pool, PoolConfig, Provider, TlsMode};
    use infinidysk_testkit::{LoopbackServer, post};

    use super::{Queue, Submission};

    #[tokio::test(flavor = "multi_thread")]
    async fn a_removal_between_reading_and_claiming_a_job_fetches_and_records_nothing() {
        let articles = post("c", "Clip.mkv", &[7; 4000], 1000);
        let mut xml = String::from("<nzb><file poster=\"p\" date=\"0\" subject=\"Clip.mkv\">");
        xml.push_str("<groups><group>a.b</group></groups><segments>");
        for (i, a) in articles.iter().enumerate() {
            let number = i + 1;
            let id = &a.message_id;
            write!(
                xml,
                "<segment bytes=\"1100\" number=\"{number}\">{id}</segment>"
            )
            .unwrap();
        }
        xml.push_str("</segments></file></nzb>");
        let server = LoopbackServer::start(articles).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 5,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(32)).unwrap(),
            key: "p0".to_owned(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]);
        let path = std::env::temp_dir().join(format!(
            "infinidysk-queue-{}.sqlite",
            infinidysk_core::ItemId::new()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        let queue = Arc::new(Queue::new(db, Arc::new(client)));
        let job = Submission {
            file_name: "job.nzb",
            category: "tv",
            priority: 0,
            post_processing: 0,
            indexer_name: None,
        };
        let id = queue.enqueue(&job, xml.as_bytes()).await.unwrap();

        // The steps of `claim`, with the removal sent after its read.
        let serial = queue.serial.lock().await;
        let job = queue.db.next_jobs(now_ms(), 1).await.unwrap().remove(0);
        assert_eq!(job.id, id);
        let removing = tokio::spawn({
            let queue = Arc::clone(&queue);
            async move { queue.remove_job(id).await }
        });
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(!removing.is_finished(), "the removal waits for the claim");
        let running = queue.activate(job.id);
        drop(serial);
        assert!(removing.await.unwrap().unwrap());
        assert!(running.removed.is_cancelled());

        queue.process(job, running).await;
        assert!(queue.active().is_empty(), "the slot is free");
        assert_eq!(server.body_commands(), 0, "no article fetched");
        assert_eq!(queue.db.queue().await.unwrap().len(), 0, "not queued");
        assert_eq!(queue.db.history().await.unwrap().len(), 0, "no history");
        assert!(
            queue
                .db
                .item_by_path("/content/tv/job")
                .await
                .unwrap()
                .is_none()
        );
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn due_work_and_active_imports_make_a_diagnostic_wait() {
        let articles = post("c", "Clip.mkv", &[7; 4000], 1000);
        let mut xml = String::from("<nzb><file poster=\"p\" date=\"0\" subject=\"Clip.mkv\">");
        xml.push_str("<groups><group>a.b</group></groups><segments>");
        for (i, a) in articles.iter().enumerate() {
            let number = i + 1;
            let id = &a.message_id;
            write!(
                xml,
                "<segment bytes=\"1100\" number=\"{number}\">{id}</segment>"
            )
            .unwrap();
        }
        xml.push_str("</segments></file></nzb>");
        let server = LoopbackServer::start(articles).await.unwrap();
        let endpoint = Endpoint::new(
            "127.0.0.1",
            server.addr().port(),
            TlsMode::Plain,
            None,
            Duration::from_secs(5),
        )
        .unwrap();
        let config = PoolConfig {
            max_connections: 5,
            pipeline_depth: 4,
            idle_timeout: Duration::from_secs(5),
            min_connections: 0,
        };
        let client = Client::new([Provider {
            pool: Pool::new(endpoint, config, Downloads::new(32)).unwrap(),
            key: "p0".to_owned(),
            name: String::new(),
            priority: 0,
            backbone: None,
        }]);
        let path = std::env::temp_dir().join(format!(
            "infinidysk-queue-{}.sqlite",
            infinidysk_core::ItemId::new()
        ));
        let db = Db::connect(&format!("sqlite:{}", path.display()))
            .await
            .unwrap();
        let queue = Arc::new(Queue::new(db, Arc::new(client)));

        // An idle, unpaused queue lets the test hold the gate at once.
        assert!(!queue.diagnostic_wait().await, "nothing is due");

        let job = Submission {
            file_name: "job.nzb",
            category: "tv",
            priority: 0,
            post_processing: 0,
            indexer_name: None,
        };
        queue.enqueue(&job, xml.as_bytes()).await.unwrap();
        assert!(
            queue.diagnostic_wait().await,
            "due work gets its turn before the hold"
        );

        // A stored pause claims nothing anyway, so the hold may proceed; the pause
        // itself is never touched.
        queue.set_paused(true).await.unwrap();
        assert!(
            !queue.diagnostic_wait().await,
            "a paused queue claims nothing"
        );
        assert!(queue.is_paused(), "the saved pause is unchanged");

        // An active import refuses the hold even while paused.
        let serial = queue.serial.lock().await;
        let job = queue.db.next_jobs(now_ms(), 1).await.unwrap().remove(0);
        let _running = queue.activate(job.id);
        drop(serial);
        assert!(
            queue.diagnostic_wait().await,
            "an active import refuses the hold"
        );
    }

    #[test]
    fn backoff_doubles_to_fifteen_minutes_then_stays() {
        let minutes: Vec<i64> = [0, 1, 2, 3, 4, 5, u32::MAX]
            .map(|a| super::backoff(a) / 60_000)
            .into();
        assert_eq!(minutes, [1, 2, 4, 8, 15, 15, 15]);
    }
}
